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

fn oauth(received_at: Option<u64>, token: &str) -> OAuthEntry {
    let mut entry = serde_json::json!({ "client_id": "c", "access_token": token });
    if let Some(at) = received_at {
        entry["token_received_at"] = at.into();
    }
    OAuthEntry::from_value(&entry).unwrap()
}

fn stored(created_at: u64, text: &str) -> StoredValue {
    StoredValue {
        value: Zeroizing::new(text.to_owned()),
        origin: "user".to_owned(),
        server: "github".to_owned(),
        dest: "cmd:abcd".to_owned(),
        created_at,
    }
}

#[test]
fn absorb_keeps_the_newer_entry_of_each_key_and_every_entry_of_either_side() {
    let mut here = Credentials::default();
    here.oauth
        .insert("newer-here".to_owned(), oauth(Some(200), "here-200"));
    here.oauth
        .insert("newer-there".to_owned(), oauth(Some(100), "here-100"));
    here.oauth
        .insert("tie".to_owned(), oauth(Some(50), "here-50"));
    here.oauth
        .insert("unstamped-here".to_owned(), oauth(None, "here-none"));
    here.oauth
        .insert("only-here".to_owned(), oauth(Some(1), "here-only"));
    here.values
        .insert("v-here".to_owned(), stored(20, "here-20"));
    here.values
        .insert("v-there".to_owned(), stored(10, "here-10"));
    here.values.insert("v-only-here".to_owned(), stored(1, "x"));

    let mut there = Credentials::default();
    there
        .oauth
        .insert("newer-here".to_owned(), oauth(Some(100), "there-100"));
    there
        .oauth
        .insert("newer-there".to_owned(), oauth(Some(300), "there-300"));
    there
        .oauth
        .insert("tie".to_owned(), oauth(Some(50), "there-50"));
    there
        .oauth
        .insert("unstamped-here".to_owned(), oauth(Some(5), "there-5"));
    there
        .oauth
        .insert("only-there".to_owned(), oauth(None, "there-only"));
    there
        .values
        .insert("v-here".to_owned(), stored(10, "there-10"));
    there
        .values
        .insert("v-there".to_owned(), stored(30, "there-30"));
    there
        .values
        .insert("v-only-there".to_owned(), stored(1, "y"));

    here.absorb(there);
    let token = |key: &str| {
        here.oauth[key].to_value::<serde_json::Value>().unwrap()["access_token"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert_eq!(token("newer-here"), "here-200");
    assert_eq!(token("newer-there"), "there-300");
    assert_eq!(
        token("tie"),
        "here-50",
        "a tie keeps the entry already here"
    );
    assert_eq!(token("unstamped-here"), "there-5", "no stamp is older");
    assert_eq!(token("only-here"), "here-only");
    assert_eq!(token("only-there"), "there-only");
    assert_eq!(here.oauth.len(), 6);
    assert_eq!(here.values["v-here"].value.as_str(), "here-20");
    assert_eq!(here.values["v-there"].value.as_str(), "there-30");
    assert!(here.values.contains_key("v-only-here"));
    assert!(here.values.contains_key("v-only-there"));
    assert_eq!(here.values.len(), 4);
}
