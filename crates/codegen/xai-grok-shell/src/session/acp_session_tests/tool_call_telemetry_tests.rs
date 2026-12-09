use std::collections::HashMap;
use std::sync::Arc;

use super::support::*;
use super::*;
use tracing::Subscriber;
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};
use tracing_subscriber::registry::LookupSpan;
use xai_grok_tools::implementations::grok_build::grep::GrepTool;
use xai_grok_tools::implementations::grok_build::read_file::ReadFileTool;
use xai_grok_tools::implementations::grok_build::search_replace::SearchReplaceTool;
use xai_grok_tools::implementations::opencode::OpenCodeWriteTool;
use xai_grok_tools::registry::types::ToolConfig;

fn search_call(id: &str, path: &str) -> crate::sampling::types::ToolCallResponse {
    crate::sampling::types::ToolCallResponse {
        id: id.to_owned(),
        kind: "function".to_owned(),
        function: crate::sampling::types::ToolCallFunction::new(
            "search_code",
            serde_json::json!({"pattern": "needle-keep", "path": path}).to_string(),
        ),
    }
}

async fn tool_result_text(actor: &SessionActor, call_id: &str) -> String {
    let conv = actor.chat_state_handle.get_conversation().await;
    conv.iter()
        .rev()
        .find_map(|item| match item {
            xai_grok_sampling_types::ConversationItem::ToolResult(result)
                if result.tool_call_id == call_id =>
            {
                Some(result.content.to_string())
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("no tool_result for {call_id}"))
}

#[serial_test::serial(tool_call_telemetry)]
#[tokio::test(flavor = "current_thread")]
async fn renamed_grep_keeps_its_output_after_a_later_model_request() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let dir = std::env::temp_dir().join(format!("grep-model-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let file = dir.join("note.txt");
            std::fs::write(&file, "needle-keep\n").unwrap();
            let (gateway_tx, _gateway_rx) =
                tokio::sync::mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
            let (persistence_tx, _persistence_rx) =
                tokio::sync::mpsc::unbounded_channel::<PersistenceMsg>();
            let actor = create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await;
            *actor.agent.borrow_mut() = test_agent_with_tools(vec![
                ToolConfig::for_tool::<GrepTool>().with_name("search_code"),
            ])
            .await;
            let toolset = actor.agent.borrow().tool_bridge().toolset();
            let (id, version) = crate::session::telemetry::tool_identity(&toolset, "search_code");
            assert_eq!(id, "GrokBuild:grep");
            assert_eq!(version.as_deref(), Some("current"));
            let (unknown, unknown_version) =
                crate::session::telemetry::tool_identity(&toolset, "not_a_tool");
            assert_eq!(unknown, "opaque");
            assert_eq!(unknown_version, None);
            actor
                .workspace_ops
                .bind_local_session(
                    &actor.session_id_string(),
                    actor.tool_context.cwd.as_path().to_path_buf(),
                    actor.tool_context.hunk_tracker_handle.clone(),
                    toolset.clone(),
                    None,
                )
                .expect("bind_local_session");

            let mut deferred = Vec::new();
            let prepared = actor
                .prepare_tool_call(
                    search_call("prep", file.to_str().unwrap()),
                    &mut deferred,
                    Some("grok-4.6"),
                )
                .await
                .expect("prepare")
                .expect("search_code prepares");
            assert_eq!(prepared.tool_id, "GrokBuild:grep");
            assert_eq!(prepared.model_id.as_deref(), Some("grok-4.6"));
            assert_ne!(prepared.invocation_id, prepared.call_id);
            let mut config = actor
                .chat_state_handle
                .get_sampling_config()
                .await
                .expect("sampling config");
            config.model = "grok-4.5".into();
            actor
                .chat_state_handle
                .update_sampling_config(config.clone());
            assert_eq!(prepared.model_id.as_deref(), Some("grok-4.6"));

            actor
                .execute_tool_calls(
                    vec![search_call("grep-1", file.to_str().unwrap())],
                    Some("grok-4.6".into()),
                )
                .await
                .expect("execute");
            let direct = toolset
                .call(
                    "search_code",
                    serde_json::json!({"pattern": "needle-keep", "path": file.to_str().unwrap()}),
                    "direct",
                    None,
                )
                .await
                .expect("direct grep");
            let stored = tool_result_text(&actor, "grep-1").await;
            assert_eq!(stored, direct.prompt_text);
            let request = actor
                .chat_state_handle
                .build_request(Vec::new(), None, "conv".into(), "req".into())
                .await
                .expect("later request");
            assert_eq!(request.model.as_deref(), Some("grok-4.5"));
            let later = request
                .items
                .iter()
                .find_map(|item| match item {
                    xai_grok_sampling_types::ConversationItem::ToolResult(result)
                        if result.tool_call_id == "grep-1" =>
                    {
                        Some(result.content.to_string())
                    }
                    _ => None,
                })
                .expect("tool result in later request");
            assert_eq!(later, direct.prompt_text);
            let _ = std::fs::remove_dir_all(dir);
        })
        .await;
}

const MODEL: &str = "grok-tool-telemetry";

fn tool_call(
    id: &str,
    name: &str,
    args: serde_json::Value,
) -> crate::sampling::types::ToolCallResponse {
    crate::sampling::types::ToolCallResponse {
        id: id.to_owned(),
        kind: "function".to_owned(),
        function: crate::sampling::types::ToolCallFunction::new(name, args.to_string()),
    }
}

#[derive(Clone)]
struct CapturedSpan {
    fields: HashMap<String, String>,
}

struct CaptureLayer {
    spans: Arc<parking_lot::Mutex<Vec<CapturedSpan>>>,
}

fn capture_spans(
    spans: &Arc<parking_lot::Mutex<Vec<CapturedSpan>>>,
) -> tracing::subscriber::DefaultGuard {
    // While this scoped subscriber is the only one registered, tracing-core caches a callsite's
    // interest from the thread that hits it first: another test's thread with no default caches
    // `never` for `tool.execution`. A second, global dispatcher stops that and enables nothing.
    let _ = tracing::subscriber::set_global_default(tracing::subscriber::NoSubscriber::default());
    tracing::subscriber::set_default(tracing_subscriber::registry().with(CaptureLayer {
        spans: Arc::clone(spans),
    }))
}

struct FieldVisitor<'a>(&'a mut HashMap<String, String>);

