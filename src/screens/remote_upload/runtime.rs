//! Event-driven runtime for `remote-upload`: SigV4 WSS reconnect loop, 8-filter subscribe
//! batching, per-vehicle actor tasks in a `JoinSet`, and fail-closed `roster.toml` persistence.

use std::collections::BTreeSet;
use std::time::Duration;

use time::OffsetDateTime;
use tokio::sync::{broadcast, mpsc, oneshot, watch};
use tokio::task::JoinSet;
use tokio::time::{Instant, MissedTickBehavior};
use tracing::{error, info, warn};

use crate::display::Display;
use crate::epd::Render;
use crate::error::{Error, Result};
use crate::frame::Frame;
use crate::handle_shutdown_signal;
use crate::screens::remote_upload::actor::{Actor, VehicleEvent};
use crate::screens::remote_upload::hook::{HookRecord, UploadHookSpec};
use crate::screens::remote_upload::roster::Roster;
use crate::screens::remote_upload::schema::{build_subscribe_batches, parse_inbound_message};
use crate::screens::remote_upload::sigv4::{sign_iot_wss_url, AwsCredentials};
use crate::screens::remote_upload::transport::{AwsIotPublisher, AwsIotWsSession, IncomingPublish};
use crate::screens::remote_upload::{view, ConnState, Model, OnlineState, VehicleState};
use crate::vehicle::{SerialNumber, Vincode};

pub const PROBE_PERIOD: Duration = Duration::from_secs(600);
const RECONNECT_INITIAL_COOLDOWN: Duration = Duration::from_secs(2);
const RECONNECT_MAX_COOLDOWN: Duration = Duration::from_secs(60);
const STABLE_SESSION_THRESHOLD: Duration = Duration::from_secs(30);

pub struct RuntimeBuilder<R: Render> {
    pub display: Display<R>,
    pub aws_endpoint: String,
    pub aws_mqtt_client: String,
    pub aws_region: String,
    pub aws_creds: Option<AwsCredentials>,
    pub vehicles: Vec<SerialNumber>,
    pub hooks: Vec<UploadHookSpec>,
    pub roster: Roster,
}

impl<R: Render> RuntimeBuilder<R> {
    pub fn build(self) -> Result<Runtime<R>> {
        let mut seen = BTreeSet::new();
        for &sn in &self.vehicles {
            if !seen.insert(sn) {
                return Err(Error::DuplicateVehicleSn(sn.to_string()));
            }
        }
        Ok(Runtime {
            display: self.display,
            aws_endpoint: self.aws_endpoint,
            aws_mqtt_client: self.aws_mqtt_client,
            aws_region: self.aws_region,
            aws_creds: self.aws_creds,
            vehicles: self.vehicles,
            hooks: self.hooks,
            roster: self.roster,
        })
    }
}

pub struct Runtime<R: Render> {
    display: Display<R>,
    aws_endpoint: String,
    aws_mqtt_client: String,
    aws_region: String,
    aws_creds: Option<AwsCredentials>,
    vehicles: Vec<SerialNumber>,
    hooks: Vec<UploadHookSpec>,
    roster: Roster,
}

