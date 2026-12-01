//! For a token that is not a JWT, `parse_jwt_expiration` returns `None` and `is_jwt_expired_or_near` returns `false`.

use base64::Engine as _;
use chrono::{DateTime, Duration, Utc};
use serde::Deserialize;

#[derive(Deserialize)]
struct Claims {
    exp: Option<i64>,
    sub: Option<String>,
}

fn decode_claims_unverified(token: &str) -> Option<Claims> {
    let mut parts = token.split('.');
    let _header = parts.next()?;
    let payload_b64 = parts.next()?;
    let _sig = parts.next()?;
    if parts.next().is_some() || payload_b64.is_empty() {
        return None;
    }
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload_b64)
        .ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub fn parse_jwt_expiration(token: &str) -> Option<DateTime<Utc>> {
    decode_claims_unverified(token)
        .and_then(|claims| claims.exp)
        .and_then(|ts| DateTime::from_timestamp(ts, 0))
}

/// The `sub` claim, the account id the issuer knows the user by. `None` for a token that is not a JWT or has no subject
pub fn parse_jwt_subject(token: &str) -> Option<String> {
    decode_claims_unverified(token)
        .and_then(|claims| claims.sub)
        .filter(|sub| !sub.is_empty())
}

pub fn is_jwt_expired_or_near(token: &str, threshold: Duration) -> bool {
    parse_jwt_expiration(token)
        .map(|exp| exp <= Utc::now() + threshold)
        .unwrap_or(false)
}

/// An unsigned JWT carrying `payload_json`; claims are read without checking the signature.
#[cfg(test)]
pub(crate) fn build_test_jwt(payload_json: &str) -> String {
    let enc = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let header = enc.encode(r#"{"alg":"RS256","typ":"JWT"}"#);
    let payload = enc.encode(payload_json);
    format!("{header}.{payload}.fake-signature")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_jwt_subject_reads_the_sub_claim() {
        let token = build_test_jwt(r#"{"sub":"auth0|user_1","exp":1772575524}"#);
        assert_eq!(Some("auth0|user_1".to_owned()), parse_jwt_subject(&token));
        assert_eq!(None, parse_jwt_subject(&build_test_jwt(r#"{"exp":1}"#)));
    }

    /// Tokens with an `aud` claim must parse successfully without signature or audience validation.
    #[test]
    fn parses_jwt_with_aud_claim() {
        let token = build_test_jwt(r#"{"aud":["some-audience"],"exp":1772575524}"#);
        let exp = parse_jwt_expiration(&token);
        assert_eq!(exp.unwrap().timestamp(), 1772575524);
    }

    #[test]
    fn non_jwt_tokens_return_none_and_not_expired() {
        for raw in ["", "opaque-token", "a.b", "a.b.c.d", "a.!!!.c"] {
            assert_eq!(parse_jwt_expiration(raw), None, "{raw}");
            assert_eq!(parse_jwt_subject(raw), None, "{raw}");
            assert!(!is_jwt_expired_or_near(raw, Duration::seconds(60)), "{raw}");
        }
    }
}
