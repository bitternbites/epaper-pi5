//! FDC-IoV MQTT (V1) message schemas, topic builders, and 8-filter subscribe batching.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::json;
use time::format_description::well_known::Rfc3339;
use time::{OffsetDateTime, UtcOffset};

use crate::vehicle::{SerialNumber, Vincode};

pub const MAX_SUBSCRIBE_FILTERS_PER_PACKET: usize = 8;

/// IoV-supported log directories selectable for `s3Upload` (`sourceDirectories`).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, clap::ValueEnum,
)]
#[serde(rename_all = "lowercase")]
pub enum LogDir {
    Journal,
    Vnd,
}

impl LogDir {
    pub fn remote_path(self) -> &'static str {
        match self {
            Self::Journal => "/tmp/logs/journal",
            Self::Vnd => "/tmp/logs/vnd",
        }
    }
}

/// Vehicle wake-up notice on `<SN>/public/status/online/v0` (triggers a probe, not direct online).
#[derive(Debug, PartialEq, Deserialize)]
struct HelloPayload {
    #[serde(rename = "vehicleId")]
    vehicle_id: SerialNumber,
    action: String,
}

/// `GetStatus Response` (`vres/get-status/v1`) and `S3Upload*` (`vres/upload-file-*/v1`).
#[derive(Debug, PartialEq, Deserialize)]
struct VehicleReply {
    sn: SerialNumber,
    vin: Option<String>,
    data: VehicleReplyData,
}

