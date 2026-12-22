//! Unified error type and `Result` alias for `epaper-status`.

use thiserror::Error;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Error)]
pub enum Error {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("GPIO error: {0}")]
    Gpio(#[from] gpiocdev::Error),
    #[error("TOML parse error: {0}")]
    TomlDe(#[from] toml::de::Error),
    #[error("GPIO chip with label '{0}' not found")]
    ChipNotFound(String),
    #[error("EPD busy wait timed out")]
    BusyTimeout,
    #[error("EPD busy wait cancelled during shutdown")]
    Cancelled,
    #[error("invalid vehicle SN '{0}': must be 25 ASCII alphanumeric bytes")]
    InvalidSn(String),
    #[error("invalid vehicle VIN '{0}': must be 17 ASCII alphanumeric bytes")]
    InvalidVin(String),
    #[error("duplicate vehicle SN '{0}' in --vehicle list")]
    DuplicateVehicleSn(String),
    #[error("invalid hooks configuration: {0}")]
    InvalidHooks(String),
    #[error("upload failed: {0}")]
    UploadFailed(String),
    #[error("unsupported file version {0} (expected 0)")]
    UnsupportedVersion(u32),
    #[error("authentication or authorization rejected: {0}")]
    AuthFailed(String),
    #[error("MQTT connection error: {0}")]
    MqttConnection(#[from] rumqttc::ConnectionError),
    #[error("MQTT client error: {0}")]
    MqttClient(#[from] rumqttc::ClientError),
    #[error("timed out waiting for broker response")]
    Timeout(#[from] tokio::time::error::Elapsed),
}
