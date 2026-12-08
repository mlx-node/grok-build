//! A models cache written before rows carried `supportsImages` is fetched again, also by a build with the same version.
//! Its own binary: the models cache path resolves once per process.

mod acp_harness;

use acp_harness::{
    AutoApproveClient, connect_and_auth, new_session, prompt_turn, run_agent_test_with_models,
};
use serde_json::json;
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
        prompt_turn(&conn, &session, "hi").await;

        let paths: Vec<_> = server.requests().into_iter().map(|r| r.path).collect();
        let first_turn = paths
            .iter()
            .position(|p| {
                ["/v1/responses", "/v1/chat/completions", "/v1/messages"].contains(&p.as_str())
            })
            .expect("the turn reaches the server");
        assert!(
            paths[..first_turn].iter().any(|p| p == "/v1/models"),
            "a catalog cached without image flags must be fetched again before the first request: {paths:?}"
        );
    });
}
