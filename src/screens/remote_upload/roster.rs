//! Fail-closed atomic `roster.toml` persistence for vehicle presence and upload hooks.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use time::serde::rfc3339;
use time::OffsetDateTime;
use tracing::error;

use crate::error::{Error, Result};
use crate::screens::remote_upload::hook::{HookRecord, UploadHookSpec};
use crate::vehicle::{SerialNumber, Vincode};

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct VehicleRecord {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vin: Option<Vincode>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "rfc3339::option"
    )]
    pub last_online: Option<OffsetDateTime>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct Roster {
    #[serde(skip)]
    path: PathBuf,
    pub version: u32,
    #[serde(default)]
    pub vehicles: BTreeMap<SerialNumber, VehicleRecord>,
    #[serde(default)]
    pub hooks: Vec<HookRecord>,
}

impl Roster {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            ..Self::default()
        }
    }

    pub fn try_load(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let mut store = match fs::read_to_string(path) {
            Ok(content) => {
                let parsed = toml::from_str::<Self>(&content)?;
                if parsed.version != 0 {
                    return Err(Error::UnsupportedVersion(parsed.version));
                }
                parsed
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(error) => return Err(Error::Io(error)),
        };
        store.path = path.to_path_buf();
        Ok(store)
    }

    fn try_save(&self) -> Result<()> {
        let serialized = toml::to_string_pretty(self).expect("Roster must be serializable");
        let parent = self
            .path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent)?;
        let tmp = parent.join(format!(
            "{}.tmp",
            self.path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("roster.toml")
        ));
        {
            let mut f = File::create(&tmp)?;
            f.write_all(serialized.as_bytes())?;
            f.sync_all()?;
        }
        fs::rename(&tmp, &self.path)?;
        if let Ok(dir) = File::open(parent) {
            let _ = dir.sync_all();
        }
        Ok(())
    }

    pub fn find_hook(&self, spec: &UploadHookSpec) -> Option<&HookRecord> {
        self.hooks.iter().find(|r| {
            (r.sn, r.since, r.until, &r.dirs) == (spec.sn, spec.since, spec.until, &spec.dirs)
        })
    }

    pub fn find_hook_by_request_mut(
        &mut self,
        sn: SerialNumber,
        req_id: &str,
    ) -> Option<&mut HookRecord> {
        self.hooks
            .iter_mut()
            .find(|r| r.sn == sn && r.request_id == req_id)
    }

    pub async fn try_record_pending_upload(&mut self, record: &HookRecord) -> bool {
        let mut candidate = self.clone();
        candidate.hooks.push(record.clone());
        let to_write = candidate.clone();
        if let Err(error) = tokio::task::spawn_blocking(move || to_write.try_save())
            .await
            .expect("roster save task must not panic")
        {
            error!("Failed to persist pending upload hook before publish due to {error}");
            return false;
        }
        *self = candidate;
        true
    }

    pub async fn persist_hook(&mut self, record: HookRecord) {
        if let Some(existing) = self.find_hook_by_request_mut(record.sn, &record.request_id) {
            *existing = record;
        } else {
            self.hooks.push(record);
        }
        self.save().await;
    }

    pub async fn save(&self) {
        let snapshot = self.clone();
        if let Err(error) = tokio::task::spawn_blocking(move || snapshot.try_save())
            .await
            .expect("roster save task must not panic")
        {
            error!("Failed to save roster file due to {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use tempfile::TempDir;
    use time::macros::datetime;

    use super::*;
    use crate::screens::remote_upload::hook::HookStatus;
    use crate::screens::remote_upload::schema::LogDir;

    #[test]
    fn roster_roundtrips_and_fails_closed_on_corrupt_toml() {
        let dir = TempDir::new().expect("tempdir must create");
        let path = dir.path().join("roster.toml");
        assert_eq!(
            Roster::try_load(&path).expect("missing must return default"),
            Roster::new(&path)
        );

        let t0 = datetime!(2026-12-19 00:00:00 UTC);
        let t1 = datetime!(2026-12-19 06:00:00 UTC);
        let sn2 = SerialNumber::from(b"FTF62A178821B26AR00018A02");
        let vin2 = Vincode::from(b"RJ021ME35VS001302");
        let mut roster = Roster::new(&path);
        roster.vehicles.insert(
            sn2,
            VehicleRecord {
                vin: Some(vin2),
                last_online: Some(t0),
            },
        );
        roster.hooks.push(HookRecord {
            sn: sn2,
            request_id: "r1".into(),
            sent_at: t0,
            last_progress_at: Some(t1),
            since: t0,
            until: t1,
            dirs: BTreeSet::from([LogDir::Vnd, LogDir::Journal]),
            status: HookStatus::Accepted,
            reason: String::new(),
        });
        roster.try_save().expect("save must succeed");
        assert!(fs::read_to_string(&path)
            .expect("read must succeed")
            .starts_with("version = 0\n"));
        assert_eq!(
            Roster::try_load(&path).expect("reload must succeed"),
            roster
        );

        fs::write(&path, "version = 1\n").expect("write must succeed");
        assert!(matches!(
            Roster::try_load(&path),
            Err(Error::UnsupportedVersion(1))
        ));

        fs::write(&path, "bad = [toml").expect("write must succeed");
        assert!(Roster::try_load(&path).is_err());
    }
}
