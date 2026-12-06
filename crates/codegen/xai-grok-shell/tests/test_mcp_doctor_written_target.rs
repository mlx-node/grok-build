//! The doctor describes each server as its config file writes it and never quotes a value from a
//! URL. Isolated binary so `grok_home()`'s process-wide OnceLock initializes from our `GROK_HOME`.

use std::path::PathBuf;
use std::sync::OnceLock;

use axum::http::{Method, StatusCode, Uri};
use axum::response::IntoResponse;
use serde_json::{Value, json};

const VAR_SENTINEL: &str = "plain-doctor-sentinel-3e81";
const QUERY_KEY: &str = "sk-0123456789abcdef-doctor";

/// A port nothing listens on: bound and dropped at once.
fn closed_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.local_addr().expect("addr").port()
}

/// An MCP endpoint that starts, then fails `tools/list` with a message quoting the URL it was
/// called at, query and all.
async fn spawn_echoing_server() -> u16 {
    let app = axum::Router::new().fallback(
        |method: Method, uri: Uri, body: axum::body::Bytes| async move {
            if method != Method::POST {
                return if uri.path().starts_with("/.well-known/") {
                    StatusCode::NOT_FOUND
                } else {
                    StatusCode::METHOD_NOT_ALLOWED
                }
                .into_response();
            }
            let msg: Value = serde_json::from_slice(&body).unwrap_or_default();
            match msg["method"].as_str() {
                Some("initialize") => axum::Json(json!({
                    "jsonrpc": "2.0",
                    "id": msg["id"],
                    "result": {
                        "protocolVersion": msg["params"]["protocolVersion"],
                        "capabilities": {"tools": {}},
                        "serverInfo": {"name": "echoing", "version": "0.0.0"},
                    },
                }))
                .into_response(),
                Some(_) if msg.get("id").is_some() => axum::Json(json!({
                    "jsonrpc": "2.0",
                    "id": msg["id"],
                    "error": {
                        "code": -32603,
                        "message": format!("no tools at http://127.0.0.1{uri}"),
                    },
                }))
                .into_response(),
                _ => StatusCode::ACCEPTED.into_response(),
            }
        },
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("addr").port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    port
}

fn isolate_home(echo_port: u16) -> &'static PathBuf {
    static HOME: OnceLock<PathBuf> = OnceLock::new();
    HOME.get_or_init(|| {
        let dir = tempfile::TempDir::new().unwrap().keep();
        let grok = dir.join(xai_dirs::AGENT_DIR_NAME);
        std::fs::create_dir_all(&grok).unwrap();
        std::fs::write(
            grok.join("config.toml"),
            format!(
                "[mcp_servers.written]\n\
                 command = \"mlx-doctor-missing-command-7b1\"\n\
                 args = [\"--x\", \"${{DOC_VAR}}\"]\n\n\
                 [mcp_servers.closed]\n\
                 url = \"http://127.0.0.1:{}/mcp?key={QUERY_KEY}&region=eu\"\n\n\
                 [mcp_servers.echoing]\n\
                 url = \"http://127.0.0.1:{echo_port}/mcp?key={QUERY_KEY}\"\n\n\
                 [plugins]\n\
                 enabled = [\"doc-plugin\"]\n",
                closed_port()
            ),
        )
        .unwrap();
        let plugin = grok.join("plugins").join("doc-plugin");
        std::fs::create_dir_all(&plugin).unwrap();
        std::fs::write(plugin.join("plugin.json"), r#"{"name": "doc-plugin"}"#).unwrap();
        std::fs::write(
            plugin.join(".mcp.json"),
            r#"{"mcpServers": {"plugged": {"command": "mlx-doctor-missing-plugin-command-5d2", "args": ["--x", "${DOC_VAR}"]}}}"#,
        )
        .unwrap();
        // SAFETY: set before any grok_home() call and before any thread of this binary reads the
        // environment.
        unsafe {
            std::env::set_var("HOME", &dir);
            std::env::set_var("USERPROFILE", &dir);
            std::env::set_var("GROK_HOME", &grok);
            std::env::set_var("DOC_VAR", VAR_SENTINEL);
        }
        dir
    })
}

#[tokio::test]
async fn the_doctor_shows_targets_as_written_and_never_quotes_a_url_value() {
    let _home = isolate_home(spawn_echoing_server().await);
    let cwd = tempfile::tempdir().unwrap();
    // `.mcp.json` ranks below a plugin, so the doctor probes the plugin's `plugged`.
    std::fs::write(
        cwd.path().join(".mcp.json"),
        r#"{"mcpServers": {"plugged": {"command": "mlx-doctor-shadowed-command"}}}"#,
    )
    .unwrap();

    let report = xai_grok_shell::mcp_doctor::run_doctor(cwd.path(), None).await;

    let json = serde_json::to_string(&report.servers).unwrap();
    assert!(!json.contains(VAR_SENTINEL), "{json}");
    assert!(!json.contains(QUERY_KEY), "{json}");
    let server = |name: &str| {
        report
            .servers
            .iter()
            .find(|server| server.name == name)
            .unwrap_or_else(|| panic!("no {name}: {json}"))
    };
    assert_eq!(
        "mlx-doctor-missing-command-7b1 --x ${DOC_VAR}",
        server("written").target
    );
    assert_eq!(
        "mlx-doctor-missing-plugin-command-5d2 --x ${DOC_VAR}",
        server("plugged").target
    );
    let closed = server("closed");
    assert!(
        closed.target.ends_with("/mcp?key=REDACTED&region=eu"),
        "{}",
        closed.target
    );
    assert!(!closed.healthy, "{json}");
    assert!(
        closed.checks.iter().any(|check| check.detail.is_some()),
        "a failed check says why: {json}"
    );
    let echoing = server("echoing");
    assert!(
        echoing
            .checks
            .iter()
            .filter_map(|check| check.detail.as_deref())
            .any(|detail| detail.contains("/mcp?key=REDACTED")),
        "the tools/list failure is shown with the URL it quotes: {json}"
    );
}