impl<R: Render> Runtime<R> {
    pub async fn run(mut self) {
        let (frame_tx, frame_rx) = watch::channel(Frame::empty());
        let mut model = Model::new(self.vehicles.clone(), &self.hooks, &self.roster);
        let authorized: BTreeSet<SerialNumber> = self.hooks.iter().map(|h| h.sn).collect();
        let batches = build_subscribe_batches(&self.vehicles, &authorized);
        let (hub_tx, hub_rx) = mpsc::channel::<HubEvent>(128);
        let (outbox_tx, outbox_rx) = mpsc::channel::<(String, Vec<u8>)>(128);
        let (incoming_tx, incoming_rx) = mpsc::channel::<IncomingPublish>(128);
        let (publisher_tx, publisher_rx) = watch::channel::<Option<AwsIotPublisher>>(None);

        let (vehicle_tx, _) = broadcast::channel::<VehicleEvent>(256);
        let _ = frame_tx.send(view(&model));

        let handle_mqtt_connection = handle_mqtt_connection(
            self.aws_endpoint,
            self.aws_mqtt_client,
            self.aws_region,
            self.aws_creds,
            batches,
            incoming_tx,
            publisher_tx,
            hub_tx.clone(),
        );
        let handle_incoming_publishes = handle_incoming_publishes(incoming_rx, vehicle_tx.clone());
        let handle_outgoing_publishes = handle_outgoing_publishes(publisher_rx.clone(), outbox_rx);
        let handle_probe_ticks = handle_probe_ticks(vehicle_tx.clone());
        let initial_vehicles: Vec<VehicleState> = model.vehicles.values().cloned().collect();
        let handle_vehicle_actors = handle_vehicle_actors(
            initial_vehicles,
            vehicle_tx.clone(),
            publisher_rx,
            outbox_tx,
            hub_tx,
        );
        let handle_model_updates =
            handle_model_updates(&mut model, &mut self.roster, vehicle_tx, frame_tx, hub_rx);
        let handle_display_loop = self.display.handle_display_loop(frame_rx);
        let handle_shutdown_signal = handle_shutdown_signal();

        tokio::select! {
            _ = handle_shutdown_signal => info!("Shutdown signal received, stopping"),
            _ = handle_display_loop => error!("Task handles display loop has ended"),
            _ = handle_mqtt_connection => error!("Task handles MQTT connection has ended"),
            _ = handle_incoming_publishes => error!("Task handles incoming MQTT publishes has ended"),
            _ = handle_outgoing_publishes => error!("Task handles outgoing MQTT publishes has ended"),
            _ = handle_probe_ticks => error!("Task handles probe ticks has ended"),
            _ = handle_vehicle_actors => error!("Task handles vehicle actors has ended"),
            _ = handle_model_updates => error!("Task handles remote-upload model updates has ended"),
        }
        self.display.clear_and_sleep().await;
    }
}

pub enum HubEvent {
    Connected,
    Disconnected,
    AuthFailed(String),
    VehicleOnline {
        sn: SerialNumber,
        vin: Option<Vincode>,
        now: OffsetDateTime,
    },
    VehicleOffline(SerialNumber),
    RecordPendingUpload {
        record: HookRecord,
        reply: oneshot::Sender<bool>,
    },
    UpdateHook(HookRecord),
}

