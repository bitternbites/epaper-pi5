//! AWS IoT Core WebSocket SigV4 URL signing (`iotdevicegateway`; token appended after signing).

use hmac::{Hmac, Mac};
use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use sha2::{Digest, Sha256};
use time::{OffsetDateTime, UtcOffset};

const SERVICE: &str = "iotdevicegateway";
const ALGORITHM: &str = "AWS4-HMAC-SHA256";
const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
const AWS_ENCODE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

type HmacSha256 = Hmac<Sha256>;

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
    now: OffsetDateTime,
) -> String {
    let utc = now.to_offset(UtcOffset::UTC);
    let date = format!(
        "{:04}{:02}{:02}",
        utc.year(),
        u8::from(utc.month()),
        utc.day()
    );
    let amz_date = format!(
        "{date}T{:02}{:02}{:02}Z",
        utc.hour(),
        utc.minute(),
        utc.second()
    );
    let scope = format!("{date}/{region}/{SERVICE}/aws4_request");
    let cred =
        utf8_percent_encode(&format!("{}/{scope}", creds.access_key_id), AWS_ENCODE).to_string();

    let query = format!("X-Amz-Algorithm={ALGORITHM}&X-Amz-Credential={cred}&X-Amz-Date={amz_date}&X-Amz-SignedHeaders=host");
    let canonical = format!("GET\n/mqtt\n{query}\nhost:{host}\n\nhost\n{EMPTY_SHA256}");
    let to_sign = format!(
        "{ALGORITHM}\n{amz_date}\n{scope}\n{}",
        hex::encode(Sha256::digest(canonical.as_bytes()))
    );

    let k_date = hmac_sha256(
        format!("AWS4{}", creds.secret_access_key).as_bytes(),
        date.as_bytes(),
    );
    let k_reg = hmac_sha256(&k_date, region.as_bytes());
    let k_svc = hmac_sha256(&k_reg, SERVICE.as_bytes());
    let key = hmac_sha256(&k_svc, b"aws4_request");
    let sig = hex::encode(hmac_sha256(&key, to_sign.as_bytes()));

    let mut url = format!("wss://{host}/mqtt?{query}&X-Amz-Signature={sig}");
    if let Some(token) = &creds.session_token {
        url.push_str("&X-Amz-Security-Token=");
        url.push_str(&utf8_percent_encode(token, AWS_ENCODE).to_string());
    }
    url
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC must accept keys of any size");
    mac.update(data);
    mac.finalize().into_bytes().into()
}

#[cfg(test)]
mod tests {
    use time::macros::datetime;

    use super::*;

    #[test]
    fn sigv4_excludes_session_token_from_signature_and_appends_after() {
        let now = datetime!(2026-12-19 06:00:00 UTC);
        let base = AwsCredentials {
            access_key_id: "AKIA".into(),
            secret_access_key: "SECRET".into(),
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
        assert!(!u1.contains("X-Amz-Expires") && !u1.contains("X-Amz-Security-Token"));
        assert!(u2.starts_with(&u1));
        assert!(u2.ends_with("&X-Amz-Security-Token=tok%2Ba%2Fb%3D%3D"));
    }
}
