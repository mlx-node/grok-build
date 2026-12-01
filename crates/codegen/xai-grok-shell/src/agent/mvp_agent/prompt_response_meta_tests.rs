use super::{PromptResponseMetaArgs, build_prompt_response_meta};
use xai_grok_sampling_types::TokenUsage;

/// Baseline args with no usage, cancellation, or structured output.
fn args<'a>(
    session_id: &'a str,
    prompt_id: &'a str,
    total_tokens: u64,
    model_id: &'a str,
) -> PromptResponseMetaArgs<'a> {
    PromptResponseMetaArgs {
        session_id,
        tool_overrides: None,
        prompt_id,
        total_tokens,
        model_id,
        last_turn_usage: None,
        prompt_usage: None,
        cancellation_category: None,
        cancellation_context: None,
        cancel_trigger: None,
        structured_output: None,
        completion_kind: None,
    }
}

#[test]
fn includes_baseline_keys_without_usage() {
    let meta = build_prompt_response_meta(args("sess-1", "prompt-1", 42_000, "grok-4.5"));
    assert_eq!(
        meta.get("sessionId").and_then(|v| v.as_str()),
        Some("sess-1")
    );
    assert_eq!(
        meta.get("requestId").and_then(|v| v.as_str()),
        Some("prompt-1")
    );
    assert_eq!(
        meta.get("promptId").and_then(|v| v.as_str()),
        Some("prompt-1")
    );
    assert_eq!(
        meta.get("totalTokens").and_then(|v| v.as_u64()),
        Some(42_000)
    );
    assert_eq!(
        meta.get("modelId").and_then(|v| v.as_str()),
        Some("grok-4.5")
    );
    // No per-turn keys when usage is absent.
    assert!(meta.get("inputTokens").is_none());
    assert!(meta.get("outputTokens").is_none());
    assert!(meta.get("cachedReadTokens").is_none());
}

#[test]
fn enriches_meta_with_camelcase_token_keys() {
    let usage = TokenUsage {
        prompt_tokens: 1500,
        completion_tokens: 200,
        total_tokens: 1700,
        reasoning_tokens: 75,
        cached_prompt_tokens: 1000,
        cache_creation_prompt_tokens: 0,
    };
    let meta = build_prompt_response_meta(PromptResponseMetaArgs {
        last_turn_usage: Some(&usage),
        ..args("sess-1", "prompt-1", 1_700, "grok-4.5")
    });
    // Bot's _META_TOKEN_KEY_MAP expects exactly these camelCase keys.
    assert_eq!(meta.get("inputTokens").and_then(|v| v.as_u64()), Some(1500));
    assert_eq!(meta.get("outputTokens").and_then(|v| v.as_u64()), Some(200));
    assert_eq!(
        meta.get("cachedReadTokens").and_then(|v| v.as_u64()),
        Some(1000)
    );
    // Reasoning tokens are carried through so diagnostics can read them
    assert_eq!(
        meta.get("reasoningTokens").and_then(|v| v.as_u64()),
        Some(75)
    );
}

#[test]
fn preserves_zero_token_values() {
    // Responses API hits with no cache return a cached_prompt_tokens of 0
    // The key is still emitted as 0 so the bot can tell "no cache hit" from "no usage data"
    // The bot's _merge_meta_usage requires the key to be present and integer-typed
    let usage = TokenUsage {
        prompt_tokens: 100,
        completion_tokens: 10,
        total_tokens: 110,
        reasoning_tokens: 0,
        cached_prompt_tokens: 0,
        cache_creation_prompt_tokens: 0,
    };
    let meta = build_prompt_response_meta(PromptResponseMetaArgs {
        last_turn_usage: Some(&usage),
        ..args("s", "p", 110, "m")
    });
    assert_eq!(
        meta.get("cachedReadTokens").and_then(|v| v.as_u64()),
        Some(0)
    );
    assert_eq!(
        meta.get("reasoningTokens").and_then(|v| v.as_u64()),
        Some(0)
    );
}

