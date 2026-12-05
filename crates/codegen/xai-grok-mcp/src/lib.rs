//! Two responsibilities:
//!
//! 1. **Isolates the `rmcp` dependency.** Consumers reach `rmcp` model types
//!    through this namespace (`xai_grok_mcp::rmcp::*`) rather than depending on
//!    `rmcp` directly.
//!
//! 2. **Owns MCP-specific integration code**:
//!    - [`credentials`]: MCP OAuth sign-ins in the agent credential store and the rmcp `CredentialStore` adapter.
//!    - `auth_status`: decides auth for HTTP servers from what is on disk.
//!    - `secret_refs`: replaces `secret:` refs in env and header values with stored values at spawn.
//!    - [`oauth`]: browser-based OAuth flow with cross-process and in-process dedup.
//!    - [`oauth_config`]: re-exports the `xai-grok-config` types that hold BYO OAuth settings from `config.toml`.
//!    - [`servers`]: MCP transport layer (rmcp's `StreamableHttpClientTransport` and `TokioChildProcess`).
//!      It also owns client lifecycle, tool invocation, error classification, and managed-MCP refresh.
//!    - [`mcp_http_client`]: backoff wrapper around the HTTP client handed to rmcp's streamable-HTTP transport.
//!      It works around rmcp's zero-backoff SSE reconnect loop.
//!    - [`oauth_http_client`]: the OAuth client under it; token refreshes finish even when their request is cancelled.
//!    - [`origin_bound_client`]: the reqwest client under both; configured headers never follow a redirect to another origin.
//!    - `stderr_log`: copies a stdio server's stderr to its log file (0600), with secret values scrubbed.
//!    - [`token_task`]: OAuth refreshes and code exchanges in tasks of their own that outlive their
//!      caller and its session; an orderly exit waits for them.

#![deny(clippy::indexing_slicing)]

pub use rmcp;

#[doc(hidden)]
pub fn isolate_grok_home_for_tests() {
    static HOME: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    HOME.get_or_init(|| {
        let dir = tempfile::TempDir::new().expect("test grok home").keep();
        // SAFETY: OnceLock-guarded single set; the concurrent env-read race is accepted in tests.
        unsafe { std::env::set_var("GROK_HOME", &dir) };
        let memo = xai_grok_config::grok_home();
        assert!(
            memo.starts_with(&dir),
            "grok-home memo was warmed before test isolation: {}",
            memo.display()
        );
    });
}

pub mod acp_transport;
mod auth_status;
mod bearer_token_file;
mod call_result;
pub mod credentials;
pub mod elicitation;
mod generation;
pub mod liveness;
pub mod mcp_http_client;
pub mod oauth;
pub mod oauth_config;
pub mod oauth_http_client;
pub mod origin_bound_client;
pub mod owned_clients;
mod secret_refs;
mod stderr_log;
pub use secret_refs::{RefSlot, stored_secret_refs};
pub mod servers;
pub mod shared_mcp_state;
pub mod token_task;
mod tool_name;
pub mod wire;
