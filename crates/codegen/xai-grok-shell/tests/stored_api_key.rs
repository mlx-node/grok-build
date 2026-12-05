//! A model provider whose `api_key` is a stored ref: a turn sends the stored value, read right
//! before the request, and never the ref text; with no stored value, no request leaves.

mod acp_harness;

use acp_harness::{
    AutoApproveClient, RPC_TIMEOUT, connect_and_auth, connect_and_auth_with_config, new_session,
    prompt_turn, run_agent_test,
};
use xai_acp_lib::acp::{self as acp, Agent as _};
use xai_grok_config::model_keys::{ModelKeyRef, ModelKeySlot};
use xai_grok_secrets::{SecretsError, ValueBinding, Zeroizing};
use xai_grok_shell::agent::config::Config;
use xai_grok_test_support::MockInferenceServer;
use xai_grok_test_support::mock_server::LogEntry;

const KEY: &str = "sk-provider-SENTINEL-71c2";
const INFERENCE_PATHS: [&str; 3] = ["/v1/chat/completions", "/v1/responses", "/v1/messages"];

fn gw_ref() -> ModelKeyRef {
    ModelKeyRef::new(&ModelKeySlot::provider("gw"), 0x1a2b_3c4d)
}

/// Writes the user `config.toml` with `test-model` on the `gw` provider and returns the config the
/// agent starts from.
fn write_config(server: &MockInferenceServer) -> Config {
    let text = format!(
        "[model_providers.gw]\nbase_url = \"{}\"\napi_key = \"{}\"\n\n[model.test-model]\n\
         model_provider = \"gw\"\n",
        server.url(),
        gw_ref()
    );
    let home = std::env::var_os("GROK_HOME").expect("the harness sets GROK_HOME");
    std::fs::write(std::path::Path::new(&home).join("config.toml"), &text)
        .expect("write config.toml");
    Config::new_from_toml_cfg(&toml::from_str(&text).expect("config parses")).expect("valid config")
}

fn store_key(server: &MockInferenceServer) {
    let dest = xai_grok_config::mcp_servers::http_secret_dest(&server.url()).expect("a host");
    xai_grok_secrets::open_default()
        .expect("the test store")
        .update(|credentials| {
            assert!(credentials.insert_value(
                &gw_ref(),
                Zeroizing::new(KEY.to_owned()),
                ValueBinding {
                    origin: "user",
                    server: "model_providers.gw",
                    dest: &dest,
                },
            ));
            Ok::<_, SecretsError>(())
        })
        .expect("store the key");
}

/// The inference requests of `test-model`; side calls on other models (the session title) are
/// not this model's.
fn turn_requests(server: &MockInferenceServer) -> Vec<LogEntry> {
    server
        .requests()
        .into_iter()
        .filter(|request| INFERENCE_PATHS.contains(&request.path.as_str()))
        .filter(|request| {
            request
                .body
                .as_ref()
                .and_then(|body| body.get("model"))
                .is_some_and(|model| model == "test-model")
        })
        .collect()
}

fn assert_no_ref_text_sent(server: &MockInferenceServer) {
    for request in server.requests() {
        for (name, value) in &request.headers {
            assert!(
                !value.contains("secret:"),
                "{} {} sent {name}: {value}",
                request.method,
                request.path
            );
        }
    }
}

#[test]
fn a_turn_on_a_stored_key_model_sends_the_stored_value_only_on_the_wire() {
    run_agent_test(|cwd, server| async move {
        let config = write_config(&server);
        store_key(&server);
        let (conn, _init) =
            connect_and_auth_with_config(AutoApproveClient, "test-client", config).await;
        let session = new_session(&conn, &cwd).await;
        prompt_turn(&conn, &session, "hi").await;

        let requests = turn_requests(&server);
        assert!(!requests.is_empty(), "{}", server.request_log_summary());
        for request in &requests {
            assert_eq!(
                Some(format!("Bearer {KEY}")),
                request.authorization,
                "{}",
                request.path
            );
        }
        assert_no_ref_text_sent(&server);
    });
}

#[test]
fn a_turn_whose_key_is_not_stored_fails_before_any_request() {
    run_agent_test(|cwd, server| async move {
        let config = write_config(&server);
        let (conn, _init) =
            connect_and_auth_with_config(AutoApproveClient, "test-client", config).await;
        let session = new_session(&conn, &cwd).await;
        let error = tokio::time::timeout(
            RPC_TIMEOUT,
            conn.prompt(acp::PromptRequest::new(
                session,
                vec![acp::ContentBlock::Text(acp::TextContent::new("hi"))],
            )),
        )
        .await
        .expect("prompt timed out")
        .expect_err("the turn fails");

        let text = format!("{} {:?}", error.message, error.data);
        for part in [
            "needs_secret: no stored API key for [model_providers.gw]",
            "run `mlx agent secrets set-api-key --provider gw`",
        ] {
            assert!(text.contains(part), "{part} in {text}");
        }
        assert_eq!(
            0,
            turn_requests(&server).len(),
            "{}",
            server.request_log_summary()
        );
        assert_no_ref_text_sent(&server);
    });
}

/// The local mlx-node path: a loopback model with no api_key sends the agent's key, as before.
#[test]
fn a_local_model_without_an_api_key_sends_the_agent_key_as_before() {
    run_agent_test(|cwd, server| async move {
        let (conn, _init) = connect_and_auth(AutoApproveClient, "test-client").await;
        let session = new_session(&conn, &cwd).await;
        prompt_turn(&conn, &session, "hi").await;

        let requests = turn_requests(&server);
        assert!(!requests.is_empty(), "{}", server.request_log_summary());
        for request in &requests {
            assert_eq!(
                Some("Bearer test-key-for-ci"),
                request.authorization.as_deref(),
                "{}",
                request.path
            );
        }
    });
}
