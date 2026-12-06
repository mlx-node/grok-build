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
use xai_grok_shell::agent::config::{Config, RuntimeResolutionContext};
use xai_grok_test_support::mock_server::LogEntry;
use xai_grok_test_support::{Conversation, MockInferenceServer, MockToolCall, Tool};

const KEY: &str = "sk-provider-SENTINEL-71c2";
const INFERENCE_PATHS: [&str; 3] = ["/v1/chat/completions", "/v1/responses", "/v1/messages"];

fn gw_ref() -> ModelKeyRef {
    ModelKeyRef::new(&ModelKeySlot::provider("gw"), 0x1a2b_3c4d)
}

/// Writes the user `config.toml` with `test-model` on the `gw` provider and returns the config the
/// agent starts from.
fn write_config(server: &MockInferenceServer) -> Config {
    write_user_config(&format!(
        "[model_providers.gw]\nbase_url = \"{}\"\napi_key = \"{}\"\n\n[model.test-model]\n\
         model_provider = \"gw\"\n",
        server.url(),
        gw_ref()
    ))
}

fn write_user_config(text: &str) -> Config {
    let home = std::env::var_os("GROK_HOME").expect("the harness sets GROK_HOME");
    std::fs::write(std::path::Path::new(&home).join("config.toml"), text)
        .expect("write config.toml");
    Config::new_from_toml_cfg(&toml::from_str(text).expect("config parses")).expect("valid config")
}

/// `config` with the runtime fields every entrypoint resolves from the user `config.toml`, such as
/// `[subagents]`.
fn with_runtime_fields(mut config: Config) -> Config {
    let home = std::env::var_os("GROK_HOME").expect("the harness sets GROK_HOME");
    let text = std::fs::read_to_string(std::path::Path::new(&home).join("config.toml"))
        .expect("read config.toml");
    let raw: toml::Value = toml::from_str(&text).expect("config parses");
    config.resolve_runtime_fields(&RuntimeResolutionContext {
        raw_config: &raw,
        remote_settings: None,
        is_headless: false,
        cli_subagents: None,
        cli_web_search_model: None,
        cli_session_summary_model: None,
        disable_web_search: false,
        todo_gate: false,
        laziness_debug_log: None,
        storage_mode: None,
    });
    config
}

fn store_key(server: &MockInferenceServer) {
    store_value(server, &gw_ref(), "model_providers.gw", KEY);
}

