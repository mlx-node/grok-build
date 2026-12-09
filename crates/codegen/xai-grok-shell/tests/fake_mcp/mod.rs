//! A fake MCP server over streamable HTTP with one `echo` tool, recording each `tools/call` it gets.

use std::sync::Arc;

use serde_json::{Value, json};

/// The `params` of every `tools/call` the fake MCP server got.
pub type Calls = Arc<parking_lot::Mutex<Vec<Value>>>;

/// Runs on its own thread so the agent's blocking MCP init cannot starve it. Returns its URL and the calls it records.
pub fn spawn_fake_mcp() -> (String, Calls) {
    let calls = Calls::default();
    let recorded = Arc::clone(&calls);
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
    axum::extract::State(calls): axum::extract::State<Calls>,
    axum::Json(req): axum::Json<Value>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let id = req.get("id").cloned().unwrap_or(Value::Null);
    let params = req.get("params").cloned().unwrap_or(Value::Null);
    let result = |result: Value| axum::Json(json!({"jsonrpc": "2.0", "id": id, "result": result}));
    match req.get("method").and_then(Value::as_str) {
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
            result(json!({"content": [{"type": "text", "text": "echoed"}], "isError": false}))
                .into_response()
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
