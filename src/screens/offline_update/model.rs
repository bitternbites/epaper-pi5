//! Pure MVU model, TOML update report summary, and state transitions for `offline-update`.

use serde::{Deserialize, Deserializer};
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct UpdateReport {
    pub version: u32,
    pub passed: u32,
    pub failed: u32,
    #[serde(default)]
    pub runs: Vec<UpdateRun>,
}

impl UpdateReport {
    pub fn summarize(&self) -> ReportSummary {
        let total = self.passed.saturating_add(self.failed);
        let (mut valid_count, mut total_secs) = (0u64, 0u64);
        for run in &self.runs {
            if let Ok(dur) = std::time::Duration::try_from(run.update_end - run.update_start) {
                total_secs = total_secs.saturating_add(dur.as_secs());
                valid_count += 1;
            }
        }
        let recent_failures = self
            .runs
            .iter()
            .enumerate()
            .filter(|(_, run)| !run.passed)
            .rev()
            .take(3)
            .map(|(idx, run)| FailureEntry {
                run_index: idx + 1,
                reason: run
                    .reason
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("unknown")
                    .to_owned(),
            })
            .collect();
        ReportSummary {
            failed: self.failed,
            total,
            avg_secs: (valid_count > 0).then(|| total_secs / valid_count),
            recent_failures,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct UpdateRun {
    #[serde(deserialize_with = "deserialize_datetime")]
    pub update_start: OffsetDateTime,
    #[serde(deserialize_with = "deserialize_datetime")]
    pub update_end: OffsetDateTime,
    pub passed: bool,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailureEntry {
    pub run_index: usize,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportSummary {
    pub failed: u32,
    pub total: u32,
    pub avg_secs: Option<u64>,
    pub recent_failures: Vec<FailureEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServiceState {
    Active,
    Inactive,
    Failed,
    Activating,
    Unknown,
}

impl ServiceState {
    pub fn from_systemd(active_state: &str) -> Self {
        match active_state {
            "active" => Self::Active,
            "inactive" => Self::Inactive,
            "failed" => Self::Failed,
            "activating" | "reloading" => Self::Activating,
            _ => Self::Unknown,
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Active => "ACTIVE",
            Self::Inactive => "INACTIVE",
            Self::Failed => "FAILED",
            Self::Activating => "STARTING",
            Self::Unknown => "UNKNOWN",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Model {
    pub service: ServiceState,
    pub link_up: bool,
    pub arp_reachable: bool,
    pub report: Option<ReportSummary>,
}

impl Default for Model {
    fn default() -> Self {
        Self {
            service: ServiceState::Unknown,
            link_up: false,
            arp_reachable: false,
            report: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Msg {
    ServiceChanged(ServiceState),
    LinkChanged(bool),
    ArpChanged(bool),
    ReportUpdated(UpdateReport),
    ReportCleared,
}

pub fn update(mut model: Model, msg: Msg) -> Model {
    match msg {
        Msg::ServiceChanged(state) => model.service = state,
        Msg::LinkChanged(up) => model.link_up = up,
        Msg::ArpChanged(reachable) => model.arp_reachable = reachable,
        Msg::ReportUpdated(report) => model.report = Some(report.summarize()),
        Msg::ReportCleared => model.report = None,
    }
    model
}

fn deserialize_datetime<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<OffsetDateTime, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Raw {
        Native(toml::value::Datetime),
        Str(String),
    }
    let s = match Raw::deserialize(deserializer)? {
        Raw::Native(dt) => dt.to_string(),
        Raw::Str(s) => s,
    };
    OffsetDateTime::parse(&s, &Rfc3339).map_err(serde::de::Error::custom)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_update_model_and_report_summary_handle_edge_cases() {
        let model = update(Model::default(), Msg::ArpChanged(true));
        assert!(!model.link_up && model.arp_reachable);
        let model = update(model, Msg::LinkChanged(true));
        assert!(model.link_up && model.arp_reachable);
        assert_eq!(ServiceState::from_systemd("active"), ServiceState::Active);
        assert_eq!(ServiceState::from_systemd("failed"), ServiceState::Failed);

        let report: UpdateReport = toml::from_str(
            r#"
version = 0
passed = 1
failed = 4
[[runs]]
update_start = 2026-12-19T00:00:00.123456789+00:00
update_end = 2026-12-19T00:01:00.123456789+00:00
passed = false
reason = "first"
[[runs]]
update_start = "2026-12-19T00:02:00Z"
update_end = "2026-12-19T00:04:00Z"
passed = true
[[runs]]
update_start = "2026-12-19T00:05:00Z"
update_end = "2026-12-19T00:06:30Z"
passed = false
reason = "second"
[[runs]]
update_start = "2026-12-19T00:08:30Z"
update_end = "2026-12-19T00:07:00Z"
passed = false
[[runs]]
update_start = "2026-12-19T00:09:00Z"
update_end = "2026-12-19T00:10:00Z"
passed = false
reason = "fourth"
"#,
        )
        .expect("toml must parse");
        let s = report.summarize();
        assert_eq!((s.failed, s.total, s.avg_secs), (4, 5, Some(82)));
        assert_eq!(s.recent_failures.len(), 3);
        assert_eq!(
            (
                s.recent_failures[0].run_index,
                s.recent_failures[1].reason.as_str()
            ),
            (5, "unknown")
        );
        assert!(update(
            update(model, Msg::ReportUpdated(report)),
            Msg::ReportCleared
        )
        .report
        .is_none());
    }
}