fn store_value(server: &MockInferenceServer, key_ref: &ModelKeyRef, table: &str, value: &str) {
    let dest = xai_grok_config::mcp_servers::http_secret_dest(&server.url()).expect("a host");
    xai_grok_secrets::open_default()
        .expect("the test store")
        .update(|credentials| {
            assert!(credentials.insert_value(
                key_ref,
                Zeroizing::new(value.to_owned()),
                ValueBinding {
                    origin: "user",
                    server: table,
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
    model_requests(server, "test-model")
}

fn model_requests(server: &MockInferenceServer, model: &str) -> Vec<LogEntry> {
    server
        .requests()
        .into_iter()
        .filter(|request| INFERENCE_PATHS.contains(&request.path.as_str()))
        .filter(|request| {
            request
                .body
                .as_ref()
                .and_then(|body| body.get("model"))
                .is_some_and(|sent| sent == model)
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

const SHARED_MODEL: &str = "shared-model";
const WORK_KEY: &str = "sk-work-SENTINEL-3b81";
const HOME_KEY: &str = "sk-home-SENTINEL-9d04";

/// The header each table of [`two_tables_on_one_model_id`] sends: its name.
const TABLE_HEADER: &str = "x-table";

/// Writes `[model.gpt-work]` and `[model.gpt-home]`, which send one model id to the mock through
/// providers `work` and `home`, stores each provider's key, and returns the config the agent
/// starts from. `head` goes before the tables.
fn two_tables_on_one_model_id(server: &MockInferenceServer, head: &str) -> Config {
    let slot = |table: &str| ModelKeySlot::provider(table);
    let work_ref = ModelKeyRef::new(&slot("work"), 0x0b0b_0001);
    let home_ref = ModelKeyRef::new(&slot("home"), 0x0b0b_0002);
    let url = server.url();
    let config = write_user_config(&format!(
        "{head}[model_providers.work]\nbase_url = \"{url}\"\napi_key = \"{work_ref}\"\n\n\
         [model_providers.home]\nbase_url = \"{url}\"\napi_key = \"{home_ref}\"\n\n\
         [model.gpt-work]\nmodel = \"{SHARED_MODEL}\"\nmodel_provider = \"work\"\n\
         extra_headers = {{ \"{TABLE_HEADER}\" = \"work\" }}\n\n\
         [model.gpt-home]\nmodel = \"{SHARED_MODEL}\"\nmodel_provider = \"home\"\n\
         extra_headers = {{ \"{TABLE_HEADER}\" = \"home\" }}\n"
    ));
    store_value(server, &work_ref, "model_providers.work", WORK_KEY);
    store_value(server, &home_ref, "model_providers.home", HOME_KEY);
    config
}

/// `session/new`, with `model` as its `modelId` when given.
async fn new_session_on(
    conn: &acp::ClientSideConnection,
    cwd: &std::path::Path,
    model: Option<&str>,
) -> acp::SessionId {
    let mut request = acp::NewSessionRequest::new(cwd.to_path_buf());
    if let Some(model) = model {
        request = request.meta(serde_json::json!({ "modelId": model }).as_object().cloned());
    }
    tokio::time::timeout(RPC_TIMEOUT, conn.new_session(request))
        .await
        .expect("session/new timed out")
        .expect("session/new failed")
        .session_id
}

async fn switch_model(conn: &acp::ClientSideConnection, session: &acp::SessionId, model: &str) {
    tokio::time::timeout(
        RPC_TIMEOUT,
        conn.set_session_model(acp::SetSessionModelRequest::new(
            session.clone(),
            acp::ModelId::new(model),
        )),
    )
    .await
    .expect("session/set_model timed out")
    .expect("session/set_model failed");
}

/// Runs a turn on `session` and returns the `Authorization` of each request it sent.
async fn turn_authorizations(
    conn: &acp::ClientSideConnection,
    server: &MockInferenceServer,
    session: &acp::SessionId,
) -> Vec<Option<String>> {
    let before = model_requests(server, SHARED_MODEL).len();
    prompt_turn(conn, session, "hi").await;
    let sent: Vec<_> = model_requests(server, SHARED_MODEL)
        .into_iter()
        .skip(before)
        .map(|request| request.authorization)
        .collect();
    assert!(!sent.is_empty(), "{}", server.request_log_summary());
    sent
}

/// Each request sends the stored key of the table whose [`TABLE_HEADER`] it sends.
fn assert_each_request_sends_its_tables_key(requests: &[LogEntry]) {
    for request in requests {
        let key = match request.header(TABLE_HEADER) {
            Some("work") => WORK_KEY,
            Some("home") => HOME_KEY,
            other => panic!("{TABLE_HEADER}: {other:?}"),
        };
        assert_eq!(
            Some(format!("Bearer {key}")),
            request.authorization,
            "conversation {:?} on {:?}",
            request.conversation,
            request.header(TABLE_HEADER)
        );
    }
}

/// Two `[model.*]` tables send the same model id to the same host, each with its own stored key.
/// A session started on either table, or switched to it, sends that table's key: never the key of
/// the other table that sends the same id.
#[test]
fn two_tables_on_one_model_id_and_host_each_send_their_own_stored_key() {
    run_agent_test(|cwd, server| async move {
        let config = two_tables_on_one_model_id(&server, "");
        let (conn, _init) =
            connect_and_auth_with_config(AutoApproveClient, "test-client", config).await;
        let work = Some(format!("Bearer {WORK_KEY}"));
        let home = Some(format!("Bearer {HOME_KEY}"));

        let started_on_work = new_session_on(&conn, &cwd, Some("gpt-work")).await;
        let started_on_home = new_session_on(&conn, &cwd, Some("gpt-home")).await;
        for sent in turn_authorizations(&conn, &server, &started_on_work).await {
            assert_eq!(work, sent, "a session started on gpt-work");
        }
        for sent in turn_authorizations(&conn, &server, &started_on_home).await {
            assert_eq!(home, sent, "a session started on gpt-home");
        }

        switch_model(&conn, &started_on_work, "gpt-home").await;
        switch_model(&conn, &started_on_home, "gpt-work").await;
        for sent in turn_authorizations(&conn, &server, &started_on_work).await {
            assert_eq!(home, sent, "a session switched to gpt-home");
        }
        for sent in turn_authorizations(&conn, &server, &started_on_home).await {
            assert_eq!(work, sent, "a session switched to gpt-work");
        }
        assert_no_ref_text_sent(&server);
    });
}

/// A `session/new` with no model id runs the default model with no model switch: the session
/// sends the stored key of the table `[models] default` names.
#[test]
fn a_session_on_the_default_model_sends_the_default_tables_stored_key() {
    for (default, key) in [("gpt-work", WORK_KEY), ("gpt-home", HOME_KEY)] {
        run_agent_test(|cwd, server| async move {
            let config = two_tables_on_one_model_id(
                &server,
                &format!("[models]\ndefault = \"{default}\"\n\n"),
            );
            let (conn, _init) =
                connect_and_auth_with_config(AutoApproveClient, "test-client", config).await;
            let session = new_session_on(&conn, &cwd, None).await;
            for sent in turn_authorizations(&conn, &server, &session).await {
                assert_eq!(Some(format!("Bearer {key}")), sent, "default {default}");
            }
        });
    }
}

/// A session switched to the model id two tables send, rather than to a table's key, runs on one
/// of them and sends that table's stored key.
#[test]
fn a_session_switched_to_a_shared_model_id_sends_the_key_of_the_table_it_runs_on() {
    run_agent_test(|cwd, server| async move {
        let config = two_tables_on_one_model_id(&server, "");
        let (conn, _init) =
            connect_and_auth_with_config(AutoApproveClient, "test-client", config).await;
        for start in ["gpt-work", "gpt-home"] {
            let session = new_session_on(&conn, &cwd, Some(start)).await;
            switch_model(&conn, &session, SHARED_MODEL).await;
            let before = model_requests(&server, SHARED_MODEL).len();
            prompt_turn(&conn, &session, "hi").await;
            let sent = model_requests(&server, SHARED_MODEL).split_off(before);
            assert!(!sent.is_empty(), "{}", server.request_log_summary());
            assert_each_request_sends_its_tables_key(&sent);
        }
        assert_no_ref_text_sent(&server);
    });
}

/// A subagent pinned by `[subagents.models]` to the model id two tables send runs on one of them:
/// each of its requests carries the stored key of the table whose settings it sends.
#[test]
fn a_subagent_pinned_to_a_shared_model_id_sends_the_key_of_the_table_it_runs_on() {
    run_agent_test(|cwd, server| async move {
        let config = with_runtime_fields(two_tables_on_one_model_id(
            &server,
            &format!("[subagents.models]\ngeneral-purpose = \"{SHARED_MODEL}\"\n\n"),
        ));
        server.set_conversations([
            Conversation::nth(1)
                .calls([MockToolCall::new(
                    Tool::Task,
                    serde_json::json!({
                        "description": "pinned child",
                        "prompt": "Reply with done.",
                        "subagent_type": "general-purpose",
                        "background": false,
                    }),
                )])
                .reply("parent done"),
            Conversation::nth(2).reply("child done"),
        ]);
        let (conn, _init) =
            connect_and_auth_with_config(AutoApproveClient, "test-client", config).await;
        let session = new_session_on(&conn, &cwd, Some("gpt-work")).await;
        prompt_turn(&conn, &session, "spawn the child").await;

        let requests = model_requests(&server, SHARED_MODEL);
        assert!(
            requests
                .iter()
                .any(|request| request.conversation == Some(2)),
            "the child sent no request: {}\n{:?}",
            server.request_log_summary(),
            server.script_violations()
        );
        assert_each_request_sends_its_tables_key(&requests);
        assert_no_ref_text_sent(&server);
    });
}