#[derive(Debug, PartialEq, Deserialize)]
struct VehicleReplyData {
    #[serde(rename = "requestId")]
    request_id: String,
    reason: Option<String>,
    message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InboundEvent {
    Hello {
        sn: SerialNumber,
    },
    ProbeReply {
        sn: SerialNumber,
        vin: Option<Vincode>,
        request_id: String,
    },
    UploadProgress {
        sn: SerialNumber,
        request_id: String,
    },
    UploadCompleted {
        sn: SerialNumber,
        request_id: String,
    },
    UploadIncomplete {
        sn: SerialNumber,
        request_id: String,
        accepted: bool,
        reason: String,
    },
}

impl InboundEvent {
    pub fn sn(&self) -> SerialNumber {
        match *self {
            Self::Hello { sn }
            | Self::ProbeReply { sn, .. }
            | Self::UploadProgress { sn, .. }
            | Self::UploadCompleted { sn, .. }
            | Self::UploadIncomplete { sn, .. } => sn,
        }
    }
}

pub fn format_utc(ts: OffsetDateTime) -> String {
    ts.to_offset(UtcOffset::UTC)
        .replace_nanosecond(0)
        .expect("zero nanosecond must be valid")
        .format(&Rfc3339)
        .expect("OffsetDateTime must format as rfc3339")
}

pub fn topic_probe_req(sn: SerialNumber) -> String {
    format!("{sn}/iov/remote-upload/sreq/get-status/v1")
}

pub fn topic_upload_req(sn: SerialNumber) -> String {
    format!("{sn}/iov/remote-upload/sreq/upload-file/v1")
}

pub fn build_subscribe_batches(
    vehicles: &[SerialNumber],
    authorized_sns: &BTreeSet<SerialNumber>,
) -> Vec<Vec<String>> {
    let mut filters = Vec::with_capacity(vehicles.len() * 2);
    for &sn in vehicles {
        filters.push(format!("{sn}/public/status/online/v0"));
        if authorized_sns.contains(&sn) {
            filters.push(format!("{sn}/iov/remote-upload/vres/#"));
        } else {
            filters.push(format!("{sn}/iov/remote-upload/vres/get-status/v1"));
        }
    }
    filters
        .chunks(MAX_SUBSCRIBE_FILTERS_PER_PACKET)
        .map(<[String]>::to_vec)
        .collect()
}

/// `GetStatus Request` (`sreq/get-status/v1`) with non-UUID `requestId` so uploads are untouched.
pub fn build_probe_payload(sn: SerialNumber, request_id: &str, now: OffsetDateTime) -> String {
    json!({
        "timestamp": format_utc(now),
        "sn": sn,
        "vin": "unknown",
        "action": "getStatus",
        "data": { "requester": "remoteUpload", "requestId": request_id, "statusRequest": "" }
    })
    .to_string()
}

/// `S3Upload Request` (`sreq/upload-file/v1`) with UUID v4 `requestId` and chosen `sourceDirectories`.
pub fn build_upload_payload(
    sn: SerialNumber,
    vin: Vincode,
    request_id: &str,
    since: OffsetDateTime,
    until: OffsetDateTime,
    dirs: &BTreeSet<LogDir>,
    now: OffsetDateTime,
) -> String {
    let dirs_json: Vec<_> = dirs
        .iter()
        .map(|d| json!({ "path": d.remote_path() }))
        .collect();
    json!({
        "timestamp": format_utc(now),
        "sn": sn,
        "vin": vin,
        "action": "s3Upload",
        "data": {
            "requester": "remoteUpload",
            "requestId": request_id,
            "logStartTime": format_utc(since),
            "logEndTime": format_utc(until),
            "sourceDirectories": dirs_json
        }
    })
    .to_string()
}

pub fn parse_inbound_message(topic: &str, payload: &[u8]) -> Option<InboundEvent> {
    let (raw_sn, rest) = topic.split_once('/')?;
    let topic_sn = SerialNumber::parse(raw_sn).ok()?;

    if rest == "public/status/online/v0" {
        let p: HelloPayload = serde_json::from_slice(payload).ok()?;
        return (p.action == "hello" && p.vehicle_id == topic_sn)
            .then_some(InboundEvent::Hello { sn: topic_sn });
    }

    let p: VehicleReply = serde_json::from_slice(payload).ok()?;
    if p.sn != topic_sn {
        return None;
    }
    let request_id = p.data.request_id;
    match rest {
        "iov/remote-upload/vres/get-status/v1" => Some(InboundEvent::ProbeReply {
            sn: topic_sn,
            vin: p.vin.as_deref().and_then(|v| Vincode::parse(v).ok()),
            request_id,
        }),
        "iov/remote-upload/vres/upload-file-list/v1"
        | "iov/remote-upload/vres/upload-file-status/v1" => Some(InboundEvent::UploadProgress {
            sn: topic_sn,
            request_id,
        }),
        "iov/remote-upload/vres/upload-file-completed/v1" => Some(InboundEvent::UploadCompleted {
            sn: topic_sn,
            request_id,
        }),
        "iov/remote-upload/vres/upload-file-incomplete/v1" => {
            let r = p.data.reason.as_deref().unwrap_or("");
            let m = p.data.message.as_deref().unwrap_or("");
            let accepted = matches!(r, "partialSuccess" | "duplicate job id")
                || matches!(m, "partialSuccess" | "duplicate job id");
            let reason = if !r.is_empty() {
                r
            } else if !m.is_empty() {
                m
            } else {
                "incomplete"
            };
            Some(InboundEvent::UploadIncomplete {
                sn: topic_sn,
                request_id,
                accepted,
                reason: reason.to_owned(),
            })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vehicle::SN_LEN;

    #[test]
    fn subscribe_batches_and_inbound_parsing_enforce_protocol_rules() {
        let vin = Vincode::from(b"RJ021ME35VS001301");
        let vehicles: Vec<SerialNumber> = [b'1', b'2', b'3', b'4', b'5', b'6']
            .into_iter()
            .map(|b| SerialNumber::from(&[b; SN_LEN]))
            .collect();
        let sn2 = SerialNumber::from(&[b'2'; SN_LEN]);
        let batches = build_subscribe_batches(&vehicles, &BTreeSet::from([sn2]));
        assert_eq!(
            (batches.len(), batches[0].len(), batches[1].len()),
            (2, 8, 4)
        );
        assert!(batches[0].contains(&format!("{sn2}/iov/remote-upload/vres/#")));
        assert!(!batches[0].contains(&format!("{sn2}/iov/remote-upload/vres/get-status/v1")));

        let inc_topic = format!("{sn2}/iov/remote-upload/vres/upload-file-incomplete/v1");
        let p1 = format!(
            r#"{{"sn":"{sn2}","vin":"{vin}","data":{{"requestId":"r1","reason":"partialSuccess","message":""}}}}"#
        );
        let p2 = format!(
            r#"{{"sn":"{sn2}","vin":"{vin}","data":{{"requestId":"r1","reason":"","message":"duplicate job id"}}}}"#
        );
        let p3 = format!(
            r#"{{"sn":"{sn2}","vin":"{vin}","data":{{"requestId":"r1","reason":"disk full","message":""}}}}"#
        );
        assert!(matches!(
            parse_inbound_message(&inc_topic, p1.as_bytes()),
            Some(InboundEvent::UploadIncomplete { accepted: true, .. })
        ));
        assert!(matches!(
            parse_inbound_message(&inc_topic, p2.as_bytes()),
            Some(InboundEvent::UploadIncomplete { accepted: true, .. })
        ));
        assert!(matches!(
            parse_inbound_message(&inc_topic, p3.as_bytes()),
            Some(InboundEvent::UploadIncomplete {
                accepted: false,
                ..
            })
        ));

        let sn9 = SerialNumber::from(b"FTF62A178821B26AR00018A99");
        let probe_topic = format!("{sn2}/iov/remote-upload/vres/get-status/v1");
        let bad = format!(r#"{{"sn":"{sn9}","vin":"{vin}","data":{{"requestId":"probe-a-1-1"}}}}"#);
        assert!(parse_inbound_message(&probe_topic, bad.as_bytes()).is_none());
    }
}
