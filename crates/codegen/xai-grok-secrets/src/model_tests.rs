use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use super::{Credentials, OAuthEntry, StoredValue};

const SECRET: &str = "sk-live-0123456789";

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Token {
    client_id: String,
    access_token: String,
}

fn document() -> Credentials {
    let mut credentials = Credentials::default();
    credentials.oauth.insert(
        "linear:https://mcp.linear.app/mcp".to_owned(),
        OAuthEntry::from_value(&Token {
            client_id: "client".to_owned(),
            access_token: SECRET.to_owned(),
        })
        .unwrap(),
    );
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
    credentials
}

#[test]
fn document_round_trips_and_keeps_oauth_as_nested_json() {
    let credentials = document();
    let bytes = credentials.to_json().unwrap();
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        value["oauth"]["linear:https://mcp.linear.app/mcp"]["access_token"], SECRET,
        "the OAuth entry is an object, not a quoted string"
    );
    assert_eq!(
        value["values"]["mcp.github.env.GITHUB_TOKEN.3f9a1c07"]["origin"],
        "user"
    );
    let back = Credentials::from_json(&bytes).unwrap();
    assert_eq!(back, credentials);
    let token: Token = back.oauth["linear:https://mcp.linear.app/mcp"]
        .to_value()
        .unwrap();
    assert_eq!(token.access_token, SECRET);
}

#[test]
fn missing_sections_read_as_empty() {
    let credentials = Credentials::from_json(b"{}").unwrap();
    assert!(credentials.is_empty());
}

#[test]
fn debug_output_never_shows_values() {
    let text = format!("{:?}", document());
    assert!(!text.contains(SECRET), "{text}");
    assert!(text.contains("linear:https://mcp.linear.app/mcp"), "{text}");
    assert!(text.contains("<redacted>"), "{text}");
}

#[test]
fn parse_errors_never_quote_the_document() {
    // serde's own message for this input quotes the string it did not expect.
    let input = format!(r#"{{"values": {{"id": "{SECRET}"}}}}"#);
    let detail = Credentials::from_json(input.as_bytes()).unwrap_err();
    assert!(!detail.contains(SECRET), "{detail}");
    assert!(detail.starts_with("unexpected shape at line 1"), "{detail}");

    let detail = Credentials::from_json(format!("{{\"oauth\": {SECRET}").as_bytes()).unwrap_err();
    assert!(!detail.contains(SECRET), "{detail}");
    assert!(detail.starts_with("invalid JSON"), "{detail}");
}