#[test]
fn usage_object_lands_on_meta() {
    let mut ledger = xai_chat_state::UsageLedger::default();
    ledger.record_main_loop_call(
        "m",
        &TokenUsage {
            prompt_tokens: 100,
            completion_tokens: 10,
            total_tokens: 999_999,
            reasoning_tokens: 0,
            cached_prompt_tokens: 0,
            cache_creation_prompt_tokens: 0,
        },
        None,
        None,
    );
    let meta = build_prompt_response_meta(PromptResponseMetaArgs {
        prompt_usage: Some(crate::extensions::notification::PromptUsage::from(&ledger)),
        ..args("s", "p", 110, "m")
    });
    assert_eq!(
        meta.get("usage")
            .and_then(|u| u.get("totalTokens"))
            .and_then(|v| v.as_u64()),
        Some(110)
    );
    assert_eq!(
        meta.get("usage")
            .and_then(|u| u.get("modelUsage"))
            .and_then(|m| m.get("m"))
            .and_then(|m| m.get("inputTokens"))
            .and_then(|v| v.as_u64()),
        Some(100)
    );
    assert!(
        build_prompt_response_meta(args("s", "p", 0, "m"))
            .get("usage")
            .is_none()
    );
}

#[test]
fn cancel_trigger_lands_as_camelcase_meta_key() {
    // When send-now cancels a turn, the PromptResponse `_meta` carries `cancelTrigger: "send_now"`
    let meta = build_prompt_response_meta(PromptResponseMetaArgs {
        cancel_trigger: Some("send_now".to_string()),
        ..args("s", "p", 0, "m")
    });
    assert_eq!(
        meta.get("cancelTrigger").and_then(|v| v.as_str()),
        Some("send_now")
    );

    // When nothing was cancelled, the key must not appear
    let none = build_prompt_response_meta(args("s", "p", 0, "m"));
    assert!(none.get("cancelTrigger").is_none());
}

#[test]
fn tool_overrides_land_as_camelcase_meta_key() {
    let overrides = xai_grok_sampling_types::ToolOverrides {
        x_search: Some(xai_grok_sampling_types::XSearchOptions {
            date_bound: Some(
                xai_grok_sampling_types::SearchDateBound::new(None, Some("2024-03-15".to_string()))
                    .unwrap(),
            ),
        }),
        web_search: None,
    };
    let meta = build_prompt_response_meta(PromptResponseMetaArgs {
        tool_overrides: Some(overrides),
        ..args("s", "p", 0, "m")
    });
    assert_eq!(
        meta.get("toolOverrides")
            .and_then(|t| t.get("xSearch"))
            .and_then(|x| x.get("dateBound"))
            .and_then(|d| d.get("toDate"))
            .and_then(|v| v.as_str()),
        Some("2024-03-15")
    );
    assert!(
        meta.get("toolOverrides")
            .and_then(|t| t.get("webSearch"))
            .is_none()
    );

    let none = build_prompt_response_meta(args("s", "p", 0, "m"));
    assert!(none.get("toolOverrides").is_none());
}

#[test]
fn structured_output_maps_to_camelcase_meta_keys() {
    // Success carries the validated value under `structuredOutput`; no error key.
    let ok = build_prompt_response_meta(PromptResponseMetaArgs {
        structured_output: Some(Ok(serde_json::json!({"name": "ada"}))),
        ..args("s", "p", 0, "m")
    });
    assert_eq!(
        ok.get("structuredOutput")
            .and_then(|s| s.get("name"))
            .and_then(|v| v.as_str()),
        Some("ada")
    );
    assert!(ok.get("structuredOutputError").is_none());

    // Failure carries the message under `structuredOutputError`; no value key.
    let err = build_prompt_response_meta(PromptResponseMetaArgs {
        structured_output: Some(Err("output does not match the required schema".to_string())),
        ..args("s", "p", 0, "m")
    });
    assert_eq!(
        err.get("structuredOutputError").and_then(|v| v.as_str()),
        Some("output does not match the required schema")
    );
    assert!(err.get("structuredOutput").is_none());

    // When no schema was requested, neither key is present
    let none = build_prompt_response_meta(args("s", "p", 0, "m"));
    assert!(none.get("structuredOutput").is_none());
    assert!(none.get("structuredOutputError").is_none());
}

#[test]
fn removed_from_queue_stamps_completion_kind() {
    let none = build_prompt_response_meta(args("s", "p", 0, "m"));
    assert!(none.get("completionKind").is_none());
    let meta = build_prompt_response_meta(PromptResponseMetaArgs {
        completion_kind: Some(crate::session::commands::REMOVED_FROM_QUEUE_KIND.to_string()),
        ..args("s", "p", 0, "m")
    });
    assert_eq!(
        meta.get("completionKind").and_then(|v| v.as_str()),
        Some("removedFromQueue")
    );
}

