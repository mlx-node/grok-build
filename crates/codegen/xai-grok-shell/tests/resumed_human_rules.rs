//! A session saved with `<human_rules>` keeps them through a cold resume and a later model switch,
//! also when the prompt it was saved with is no longer the one the agent renders today.
//! A head the harness did not generate gives no rules, even when it ends in such a block:
//! a client's own prompt, a plan-shaped head under a profile that never wrote the browser block,
//! or a head the load itself sets from `systemPromptOverride`. The load's own `rules` stand in then.

mod acp_harness;

use acp_harness::{
    AutoApproveClient, RPC_TIMEOUT, connect_and_auth, new_session, prompt_turn,
    run_agent_test_with_models,
};
use xai_acp_lib::acp::{self as acp, Agent as _};
use xai_grok_shell::sampling::ConversationItem;
use xai_grok_shell::session::info::Info;
use xai_grok_shell::session::storage::{JsonlStorageAdapter, StorageAdapter};
use xai_grok_test_support::MockModelEntry;

const RULES: &str = "Name every file you change. RULES-SENTINEL-5e2a";
const LOAD_RULES: &str = "Say which page you checked. LOAD-RULES-SENTINEL-71c4";

/// The block the plan agents' template appended to their prompt until it was removed.
const LEGACY_BROWSER_BLOCK: &str = "\n\n<browser_verification>\n\
When your work changes anything a user sees or interacts with in a web app (UI components, layout, styling, routing, or the state and data that pages render), you MUST verify your work in the browser before finishing, whenever browser tools are available.\n\
\n\
Verifying means more than confirming that the changed screen renders:\n\
1. Exercise the feature you changed end to end, interacting with it the way a user would.\n\
2. Visit every page and route that shares the state, data, or components you touched, and confirm the application still behaves consistently everywhere.\n\
3. Actively hunt for regressions in existing behavior; do not stop at the happy path.\n\
4. When layout or styling changed, check both desktop and mobile viewport sizes.\n\
\n\
If verification reveals a problem, fix it and verify again before ending your turn.\n\
</browser_verification>";

