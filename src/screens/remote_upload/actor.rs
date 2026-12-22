//! Per-vehicle sequential actor (`probe -> upload hook`) for `remote-upload`.

use std::time::Duration;

use time::OffsetDateTime;
use tokio::sync::{broadcast, mpsc, oneshot, watch};
use tokio::time::Instant;
use tracing::{error, warn};
use uuid::Uuid;

use crate::screens::remote_upload::hook::{HookRecord, HookStatus, UploadHookSpec};
use crate::screens::remote_upload::runtime::HubEvent;
use crate::screens::remote_upload::schema::{
    build_probe_payload, build_upload_payload, topic_probe_req, topic_upload_req, InboundEvent,
};
use crate::screens::remote_upload::transport::AwsIotPublisher;
use crate::vehicle::{SerialNumber, Vincode};

pub const PROBE_ATTEMPTS: usize = 2;
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(60);
pub const UPLOAD_ACCEPT_TIMEOUT: Duration = Duration::from_secs(120);
pub const UPLOAD_STALL_TIMEOUT: Duration = Duration::from_secs(10_800);

#[derive(Clone)]
pub enum VehicleEvent {
    Connected,
    Disconnected,
    ProbeTick,
    Inbound(InboundEvent),
}

pub struct Actor {
    pub sn: SerialNumber,
    pub publisher_rx: watch::Receiver<Option<AwsIotPublisher>>,
    pub outbox_tx: mpsc::Sender<(String, Vec<u8>)>,
    pub hub_tx: mpsc::Sender<HubEvent>,
}

impl Actor {
    pub async fn run(
        self,
        authorized_hook: Option<UploadHookSpec>,
        mut upload: Option<HookRecord>,
        mut rx: broadcast::Receiver<VehicleEvent>,
    ) {
        // Resume any actively timed upload loaded from roster.toml.
        if let Some(rec) = upload.as_mut() {
            if matches!(rec.status, HookStatus::Pending | HookStatus::Accepted) {
                self.track_upload(rec, &mut rx).await;
            }
        }

        while let Some(ev) = self.next_event(&mut rx).await {
            match ev {
                VehicleEvent::Connected => {}
                VehicleEvent::ProbeTick | VehicleEvent::Inbound(InboundEvent::Hello { .. })
                    if self.is_connected() => {}
                VehicleEvent::Inbound(inbound) => {
                    self.handle_waiting_upload(&mut upload, inbound, &mut rx)
                        .await;
                    continue;
                }
                _ => continue,
            }

            match self.probe(&mut rx).await {
                Some(Ok(vin)) => {
                    let now = OffsetDateTime::now_utc();
                    let _ = self
                        .hub_tx
                        .send(HubEvent::VehicleOnline {
                            sn: self.sn,
                            vin,
                            now,
                        })
                        .await;
                    if self.is_connected() && upload.is_none() {
                        if let Some(spec) = &authorized_hook {
                            upload = self.run_upload_hook(spec, &mut rx).await;
                        }
                    }
                }
                Some(Err(())) => {
                    let _ = self.hub_tx.send(HubEvent::VehicleOffline(self.sn)).await;
                }
                None => {}
            }
        }
    }

    fn is_connected(&self) -> bool {
        self.publisher_rx.borrow().is_some()
    }

