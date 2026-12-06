//! Credential store notices in the terminal UI: sign-ins reset, a plaintext copy left behind, a
//! store that moved or changed, a locked keychain, values written as text. Each kind is shown once
//! per pager process, as a system line in the transcript of the session whose MCP init brought it
//! up.
//!
//! ```text
//! x.ai/mcp_initialized (root session) ─► x.ai/mcp/auth_status ─► notices ─► not shown yet?
//!                                                                         ─► system line
//! ```
//!
//! `x.ai/mcp/auth_status` never reads the credential store, so asking costs no keychain prompt.

use std::collections::BTreeMap;

use xai_acp_lib::{AcpAgentTx, acp, acp_send};

use super::agent::AgentId;
use super::app_view::AppView;

/// One notice, with the key it is shown once under.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CredentialNotice {
    pub key: String,
    pub text: String,
}

#[derive(serde::Deserialize)]
struct AuthStatus {
    #[serde(default)]
    servers: Vec<ServerStatus>,
    #[serde(default)]
    notices: Vec<String>,
    #[serde(default)]
    plaintext_values: usize,
}

#[derive(serde::Deserialize)]
struct ServerStatus {
    server_name: String,
    status: String,
    /// A finer code under `status`, e.g. `no_session`.
    #[serde(default)]
    reason: Option<String>,
}

/// Why a keychain store is `credentials_locked` and the way out. macOS answers "locked" also when
/// the keychain cannot show its access prompt in this session (an SSH login), where unlocking
/// alone does not help.
#[cfg(target_os = "macos")]
const LOCKED: &str = "the system keychain is locked, refused access or cannot show its access \
                      prompt in this session. Unlock it (security unlock-keychain) or run mlx \
                      agent from the desktop session, then restart the agent.";
#[cfg(not(target_os = "macos"))]
const LOCKED: &str =
    "the system keychain is locked or refused access. Unlock it and restart the agent.";

/// What to say about servers that did not start for a credential store `status` and its finer
/// `reason`; `None` for a status shown elsewhere (`needs_auth` in the MCP list) or unknown.
fn status_text(status: &str, reason: Option<&str>, servers: &str) -> Option<String> {
    let text = match (status, reason) {
        // Nothing is locked: the login has no OS key store (Windows Credential Manager, the Linux
        // Secret Service).
        ("credentials_locked", Some("no_session")) => format!(
            "MCP servers {servers} did not start: {}.",
            xai_grok_secrets::SecretsError::NoSession
        ),
        ("credentials_moved", _) => format!(
            "MCP servers {servers} did not start: the credential store belongs to another agent \
             home. Run `mlx agent secrets rekey` to use it here."
        ),
        ("credentials_store_changed", _) => format!(
            "MCP servers {servers} did not start: credentials.enc exists, but this agent uses the \
             file store. Restart the agent; if the file store is set on purpose, run `mlx agent \
             secrets reset`."
        ),
        ("credentials_reset", _) => format!(
            "MCP servers {servers} did not start: the system keychain no longer holds the key of \
             the credential store, so their sign-ins and secret values are gone. Sign in and set \
             them again."
        ),
        ("credentials_locked", _) => format!("MCP servers {servers} did not start: {LOCKED}"),
        ("needs_secret", _) => format!(
            "MCP servers {servers} did not start: a secret value they refer to is not in the \
             credential store. Set it again with `mlx agent mcp add`."
        ),
        ("credentials_error", _) => format!(
            "MCP servers {servers} did not start: the credential store cannot be read. Run `mlx \
             agent mcp doctor` for details."
        ),
        _ => return None,
    };
    Some(text)
}

/// The notices in an `x.ai/mcp/auth_status` result; `None` when it is not one.
pub(crate) fn notices_from_auth_status(
    result: &serde_json::Value,
) -> Option<Vec<CredentialNotice>> {
    let status: AuthStatus = serde_json::from_value(result.clone()).ok()?;
    let mut notices: Vec<CredentialNotice> = status
        .notices
        .into_iter()
        .filter(|text| !text.is_empty())
        .map(|text| CredentialNotice {
            key: format!("notice:{text}"),
            text,
        })
        .collect();
    let mut by_status: BTreeMap<(String, Option<String>), Vec<String>> = BTreeMap::new();
    for server in status.servers {
        by_status
            .entry((server.status, server.reason))
            .or_default()
            .push(server.server_name);
    }
    for ((status, reason), mut servers) in by_status {
        servers.sort();
        if let Some(text) = status_text(&status, reason.as_deref(), &servers.join(", ")) {
            let key = match reason {
                Some(reason) => format!("{status}:{reason}"),
                None => status,
            };
            notices.push(CredentialNotice { key, text });
        }
    }
    if let Some(text) =
        xai_grok_shell::util::config::plaintext_values_warning(status.plaintext_values)
    {
        notices.push(CredentialNotice {
            key: "plaintext_values".to_owned(),
            text,
        });
    }
    Some(notices)
}

/// Ask the agent for the credential notices of `session_id` (`x.ai/mcp/auth_status`). Empty when
/// the request fails or its answer is not a status.
pub(crate) async fn fetch_credential_notices(
    acp_tx: &AcpAgentTx,
    session_id: &acp::SessionId,
) -> Vec<CredentialNotice> {
    let params = serde_json::json!({ "session_id": session_id.0.to_string() });
    let Ok(raw) = serde_json::value::to_raw_value(&params) else {
        return Vec::new();
    };
    let req = acp::ExtRequest::new("x.ai/mcp/auth_status", raw.into());
    match acp_send(req, acp_tx).await {
        Ok(resp) => {
            let wrapper: serde_json::Value = serde_json::from_str(resp.0.get()).unwrap_or_default();
            let result = wrapper.get("result").unwrap_or(&wrapper);
            notices_from_auth_status(result).unwrap_or_default()
        }
        Err(e) => {
            tracing::debug!(error = %e, "x.ai/mcp/auth_status failed; no credential notices");
            Vec::new()
        }
    }
}

/// Show each notice not shown before in this process in `agent_id`'s transcript. A notice for an
/// agent that is gone stays unshown, so the next session can still show it.
pub(crate) fn show_credential_notices(
    app: &mut AppView,
    agent_id: AgentId,
    notices: Vec<CredentialNotice>,
) -> bool {
    let Some(agent) = app.agents.get_mut(&agent_id) else {
        return false;
    };
    let mut shown = false;
    for notice in notices {
        if !app.shown_credential_notices.insert(notice.key) {
            continue;
        }
        super::mode_switch::push_block_behind_live_stream(
            &mut agent.scrollback,
            crate::scrollback::block::RenderBlock::system(notice.text),
        );
        shown = true;
    }
    shown
}

#[cfg(test)]
#[path = "credential_notices_tests.rs"]
mod tests;
