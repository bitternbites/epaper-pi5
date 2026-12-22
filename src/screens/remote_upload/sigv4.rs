//! AWS IoT Core WebSocket SigV4 URL presigning (`iotdevicegateway`, 300s expiry;
//! session token appended after signing).

use std::time::{Duration, SystemTime};

use aws_credential_types::Credentials;
use aws_sigv4::http_request::{
    sign, SignableBody, SignableRequest, SignatureLocation, SigningSettings,
};
use aws_sigv4::sign::v4;
use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};

const SERVICE: &str = "iotdevicegateway";
const PRESIGN_EXPIRES: Duration = Duration::from_secs(300);
const AWS_ENCODE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AwsCredentials {
    pub access_key_id: String,
    pub secret_access_key: String,
    pub session_token: Option<String>,
}

impl AwsCredentials {
    pub fn from_env() -> Option<Self> {
        Some(Self {
            access_key_id: std::env::var("AWS_ACCESS_KEY_ID")
                .ok()
                .filter(|s| !s.is_empty())?,
            secret_access_key: std::env::var("AWS_SECRET_ACCESS_KEY")
                .ok()
                .filter(|s| !s.is_empty())?,
            session_token: std::env::var("AWS_SESSION_TOKEN")
                .ok()
                .filter(|s| !s.is_empty()),
        })
    }
}

pub fn sign_iot_wss_url(
    host: &str,
    region: &str,
    creds: &AwsCredentials,
    now: SystemTime,
) -> String {
    // AWS IoT Core requires X-Amz-Security-Token to be appended AFTER signing.
    let identity = Credentials::new(
        creds.access_key_id.clone(),
        creds.secret_access_key.clone(),
        None,
        None,
        "env",
    )
    .into();

    let mut settings = SigningSettings::default();
    settings.signature_location = SignatureLocation::QueryParams;
    settings.expires_in = Some(PRESIGN_EXPIRES);

    let params = v4::SigningParams::builder()
        .identity(&identity)
        .region(region)
        .name(SERVICE)
        .time(now)
        .settings(settings)
        .build()
        .expect("SigV4 signing params must be valid")
        .into();

    let mut req = http::Request::builder()
        .method("GET")
        .uri(format!("wss://{host}/mqtt"))
        .body(())
        .expect("MQTT WebSocket URI must be valid");
    let signable = SignableRequest::new(
        "GET",
        req.uri().to_string(),
        std::iter::empty(),
        SignableBody::Bytes(&[]),
    )
    .expect("signable request must be valid");
    let (instructions, _) = sign(signable, &params)
        .expect("SigV4 signing must succeed")
        .into_parts();
    instructions.apply_to_request_http1x(&mut req);

    let mut url = req.uri().to_string();
    if let Some(token) = &creds.session_token {
        url.push_str("&X-Amz-Security-Token=");
        url.push_str(&utf8_percent_encode(token, AWS_ENCODE).to_string());
    }
    url
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use super::*;

    #[test]
    fn sigv4_excludes_session_token_from_signature_and_appends_after() {
        let now = UNIX_EPOCH + Duration::from_secs(1_797_660_000);
        let base = AwsCredentials {
            access_key_id: "TEST_KEY_ID".into(),
            secret_access_key: "TEST_SECRET_VALUE".into(),
            session_token: None,
        };
        let with_tok = AwsCredentials {
            session_token: Some("tok+a/b==".into()),
            ..base.clone()
        };

        let u1 = sign_iot_wss_url(
            "ex.iot.ap-northeast-1.amazonaws.com",
            "ap-northeast-1",
            &base,
            now,
        );
        let u2 = sign_iot_wss_url(
            "ex.iot.ap-northeast-1.amazonaws.com",
            "ap-northeast-1",
            &with_tok,
            now,
        );
        assert!(u1.starts_with("wss://ex.iot.ap-northeast-1.amazonaws.com/mqtt?"));
        assert!(u1.contains("X-Amz-Expires=300"));
        assert!(u1.contains("iotdevicegateway"));
        assert!(!u1.contains("X-Amz-Security-Token"));
        assert!(u2.starts_with(&u1));
        assert!(u2.ends_with("&X-Amz-Security-Token=tok%2Ba%2Fb%3D%3D"));
    }
}
