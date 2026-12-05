//! Anthropic Messages API (`/v1/messages`) wire types.

use serde::{Deserialize, Serialize};

// ============================================================================
// Request Types
// ============================================================================

/// POST /v1/messages request body
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MessagesRequest {
    pub model: String,
    pub messages: Vec<Message>,
    pub max_tokens: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system: Option<SystemParam>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<ToolParam>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_choice: Option<ToolChoiceParam>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top_k: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_sequences: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking: Option<ThinkingConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_config: Option<OutputConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Metadata>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extra_body: Option<ExtraBody>,
}

/// mlx-node fork: the local MLX server reads the level from `extra_body.reasoning_effort` and never from `output_config.effort`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtraBody {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OutputConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format: Option<OutputFormat>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum OutputFormat {
    JsonSchema { schema: serde_json::Value },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    pub role: MessageRole,
    pub content: MessageContent,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MessageRole {
    User,
    Assistant,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum MessageContent {
    Text(String),
    Blocks(Vec<ContentBlock>),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SystemParam {
    Text(String),
    Blocks(Vec<TextBlock>),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TextBlock {
    #[serde(rename = "type")]
    pub r#type: String, // always "text"
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_control: Option<CacheControl>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CacheControl {
    #[serde(rename = "type")]
    pub r#type: String, // "ephemeral"
}

impl CacheControl {
    pub fn ephemeral() -> Self {
        Self {
            r#type: "ephemeral".to_owned(),
        }
    }
}

/// Content blocks used in both requests and responses
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentBlock {
    Text {
        text: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        cache_control: Option<CacheControl>,
    },
    Image {
        source: ImageSource,
        #[serde(skip_serializing_if = "Option::is_none")]
        cache_control: Option<CacheControl>,
    },
    ToolUse {
        id: String,
        name: String,
        input: serde_json::Value,
        #[serde(skip_serializing_if = "Option::is_none")]
        cache_control: Option<CacheControl>,
    },
    ToolResult {
        tool_use_id: String,
        content: ToolResultContent,
        #[serde(skip_serializing_if = "Option::is_none")]
        cache_control: Option<CacheControl>,
    },
    Thinking {
        thinking: String,
        // mlx-node fork: optional on parse — local MLX servers have no
        // encrypted-reasoning service and may emit thinking blocks without
        // one; serialization keeps writing whatever we parsed (or "").
        #[serde(default)]
        signature: String,
    },
    /// Encrypted reasoning the model chose to redact: an opaque `data` blob, never plaintext.
    /// Parsed so a stream carrying one deserializes instead of failing the whole event parse; request-building and the sampler never construct one.
    RedactedThinking { data: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ImageSource {
    Base64 { media_type: String, data: String },
    Url { url: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ToolResultContent {
    Text(String),
    Blocks(Vec<ContentBlock>),
}

/// Tool definition (Anthropic Messages API format)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolParam {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub input_schema: serde_json::Value,
}

/// Tool choice (Anthropic Messages API format)
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToolChoiceParam {
    Auto,
    Any,
    Tool { name: String },
}

/// Three modes per the Anthropic Messages API: Adaptive: 4.6+ models, API decides budget; Enabled: 4.0-4.5 models,
/// explicit budget_tokens; Disabled: pre-thinking models or thinking_budget=0.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThinkingDisplay {
    Omitted,
    Summarized,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ThinkingConfig {
    Enabled {
        budget_tokens: u32,
    },
    Adaptive {
        // Newer thinking-capable models omit thinking content unless display = "summarized".
        // Older models ignore this field; skipping `None` keeps the old wire shape
        #[serde(skip_serializing_if = "Option::is_none")]
        display: Option<ThinkingDisplay>,
    },
    Disabled,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Metadata {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
}

// ============================================================================
// Response Types
// ============================================================================

/// Non-streaming response from POST /v1/messages
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MessagesResponse {
    pub id: String,
    #[serde(rename = "type")]
    pub r#type: String, // "message"
    pub role: String, // "assistant"
    pub content: Vec<ContentBlock>,
    pub model: String,
    pub stop_reason: Option<StopReason>,
    pub usage: MessagesUsage,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    EndTurn,
    MaxTokens,
    ToolUse,
    StopSequence,
    Refusal,
    PauseTurn,
    ModelContextWindowExceeded,
    /// Catch-all so a new server-side stop reason never fails the terminal `message_delta` parse and discards an already-streamed response.
    /// Preserves the wire string for logging and faithful re-serialization.
    /// Must stay the LAST variant: serde tries the tagged variants above first.
    #[serde(untagged)]
    Unknown(String),
}

impl StopReason {
    /// The verbatim wire string, derived from the serde `snake_case` renames so it cannot drift from the wire contract.
    /// `Unknown` yields its inner string unchanged.
    pub fn wire_str(&self) -> String {
        match serde_json::to_value(self) {
            Ok(serde_json::Value::String(s)) => s,
            other => {
                debug_assert!(
                    false,
                    "StopReason must serialize to a string, got {other:?}"
                );
                "end_turn".to_string()
            }
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MessagesUsage {
    pub input_tokens: u32,
    pub output_tokens: u32,
    #[serde(default)]
    pub cache_creation_input_tokens: u32,
    #[serde(default)]
    pub cache_read_input_tokens: u32,
}

// ============================================================================
// Streaming Event Types
// ============================================================================

/// Top-level streaming event (SSE `type` field determines variant)
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MessageStreamEvent {
    MessageStart {
        message: MessagesResponse,
    },
    MessageDelta {
        delta: MessageDeltaBody,
        usage: MessageDeltaUsage,
    },
    MessageStop,
    ContentBlockStart {
        index: u32,
        content_block: ContentBlock,
    },
    ContentBlockDelta {
        index: u32,
        delta: StreamDelta,
    },
    ContentBlockStop {
        index: u32,
    },
    // mlx-node fork: the local MLX server rides live progress on the keepalive ping.
    Ping {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mlx_progress: Option<crate::StreamProgress>,
    },
    Error {
        error: StreamError,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MessageDeltaBody {
    pub stop_reason: Option<StopReason>,
    /// The stop sequence that was matched, present only when `stop_reason == "stop_sequence"`; `None` otherwise.
    /// Consumers echo it on the Messages API `message.stop_sequence`.
    /// Optional so its absence never fails the terminal parse.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_sequence: Option<String>,
    /// Provider detail for the stop; on `refusal`, `explanation` carries the
    /// reason the request was blocked (e.g. an Anthropic ToS auto-refusal).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_details: Option<StopDetails>,
}

/// Detail for a terminal `message_delta`, e.g. `{"type":"refusal","category":"frontier_llm","explanation":"..."}`.
/// All fields optional so an unknown shape never fails the terminal parse.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StopDetails {
    #[serde(rename = "type", default)]
    pub r#type: Option<String>,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub explanation: Option<String>,
}

/// mlx-node fork: lenient deserializers for optional measured-prefill extension
/// fields on `MessageDeltaUsage` so a malformed extension value never fails
/// deserialization of the terminal `message_delta` SSE event.
fn deserialize_lenient_opt_f64<'de, D>(deserializer: D) -> Result<Option<f64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(serde_json::Value::deserialize(deserializer)?.as_f64())
}

fn deserialize_lenient_opt_u32<'de, D>(deserializer: D) -> Result<Option<u32>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(serde_json::Value::deserialize(deserializer)?
        .as_u64()
        .and_then(|v| u32::try_from(v).ok()))
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MessageDeltaUsage {
    pub output_tokens: u32,
    #[serde(default)]
    pub input_tokens: Option<u32>,
    #[serde(default)]
    pub cache_read_input_tokens: Option<u32>,
    #[serde(default)]
    pub cache_creation_input_tokens: Option<u32>,
    // mlx-node fork: the local MLX server's `message_delta.usage` carries
    // per-response perf counters; optional so other backends parse unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_to_first_token_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefill_tokens_per_second: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decode_tokens_per_second: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefill_input_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_prefix_tokens: Option<u32>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_lenient_opt_f64"
    )]
    pub prefill_ms: Option<f64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_lenient_opt_u32"
    )]
    pub prefill_tokens: Option<u32>,
}

/// Content delta within a content_block_delta event
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StreamDelta {
    TextDelta { text: String },
    InputJsonDelta { partial_json: String },
    ThinkingDelta { thinking: String },
    SignatureDelta { signature: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamError {
    #[serde(rename = "type")]
    pub r#type: String,
    pub message: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_reason_deserializes_all_known_values_and_catches_unknown() {
        let parse = |raw: &str| -> StopReason {
            serde_json::from_str(&format!("\"{raw}\""))
                .unwrap_or_else(|e| panic!("stop_reason {raw:?} must parse: {e}"))
        };
        assert!(matches!(parse("end_turn"), StopReason::EndTurn));
        assert!(matches!(parse("max_tokens"), StopReason::MaxTokens));
        assert!(matches!(parse("tool_use"), StopReason::ToolUse));
        assert!(matches!(parse("stop_sequence"), StopReason::StopSequence));
        assert!(matches!(parse("refusal"), StopReason::Refusal));
        assert!(matches!(parse("pause_turn"), StopReason::PauseTurn));
        assert!(matches!(
            parse("model_context_window_exceeded"),
            StopReason::ModelContextWindowExceeded
        ));
        match parse("some_future_stop_reason") {
            StopReason::Unknown(s) => assert_eq!(s, "some_future_stop_reason"),
            other => panic!("unknown value must preserve the wire string, got {other:?}"),
        }

        // wire_str is the inverse: known variants round-trip through the serde renames, Unknown yields its inner string unchanged
        assert_eq!(StopReason::MaxTokens.wire_str(), "max_tokens");
        assert_eq!(
            StopReason::ModelContextWindowExceeded.wire_str(),
            "model_context_window_exceeded"
        );
        assert_eq!(
            StopReason::Unknown("some_future_stop_reason".to_string()).wire_str(),
            "some_future_stop_reason"
        );
        assert_eq!(
            serde_json::to_string(&StopReason::Unknown("some_future_stop_reason".into())).unwrap(),
            "\"some_future_stop_reason\"",
            "catch-all must re-serialize the wire string faithfully"
        );
        // The catch-all must also work through the Option<StopReason> field it is parsed from in production
        let delta: MessageDeltaBody =
            serde_json::from_str(r#"{"stop_reason":"mystery_reason"}"#).unwrap();
        match delta.stop_reason {
            Some(StopReason::Unknown(s)) => assert_eq!(s, "mystery_reason"),
            other => panic!("expected Unknown through Option, got {other:?}"),
        }
    }

    /// The terminal `message_delta` of a refusal-terminated stream must parse.
    /// The fixture is a full event because the internally-tagged `MessageStreamEvent` wrapper is the production parse site.
    #[test]
    fn message_delta_with_refusal_stop_reason_parses() {
        let event: MessageStreamEvent = serde_json::from_str(
            r#"{"type":"message_delta","delta":{"stop_reason":"refusal"},"usage":{"output_tokens":5,"input_tokens":10}}"#,
        )
        .expect("refusal message_delta must deserialize");
        match event {
            MessageStreamEvent::MessageDelta { delta, usage } => {
                assert!(matches!(delta.stop_reason, Some(StopReason::Refusal)));
                assert!(delta.stop_details.is_none(), "no stop_details on the wire");
                assert_eq!(usage.output_tokens, 5);
            }
            other => panic!("expected MessageDelta, got {other:?}"),
        }
    }

    /// A refusal `message_delta` carrying `stop_details` (as emitted by
    /// Anthropic ToS auto-refusals) must parse and preserve the explanation,
    /// and unknown keys inside `stop_details` must not fail the parse.
    #[test]
    fn message_delta_with_refusal_stop_details_parses() {
        let event: MessageStreamEvent = serde_json::from_str(
            r#"{"type":"message_delta","delta":{"stop_reason":"refusal","stop_sequence":null,"stop_details":{"type":"refusal","category":"frontier_llm","explanation":"This request was blocked.","future_key":42}},"usage":{"output_tokens":0}}"#,
        )
        .expect("refusal message_delta with stop_details must deserialize");
        match event {
            MessageStreamEvent::MessageDelta { delta, .. } => {
                assert!(matches!(delta.stop_reason, Some(StopReason::Refusal)));
                let details = delta.stop_details.expect("stop_details must be captured");
                assert_eq!(details.r#type.as_deref(), Some("refusal"));
                assert_eq!(details.category.as_deref(), Some("frontier_llm"));
                assert_eq!(
                    details.explanation.as_deref(),
                    Some("This request was blocked.")
                );
            }
            other => panic!("expected MessageDelta, got {other:?}"),
        }
    }

    /// A `stop_sequence`-terminated `message_delta` must parse and preserve the matched string.
    /// Consumers echo it on the Messages API `message.stop_sequence`.
    #[test]
    fn message_delta_captures_matched_stop_sequence() {
        let event: MessageStreamEvent = serde_json::from_str(
            r#"{"type":"message_delta","delta":{"stop_reason":"stop_sequence","stop_sequence":"END"},"usage":{"output_tokens":7}}"#,
        )
        .expect("stop_sequence message_delta must deserialize");
        match event {
            MessageStreamEvent::MessageDelta { delta, .. } => {
                assert!(matches!(delta.stop_reason, Some(StopReason::StopSequence)));
                assert_eq!(delta.stop_sequence.as_deref(), Some("END"));
            }
            other => panic!("expected MessageDelta, got {other:?}"),
        }

        // Absent `stop_sequence` stays `None` and never fails the parse.
        let event: MessageStreamEvent = serde_json::from_str(
            r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":1}}"#,
        )
        .expect("end_turn message_delta must deserialize");
        match event {
            MessageStreamEvent::MessageDelta { delta, .. } => {
                assert_eq!(delta.stop_sequence, None);
            }
            other => panic!("expected MessageDelta, got {other:?}"),
        }
    }

    /// mlx-node fork: the local MLX server stamps per-response perf counters on `message_delta.usage`.
    /// They must parse; other backends omit them and every field stays `None`.
    #[test]
    fn message_delta_parses_mlx_perf_extension_fields() {
        let event: MessageStreamEvent = serde_json::from_str(
            r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":123,"input_tokens":2300,"cache_read_input_tokens":2100,"cache_creation_input_tokens":0,"time_to_first_token_ms":450.2,"prefill_tokens_per_second":412.5,"decode_tokens_per_second":38.1,"prefill_input_tokens":200,"cached_prefix_tokens":2100,"prefill_ms":410.5,"prefill_tokens":1850}}"#,
        )
        .expect("mlx perf message_delta must deserialize");
        let MessageStreamEvent::MessageDelta { usage, .. } = event else {
            panic!("expected MessageDelta");
        };
        assert_eq!(usage.output_tokens, 123);
        assert_eq!(usage.time_to_first_token_ms, Some(450.2));
        assert_eq!(usage.prefill_tokens_per_second, Some(412.5));
        assert_eq!(usage.decode_tokens_per_second, Some(38.1));
        assert_eq!(usage.prefill_input_tokens, Some(200));
        assert_eq!(usage.cached_prefix_tokens, Some(2100));
        assert_eq!(usage.prefill_ms, Some(410.5));
        assert_eq!(usage.prefill_tokens, Some(1850));

        let event: MessageStreamEvent = serde_json::from_str(
            r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":1}}"#,
        )
        .expect("plain message_delta must deserialize");
        let MessageStreamEvent::MessageDelta { usage, .. } = event else {
            panic!("expected MessageDelta");
        };
        assert_eq!(usage.time_to_first_token_ms, None);
        assert_eq!(usage.cached_prefix_tokens, None);
        assert_eq!(usage.prefill_ms, None);
        assert_eq!(usage.prefill_tokens, None);
    }

    /// mlx-node fork: malformed `prefill_ms` / `prefill_tokens` extension values must never fail
    /// parsing the terminal `message_delta` event; they fall back to `None` while core fields stay intact.
    #[test]
    fn message_delta_ignores_malformed_measured_prefill_extension_fields() {
        let cases = [
            r#"{"prefill_ms":"bad","prefill_tokens":-1}"#,
            r#"{"prefill_ms":"12ms","prefill_tokens":12.5}"#,
            r#"{"prefill_ms":true,"prefill_tokens":999999999999}"#,
            r#"{"prefill_ms":{},"prefill_tokens":{}}"#,
            r#"{"prefill_ms":[1,2],"prefill_tokens":["x"]}"#,
            r#"{"prefill_ms":null,"prefill_tokens":null}"#,
            r#"{"prefill_ms":{"nested":[true,"x"]},"prefill_tokens":false}"#,
        ];
        for ext in cases {
            let ext_inner = ext
                .strip_prefix('{')
                .and_then(|s| s.strip_suffix('}'))
                .unwrap();
            let raw = format!(
                r#"{{"type":"message_delta","delta":{{"stop_reason":"end_turn"}},"usage":{{"output_tokens":42,{ext_inner}}}}}"#
            );
            let event: MessageStreamEvent = serde_json::from_str(&raw)
                .unwrap_or_else(|e| panic!("malformed extension {ext} must not fail parse: {e}"));
            let MessageStreamEvent::MessageDelta { delta, usage } = event else {
                panic!("expected MessageDelta");
            };
            assert!(matches!(delta.stop_reason, Some(StopReason::EndTurn)));
            assert_eq!(usage.output_tokens, 42);
            assert_eq!(usage.prefill_ms, None, "case {ext}");
            assert_eq!(usage.prefill_tokens, None, "case {ext}");
        }

        // Valid numeric boundary values still parse, and required fields stay strictly typed.
        let event: MessageStreamEvent = serde_json::from_str(
            r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":7,"prefill_ms":410,"prefill_tokens":4294967295}}"#,
        )
        .expect("valid integer prefill_ms and u32::MAX prefill_tokens must parse");
        let MessageStreamEvent::MessageDelta { usage, .. } = event else {
            panic!("expected MessageDelta");
        };
        assert_eq!(usage.output_tokens, 7);
        assert_eq!(usage.prefill_ms, Some(410.0));
        assert_eq!(usage.prefill_tokens, Some(u32::MAX));

        assert!(
            serde_json::from_str::<MessageStreamEvent>(
                r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":"bad"}}"#,
            )
            .is_err(),
            "required output_tokens must remain strictly parsed"
        );
    }

    /// mlx-node fork: a plain ping must parse and serialize unchanged.
    #[test]
    fn plain_ping_round_trips_without_progress() {
        let event: MessageStreamEvent =
            serde_json::from_str(r#"{"type":"ping"}"#).expect("plain ping must deserialize");
        assert!(matches!(
            event,
            MessageStreamEvent::Ping { mlx_progress: None }
        ));
        assert_eq!(serde_json::to_string(&event).unwrap(), r#"{"type":"ping"}"#);
    }

    /// mlx-node fork: the MLX server's `mlx_progress` on a ping must parse with the contract field names.
    #[test]
    fn ping_parses_mlx_progress() {
        let event: MessageStreamEvent = serde_json::from_str(
            r#"{"type":"ping","mlx_progress":{"phase":"prefill","elapsed_ms":20000,"prefill_total":20700,"prefill_done":12300,"cached_tokens":4096,"prefill_tokens_per_second":571.2,"generated_tokens":0,"decode_tokens_per_second":49.8}}"#,
        )
        .expect("ping with mlx_progress must deserialize");
        let MessageStreamEvent::Ping {
            mlx_progress: Some(progress),
        } = event
        else {
            panic!("expected Ping with progress, got {event:?}");
        };
        assert_eq!(
            progress,
            crate::StreamProgress {
                phase: Some(crate::StreamProgressPhase::Prefill),
                elapsed_ms: Some(20000),
                prefill_total: Some(20700),
                prefill_done: Some(12300),
                cached_tokens: Some(4096),
                prefill_tokens_per_second: Some(571.2),
                generated_tokens: Some(0),
                decode_tokens_per_second: Some(49.8),
            }
        );

        let event: MessageStreamEvent =
            serde_json::from_str(r#"{"type":"ping","mlx_progress":{"phase":"queued"}}"#).unwrap();
        let MessageStreamEvent::Ping {
            mlx_progress: Some(progress),
        } = event
        else {
            panic!("expected Ping with progress, got {event:?}");
        };
        assert_eq!(progress.phase, Some(crate::StreamProgressPhase::Queued));
        assert_eq!(progress.elapsed_ms, None);
        assert_eq!(progress.prefill_done, None);
        assert_eq!(
            serde_json::to_string(&progress).unwrap(),
            r#"{"phase":"queued"}"#
        );
    }

    /// mlx-node fork: exact `data:` payloads the mlx-node server's `buildProgressPing` writes
    /// (golden in its `__test__/server/anthropic-response-mapper.test.ts`). None may read as a stream error.
    #[test]
    fn ping_parses_mlx_node_server_golden_frames() {
        let cases = [
            (
                r#"{"type":"ping","mlx_progress":{"phase":"prefill","elapsed_ms":20000,"prefill_total":20700,"prefill_done":12300,"cached_tokens":4096,"prefill_tokens_per_second":571.1}}"#,
                crate::StreamProgress {
                    phase: Some(crate::StreamProgressPhase::Prefill),
                    elapsed_ms: Some(20000),
                    prefill_total: Some(20700),
                    prefill_done: Some(12300),
                    cached_tokens: Some(4096),
                    prefill_tokens_per_second: Some(571.1),
                    ..Default::default()
                },
            ),
            (
                r#"{"type":"ping","mlx_progress":{"phase":"decode","elapsed_ms":40000,"prefill_total":20700,"prefill_done":20700,"cached_tokens":4096,"generated_tokens":84,"decode_tokens_per_second":49.8}}"#,
                crate::StreamProgress {
                    phase: Some(crate::StreamProgressPhase::Decode),
                    elapsed_ms: Some(40000),
                    prefill_total: Some(20700),
                    prefill_done: Some(20700),
                    cached_tokens: Some(4096),
                    generated_tokens: Some(84),
                    decode_tokens_per_second: Some(49.8),
                    ..Default::default()
                },
            ),
            (
                r#"{"type":"ping","mlx_progress":{"phase":"queued","elapsed_ms":10000}}"#,
                crate::StreamProgress {
                    phase: Some(crate::StreamProgressPhase::Queued),
                    elapsed_ms: Some(10000),
                    ..Default::default()
                },
            ),
        ];
        for (data, expected) in cases {
            assert!(
                crate::error::try_parse_stream_error(data).is_none(),
                "{data} must not read as a stream error"
            );
            let event: MessageStreamEvent = serde_json::from_str(data).expect(data);
            let MessageStreamEvent::Ping {
                mlx_progress: Some(progress),
            } = event
            else {
                panic!("expected Ping with progress, got {event:?}");
            };
            assert_eq!(progress, expected, "{data}");
        }
    }

    /// mlx-node fork: an unrelated extra field on a ping is ignored, not an error.
    #[test]
    fn ping_ignores_unrelated_extra_field() {
        let event: MessageStreamEvent =
            serde_json::from_str(r#"{"type":"ping","future_key":{"x":1}}"#)
                .expect("ping with unknown field must deserialize");
        assert!(matches!(
            event,
            MessageStreamEvent::Ping { mlx_progress: None }
        ));
    }

    /// mlx-node fork: a phase this build does not know maps to `Unknown`, keeping the rest of the progress.
    #[test]
    fn ping_progress_with_unknown_phase_parses() {
        let event: MessageStreamEvent = serde_json::from_str(
            r#"{"type":"ping","mlx_progress":{"phase":"verifying","generated_tokens":84}}"#,
        )
        .expect("unknown phase must deserialize");
        let MessageStreamEvent::Ping {
            mlx_progress: Some(progress),
        } = event
        else {
            panic!("expected Ping with progress, got {event:?}");
        };
        assert_eq!(progress.phase, Some(crate::StreamProgressPhase::Unknown));
        assert_eq!(progress.generated_tokens, Some(84));
    }

    /// A `redacted_thinking` content block must deserialize into the dedicated variant, preserving the opaque `data`.
    /// Failing the whole `content_block_start` parse would discard an already-streamed response.
    #[test]
    fn redacted_thinking_content_block_parses() {
        let event: MessageStreamEvent = serde_json::from_str(
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"redacted_thinking","data":"EvwBCkgY...opaque"}}"#,
        )
        .expect("redacted_thinking content_block_start must deserialize");
        match event {
            MessageStreamEvent::ContentBlockStart { content_block, .. } => match content_block {
                ContentBlock::RedactedThinking { data } => {
                    assert_eq!(data, "EvwBCkgY...opaque");
                }
                other => panic!("expected RedactedThinking, got {other:?}"),
            },
            other => panic!("expected ContentBlockStart, got {other:?}"),
        }

        // Round-trips to Claude's wire shape.
        let json =
            serde_json::to_value(ContentBlock::RedactedThinking { data: "abc".into() }).unwrap();
        assert_eq!(
            json.get("type"),
            Some(&serde_json::json!("redacted_thinking"))
        );
        assert_eq!(json.get("data"), Some(&serde_json::json!("abc")));
    }

    #[test]
    fn output_format_json_schema_wire_shape() {
        let fmt = OutputFormat::JsonSchema {
            schema: serde_json::json!({"type": "object", "properties": {"x": {"type": "string"}}}),
        };
        let json = serde_json::to_value(&fmt).unwrap();
        assert_eq!(json.get("type"), Some(&serde_json::json!("json_schema")));
        assert_eq!(
            json.get("schema").and_then(|s| s.get("type")),
            Some(&serde_json::json!("object"))
        );
        assert!(json.get("name").is_none());

        let config = OutputConfig {
            effort: None,
            format: Some(fmt),
        };
        let json = serde_json::to_value(&config).unwrap();
        assert!(json.get("effort").is_none(), "effort omitted when None");
        assert_eq!(
            json.get("format").and_then(|f| f.get("type")),
            Some(&serde_json::json!("json_schema"))
        );
    }
}
