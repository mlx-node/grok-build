//! A models cache written before rows carried `supportsImages` is fetched again, also by a build with the same version.
//! Its own binary: the models cache path resolves once per process.

mod acp_harness;

use acp_harness::{
    AutoApproveClient, RPC_TIMEOUT, connect_and_auth, new_session, run_agent_test_with_models,
};
use serde_json::json;
use xai_acp_lib::acp::{self as acp, Agent as _};
use xai_grok_shell::agent::config::{EndpointsConfig, ModelEntry};
use xai_grok_test_support::MockModelEntry;

/// The `models_cache.json` the previous build writes for the harness's API-key login: same version string, same scope
/// with the row mark of that build, a row with no image flag, fetched just now.
fn cache_without_image_flags(server_url: &str) -> serde_json::Value {
    let mut row = ModelEntry::fallback("test-model", &EndpointsConfig::default());
    row.info.id = Some("test-model".to_owned());
    row.info.base_url = server_url.to_owned();
    row.info.discovery_base_url = Some(server_url.to_owned());
    row.api_base_url = Some(server_url.to_owned());
    let row = serde_json::to_value(row).expect("row serializes");
    assert!(
        row["info"].get("supports_images").is_none(),
        "the previous build never wrote `supports_images`"
    );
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
        "models": { "test-model": row },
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
fn a_catalog_cached_without_image_flags_is_refetched_before_the_first_request() {
    let row = MockModelEntry::new("test-model").with_supports_images(false);
    run_agent_test_with_models(vec![row], |cwd, server| async move {
        let home = std::path::PathBuf::from(std::env::var_os("GROK_HOME").expect("GROK_HOME"));
        assert_eq!(
            xai_dirs::grok_home(),
            home,
            "the models cache must resolve under this test's home"
        );
        std::fs::write(
            home.join("models_cache.json"),
            serde_json::to_vec_pretty(&cache_without_image_flags(&server.url()))
                .expect("cache serializes"),
        )
        .expect("write the old cache");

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
        let first_turn = requests
            .iter()
            .position(|r| r.conversation.is_some())
            .expect("the turn reaches the server");
        assert!(
            paths[..first_turn].contains(&"/v1/models"),
            "a catalog cached without image flags must be fetched again before the first request: {paths:?}"
        );
        let body = requests[first_turn].body.clone().expect("turn body");
        assert_eq!(body["model"], "test-model");
        let body = body.to_string();
        assert!(
            body.contains(xai_grok_sampler::IMAGE_OMITTED_NO_VISION) && !body.contains(&image),
            "the fetched rows replace the cached ones, so their text-only flag holds"
        );
    });
}
