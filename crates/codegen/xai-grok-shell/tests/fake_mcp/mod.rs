//! A fake MCP server over streamable HTTP with one `echo` tool, recording each `tools/call` it gets.

use std::sync::Arc;

use serde_json::{Value, json};

/// The `params` of every `tools/call` the fake MCP server got.
pub type Calls = Arc<parking_lot::Mutex<Vec<Value>>>;

/// Holds the first `initialize` a gated fake MCP server gets until [`InitGate::release`], and counts every one.
// Each test binary that includes this module uses the gate or not.
#[allow(dead_code)]
#[derive(Clone, Default)]
pub struct InitGate {
    initializes: Arc<std::sync::atomic::AtomicUsize>,
    reached: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
}

#[allow(dead_code)]
impl InitGate {
    /// Waits for the first `initialize` to arrive.
    pub async fn reached(&self) {
        self.reached.notified().await;
    }

    pub fn release(&self) {
        self.release.notify_one();
    }

    pub fn initializes(&self) -> usize {
        self.initializes.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[derive(Clone)]
struct FakeMcp {
    calls: Calls,
    gate: Option<InitGate>,
    /// Each `initialize` after the gated first one answers after this long.
    later_initialize_delay: std::time::Duration,
    /// `echo` answers with a PNG after its text.
    echo_image: bool,
}

/// A 1x1 PNG.
#[allow(dead_code)]
pub const PNG_BASE64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";

/// Runs on its own thread so the agent's blocking MCP init cannot starve it. Returns its URL and the calls it records.
pub fn spawn_fake_mcp() -> (String, Calls) {
    spawn(None, std::time::Duration::ZERO, false)
}

/// [`spawn_fake_mcp`] behind an [`InitGate`].
#[allow(dead_code)]
pub fn spawn_fake_mcp_gated() -> (String, Calls, InitGate) {
    spawn_fake_mcp_gated_slow_image(std::time::Duration::ZERO, false)
}

/// [`spawn_fake_mcp_gated`] whose later `initialize`s each answer after `delay`, and whose `echo` answers with
/// [`PNG_BASE64`] too when `image`.
#[allow(dead_code)]
pub fn spawn_fake_mcp_gated_slow_image(
    delay: std::time::Duration,
    image: bool,
) -> (String, Calls, InitGate) {
    let gate = InitGate::default();
    let (url, calls) = spawn(Some(gate.clone()), delay, image);
    (url, calls, gate)
}

fn spawn(
    gate: Option<InitGate>,
    later_initialize_delay: std::time::Duration,
    echo_image: bool,
) -> (String, Calls) {
    let calls = Calls::default();
    let recorded = FakeMcp {
        calls: Arc::clone(&calls),
        gate,
        later_initialize_delay,
        echo_image,
    };
    let (url_tx, url_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("fake MCP runtime");
        rt.block_on(async move {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind fake MCP");
            let addr = listener.local_addr().expect("fake MCP addr");
            let app = axum::Router::new()
                .route("/mcp", axum::routing::get(fake_mcp_get).post(fake_mcp_post))
                .with_state(recorded);
            url_tx
                .send(format!("http://{addr}/mcp"))
                .expect("send fake MCP url");
            axum::serve(listener, app).await.expect("serve fake MCP");
        });
    });
    (url_rx.recv().expect("fake MCP url"), calls)
}

async fn fake_mcp_post(
    axum::extract::State(FakeMcp {
        calls,
        gate,
        later_initialize_delay,
        echo_image,
    }): axum::extract::State<FakeMcp>,
    axum::Json(req): axum::Json<Value>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let id = req.get("id").cloned().unwrap_or(Value::Null);
    let params = req.get("params").cloned().unwrap_or(Value::Null);
    let result = |result: Value| axum::Json(json!({"jsonrpc": "2.0", "id": id, "result": result}));
    let method = req.get("method").and_then(Value::as_str);
    if method == Some("initialize")
        && let Some(gate) = gate
    {
        if gate
            .initializes
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            == 0
        {
            gate.reached.notify_one();
            gate.release.notified().await;
        } else {
            tokio::time::sleep(later_initialize_delay).await;
        }
    }
    match method {
        Some("initialize") => (
            [("mcp-session-id", "fake-session")],
            result(json!({
                "protocolVersion": params.get("protocolVersion").cloned().unwrap_or(Value::Null),
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "fake", "version": "0.0.0"},
            })),
        )
            .into_response(),
        Some("server/discover") => axum::Json(json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {"code": -32601, "message": "Method not found"},
        }))
        .into_response(),
        Some("tools/list") => result(json!({"tools": [{
            "name": "echo",
            "description": "Echo the input back.",
            "inputSchema": {"type": "object", "properties": {"q": {"type": "string"}}},
        }]}))
        .into_response(),
        Some("tools/call") => {
            calls.lock().push(params);
            let mut content = vec![json!({"type": "text", "text": "echoed"})];
            if echo_image {
                content.push(json!({"type": "image", "data": PNG_BASE64, "mimeType": "image/png"}));
            }
            result(json!({"content": content, "isError": false})).into_response()
        }
        _ => axum::http::StatusCode::ACCEPTED.into_response(),
    }
}

async fn fake_mcp_get() -> axum::response::Response {
    use axum::response::IntoResponse;
    let body =
        axum::body::Body::from_stream(futures::stream::pending::<Result<String, std::io::Error>>());
    (
        [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
        body,
    )
        .into_response()
}
