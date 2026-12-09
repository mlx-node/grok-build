//! A tool call has two ids: the provider's, which the transcript pairs the call's result by, and the ACP id the client
//! sees. They differ when the provider's id names a call still live in another session. A stop or a send-now that
//! moves a running helper or command to the background must answer the provider's id and name the task, or the next
//! turn reads halt text and cannot reach the work that is still running.
//! Its own binary: the agent's home resolves once per process.

mod acp_harness;

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use acp_harness::{RPC_TIMEOUT, allow_once, connect_and_auth, new_session, run_agent_test};
use serde_json::{Value, json};
use xai_acp_lib::acp::{self as acp, Agent as _};
use xai_grok_test_support::{
    Conversation, MockInferenceServer, ModelEvent, ScriptViolation, ev_completed, ev_function_call,
};

const SHARED_CALL: &str = "call_0";

/// Allows every prompt; records the tool calls the client sees and the helpers each session spawns.
#[derive(Clone, Default)]
struct Recorder {
    /// `(session, ACP id)` of each `tool_call`.
    tool_calls: Rc<RefCell<Vec<(String, String)>>>,
    /// `(parent session, subagent id)` of each `subagent_spawned`.
    spawned: Rc<RefCell<Vec<(String, String)>>>,
}

#[async_trait::async_trait(?Send)]
impl acp::Client for Recorder {
    async fn request_permission(
        &self,
        args: acp::RequestPermissionRequest,
    ) -> acp::Result<acp::RequestPermissionResponse> {
        Ok(acp::RequestPermissionResponse::new(allow_once(&args)))
    }

    async fn session_notification(&self, args: acp::SessionNotification) -> acp::Result<()> {
        if let acp::SessionUpdate::ToolCall(call) = args.update {
            self.tool_calls.borrow_mut().push((
                args.session_id.0.to_string(),
                call.tool_call_id.0.to_string(),
            ));
        }
        Ok(())
    }

    async fn ext_notification(&self, args: acp::ExtNotification) -> acp::Result<()> {
        if args.method.as_ref() != "x.ai/session_notification" {
            return Ok(());
        }
        let Ok(params) = serde_json::from_str::<Value>(args.params.get()) else {
            return Ok(());
        };
        let update = &params["update"];
        if update["sessionUpdate"] == "subagent_spawned"
            && let (Some(parent), Some(subagent)) = (
                update["parent_session_id"].as_str(),
                update["subagent_id"].as_str(),
            )
        {
            self.spawned
                .borrow_mut()
                .push((parent.to_owned(), subagent.to_owned()));
        }
        Ok(())
    }
}

impl Recorder {
    fn helper_of(&self, session: &acp::SessionId) -> String {
        let spawned = self.spawned.borrow();
        let helpers: Vec<&String> = spawned
            .iter()
            .filter(|(parent, _)| *parent == *session.0)
            .map(|(_, subagent)| subagent)
            .collect();
        let [helper] = helpers.as_slice() else {
            panic!("{} spawned one helper: {spawned:?}", session.0);
        };
        (*helper).clone()
    }

    fn tool_call_of(&self, session: &acp::SessionId) -> String {
        let tool_calls = self.tool_calls.borrow();
        let ids: Vec<&String> = tool_calls
            .iter()
            .filter(|(owner, _)| *owner == *session.0)
            .map(|(_, id)| id)
            .collect();
        let [id] = ids.as_slice() else {
            panic!("{} showed one tool call: {tool_calls:?}", session.0);
        };
        (*id).clone()
    }
}

/// A foreground `general-purpose` helper spawned by a call named `call_id`, as the model's whole reply.
fn spawn_helper(call_id: &str) -> Vec<ModelEvent> {
    vec![
        ev_function_call(
            call_id,
            "spawn_subagent",
            &json!({
                "description": "helper",
                "prompt": "Wait.",
                "subagent_type": "general-purpose",
                "background": false,
            })
            .to_string(),
        ),
        ev_completed(&format!("resp_spawn_{call_id}")),
    ]
}

/// A foreground command that touches `started`, then runs on, called `call_id`, as the model's whole reply.
fn run_command(call_id: &str, started: &str) -> Vec<ModelEvent> {
    vec![
        ev_function_call(
            call_id,
            "run_terminal_command",
            &json!({
                "command": format!("touch {started} && sleep 30"),
                "description": "wait",
            })
            .to_string(),
        ),
        ev_completed(&format!("resp_run_{call_id}")),
    ]
}

fn start_prompt(
    conn: &Rc<acp::ClientSideConnection>,
    session: &acp::SessionId,
    text: &str,
    meta: Option<Value>,
) -> tokio::task::JoinHandle<acp::StopReason> {
    let conn = Rc::clone(conn);
    let request = acp::PromptRequest::new(
        session.clone(),
        vec![acp::ContentBlock::Text(acp::TextContent::new(
            text.to_owned(),
        ))],
    )
    .meta(meta.and_then(|meta| meta.as_object().cloned()));
    let session = session.0.to_string();
    tokio::task::spawn_local(async move {
        tokio::time::timeout(RPC_TIMEOUT, conn.prompt(request))
            .await
            .unwrap_or_else(|_| panic!("prompt on {session} timed out"))
            .unwrap_or_else(|e| panic!("prompt on {session} failed: {e}"))
            .stop_reason
    })
}

async fn parked(server: &MockInferenceServer, park: u64) {
    tokio::time::timeout(RPC_TIMEOUT, server.wait_until_scripted_park(park))
        .await
        .expect("the helper's reply parks");
}

