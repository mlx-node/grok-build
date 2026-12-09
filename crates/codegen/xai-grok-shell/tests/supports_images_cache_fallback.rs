//! A models cache the build before `supportsImages` wrote still serves when the refetch fails: the session keeps its
//! model, and that model's image flag reads unknown, so images go. Its own binary: the models cache path resolves once
//! per process.

mod acp_harness;

use acp_harness::{
    AutoApproveClient, RPC_TIMEOUT, connect_and_auth, new_session, run_agent_test_with_models,
};
use serde_json::{Value, json};
use xai_acp_lib::acp::{self as acp, Agent as _};
use xai_grok_shell::agent::config::{EndpointsConfig, ModelEntry};
use xai_grok_test_support::{MockModelEntry, ScriptedResponse};

/// What the previous build wrote for the harness's API-key login: same version, same scope with that build's row
/// mark, a row with no image flag, fetched just now.
fn previous_mark_cache(server_url: &str) -> Value {
    let mut row = ModelEntry::fallback("test-model", &EndpointsConfig::default());
    row.info.id = Some("test-model".to_owned());
    row.info.base_url = server_url.to_owned();
    row.info.discovery_base_url = Some(server_url.to_owned());
    row.api_base_url = Some(server_url.to_owned());
    json!({
        "fetched_at": chrono::Utc::now(),
        "grok_version": xai_grok_version::VERSION,
        "auth_method": "api_key",
        "origin": format!("{server_url}/models#rows=discovery-base"),
        "identity": xai_grok_shell::agent::remote_config::scope_hash(&[
            "models-api-key",
            "test-key-for-ci",
            "",
        ]),
        "models": { "test-model": serde_json::to_value(row).expect("row serializes") },
    })
}

fn png() -> String {
    use base64::Engine as _;
    let img = image::RgbaImage::from_pixel(32, 32, image::Rgba([128, 64, 32, 255]));
    let mut buf = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut buf), image::ImageFormat::Png)
        .expect("png");
    base64::engine::general_purpose::STANDARD.encode(&buf)
}

#[test]
fn a_previous_mark_cache_keeps_the_model_when_the_refetch_fails() {
    // The listing says text-only, but it never arrives.
    let row = MockModelEntry::new("test-model").with_supports_images(false);
    run_agent_test_with_models(vec![row], |cwd, server| async move {
        let home = std::path::PathBuf::from(std::env::var_os("GROK_HOME").expect("GROK_HOME"));
        assert_eq!(xai_dirs::grok_home(), home);
        std::fs::write(
            home.join("models_cache.json"),
            serde_json::to_vec_pretty(&previous_mark_cache(&server.url())).expect("cache"),
        )
        .expect("write the previous build's cache");
        for _ in 0..50 {
            server.enqueue_response("/v1/models", ScriptedResponse::text(503, "unavailable"));
        }

        let (conn, _init) = connect_and_auth(AutoApproveClient, "test-client").await;
        let session = new_session(&conn, &cwd).await;
        let image = png();
        let resp = tokio::time::timeout(
            RPC_TIMEOUT,
            conn.prompt(acp::PromptRequest::new(
                session.clone(),
                vec![
                    acp::ContentBlock::Text(acp::TextContent::new("what is in it?".to_owned())),
                    acp::ContentBlock::Image(acp::ImageContent::new(
                        image.clone(),
                        "image/png".to_owned(),
                    )),
                ],
            )),
        )
        .await
        .expect("prompt timed out")
        .expect("prompt failed");
        assert!(matches!(resp.stop_reason, acp::StopReason::EndTurn));

        let requests = server.requests();
        let paths: Vec<_> = requests.iter().map(|r| r.path.as_str()).collect();
        let turn = requests
            .iter()
            .position(|r| r.conversation.is_some())
            .expect("the turn reaches the server");
        assert!(
            paths[..turn].contains(&"/v1/models"),
            "the previous build's rows are fetched again first: {paths:?}"
        );
        let body = requests[turn].body.clone().expect("turn body");
        assert_eq!(body["model"], "test-model", "the session keeps its model");
        let body = body.to_string();
        assert!(
            body.contains(&image),
            "an unknown image flag sends the image"
        );
        assert!(!body.contains(xai_grok_sampler::IMAGE_OMITTED_NO_VISION));
    });
}