impl tracing::field::Visit for FieldVisitor<'_> {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.0.insert(field.name().to_owned(), format!("{value:?}"));
    }

    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        self.0.insert(field.name().to_owned(), value.to_owned());
    }

    fn record_i64(&mut self, field: &tracing::field::Field, value: i64) {
        self.0.insert(field.name().to_owned(), value.to_string());
    }

    fn record_bool(&mut self, field: &tracing::field::Field, value: bool) {
        self.0.insert(field.name().to_owned(), value.to_string());
    }
}

impl<S> Layer<S> for CaptureLayer
where
    S: Subscriber + for<'lookup> LookupSpan<'lookup>,
{
    fn on_new_span(
        &self,
        attrs: &tracing::span::Attributes<'_>,
        id: &tracing::span::Id,
        ctx: Context<'_, S>,
    ) {
        let mut fields = HashMap::new();
        attrs.record(&mut FieldVisitor(&mut fields));
        if let Some(span) = ctx.span(id) {
            span.extensions_mut().insert(fields);
        }
    }

    fn on_record(
        &self,
        id: &tracing::span::Id,
        values: &tracing::span::Record<'_>,
        ctx: Context<'_, S>,
    ) {
        let Some(span) = ctx.span(id) else {
            return;
        };
        let mut extensions = span.extensions_mut();
        let Some(fields) = extensions.get_mut::<HashMap<String, String>>() else {
            return;
        };
        values.record(&mut FieldVisitor(fields));
    }

    fn on_close(&self, id: tracing::span::Id, ctx: Context<'_, S>) {
        let Some(span) = ctx.span(&id) else {
            return;
        };
        if span.name() != "tool.execution" {
            return;
        }
        let fields = span
            .extensions()
            .get::<HashMap<String, String>>()
            .cloned()
            .unwrap_or_default();
        self.spans.lock().push(CapturedSpan { fields });
    }
}

fn field<'a>(span: &'a CapturedSpan, key: &str) -> Option<&'a str> {
    span.fields.get(key).map(|value| value.trim_matches('"'))
}

fn span_for<'a>(spans: &'a [CapturedSpan], call_id: &str) -> &'a CapturedSpan {
    spans
        .iter()
        .find(|span| field(span, "tool_call_id") == Some(call_id))
        .unwrap_or_else(|| panic!("no tool.execution for {call_id}"))
}

