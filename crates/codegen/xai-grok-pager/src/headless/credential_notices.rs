//! The credential notices of a `-p` run: what the terminal UI shows in the session (sign-ins
//! reset, a plaintext copy left behind, servers the credential store kept from starting, values
//! written as text), each once on stderr. Stdout is the run's machine output. A run a signal ends,
//! that fails before its turn, or that loses its agent connection prints only the notices of its
//! own credential store.

use std::io::Write;
use std::time::Duration;

use xai_acp_lib::{AcpAgentTx, acp};
use xai_grok_secrets::StoreNotice;

use crate::app::credential_notices::fetch_credential_notices;
use crate::best_effort_stderr::write_line;

/// Bound on the ask as the run ends, so a hung handler cannot hold the exit.
const CREDENTIAL_NOTICES_TIMEOUT: Duration = Duration::from_secs(1);

/// Print the session's credential notices on stderr. Called once, as the run ends.
pub(crate) async fn print_credential_notices(acp_tx: &AcpAgentTx, session_id: &acp::SessionId) {
    let deadline = tokio::time::Instant::now() + CREDENTIAL_NOTICES_TIMEOUT;
    write_credential_notices_until(acp_tx, session_id, deadline, &mut std::io::stderr()).await;
}

pub(crate) async fn write_credential_notices_until(
    acp_tx: &AcpAgentTx,
    session_id: &acp::SessionId,
    deadline: tokio::time::Instant,
    out: &mut impl Write,
) {
    let Ok(notices) =
        tokio::time::timeout_at(deadline, fetch_credential_notices(acp_tx, session_id)).await
    else {
        tracing::warn!(
            "headless: x.ai/mcp/auth_status exceeded its deadline; no credential notices"
        );
        return;
    };
    for notice in notices {
        write_line(out, &notice.text);
    }
}

/// Print the notices of this process's own credential store that are still owed on stderr, without
/// asking the agent: for a run that did not end with [`print_credential_notices`]. A plaintext copy
/// of secrets that a store move left behind is told nowhere else, and the next run cannot find it
/// again; servers that did not start and values written as text show again on the next run.
pub(crate) async fn print_store_notices() {
    let deadline = tokio::time::Instant::now() + CREDENTIAL_NOTICES_TIMEOUT;
    write_store_notices_until(
        xai_grok_mcp::credentials::take_store_notices,
        deadline,
        &mut std::io::stderr(),
    )
    .await;
}

/// `take` runs off the async runtime: it waits while another thread opens the store, which can
/// take as long as a keychain prompt.
pub(crate) async fn write_store_notices_until(
    take: impl FnOnce() -> Vec<StoreNotice> + Send + 'static,
    deadline: tokio::time::Instant,
    out: &mut impl Write,
) {
    let Ok(Ok(notices)) =
        tokio::time::timeout_at(deadline, tokio::task::spawn_blocking(take)).await
    else {
        tracing::warn!(
            "headless: the credential store stayed busy past the deadline; no store notices"
        );
        return;
    };
    for notice in notices {
        write_line(out, &notice.to_string());
    }
}

#[cfg(test)]
#[path = "credential_notices_tests.rs"]
mod tests;
