use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use zeroize::Zeroizing;

use super::{Envelope, open, seal};
use crate::model::{Credentials, OAuthEntry, StoredValue};
use crate::os::DataKey;

const SECRET: &str = "ghp_0123456789abcdefSECRET";
const ACCOUNT: &str = "credentials-key:v1:0123456789abcdef0123456789abcdef";

fn key() -> DataKey {
    DataKey::new(*b"0123456789abcdef0123456789abcdef")
}

fn document() -> Credentials {
    let mut credentials = Credentials::default();
    credentials.values.insert(
        "mcp.github.env.GITHUB_TOKEN.3f9a1c07".to_owned(),
        StoredValue {
            value: Zeroizing::new(SECRET.to_owned()),
            origin: "user".to_owned(),
            server: "github".to_owned(),
            dest: "cmd:abcd".to_owned(),
            created_at: 1_764_806_400,
        },
    );
    credentials.oauth.insert(
        "linear:https://mcp.linear.app/mcp".to_owned(),
        OAuthEntry::from_value(&serde_json::json!({ "access_token": SECRET })).unwrap(),
    );
    credentials
}

fn flip_base64_byte(text: &str, index: usize) -> String {
    let mut bytes = STANDARD.decode(text).unwrap();
    bytes[index] ^= 0x01;
    STANDARD.encode(bytes)
}

#[test]
fn a_fixed_key_round_trips_the_document_through_the_file_form() {
    let sealed = seal(&key(), ACCOUNT, 7, &document()).unwrap();
    let text = sealed.to_json().unwrap();
    assert!(!text.contains(SECRET), "{text}");
    assert!(
        !text.contains("GITHUB_TOKEN"),
        "ids are inside the ciphertext"
    );

    let parsed = Envelope::parse(text.as_bytes()).unwrap();
    assert_eq!(parsed, sealed);
    assert_eq!(parsed.account, ACCOUNT);
    assert_eq!(parsed.generation, 7);
    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["v"], 1);
    assert_eq!(value["gen"], 7);
    assert_eq!(STANDARD.decode(&parsed.nonce).unwrap().len(), 12);

    assert_eq!(open(&key(), ACCOUNT, &parsed).unwrap(), document());
}

#[test]
fn every_seal_uses_a_fresh_nonce() {
    let a = seal(&key(), ACCOUNT, 1, &document()).unwrap();
    let b = seal(&key(), ACCOUNT, 1, &document()).unwrap();
    assert_ne!(a.nonce, b.nonce);
    assert_ne!(a.ct, b.ct);
}

#[test]
fn any_change_to_ciphertext_nonce_account_or_key_fails_to_open() {
    let sealed = seal(&key(), ACCOUNT, 1, &document()).unwrap();
    let ct_len = STANDARD.decode(&sealed.ct).unwrap().len();

    let mut cases = Vec::new();
    for index in [0, ct_len / 2, ct_len - 1] {
        let mut tampered = sealed.clone();
        tampered.ct = flip_base64_byte(&sealed.ct, index);
        cases.push((tampered, ACCOUNT, key()));
    }
    let mut tampered = sealed.clone();
    tampered.nonce = flip_base64_byte(&sealed.nonce, 0);
    cases.push((tampered, ACCOUNT, key()));
    let mut truncated = sealed.clone();
    truncated.ct = STANDARD.encode(&STANDARD.decode(&sealed.ct).unwrap()[..ct_len - 1]);
    cases.push((truncated, ACCOUNT, key()));
    cases.push((sealed.clone(), "credentials-key:v1:ffff", key()));
    cases.push((sealed.clone(), ACCOUNT, DataKey::new([9; 32])));

    for (envelope, account, key) in cases {
        let err = open(&key, account, &envelope).unwrap_err();
        assert!(err.starts_with("decryption failed"), "{err}");
        assert!(!err.contains(SECRET), "{err}");
    }
}

#[test]
fn malformed_envelopes_are_rejected_without_quoting_the_file() {
    let sealed = seal(&key(), ACCOUNT, 1, &document()).unwrap();
    let mut value: serde_json::Value = serde_json::from_str(&sealed.to_json().unwrap()).unwrap();
    value["v"] = 2.into();
    let err = Envelope::parse(value.to_string().as_bytes()).unwrap_err();
    assert!(err.contains("version 2"), "{err}");

    let mut value: serde_json::Value = serde_json::from_str(&sealed.to_json().unwrap()).unwrap();
    value["extra"] = SECRET.into();
    let err = Envelope::parse(value.to_string().as_bytes()).unwrap_err();
    assert!(!err.contains(SECRET), "{err}");

    let plaintext = document().to_json().unwrap();
    let err = Envelope::parse(&plaintext).unwrap_err();
    assert!(err.starts_with("not an encrypted credential file"), "{err}");
    assert!(!err.contains(SECRET), "{err}");

    let mut bad_nonce = sealed.clone();
    bad_nonce.nonce = STANDARD.encode([0u8; 8]);
    let err = open(&key(), ACCOUNT, &bad_nonce).unwrap_err();
    assert!(err.contains("nonce"), "{err}");
}
