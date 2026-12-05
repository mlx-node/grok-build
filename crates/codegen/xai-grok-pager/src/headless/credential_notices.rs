//! The credential notices of a `-p` run: what the terminal UI shows in the session (sign-ins
//! reset, a plaintext copy left behind, servers the credential store kept from starting, values
//! written as text), each once on stderr. Stdout is the run's machine output.

use std::io::Write;
use std::time::Duration;

use xai_acp_lib::{AcpAgentTx, acp};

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

#[cfg(test)]
#[path = "credential_notices_tests.rs"]
mod tests;