fn assert_grep(
    spans: &[CapturedSpan],
    call_id: &str,
    status: &str,
    reason: Option<&str>,
    outcome: &str,
) {
    let span = span_for(spans, call_id);
    assert!(
        field(span, "invocation_id").is_some(),
        "{call_id} invocation"
    );
    assert_eq!(field(span, "model_id"), Some(MODEL), "{call_id}");
    assert_eq!(field(span, "tool_name"), Some("search_code"), "{call_id}");
    assert_eq!(field(span, "tool_id"), Some("GrokBuild:grep"), "{call_id}");
    assert_eq!(field(span, "tool_version"), Some("current"), "{call_id}");
    assert_eq!(field(span, "source_status"), Some(status), "{call_id}");
    assert_eq!(field(span, "source_reason"), reason, "{call_id}");
    assert_eq!(field(span, "outcome"), Some(outcome), "{call_id}");
    assert!(field(span, "read_file_role").is_none(), "{call_id}");
    assert_eq!(
        field(span, "success"),
        Some(if outcome == "error" { "false" } else { "true" }),
        "{call_id}"
    );
    assert!(field(span, "session_id").is_some(), "{call_id}");
    assert!(!span.fields.contains_key("path_scope"), "{call_id}");
    assert!(
        !format!("{:?}", span.fields).contains("secret-project"),
        "{call_id}"
    );
}

fn assert_tool_span(spans: &[CapturedSpan], call_id: &str, tool_name: &str, tool_id: &str) {
    let span = span_for(spans, call_id);
    assert!(
        field(span, "invocation_id").is_some(),
        "{call_id} invocation"
    );
    assert_eq!(field(span, "tool_name"), Some(tool_name), "{call_id}");
    assert_eq!(field(span, "tool_id"), Some(tool_id), "{call_id}");
    assert_eq!(field(span, "model_id"), Some(MODEL), "{call_id}");
    assert!(!span.fields.contains_key("path_scope"), "{call_id}");
    assert!(
        !format!("{:?}", span.fields).contains("secret-project"),
        "{call_id}"
    );
    assert!(
        !format!("{:?}", span.fields).contains("CANARY_BODY"),
        "{call_id}"
    );
}

#[serial_test::serial(tool_call_telemetry)]
#[tokio::test(flavor = "current_thread")]
async fn execute_tool_calls_records_the_execution_span() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let scratch =
                std::env::temp_dir().join(format!("secret-project-{}", std::process::id()));
            let repo = std::env::temp_dir().join(format!("opt-repo-{}", std::process::id()));
            std::fs::create_dir_all(&scratch).unwrap();
            std::fs::create_dir_all(&repo).unwrap();
            let note = scratch.join("note.txt");
            let out = scratch.join("out.txt");
            std::fs::write(&note, "needle-keep\nalpha\n").unwrap();
            let note_path = note.to_string_lossy().into_owned();
            let out_path = out.to_string_lossy().into_owned();
            let (gateway_tx, _gateway_rx) =
                tokio::sync::mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
            let (persistence_tx, _persistence_rx) =
                tokio::sync::mpsc::unbounded_channel::<PersistenceMsg>();
            let mut actor = create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await;
            *actor.agent.borrow_mut() = test_agent_with_tools(vec![
                ToolConfig::for_tool::<GrepTool>().with_name("search_code"),
                ToolConfig::for_tool::<ReadFileTool>().with_name("read_note"),
                ToolConfig::for_tool::<SearchReplaceTool>(),
                ToolConfig::for_tool::<OpenCodeWriteTool>(),
            ])
            .await;
            let toolset = actor.agent.borrow().tool_bridge().toolset();
            actor
                .workspace_ops
                .bind_local_session(
                    &actor.session_id_string(),
                    actor.tool_context.cwd.as_path().to_path_buf(),
                    actor.tool_context.hunk_tracker_handle.clone(),
                    toolset,
                    None,
                )
                .expect("bind_local_session");
            actor.session_info.cwd = repo.to_string_lossy().into_owned();

            let spans = Arc::new(parking_lot::Mutex::new(Vec::new()));
            let _guard = capture_spans(&spans);

            actor
                .execute_tool_calls(
                    vec![
                        tool_call(
                            "hit",
                            "search_code",
                            serde_json::json!({"pattern": "needle-keep", "path": note_path}),
                        ),
                        tool_call(
                            "empty",
                            "search_code",
                            serde_json::json!({"pattern": "needle-missing", "path": note_path}),
                        ),
                        // Spawn rejects a null argument, so this is exit -1 without the tool timeout.
                        tool_call(
                            "neg",
                            "search_code",
                            serde_json::json!({"pattern": "bad\u{0000}pattern", "path": note_path}),
                        ),
                    ],
                    Some(MODEL.into()),
                )
                .await
                .expect("grep execute");
            actor
                .execute_tool_calls(
                    vec![
                        tool_call(
                            "read-tmp",
                            "read_note",
                            serde_json::json!({"target_file": note_path}),
                        ),
                        tool_call(
                            "edit-tmp",
                            "search_replace",
                            serde_json::json!({
                                "file_path": note_path,
                                "old_string": "alpha",
                                "new_string": "beta",
                            }),
                        ),
                        tool_call(
                            "write-tmp",
                            "write",
                            serde_json::json!({"file_path": out_path, "content": "CANARY_BODY"}),
                        ),
                        tool_call(
                            "read-blank",
                            "read_note",
                            serde_json::json!({"target_file": "   "}),
                        ),
                    ],
                    Some(MODEL.into()),
                )
                .await
                .expect("path execute");

            let captured = spans.lock().clone();
            assert_grep(&captured, "hit", "succeeded", None, "success");
            assert_grep(&captured, "empty", "empty", None, "success");
            assert_grep(
                &captured,
                "neg",
                "failed",
                Some("search.unclassified_exit"),
                "error",
            );
            assert_tool_span(&captured, "read-tmp", "read_note", "GrokBuild:read_file");
            assert_tool_span(
                &captured,
                "edit-tmp",
                "search_replace",
                "GrokBuild:search_replace",
            );
            assert_no_read_profile(&captured, "edit-tmp");
            assert_tool_span(&captured, "write-tmp", "write", "OpenCode:write");
            assert_no_read_profile(&captured, "write-tmp");
            let blank = span_for(&captured, "read-blank");
            assert!(field(blank, "invocation_id").is_some());
            assert_eq!(field(blank, "tool_name"), Some("read_note"));
            assert_eq!(field(blank, "tool_id"), Some("GrokBuild:read_file"));
            assert!(!blank.fields.contains_key("path_scope"));
            assert!(!format!("{:?}", blank.fields).contains("secret-project"));
            let _ = std::fs::remove_dir_all(scratch);
            let _ = std::fs::remove_dir_all(repo);
        })
        .await;
}