async fn handle_vehicle_actors(
    vehicles: Vec<VehicleState>,
    vehicle_tx: broadcast::Sender<VehicleEvent>,
    publisher_rx: watch::Receiver<Option<AwsIotPublisher>>,
    outbox_tx: mpsc::Sender<(String, Vec<u8>)>,
    hub_tx: mpsc::Sender<HubEvent>,
) {
    let mut tasks = JoinSet::new();
    for state in vehicles {
        let rx = vehicle_tx.subscribe();
        let actor = Actor {
            sn: state.sn,
            publisher_rx: publisher_rx.clone(),
            outbox_tx: outbox_tx.clone(),
            hub_tx: hub_tx.clone(),
        };
        tasks.spawn(actor.run(state.authorized_hook, state.upload, rx));
    }
    if tasks.is_empty() {
        std::future::pending::<()>().await;
        return;
    }
    if let Some(Err(error)) = tasks.join_next().await {
        error!("Vehicle actor task panicked due to {error}");
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_mqtt_connection(
    aws_endpoint: String,
    aws_mqtt_client: String,
    aws_region: String,
    aws_creds: Option<AwsCredentials>,
    batches: Vec<Vec<String>>,
    incoming_tx: mpsc::Sender<IncomingPublish>,
    publisher_tx: watch::Sender<Option<AwsIotPublisher>>,
    hub_tx: mpsc::Sender<HubEvent>,
) {
    let Some(creds) = aws_creds else {
        let _ = hub_tx
            .send(HubEvent::AuthFailed(
                "AWS credentials are missing from environment".into(),
            ))
            .await;
        std::future::pending::<()>().await;
        return;
    };
    let mut backoff = RECONNECT_INITIAL_COOLDOWN;
    loop {
        let url = sign_iot_wss_url(
            &aws_endpoint,
            &aws_region,
            &creds,
            OffsetDateTime::now_utc(),
        );
        info!("Connecting to AWS IoT MQTT WebSocket");

        let (publisher, mut poller) = match async {
            let (mut session, mut poller) =
                AwsIotWsSession::connect(url, aws_mqtt_client.clone(), incoming_tx.clone()).await?;
            for batch in &batches {
                session.subscribe_batch(batch.clone(), &mut poller).await?;
            }
            Ok::<_, Error>((session.into_publisher(), poller))
        }
        .await
        {
            Ok(pair) => pair,
            Err(Error::AuthFailed(reason)) => {
                let _ = hub_tx.send(HubEvent::AuthFailed(reason)).await;
                std::future::pending::<()>().await;
                return;
            }
            Err(error) => {
                warn!("Failed to connect or subscribe to AWS IoT due to {error}, retrying");
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(RECONNECT_MAX_COOLDOWN);
                continue;
            }
        };

        publisher_tx.send_replace(Some(publisher));
        if hub_tx.send(HubEvent::Connected).await.is_err() {
            return;
        }
        let connected_at = Instant::now();

        let auth_failed = match poller.wait().await {
            Err(Error::AuthFailed(reason)) => Some(reason),
            Err(error) => {
                warn!("MQTT connection lost due to {error}, retrying");
                None
            }
            Ok(()) => None,
        };
        publisher_tx.send_replace(None);
        if let Some(reason) = auth_failed {
            let _ = hub_tx.send(HubEvent::AuthFailed(reason)).await;
            std::future::pending::<()>().await;
            return;
        }
        if hub_tx.send(HubEvent::Disconnected).await.is_err() {
            return;
        }
        if connected_at.elapsed() >= STABLE_SESSION_THRESHOLD {
            backoff = RECONNECT_INITIAL_COOLDOWN;
        }
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(RECONNECT_MAX_COOLDOWN);
    }
}

async fn handle_probe_ticks(vehicle_tx: broadcast::Sender<VehicleEvent>) {
    let mut interval = tokio::time::interval_at(Instant::now() + PROBE_PERIOD, PROBE_PERIOD);
    interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        interval.tick().await;
        let _ = vehicle_tx.send(VehicleEvent::ProbeTick);
    }
}

async fn handle_incoming_publishes(
    mut incoming_rx: mpsc::Receiver<IncomingPublish>,
    vehicle_tx: broadcast::Sender<VehicleEvent>,
) {
    while let Some(p) = incoming_rx.recv().await {
        if let Some(event) = parse_inbound_message(&p.topic, &p.payload) {
            let _ = vehicle_tx.send(VehicleEvent::Inbound(event));
        }
    }
}

async fn handle_outgoing_publishes(
    publisher_rx: watch::Receiver<Option<AwsIotPublisher>>,
    mut outbox_rx: mpsc::Receiver<(String, Vec<u8>)>,
) {
    while let Some((topic, payload)) = outbox_rx.recv().await {
        let Some(publisher) = publisher_rx.borrow().clone() else {
            continue;
        };
        if let Err(error) = publisher.publish_qos1(topic, payload).await {
            warn!("Failed to publish MQTT message due to {error}, skipped");
        }
    }
}

async fn handle_model_updates(
    model: &mut Model,
    roster: &mut Roster,
    vehicle_tx: broadcast::Sender<VehicleEvent>,
    frame_tx: watch::Sender<Frame>,
    mut hub_rx: mpsc::Receiver<HubEvent>,
) {
    while let Some(ev) = hub_rx.recv().await {
        match ev {
            HubEvent::Connected => {
                model.conn = ConnState::Active;
                let _ = vehicle_tx.send(VehicleEvent::Connected);
            }
            HubEvent::Disconnected => {
                model.conn = ConnState::Connecting;
                let _ = vehicle_tx.send(VehicleEvent::Disconnected);
            }
            HubEvent::AuthFailed(reason) => {
                error!("AWS IoT authentication failed due to {reason}");
                model.conn = ConnState::AuthError;
                let _ = vehicle_tx.send(VehicleEvent::Disconnected);
            }
            HubEvent::VehicleOnline { sn, vin, now } => {
                if let Some(v) = model.vehicles.get_mut(&sn) {
                    v.online = OnlineState::Online;
                }
                let entry = roster.vehicles.entry(sn).or_default();
                entry.last_online = Some(now);
                if vin.is_some() {
                    entry.vin = vin;
                }
                roster.save().await;
            }
            HubEvent::VehicleOffline(sn) => {
                if let Some(v) = model.vehicles.get_mut(&sn) {
                    v.online = OnlineState::Offline;
                }
            }
            HubEvent::RecordPendingUpload { record, reply } => {
                let recorded = roster.try_record_pending_upload(&record).await;
                if recorded {
                    if let Some(v) = model.vehicles.get_mut(&record.sn) {
                        v.upload = Some(record);
                    }
                }
                let _ = reply.send(recorded);
            }
            HubEvent::UpdateHook(record) => {
                if let Some(v) = model.vehicles.get_mut(&record.sn) {
                    v.upload = Some(record.clone());
                }
                roster.persist_hook(record).await;
            }
        }
        let _ = frame_tx.send(view(model));
    }
}

#[cfg(test)]
mod tests {
    use rumqttc::{AsyncClient, MqttOptions};
    use tempfile::TempDir;
    use time::macros::datetime;

    use super::*;
    use crate::screens::remote_upload::actor::{PROBE_TIMEOUT, UPLOAD_STALL_TIMEOUT};
    use crate::screens::remote_upload::hook::{default_log_dirs, HookStatus};
    use crate::screens::remote_upload::schema::InboundEvent;
    use crate::screens::remote_upload::transport::AwsIotPublisher;

    fn dummy_publisher() -> AwsIotPublisher {
        let (client, _eventloop) = AsyncClient::new(MqttOptions::new("test", "127.0.0.1", 1883), 8);
        AwsIotPublisher::from_client(client)
    }

    #[tokio::test(start_paused = true)]
    async fn runtime_persists_before_upload_publish_and_tracks_lifecycle() {
        let dir = TempDir::new().expect("tempdir must create");
        let roster_path = dir.path().join("roster.toml");
        let t0 = datetime!(2026-12-19 00:00:00 UTC);
        let t1 = datetime!(2026-12-19 06:00:00 UTC);
        let sn1 = SerialNumber::from(b"FTF62A178821B26AR00018A01");
        let sn2 = SerialNumber::from(b"FTF62A178821B26AR00018A02");
        let vin1 = Vincode::from(b"RJ021ME35VS001301");
        let hook = UploadHookSpec {
            sn: sn1,
            vin: vin1,
            since: t0,
            until: t1,
            dirs: default_log_dirs(),
        };

        let (hub_tx, hub_rx) = mpsc::channel(64);
        let (outbox_tx, mut outbox_rx) = mpsc::channel(64);
        let (_pub_tx, pub_rx) = watch::channel(Some(dummy_publisher()));
        let (frame_tx, _frame_rx) = watch::channel(Frame::empty());

        let mut model = Model::new(vec![sn1, sn2], &[hook], &Roster::default());
        let mut roster = Roster::new(&roster_path);
        let (vehicle_tx, _) = broadcast::channel(64);
        let initial_vehicles: Vec<VehicleState> = model.vehicles.values().cloned().collect();
        let vehicle_actors = tokio::spawn(handle_vehicle_actors(
            initial_vehicles,
            vehicle_tx.clone(),
            pub_rx,
            outbox_tx,
            hub_tx.clone(),
        ));
        tokio::task::yield_now().await;

        let hub_vehicle_tx = vehicle_tx.clone();
        let hub_task = tokio::spawn(async move {
            handle_model_updates(&mut model, &mut roster, hub_vehicle_tx, frame_tx, hub_rx).await;
            model
        });

        // Connected triggers a probe round for both vehicles.
        hub_tx
            .send(HubEvent::Connected)
            .await
            .expect("send must succeed");
        let p1 = outbox_rx.recv().await.expect("first probe must be queued");
        let p2 = outbox_rx.recv().await.expect("second probe must be queued");
        let (_, probe1_payload) = if p1.0.starts_with(sn1.as_str()) {
            p1
        } else {
            p2
        };
        let probe_req_id = serde_json::from_slice::<serde_json::Value>(&probe1_payload)
            .expect("probe payload must be json")["data"]["requestId"]
            .as_str()
            .expect("probe requestId must exist")
            .to_owned();

        // Probe reply on sn1 persists Pending BEFORE queuing upload-file/v1.
        let _ = vehicle_tx.send(VehicleEvent::Inbound(InboundEvent::ProbeReply {
            sn: sn1,
            vin: Some(vin1),
            request_id: probe_req_id,
        }));
        let (upload_topic, upload_payload) = outbox_rx
            .recv()
            .await
            .expect("upload request must be queued");
        assert_eq!(
            upload_topic,
            format!("{sn1}/iov/remote-upload/sreq/upload-file/v1")
        );
        let upload_req_id = serde_json::from_slice::<serde_json::Value>(&upload_payload)
            .expect("upload payload must be json")["data"]["requestId"]
            .as_str()
            .expect("upload requestId must exist")
            .to_owned();
        let persisted = Roster::try_load(&roster_path).expect("roster must load");
        assert_eq!(
            (persisted.hooks.len(), persisted.hooks[0].status),
            (1, HookStatus::Pending)
        );

        // Progress -> Accepted before advancing time so sn1's accept timer does not expire.
        let _ = vehicle_tx.send(VehicleEvent::Inbound(InboundEvent::UploadProgress {
            sn: sn1,
            request_id: upload_req_id.clone(),
        }));
        tokio::task::yield_now().await;

        // Two probe timeouts mark sn2 Offline.
        tokio::time::advance(PROBE_TIMEOUT).await;
        let _retry = outbox_rx
            .recv()
            .await
            .expect("sn2 retry probe must be queued");
        tokio::time::advance(PROBE_TIMEOUT).await;
        tokio::time::sleep(Duration::from_millis(10)).await;

        // Stall -> Waiting -> Completed (late completion handled in main loop).
        tokio::time::advance(UPLOAD_STALL_TIMEOUT).await;
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert_eq!(
            Roster::try_load(&roster_path)
                .expect("roster must load")
                .hooks[0]
                .status,
            HookStatus::Waiting
        );
        let _ = vehicle_tx.send(VehicleEvent::Inbound(InboundEvent::UploadCompleted {
            sn: sn1,
            request_id: upload_req_id,
        }));
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert_eq!(
            Roster::try_load(&roster_path)
                .expect("roster must load")
                .hooks[0]
                .status,
            HookStatus::Completed
        );

        vehicle_actors.abort();
        let _ = vehicle_actors.await;
        drop(hub_tx);
        let final_model = hub_task.await.expect("hub task must finish");
        assert_eq!(final_model.vehicles[&sn2].online, OnlineState::Offline);
    }
}
