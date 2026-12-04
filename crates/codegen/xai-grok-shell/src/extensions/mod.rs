pub mod agent_runtime;
pub(crate) mod background_task;
pub mod btw;
pub(crate) mod chat_conversation_history;
pub mod compact;
pub mod content;
pub mod credentials;
pub mod debug;
pub mod fs;
pub mod git;
pub mod hooks;
pub mod hunk_tracker;
pub mod interject;
pub mod jj;
pub mod marketplace;
pub mod mcp;
pub mod notification;
pub mod plugins;
pub mod pr;
pub mod prompt_history;
pub mod prompt_meta;
pub mod recap;
pub mod repair;
pub mod rewind;
pub mod routing;
pub mod search;
pub(crate) mod session_admin;
pub mod session_search;
pub(crate) mod session_state;
pub mod session_updates;
pub mod skills;
pub mod subagent_message;
pub mod suggest;
pub mod task;
pub mod terminal;
pub mod usage;
pub(crate) mod workflows;
pub mod worktree;
pub(crate) mod worktree_seed;
use crate::session::ExtMethodResult;
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::sync::Arc;
use xai_acp_lib::acp;
pub type ExtResult = Result<acp::ExtResponse, acp::Error>;
pub(crate) fn parse_params<T: DeserializeOwned>(args: &acp::ExtRequest) -> Result<T, acp::Error> {
    parse_params_str(args.params.get())
}
/// Deserialize ACP params from their raw JSON string, mapping a parse failure to `invalid_params`.
/// Used by [`parse_params`] and the bridge `encode` hooks, which hold the params `RawValue` directly.
pub(crate) fn parse_params_str<T: DeserializeOwned>(raw: &str) -> Result<T, acp::Error> {
    serde_json::from_str(raw).map_err(|e| invalid_params(&e))
}

/// `invalid_params` for params that did not parse. serde's message quotes what it read
/// (`invalid type: string "..."`), and params carry secrets, so the error says only what kind of
/// fault it is, where, and which field is missing (a missing field is named by our own type).
pub(crate) fn invalid_params(error: &serde_json::Error) -> acp::Error {
    acp::Error::invalid_params().data(invalid_params_detail(error))
}

fn invalid_params_detail(error: &serde_json::Error) -> String {
    use serde_json::error::Category;
    let what = match error.classify() {
        Category::Syntax => "malformed JSON".to_owned(),
        Category::Eof => "the JSON ends early".to_owned(),
        Category::Io => "the params could not be read".to_owned(),
        Category::Data => match missing_field(error) {
            Some(field) => format!("missing field `{field}`"),
            None => "a field has the wrong type or value".to_owned(),
        },
    };
    format!(
        "invalid params: {what} at line {} column {}",
        error.line(),
        error.column()
    )
}

/// The field a `missing field `<name>`` error names. serde builds that message from the
/// deserialized type's own field names; anything else is not taken.
fn missing_field(error: &serde_json::Error) -> Option<String> {
    const MAX_FIELD: usize = 64;
    let message = error.to_string();
    let rest = message.strip_prefix("missing field `")?;
    let field = rest.get(..rest.find('`')?)?;
    (!field.is_empty()
        && field.len() <= MAX_FIELD
        && field
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'))
    .then(|| field.to_owned())
}
pub fn parse_session_id(args: &acp::ExtRequest) -> Option<acp::SessionId> {
    let v: serde_json::Value = serde_json::from_str(args.params.get()).ok()?;
    let sid = v.get("sessionId")?.as_str()?;
    Some(acp::SessionId::new(sid))
}
pub fn to_ext_response<T: Serialize>(result: anyhow::Result<T>) -> ExtResult {
    ExtMethodResult::from_result(result)
        .to_ext_response()
        .map_err(|e| acp::Error::internal_error().data(e.to_string()))
}
/// Wrap a serializable value as an `ExtResponse` without the `ExtMethodResult` envelope.
pub(crate) fn to_raw_response<T: Serialize>(v: &T) -> ExtResult {
    serde_json::value::to_raw_value(v)
        .map(|raw| acp::ExtResponse::new(Arc::from(raw)))
        .map_err(|e| acp::Error::internal_error().data(e.to_string()))
}
pub(crate) fn to_ext_response_partial<T: Serialize>(
    result: anyhow::Result<T>,
    warning: Option<String>,
) -> ExtResult {
    let ext_result = match (result, warning) {
        (Ok(data), Some(warn)) => ExtMethodResult::partial(data, warn),
        (Ok(data), None) => ExtMethodResult::success(data),
        (Err(e), _) => ExtMethodResult::failure(e),
    };
    ext_result
        .to_ext_response()
        .map_err(|e| acp::Error::internal_error().data(e.to_string()))
}
/// Empty response for operations that return no data.
#[derive(Debug, Serialize)]
pub struct Empty {}

#[cfg(test)]
#[path = "params_tests.rs"]
mod params_tests;