fn assert_no_read_profile(spans: &[CapturedSpan], call_id: &str) {
    let span = span_for(spans, call_id);
    assert!(
        field(span, "invocation_id").is_some(),
        "{call_id} invocation"
    );
    assert!(field(span, "read_file_role").is_none(), "{call_id}");
    assert!(field(span, "read_limit_kind").is_none(), "{call_id}");
}

fn assert_read_span_sanitized(spans: &[CapturedSpan], call_id: &str, canary: &str) {
    let span = span_for(spans, call_id);
    assert!(
        field(span, "invocation_id").is_some(),
        "{call_id} invocation"
    );
    let rendered = format!("{:?}", span.fields);
    assert!(!rendered.contains(canary), "{call_id} {rendered}");
}

#[serial_test::serial(tool_call_telemetry)]
#[tokio::test(flavor = "current_thread")]
async fn read_profile_records_on_the_execution_span() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let root = std::env::temp_dir().join(format!("secret-read-dir-{}", std::process::id()));
            std::fs::create_dir_all(&root).unwrap();
            let note = root.join("note.txt");
            let huge = root.join("huge.txt");
            let window = root.join("window.txt");
            let missing = root.join("SKILL.md");
            std::fs::write(&note, "hi\n").unwrap();
            let over = "Q".repeat(
                xai_grok_tools::implementations::grok_build::read_file::READ_FILE_MAX_BYTES
                    + xai_token_estimation::BYTES_PER_TOKEN as usize,
            );
            std::fs::write(&huge, over).unwrap();
            std::fs::write(&window, "line-1-xxxxxxxx\nline-2-xxxxxxxx\nline-3-xxxxxxxx\nline-4-xxxxxxxx\nline-5-xxxxxxxx\nline-6-xxxxxxxx\n").unwrap();
            let (gateway_tx, _gateway_rx) =
                tokio::sync::mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
            let (persistence_tx, _persistence_rx) =
                tokio::sync::mpsc::unbounded_channel::<PersistenceMsg>();
            let actor = create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await;
            *actor.agent.borrow_mut() = test_agent_with_tools(vec![
                ToolConfig::for_tool::<ReadFileTool>().with_name("read_note"),
                ToolConfig::for_tool::<SearchReplaceTool>(),
            ])
            .await;
            let toolset = actor.agent.borrow().tool_bridge().toolset();
            actor
                .workspace_ops
                .bind_local_session(
                    &actor.session_id_string(),
                    actor.tool_context.cwd.as_path().to_path_buf(),
                    actor.tool_context.hunk_tracker_handle.clone(),
                    toolset.clone(),
                    None,
                )
                .expect("bind_local_session");
            let spans = Arc::new(parking_lot::Mutex::new(Vec::new()));
            let _guard = capture_spans(&spans);
            let note_path = note.to_string_lossy().into_owned();
            let missing_path = missing.to_string_lossy().into_owned();
            let huge_path = huge.to_string_lossy().into_owned();
            actor
                .execute_tool_calls(
                    vec![
                        tool_call(
                            "read-ok",
                            "read_note",
                            serde_json::json!({"target_file": note_path}),
                        ),
                        tool_call(
                            "read-missing",
                            "read_note",
                            serde_json::json!({"target_file": missing_path}),
                        ),
                        tool_call(
                            "read-cap",
                            "read_note",
                            serde_json::json!({"target_file": huge_path}),
                        ),
                        tool_call(
                            "edit-other",
                            "search_replace",
                            serde_json::json!({
                                "file_path": note_path,
                                "old_string": "hi",
                                "new_string": "yo",
                            }),
                        ),
                    ],
                    Some(MODEL.into()),
                )
                .await
                .expect("read execute");
            {
                let mut resources = toolset.resources.lock().await;
                resources.insert(xai_grok_tools::types::resources::Params(
                    xai_grok_tools::implementations::grok_build::read_file::ReadFileParams {
                        max_output_bytes: Some(15),
                        ..Default::default()
                    },
                ));
                resources.insert(xai_grok_tools::types::resources::TruncationCfg(
                    xai_grok_tools::types::context::TruncationConfig {
                        max_lines_read: Some(2),
                        ..Default::default()
                    },
                ));
            }
            let window_path = window.to_string_lossy().into_owned();
            actor
                .execute_tool_calls(
                    vec![tool_call(
                        "read-both",
                        "read_note",
                        serde_json::json!({"target_file": window_path}),
                    )],
                    Some(MODEL.into()),
                )
                .await
                .expect("capped read");
            let captured = spans.lock().clone();
            let canary = "secret-read-dir";
            assert_read_span_sanitized(&captured, "read-ok", canary);
            assert_read_span_sanitized(&captured, "read-missing", canary);
            assert_read_span_sanitized(&captured, "read-cap", canary);
            assert_read_span_sanitized(&captured, "read-both", canary);
            assert_no_read_profile(&captured, "edit-other");

            let ok = span_for(&captured, "read-ok");
            assert_eq!(field(ok, "tool_id"), Some("GrokBuild:read_file"));
            assert_eq!(field(ok, "tool_name"), Some("read_note"));
            assert_eq!(field(ok, "read_file_role"), Some("ordinary"));
            assert_eq!(field(ok, "source_status"), Some("succeeded"));
            assert_eq!(field(ok, "read_limit_kind"), Some("none"));
            assert_eq!(field(ok, "read_lines_disposition"), Some("within_limit"));
            assert_eq!(field(ok, "read_tokens_disposition"), Some("within_limit"));

            let missing_span = span_for(&captured, "read-missing");
            assert_eq!(field(missing_span, "tool_id"), Some("GrokBuild:read_file"));
            assert_eq!(field(missing_span, "read_file_role"), Some("skill_entry"));
            assert_eq!(
                field(missing_span, "read_skill_match"),
                Some("unregistered")
            );
            assert_eq!(field(missing_span, "source_status"), Some("failed"));
            assert_eq!(
                field(missing_span, "source_reason"),
                Some("read.not_found")
            );
            assert_eq!(
                field(missing_span, "read_tokens_disposition"),
                Some("unobserved")
            );
            assert_ne!(field(missing_span, "read_limit_kind"), Some("tokens"));
            assert!(field(missing_span, "read_tokens_observed").is_none());

            let capped = span_for(&captured, "read-cap");
            assert_eq!(field(capped, "read_limit_kind"), Some("tokens"));
            assert_eq!(field(capped, "read_tokens_disposition"), Some("rejected"));
            assert_eq!(field(capped, "read_tokens_limit"), Some("25000"));
            assert!(field(capped, "read_tokens_observed").is_none());
            assert_eq!(field(capped, "source_status"), Some("failed"));
            assert_eq!(field(capped, "source_reason"), Some("read.token_limit"));
            assert_eq!(field(capped, "outcome"), Some("error"));

            let both = span_for(&captured, "read-both");
            assert_eq!(field(both, "read_limit_kind"), Some("multiple"));
            assert_eq!(field(both, "read_lines_disposition"), Some("truncated"));
            assert_eq!(field(both, "read_bytes_disposition"), Some("truncated"));
            assert_eq!(field(both, "tool_id"), Some("GrokBuild:read_file"));
            let _ = std::fs::remove_dir_all(root);
        })
        .await;
}