async fn exists(path: &Path) {
    tokio::time::timeout(RPC_TIMEOUT, async {
        while !path.exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the command starts");
}

/// The text every result for `call_id` carries in the last model request that contains `marker`, in any wire format.
fn results_for(server: &MockInferenceServer, marker: &str, call_id: &str) -> Vec<String> {
    let body = server
        .requests()
        .into_iter()
        .filter_map(|request| request.body)
        .filter(|body| body.to_string().contains(marker))
        .next_back()
        .unwrap_or_else(|| panic!("a model request carries {marker:?}"));
    let mut results = Vec::new();
    let mut stack = vec![&body];
    while let Some(value) = stack.pop() {
        match value {
            Value::Array(items) => stack.extend(items),
            Value::Object(fields) => {
                let answers_call = ["call_id", "tool_call_id", "tool_use_id"]
                    .iter()
                    .any(|key| fields.get(*key).and_then(Value::as_str) == Some(call_id));
                match fields.get("output").or_else(|| fields.get("content")) {
                    Some(Value::String(text)) if answers_call => results.push(text.clone()),
                    Some(other) if answers_call => results.push(other.to_string()),
                    _ => stack.extend(fields.values()),
                }
            }
            _ => {}
        }
    }
    results
}

#[test]
fn work_moved_to_the_background_answers_the_model_call() {
    run_agent_test(|cwd, server| async move {
        let parks = [
            server.arm_scripted_park(),
            server.arm_scripted_park(),
            server.arm_scripted_park(),
        ];
        server.set_conversations([
            Conversation::nth(1)
                .scripted_events(spawn_helper(SHARED_CALL))
                .reply("holder done"),
            Conversation::nth(2).hold_for(parks[0]).reply("helper done"),
            Conversation::nth(3)
                .scripted_events(spawn_helper(SHARED_CALL))
                .reply("stopped done"),
            Conversation::nth(4).hold_for(parks[1]).reply("helper done"),
            Conversation::nth(5)
                .scripted_events(spawn_helper(SHARED_CALL))
                .reply("sent now done"),
            Conversation::nth(6).hold_for(parks[2]).reply("helper done"),
            Conversation::nth(7)
                .scripted_events(run_command(SHARED_CALL, "started"))
                .reply("command done"),
        ]);
        let recorder = Recorder::default();
        let (conn, _init) = connect_and_auth(recorder.clone(), "test-client").await;
        let conn = Rc::new(conn);

        let holder = new_session(&conn, &cwd).await;
        let _holding = start_prompt(&conn, &holder, "hold call_0", None);
        parked(&server, parks[0]).await;

        let stopped = new_session(&conn, &cwd).await;
        let stopped_turn = start_prompt(&conn, &stopped, "spawn, then stop", None);
        parked(&server, parks[1]).await;
        conn.cancel(
            acp::CancelNotification::new(stopped.clone())
                .meta(json!({"cancelSubagents": false}).as_object().cloned()),
        )
        .await
        .expect("session/cancel");
        assert_eq!(acp::StopReason::Cancelled, stopped_turn.await.unwrap());
        let after_stop = start_prompt(&conn, &stopped, "after the stop", None);
        assert_eq!(acp::StopReason::EndTurn, after_stop.await.unwrap());

        let sent_now = new_session(&conn, &cwd).await;
        let first_turn = start_prompt(&conn, &sent_now, "spawn, then send now", None);
        parked(&server, parks[2]).await;
        let after_send_now = start_prompt(
            &conn,
            &sent_now,
            "after the send now",
            Some(json!({"sendNow": true})),
        );
        assert_eq!(acp::StopReason::EndTurn, after_send_now.await.unwrap());
        first_turn.await.unwrap();

        let commanded = new_session(&conn, &cwd).await;
        let command_turn = start_prompt(&conn, &commanded, "run, then send now", None);
        exists(&cwd.join("started")).await;
        let after_command = start_prompt(
            &conn,
            &commanded,
            "after the command moved",
            Some(json!({"sendNow": true})),
        );
        assert_eq!(acp::StopReason::EndTurn, after_command.await.unwrap());
        command_turn.await.unwrap();

        for (session, marker, cause) in [
            (&stopped, "after the stop", "the user stopped this turn"),
            (
                &sent_now,
                "after the send now",
                "the user's message ended this turn",
            ),
        ] {
            assert_ne!(
                SHARED_CALL,
                recorder.tool_call_of(session),
                "{SHARED_CALL} was live in the holder, so the client sees a fresh id"
            );
            let helper = recorder.helper_of(session);
            let results = results_for(&server, marker, SHARED_CALL);
            let [result] = results.as_slice() else {
                panic!("one result answers {SHARED_CALL}: {results:?}");
            };
            assert!(
                result.contains(cause) && result.contains(&format!("subagent_id: {helper}")),
                "the result names the helper still running: {result}"
            );
        }

        let unexpected: Vec<ScriptViolation> = server
            .finish_scripts()
            .into_iter()
            .filter(|violation| {
                !matches!(
                    violation,
                    ScriptViolation::Unfinished { conversation, .. }
                        if [1, 2, 4, 6].contains(conversation)
                )
            })
            .collect();
        let task_id = recorder.tool_call_of(&commanded);
        assert_ne!(SHARED_CALL, task_id, "the command's call has a fresh id");
        let results = results_for(&server, "after the command moved", SHARED_CALL);
        let [result] = results.as_slice() else {
            panic!("one result answers {SHARED_CALL}: {results:?}");
        };
        assert!(
            result.contains("Command was moved to the background")
                && result.contains(&format!("(task_id: {task_id})")),
            "the result names the command still running: {result}"
        );
        assert_eq!(
            Vec::<String>::new(),
            results_for(&server, "after the command moved", &task_id),
            "no result answers a call the model never made"
        );
        assert!(
            unexpected.is_empty(),
            "{unexpected:?}\n{}",
            server.request_log_summary()
        );
    });
}
