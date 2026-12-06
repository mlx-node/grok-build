use serde::Deserialize;
use xai_acp_lib::acp;

use super::{parse_params, parse_params_str};

const SENTINEL: &str = "sk-params-sentinel-9b17e4";

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
struct Request {
    server_name: String,
    #[serde(default)]
    cache: bool,
    #[serde(default)]
    mode: Option<Mode>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Mode {
    Fast,
}

fn shown(error: &acp::Error) -> String {
    format!("{error} {error:?}")
}

/// A refused request never comes back in the error: the params can carry secrets.
#[test]
fn a_params_error_never_echoes_the_request() {
    let bad = [
        format!(r#"{{"serverName": "gh", "cache": "{SENTINEL}"}}"#),
        format!(r#"{{"serverName": "gh", "mode": "{SENTINEL}"}}"#),
        format!(r#"{{"serverName": {{"{SENTINEL}": 1}}}}"#),
        format!(r#"[{{"{SENTINEL}": 1}}]"#),
        format!(r#"{{"serverName": "gh", "cache": true, {SENTINEL}}}"#),
        format!(r#"{{"serverName": "{SENTINEL}"#),
        format!(r#"{{"{SENTINEL}": "x"}}"#),
    ];
    for raw in bad {
        let error = parse_params_str::<Request>(&raw).expect_err(&raw);
        assert_eq!(acp::ErrorCode::InvalidParams, error.code, "{raw}");
        let text = shown(&error);
        assert!(!text.contains(SENTINEL), "echoed: {text}");
        assert!(text.contains("invalid params: "), "{text}");
    }
}

#[test]
fn a_params_error_says_what_kind_of_fault_and_where() {
    let detail = |raw: &str| {
        parse_params_str::<Request>(raw)
            .expect_err(raw)
            .data
            .and_then(|data| data.as_str().map(str::to_owned))
            .expect("string data")
    };
    assert_eq!(
        "invalid params: missing field `serverName` at line 1 column 15",
        detail(r#"{"cache": true}"#)
    );
    assert_eq!(
        "invalid params: a field has the wrong type or value at line 1 column 31",
        detail(r#"{"serverName": "gh", "cache": 1}"#)
    );
    assert_eq!(
        "invalid params: malformed JSON at line 1 column 2",
        detail("{x")
    );
    assert_eq!(
        "invalid params: the JSON ends early at line 1 column 1",
        detail("{")
    );
}

#[test]
fn ext_requests_use_the_same_fixed_text() {
    let request = acp::ExtRequest::new(
        "x.ai/mcp/list",
        serde_json::value::RawValue::from_string(format!(r#"{{"cache": "{SENTINEL}"}}"#))
            .expect("raw params")
            .into(),
    );
    let error = parse_params::<crate::extensions::mcp::McpListRequest>(&request)
        .expect_err("cache is a bool");
    assert!(!shown(&error).contains(SENTINEL));
}
