//! Optional `hooks.toml` upload authorization schema and validation.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use time::serde::rfc3339;
use time::OffsetDateTime;

use crate::error::{Error, Result};
use crate::screens::remote_upload::schema::LogDir;
use crate::vehicle::{SerialNumber, Vincode};

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct HooksConfig {
    pub version: u32,
    #[serde(default)]
    pub uploads: Vec<UploadHookSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct UploadHookSpec {
    pub sn: SerialNumber,
    pub vin: Vincode,
    #[serde(with = "rfc3339")]
    pub since: OffsetDateTime,
    #[serde(with = "rfc3339")]
    pub until: OffsetDateTime,
    #[serde(default = "default_log_dirs")]
    pub dirs: BTreeSet<LogDir>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum HookStatus {
    Pending,
    Accepted,
    Completed,
    Failed,
    Waiting,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct HookRecord {
    pub sn: SerialNumber,
    pub request_id: String,
    #[serde(with = "rfc3339")]
    pub sent_at: OffsetDateTime,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "rfc3339::option"
    )]
    pub last_progress_at: Option<OffsetDateTime>,
    #[serde(with = "rfc3339")]
    pub since: OffsetDateTime,
    #[serde(with = "rfc3339")]
    pub until: OffsetDateTime,
    pub dirs: BTreeSet<LogDir>,
    pub status: HookStatus,
    #[serde(default)]
    pub reason: String,
}

pub fn default_log_dirs() -> BTreeSet<LogDir> {
    BTreeSet::from([LogDir::Journal, LogDir::Vnd])
}

pub fn load_hooks(
    path: impl AsRef<Path>,
    allowed_vehicles: &[SerialNumber],
) -> Result<HooksConfig> {
    let config: HooksConfig = toml::from_str(&fs::read_to_string(path.as_ref())?)?;
    if config.version != 0 {
        return Err(Error::UnsupportedVersion(config.version));
    }
    let allowed: BTreeSet<SerialNumber> = allowed_vehicles.iter().copied().collect();
    let mut seen = BTreeSet::new();
    for spec in &config.uploads {
        if !allowed.contains(&spec.sn) {
            return Err(Error::InvalidHooks(format!(
                "hook SN '{}' is not in --vehicle list",
                spec.sn
            )));
        }
        if !seen.insert(spec.sn) {
            return Err(Error::InvalidHooks(format!(
                "duplicate hook SN '{}'",
                spec.sn
            )));
        }
        if spec.since >= spec.until || spec.dirs.is_empty() {
            return Err(Error::InvalidHooks(format!(
                "invalid time range or dirs for '{}'",
                spec.sn
            )));
        }
    }
    Ok(config)
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn load_hooks_rejects_unlisted_vehicle_sn() {
        let dir = TempDir::new().expect("tempdir must create");
        let hooks = dir.path().join("hooks.toml");
        let sn1 = SerialNumber::from(b"FTF62A178821B26AR00018A01");
        let sn99 = SerialNumber::from(b"FTF62A178821B26AR00018A99");
        let vin2 = Vincode::from(b"RJ021ME35VS001302");
        fs::write(
            &hooks,
            format!(
                "version = 0\n[[uploads]]\nsn = \"{sn99}\"\nvin = \"{vin2}\"\nsince = \"2026-12-19T00:00:00Z\"\nuntil = \"2026-12-19T06:00:00Z\"\n"
            ),
        )
        .expect("write must succeed");
        assert!(load_hooks(&hooks, &[sn1]).is_err());

        fs::write(&hooks, "version = 1\n").expect("write must succeed");
        assert!(matches!(
            load_hooks(&hooks, &[sn1]),
            Err(Error::UnsupportedVersion(1))
        ));
    }
}