    async fn next_event(&self, rx: &mut broadcast::Receiver<VehicleEvent>) -> Option<VehicleEvent> {
        loop {
            match rx.recv().await {
                Ok(VehicleEvent::Inbound(ev)) if ev.sn() != self.sn => continue,
                Ok(ev) => return Some(ev),
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    warn!(
                        "Vehicle {} lagged behind broadcast by {n} events, skipped",
                        self.sn
                    );
                }
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    }

    async fn publish(&self, topic: String, payload: Vec<u8>) {
        if let Err(error) = self.outbox_tx.send((topic, payload)).await {
            error!("Failed to queue MQTT publish due to {error}");
        }
    }

    /// Sends up to `PROBE_ATTEMPTS` `getStatus` requests.
    /// Returns `Some(Ok(vin))` on reply, `Some(Err(()))` on timeout, or `None` on disconnect.
    async fn probe(
        &self,
        rx: &mut broadcast::Receiver<VehicleEvent>,
    ) -> Option<Result<Option<Vincode>, ()>> {
        let mut valid_ids = Vec::with_capacity(PROBE_ATTEMPTS);
        for _ in 0..PROBE_ATTEMPTS {
            let req_id = format!("probe-{}", Uuid::new_v4());
            valid_ids.push(req_id.clone());
            self.publish(
                topic_probe_req(self.sn),
                build_probe_payload(self.sn, &req_id, OffsetDateTime::now_utc()).into_bytes(),
            )
            .await;

            let deadline = Instant::now() + PROBE_TIMEOUT;
            loop {
                match tokio::time::timeout_at(deadline, self.next_event(rx)).await {
                    Ok(Some(VehicleEvent::Disconnected)) | Ok(None) => return None,
                    Ok(Some(VehicleEvent::Inbound(InboundEvent::ProbeReply {
                        vin,
                        request_id,
                        ..
                    }))) if valid_ids.iter().any(|id| id == &request_id) => return Some(Ok(vin)),
                    Ok(Some(_)) => continue,
                    Err(_) => break,
                }
            }
        }
        Some(Err(()))
    }

    async fn run_upload_hook(
        &self,
        spec: &UploadHookSpec,
        rx: &mut broadcast::Receiver<VehicleEvent>,
    ) -> Option<HookRecord> {
        let now = OffsetDateTime::now_utc();
        let request_id = Uuid::new_v4().to_string();
        let mut record = HookRecord {
            sn: spec.sn,
            request_id: request_id.clone(),
            sent_at: now,
            last_progress_at: None,
            since: spec.since,
            until: spec.until,
            dirs: spec.dirs.clone(),
            status: HookStatus::Pending,
            reason: String::new(),
        };
        let (reply_tx, reply_rx) = oneshot::channel();
        if self
            .hub_tx
            .send(HubEvent::RecordPendingUpload {
                record: record.clone(),
                reply: reply_tx,
            })
            .await
            .is_err()
            || !reply_rx.await.unwrap_or(false)
        {
            return None;
        }

        let payload = build_upload_payload(
            spec.sn,
            spec.vin,
            &request_id,
            spec.since,
            spec.until,
            &spec.dirs,
            now,
        )
        .into_bytes();
        self.publish(topic_upload_req(spec.sn), payload).await;
        self.track_upload(&mut record, rx).await;
        Some(record)
    }

    async fn handle_waiting_upload(
        &self,
        upload: &mut Option<HookRecord>,
        inbound: InboundEvent,
        rx: &mut broadcast::Receiver<VehicleEvent>,
    ) {
        let Some(rec) = upload.as_mut().filter(|r| r.status == HookStatus::Waiting) else {
            return;
        };
        let now = OffsetDateTime::now_utc();
        match inbound {
            InboundEvent::UploadProgress { request_id, .. }
            | InboundEvent::UploadIncomplete {
                request_id,
                accepted: true,
                ..
            } if request_id == rec.request_id => {
                rec.status = HookStatus::Accepted;
                rec.last_progress_at = Some(now);
                let _ = self.hub_tx.send(HubEvent::UpdateHook(rec.clone())).await;
                self.track_upload(rec, rx).await;
            }
            InboundEvent::UploadCompleted { request_id, .. } if request_id == rec.request_id => {
                rec.status = HookStatus::Completed;
                rec.last_progress_at = Some(now);
                rec.reason.clear();
                let _ = self.hub_tx.send(HubEvent::UpdateHook(rec.clone())).await;
            }
            InboundEvent::UploadIncomplete {
                request_id,
                accepted: false,
                reason,
                ..
            } if request_id == rec.request_id => {
                rec.status = HookStatus::Failed;
                rec.last_progress_at = Some(now);
                rec.reason = reason;
                let _ = self.hub_tx.send(HubEvent::UpdateHook(rec.clone())).await;
            }
            _ => {}
        }
    }

    async fn track_upload(
        &self,
        record: &mut HookRecord,
        rx: &mut broadcast::Receiver<VehicleEvent>,
    ) {
        let mut deadline = match record.status {
            HookStatus::Pending => Instant::now() + UPLOAD_ACCEPT_TIMEOUT,
            HookStatus::Accepted => Instant::now() + UPLOAD_STALL_TIMEOUT,
            _ => return,
        };

        loop {
            let next = tokio::time::timeout_at(deadline, self.next_event(rx)).await;
            let now = OffsetDateTime::now_utc();
            match next {
                Ok(None) => return,
                Ok(Some(VehicleEvent::Inbound(
                    InboundEvent::UploadProgress { request_id, .. }
                    | InboundEvent::UploadIncomplete {
                        request_id,
                        accepted: true,
                        ..
                    },
                ))) if request_id == record.request_id => {
                    record.status = HookStatus::Accepted;
                    record.last_progress_at = Some(now);
                    deadline = Instant::now() + UPLOAD_STALL_TIMEOUT;
                    let _ = self.hub_tx.send(HubEvent::UpdateHook(record.clone())).await;
                }
                Ok(Some(VehicleEvent::Inbound(InboundEvent::UploadCompleted {
                    request_id,
                    ..
                }))) if request_id == record.request_id => {
                    record.status = HookStatus::Completed;
                    record.last_progress_at = Some(now);
                    record.reason.clear();
                    let _ = self.hub_tx.send(HubEvent::UpdateHook(record.clone())).await;
                    return;
                }
                Ok(Some(VehicleEvent::Inbound(InboundEvent::UploadIncomplete {
                    request_id,
                    accepted: false,
                    reason,
                    ..
                }))) if request_id == record.request_id => {
                    record.status = HookStatus::Failed;
                    record.last_progress_at = Some(now);
                    record.reason = reason;
                    let _ = self.hub_tx.send(HubEvent::UpdateHook(record.clone())).await;
                    return;
                }
                Ok(Some(_)) => {}
                Err(_) if record.status == HookStatus::Pending => {
                    record.status = HookStatus::Failed;
                    record.reason = "accept timeout".to_owned();
                    let _ = self.hub_tx.send(HubEvent::UpdateHook(record.clone())).await;
                    return;
                }
                Err(_) => {
                    record.status = HookStatus::Waiting;
                    let _ = self.hub_tx.send(HubEvent::UpdateHook(record.clone())).await;
                    return;
                }
            }
        }
    }
}