fn tokens_line(meta_key: &str, total: Option<u64>) -> String {
    let meta = match total {
        Some(n) => format!(r#","{meta_key}":{{"totalTokens":{n}}}"#),
        None => String::new(),
    };
    format!(
        r#"{{"timestamp":1,"method":"_x.ai/session/update","params":{{"sessionId":"s","update":{{"sessionUpdate":"agent_message_chunk","content":{{"type":"text","text":"hi"}}}}{meta}}}}}"#
    )
}

fn initial_tokens(lines: &[String]) -> u64 {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("updates.jsonl");
    std::fs::write(&path, lines.join("\n") + "\n").unwrap();
    super::MvpAgent::extract_initial_tokens_from_updates(&Some(path))
}

#[test]
fn no_replay_restart_reads_params_underscore_meta_total_tokens() {
    assert_eq!(
        initial_tokens(&[tokens_line("_meta", Some(1200)), tokens_line("_meta", Some(5432))]),
        5432
    );
}

#[test]
fn no_replay_restart_falls_back_to_previous_line_with_count() {
    assert_eq!(
        initial_tokens(&[tokens_line("_meta", Some(777)), tokens_line("_meta", None)]),
        777
    );
}

#[test]
fn no_replay_restart_ignores_legacy_params_meta_key() {
    assert_eq!(initial_tokens(&[tokens_line("meta", Some(999))]), 0);
}

#[test]
fn no_replay_restart_reads_count_from_tail_of_large_file() {
    let filler = tokens_line("_meta", None);
    let mut lines = vec![tokens_line("_meta", Some(11))];
    while lines.iter().map(|l| l.len() + 1).sum::<usize>() < 70 * 1024 {
        lines.push(filler.clone());
    }
    lines.push(tokens_line("_meta", Some(4242)));
    lines.push(filler);
    assert_eq!(initial_tokens(&lines), 4242);
}

fn rewind_marker_line(target: usize) -> String {
    format!(
        r#"{{"timestamp":2,"method":"_x.ai/session/update","params":{{"sessionId":"s","update":{{"sessionUpdate":"rewind_marker","target_prompt_index":{target},"created_at":"2025-01-01T00:00:00Z"}}}}}}"#
    )
}

#[test]
fn no_replay_restart_after_rewind_ignores_the_abandoned_count() {
    assert_eq!(
        initial_tokens(&[tokens_line("_meta", Some(150_000)), rewind_marker_line(0)]),
        0
    );
}

#[test]
fn no_replay_restart_reads_a_count_written_after_the_rewind() {
    assert_eq!(
        initial_tokens(&[
            tokens_line("_meta", Some(150_000)),
            rewind_marker_line(0),
            tokens_line("_meta", Some(20_000)),
        ]),
        20_000
    );
}

#[test]
fn no_replay_restart_scan_passes_a_user_chunk_naming_rewind_marker() {
    let user_chunk = r#"{"timestamp":3,"method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"user_message_chunk","content":{"type":"text","text":"what is a rewind_marker?"}}}}"#;
    assert_eq!(
        initial_tokens(&[tokens_line("_meta", Some(150_000)), user_chunk.to_owned()]),
        150_000
    );
}

fn compact_completed_line(total: Option<u64>) -> String {
    let meta = total.map_or(String::new(), |n| {
        format!(r#","_meta":{{"eventId":"s-9","totalTokens":{n}}}"#)
    });
    format!(
        r#"{{"timestamp":4,"method":"_x.ai/session/update","params":{{"sessionId":"s","update":{{"sessionUpdate":"auto_compact_completed","tokens_before":150000,"tokens_after":12000}}{meta}}}}}"#
    )
}

fn uncounted_turn_completed_line() -> String {
    r#"{"timestamp":5,"method":"_x.ai/session/update","params":{"sessionId":"s","update":{"sessionUpdate":"turn_completed","prompt_id":"p-compact","stop_reason":"end_turn"}}}"#.to_owned()
}

#[test]
fn no_replay_restart_after_compaction_seeds_the_compacted_count() {
    assert_eq!(
        initial_tokens(&[
            tokens_line("_meta", Some(150_000)),
            compact_completed_line(Some(12_000)),
            uncounted_turn_completed_line(),
        ]),
        12_000
    );
}

#[test]
fn no_replay_restart_reads_a_count_written_after_the_compaction() {
    assert_eq!(
        initial_tokens(&[
            tokens_line("_meta", Some(150_000)),
            compact_completed_line(Some(12_000)),
            uncounted_turn_completed_line(),
            tokens_line("_meta", Some(13_500)),
        ]),
        13_500
    );
}
