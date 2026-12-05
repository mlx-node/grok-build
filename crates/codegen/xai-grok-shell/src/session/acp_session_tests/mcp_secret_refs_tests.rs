//! A session spawn resolves `secret:` refs only against the session's own definitions: the
//! spawn gets the agent's bindings, and a server that may not use stored values fails alone with
//! `needs_secret` while the others start.
use super::support::*;
use super::*;

const REF: &str = "secret:mcp.jsonsrv.env.TOKEN.3f9a1c07";

/// A trusted repo whose `.mcp.json` defines `jsonsrv` with a ref. `.mcp.json` servers may never
/// use stored values, so the outcome is decided before the store is read.
fn repo_with_json_ref_server() -> tempfile::TempDir {
    let repo = tempfile::tempdir().unwrap();
    git2::Repository::init(repo.path()).unwrap();
    std::fs::write(
        repo.path().join(".mcp.json"),
        format!(
            r#"{{"mcpServers": {{"jsonsrv": {{"command": "true", "env": {{"TOKEN": "{REF}"}}}}}}}}"#
        ),
    )
    .unwrap();
    crate::agent::folder_trust::record_for_test(repo.path(), true);
    repo
}

fn jsonsrv(args: &[&str]) -> acp::McpServer {
    acp::McpServer::Stdio(
        acp::McpServerStdio::new("jsonsrv".to_string(), "true")
            .args(args.iter().map(|a| (*a).to_owned()).collect())
            .env(vec![acp::EnvVariable::new("TOKEN", REF)]),
    )
}

/// What one init pass over `configs` in `cwd` left for `jsonsrv`, and whether `plain` started.
struct InitOutcome {
    detail: String,
    status: Option<&'static str>,
    auth_status: Vec<crate::extensions::mcp::McpAuthStatusEntry>,
    plain_started: bool,
}

async fn init_outcome(cwd: &std::path::Path, configs: Vec<acp::McpServer>) -> InitOutcome {
    let mut a = plain_actor().await;
    a.session_info.cwd = cwd.display().to_string();
    a.mcp_state.lock().await.configs = configs;
    a.ensure_mcp_tools_initialized().await;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        {
            let state = a.mcp_state.lock().await;
            if state.is_initialized() {
                return InitOutcome {
                    detail: state
                        .init_failed
                        .get("jsonsrv")
                        .cloned()
                        .unwrap_or_default(),
                    status: state
                        .credential_failures()
                        .find(|(name, _)| name.as_str() == "jsonsrv")
                        .map(|(_, failure)| failure.status),
                    auth_status: crate::extensions::mcp::auth_status_entries(&state),
                    plain_started: state.owned_clients.contains_key("plain"),
                };
            }
        }
        assert!(std::time::Instant::now() < deadline, "init never settled");
        tokio::time::sleep(ms(25)).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_session_spawn_checks_refs_against_its_own_definitions() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let repo = repo_with_json_ref_server();

            // The session's own `.mcp.json` definition: found, and refused for its origin.
            let own = init_outcome(repo.path(), vec![jsonsrv(&[]), stdio("plain", "true")]).await;
            assert!(
                own.detail.contains("only servers from the agent's config"),
                "{}",
                own.detail
            );
            assert!(own.plain_started, "other servers start");
            assert_eq!(
                vec![crate::extensions::mcp::McpAuthStatusEntry {
                    server_name: "jsonsrv".to_owned(),
                    status: "needs_secret",
                    reason: None,
                }],
                own.auth_status
            );

            // A client copy with one more arg is no definition of the session's.
            let copy = init_outcome(repo.path(), vec![jsonsrv(&["--more"])]).await;
            assert!(
                copy.detail.contains("not one the agent loaded"),
                "{}",
                copy.detail
            );
            assert_eq!(Some("needs_secret"), copy.status);
        })
        .await;
}
