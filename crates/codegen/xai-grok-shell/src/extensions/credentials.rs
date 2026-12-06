//! `x.ai/credentials/status`: which credential store the agent uses and why, whether it can be
//! read now, what protects it, how many env and header values the agent's own config files hold
//! as text, and what the store did that the user has not been told yet. The answer never holds a
//! value.

use std::path::Path;

use serde::{Deserialize, Serialize};
use xai_acp_lib::acp;
use xai_grok_secrets::StoreKind;

use super::{ExtResult, parse_params, to_ext_response};
use crate::agent::MvpAgent;

/// Shared prefix that routes every credentials ext method to [`handle`].
pub const PREFIX: &str = "x.ai/credentials/";
pub const STATUS: &str = "x.ai/credentials/status";

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StatusRequest {
    /// The session whose folder's project config files are counted; the agent's folder without
    /// one.
    #[serde(default)]
    session_id: Option<String>,
}

/// The state of the credential store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CredentialsStatus {
    /// `keychain`, `file` or `memory`; `None` when the store cannot be opened.
    pub store: Option<&'static str>,
    /// Why that store was chosen: `env`, `setting`, `default`, `keychain-unreachable`, or why the
    /// keychain cannot be used here (`platform`, `not-built`, `not-allowed`, `temp-home`).
    pub reason: Option<&'static str>,
    /// The keychain is locked, denied access, or did not answer: nothing stored can be used
    /// until it is unlocked.
    pub locked: bool,
    /// `acl`: encrypted, and the key is released to this program only (macOS keychain).
    /// `user-readable`: encrypted at rest, but any program of the same user can read the key
    /// (Windows Credential Manager, the Linux Secret Service), or nothing is on disk (memory).
    /// `file`: a 0600 file.
    pub protection: Option<&'static str>,
    /// Secret values written as text in the user and project `config.toml` files: MCP values and
    /// model API keys.
    pub plaintext_values: usize,
    /// The status code of a store that cannot be opened or read (`credentials_locked`,
    /// `credentials_moved`, `credentials_reset`, `credentials_store_changed`,
    /// `credentials_error`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<&'static str>,
    /// A finer code under `error` where the code alone would send the user the wrong way:
    /// `no_session` (`credentials_locked` from a login with no OS key store: a Windows logon
    /// session with no Credential Manager, or on Linux no session bus, no Secret Service or no
    /// login keyring; nothing is locked and unlocking cannot help).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_reason: Option<&'static str>,
    /// What the store did that the user has not been told yet (old sign-ins reset, a plaintext
    /// copy left behind), each once per agent process: the first surface that asks reports it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notices: Vec<String>,
}

/// The status for a session in `cwd`. Blocks (store lock, disk, keychain): call it from
/// `spawn_blocking` in async code.
pub fn credentials_status(cwd: &Path) -> CredentialsStatus {
    let plaintext_values = crate::util::config::own_config_plaintext_values(cwd);
    let (store, reason, protection, read, notices) = match xai_grok_secrets::open_default() {
        Ok(store) => {
            // Before the notices: a read can move `credentials.json` in and leave one.
            let read = store.load().map(drop);
            (
                Some(store.kind().as_str()),
                Some(store.selection().reason.as_str()),
                Some(protection(store.kind())),
                read,
                store.take_notices(),
            )
        }
        Err(e) => (None, None, None, Err(e), Vec::new()),
    };
    let failure = read.err();
    let error = failure.as_ref().map(xai_grok_secrets::SecretsError::status);
    CredentialsStatus {
        store,
        reason,
        locked: error == Some("credentials_locked"),
        protection,
        plaintext_values,
        error,
        error_reason: failure
            .as_ref()
            .and_then(xai_grok_secrets::SecretsError::reason),
        notices: notices.iter().map(ToString::to_string).collect(),
    }
}

fn protection(kind: StoreKind) -> &'static str {
    match kind {
        StoreKind::Keychain if cfg!(target_os = "macos") => "acl",
        StoreKind::Keychain | StoreKind::Memory => "user-readable",
        StoreKind::File => "file",
    }
}

#[tracing::instrument(skip_all, fields(method = %args.method))]
pub async fn handle(agent: &MvpAgent, args: &acp::ExtRequest) -> ExtResult {
    match args.method.as_ref() {
        STATUS => {
            let req = parse_params::<StatusRequest>(args)?;
            let cwd = req
                .session_id
                .and_then(|sid| agent.get_session_cwd(&acp::SessionId::new(sid)))
                .unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
            let status = tokio::task::spawn_blocking(move || credentials_status(&cwd))
                .await
                .map_err(|e| acp::Error::internal_error().data(e.to_string()))?;
            to_ext_response(Ok(status))
        }
        _ => Err(acp::Error::method_not_found()),
    }
}

#[cfg(test)]
#[path = "credentials_tests.rs"]
mod tests;
