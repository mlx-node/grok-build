use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use xai_acp_lib::AcpAgentMessage;
use xai_acp_lib::acp;

use super::write_credential_notices_until;

const COPY: &str =
    "A plaintext copy of your MCP sign-ins remains at /elsewhere/old.json; delete it.";

enum Reply {
    Body(serde_json::Value),
    Fail,
    Hang,
}

/// Each ext method the agent was asked, with its params.
type Asked = Arc<Mutex<Vec<(String, String)>>>;

/// An agent that answers every ext method with `reply`, and records what it was asked.
fn spawn_agent(reply: Reply) -> (xai_acp_lib::AcpAgentTx, Asked) {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&asked);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Some(msg) = rx.recv().await {
            let AcpAgentMessage::ExtMethod(args) = msg else {
                continue;
            };
            seen.lock().push((
                args.request.method.to_string(),
                args.request.params.get().to_owned(),
            ));
            match &reply {
                Reply::Body(body) => {
                    let raw = serde_json::value::to_raw_value(body).unwrap();
                    let _ = args
                        .response_tx
                        .send(Ok(acp::ExtResponse::new(Arc::from(raw))));
                }
                Reply::Fail => {
                    let _ = args.response_tx.send(Err(acp::Error::internal_error()));
                }
                Reply::Hang => held.push(args.response_tx),
            }
        }
    });
    (tx, asked)
}

fn session() -> acp::SessionId {
    acp::SessionId::new("s-1")
}

fn deadline(after: Duration) -> tokio::time::Instant {
    tokio::time::Instant::now() + after
}

/// A `-p` run tells what the terminal UI would show in the session, one notice per stderr line.
#[tokio::test]
async fn each_credential_notice_of_the_session_is_one_line() {
    let (tx, asked) = spawn_agent(Reply::Body(serde_json::json!({
        "result": {
            "servers": [
                { "server_name": "gh", "status": "credentials_locked", "reason": "no_session" },
                { "server_name": "oauth", "status": "needs_auth" },
            ],
            "notices": [COPY],
            "plaintext_values": 1,
        }
    })));
    let mut out = Vec::new();

    write_credential_notices_until(&tx, &session(), deadline(Duration::from_secs(5)), &mut out)
        .await;

    let printed = String::from_utf8(out).unwrap();
    let lines: Vec<&str> = printed.lines().collect();
    assert_eq!(3, lines.len(), "{printed}");
    assert_eq!(COPY, lines[0]);
    assert_eq!(
        format!(
            "MCP servers gh did not start: {}.",
            xai_grok_secrets::SecretsError::NoSession
        ),
        lines[1]
    );
    assert!(
        lines[2].starts_with("1 MCP env or header value is written in config.toml as text"),
        "{printed}"
    );
    let asked = asked.lock().clone();
    assert_eq!(1, asked.len(), "asked once: {asked:?}");
    assert_eq!("x.ai/mcp/auth_status", asked[0].0);
    let params: serde_json::Value = serde_json::from_str(&asked[0].1).unwrap();
    assert_eq!(serde_json::json!({ "session_id": "s-1" }), params);
}

#[tokio::test]
async fn a_status_with_nothing_to_tell_prints_nothing() {
    let (tx, _) = spawn_agent(Reply::Body(serde_json::json!({
        "result": { "servers": [], "plaintext_values": 0 }
    })));
    let mut out = Vec::new();
    write_credential_notices_until(&tx, &session(), deadline(Duration::from_secs(5)), &mut out)
        .await;
    assert!(out.is_empty(), "{}", String::from_utf8_lossy(&out));
}

/// The ask runs as the run ends: a failed or unanswered one costs at most its bound.
#[tokio::test]
async fn a_failed_or_unanswered_status_prints_nothing_and_never_holds_the_exit() {
    let (tx, _) = spawn_agent(Reply::Fail);
    let mut out = Vec::new();
    write_credential_notices_until(&tx, &session(), deadline(Duration::from_secs(5)), &mut out)
        .await;
    assert!(out.is_empty());

    let (tx, asked) = spawn_agent(Reply::Hang);
    let started = std::time::Instant::now();
    write_credential_notices_until(
        &tx,
        &session(),
        deadline(Duration::from_millis(50)),
        &mut out,
    )
    .await;
    assert!(out.is_empty());
    assert_eq!(1, asked.lock().len());
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
}