/// The session's `system_prompt.txt`, once it exists; the sessions dir name encodes the cwd, so we scan for it.
async fn saved_system_prompt(session_id: &str) -> String {
    let sessions = std::path::PathBuf::from(std::env::var("GROK_HOME").expect("GROK_HOME set"))
        .join("sessions");
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let found = std::fs::read_dir(&sessions).ok().and_then(|dirs| {
            dirs.filter_map(|e| Some(e.ok()?.path().join(session_id).join("system_prompt.txt")))
                .find(|p| p.exists())
        });
        if let Some(path) = found {
            return std::fs::read_to_string(path).expect("read system_prompt.txt");
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "{session_id}: system_prompt.txt never written"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

async fn seed_session(cwd: &std::path::Path, id: &str, head: &str) -> Info {
    let info = Info {
        id: acp::SessionId::new(id),
        cwd: cwd.to_string_lossy().into_owned(),
    };
    let storage = JsonlStorageAdapter::new();
    storage
        .init_session(&info, acp::ModelId::new("test-model"))
        .await
        .expect("init session");
    for item in [
        ConversationItem::system(head.to_owned()),
        ConversationItem::user("hello"),
        ConversationItem::assistant("Hi."),
    ] {
        storage
            .append_chat_message(&info, &item)
            .await
            .expect("append message");
    }
    info
}

/// The last request body that sent the turn's `marker` to the model.
fn turn_body(server: &xai_grok_test_support::MockInferenceServer, marker: &str) -> String {
    server
        .requests()
        .into_iter()
        .filter(|r| r.path == "/v1/chat/completions" || r.path == "/v1/responses")
        .filter_map(|r| r.body.map(|b| b.to_string()))
        .rfind(|body| body.contains(marker))
        .unwrap_or_else(|| panic!("no request carried {marker}"))
}

/// The prompt a fresh session of `profile` starts with.
async fn fresh_base(
    conn: &acp::ClientSideConnection,
    cwd: &std::path::Path,
    profile: &str,
) -> String {
    let id = tokio::time::timeout(
        RPC_TIMEOUT,
        conn.new_session(
            acp::NewSessionRequest::new(cwd.to_path_buf()).meta(
                serde_json::json!({ "modelId": "test-model", "agentProfile": profile })
                    .as_object()
                    .cloned(),
            ),
        ),
    )
    .await
    .expect("session/new timed out")
    .expect("session/new failed")
    .session_id;
    saved_system_prompt(&id.0).await
}

/// Loads the seeded session with `load_meta`, checks resume kept `head`, switches the model, and returns the next turn's body.
async fn body_after_resume_and_switch(
    conn: &acp::ClientSideConnection,
    server: &xai_grok_test_support::MockInferenceServer,
    cwd: &std::path::Path,
    id: &str,
    head: &str,
    load_meta: serde_json::Value,
) -> String {
    let info = seed_session(cwd, id, head).await;
    tokio::time::timeout(
        RPC_TIMEOUT,
        conn.load_session(
            acp::LoadSessionRequest::new(info.id.clone(), cwd.to_path_buf())
                .meta(load_meta.as_object().cloned()),
        ),
    )
    .await
    .expect("session/load timed out")
    .expect("session/load failed");
    assert_eq!(
        saved_system_prompt(id).await,
        head,
        "{id}: resume keeps the saved head byte for byte"
    );

    tokio::time::timeout(
        RPC_TIMEOUT,
        conn.set_session_model(acp::SetSessionModelRequest::new(
            info.id.clone(),
            acp::ModelId::new("other-model"),
        )),
    )
    .await
    .expect("session/set_model timed out")
    .expect("session/set_model failed");

    let marker = format!("after the switch in {id}");
    prompt_turn(conn, &info.id, &marker).await;
    let body = turn_body(server, &marker);
    assert!(
        body.contains("other-model"),
        "{id}: the turn goes to the new model"
    );
    body
}

/// One agent for every case: the grok home is cached per process, so a second agent would save under the first one's.
#[test]
fn rules_survive_resume_and_a_model_switch_only_from_a_generated_head() {
    run_agent_test_with_models(
        vec![
            MockModelEntry::new("test-model"),
            MockModelEntry::new("other-model"),
        ],
        |cwd, server| async move {
            let (conn, _init) = connect_and_auth(AutoApproveClient, "test-client").await;
            let fresh = new_session(&conn, &cwd).await;
            let base = saved_system_prompt(&fresh.0).await;
            let build_base = fresh_base(&conn, &cwd, "grok-build").await;
            let rules_head = |saved_base: &str| {
                format!("{saved_base}\n\n<human_rules>\n{RULES}\n</human_rules>")
            };
            let legacy_plan_head = rules_head(&format!("{base}{LEGACY_BROWSER_BLOCK}"));

            for (id, head, load_meta, sent_rules) in [
                (
                    "current-template-session",
                    rules_head(&base),
                    serde_json::json!({}),
                    Some(RULES),
                ),
                (
                    "legacy-template-session",
                    legacy_plan_head.clone(),
                    serde_json::json!({}),
                    Some(RULES),
                ),
                // A systemPromptOverride is kept verbatim, so it can end in a block the harness never wrote
                (
                    "verbatim-override-session",
                    rules_head("A client's own prompt, sent as systemPromptOverride."),
                    serde_json::json!({}),
                    None,
                ),
                // Only the plan agents' prompt ever ended in the browser block
                (
                    "build-profile-legacy-block-session",
                    rules_head(&format!("{build_base}{LEGACY_BROWSER_BLOCK}")),
                    serde_json::json!({ "agentProfile": "grok-build" }),
                    None,
                ),
                // The client sets this head on load; that it looks generated does not make it so
                (
                    "cold-load-override-session",
                    legacy_plan_head.clone(),
                    serde_json::json!({ "systemPromptOverride": legacy_plan_head }),
                    None,
                ),
                (
                    "verbatim-override-with-load-rules-session",
                    rules_head("A client's own prompt, sent as systemPromptOverride."),
                    serde_json::json!({ "rules": LOAD_RULES }),
                    Some(LOAD_RULES),
                ),
                (
                    "current-template-with-load-rules-session",
                    rules_head(&base),
                    serde_json::json!({ "rules": LOAD_RULES }),
                    Some(RULES),
                ),
            ] {
                let body =
                    body_after_resume_and_switch(&conn, &server, &cwd, id, &head, load_meta).await;
                for rules in [RULES, LOAD_RULES] {
                    assert_eq!(
                        body.contains(rules),
                        sent_rules == Some(rules),
                        "{id}: after the switch the model gets {sent_rules:?}, saved rules only from a generated head"
                    );
                }
            }
        },
    );
}
