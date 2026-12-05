//! The doctor describes each server as its config file writes it and never quotes a value from a
//! URL. Isolated binary so `grok_home()`'s process-wide OnceLock initializes from our `GROK_HOME`.

use std::path::PathBuf;
use std::sync::OnceLock;

const VAR_SENTINEL: &str = "plain-doctor-sentinel-3e81";
const QUERY_KEY: &str = "sk-0123456789abcdef-doctor";

/// A port nothing listens on: bound and dropped at once.
fn closed_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.local_addr().expect("addr").port()
}

fn isolate_home() -> &'static PathBuf {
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
                 url = \"http://127.0.0.1:{}/mcp?key={QUERY_KEY}&region=eu\"\n",
                closed_port()
            ),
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
    let _home = isolate_home();
    let cwd = tempfile::tempdir().unwrap();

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
}
