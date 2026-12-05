//! These tests live outside `messages.rs` so the implementation reads top-to-bottom.
//! `#[path = "messages_tests.rs"] mod tests;` in messages.rs wires them in.

use super::*;
use futures_util::stream;

fn nth<T>(xs: &[T], i: usize) -> &T {
    let Some(x) = xs.get(i) else {
        panic!("expected item {i}, got {} items", xs.len());
    };
    x
}
use std::pin::pin;
use xai_grok_sampling_types::messages::{
    ContentBlock, MessageDeltaBody, MessageDeltaUsage, MessagesResponse, MessagesUsage,
    StreamDelta, StreamError,
};

fn rid() -> RequestId {
    RequestId::from("msg-test")
}

fn message_start() -> MessageStreamEvent {
    MessageStreamEvent::MessageStart {
        message: MessagesResponse {
            id: "msg_1".into(),
            r#type: "message".into(),
            role: "assistant".into(),
            content: vec![],
            model: "messages-compatible-model".into(),
            stop_reason: None,
            usage: MessagesUsage {
                input_tokens: 10,
                output_tokens: 0,
                cache_creation_input_tokens: 0,
                cache_read_input_tokens: 0,
            },
        },
    }
}

fn text_block_start(index: u32) -> MessageStreamEvent {
    MessageStreamEvent::ContentBlockStart {
        index,
        content_block: ContentBlock::Text {
            text: String::new(),
            cache_control: None,
        },
    }
}

fn text_delta(index: u32, text: &str) -> MessageStreamEvent {
    MessageStreamEvent::ContentBlockDelta {
        index,
        delta: StreamDelta::TextDelta { text: text.into() },
    }
}

fn block_stop(index: u32) -> MessageStreamEvent {
    MessageStreamEvent::ContentBlockStop { index }
}

/// The event sequence for one thinking block: start, one text delta, one signature delta, stop.
fn thinking_block(
    index: u32,
    text: &str,
    sig: &str,
) -> Vec<Result<MessageStreamEvent, SamplingError>> {
    vec![
        Ok(MessageStreamEvent::ContentBlockStart {
            index,
            content_block: ContentBlock::Thinking {
                thinking: String::new(),
                signature: String::new(),
            },
        }),
        Ok(MessageStreamEvent::ContentBlockDelta {
            index,
            delta: StreamDelta::ThinkingDelta {
                thinking: text.into(),
            },
        }),
        Ok(MessageStreamEvent::ContentBlockDelta {
            index,
            delta: StreamDelta::SignatureDelta {
                signature: sig.into(),
            },
        }),
        Ok(block_stop(index)),
    ]
}

fn message_delta_with_stop(stop: messages::StopReason) -> MessageStreamEvent {
    MessageStreamEvent::MessageDelta {
        delta: MessageDeltaBody {
            stop_reason: Some(stop),
            stop_sequence: None,
            stop_details: None,
        },
        usage: MessageDeltaUsage {
            output_tokens: 5,
            input_tokens: Some(10),
            cache_read_input_tokens: None,
            cache_creation_input_tokens: None,
            ..Default::default()
        },
    }
}

/// A refusal `message_delta` carrying a provider `stop_details.explanation`, mirroring the Anthropic Messages API ToS auto-refusal wire shape.
fn message_delta_refusal_with_explanation(explanation: &str) -> MessageStreamEvent {
    MessageStreamEvent::MessageDelta {
        delta: MessageDeltaBody {
            stop_reason: Some(messages::StopReason::Refusal),
            stop_sequence: None,
            stop_details: Some(messages::StopDetails {
                r#type: Some("refusal".to_string()),
                category: Some("frontier_llm".to_string()),
                explanation: Some(explanation.to_string()),
            }),
        },
        usage: MessageDeltaUsage {
            output_tokens: 0,
            input_tokens: Some(10),
            cache_read_input_tokens: None,
            cache_creation_input_tokens: None,
            ..Default::default()
        },
    }
}

async fn collect(s: impl Stream<Item = SamplingEvent>) -> Vec<SamplingEvent> {
    let mut out = Vec::new();
    let mut s = pin!(s);
    while let Some(ev) = s.next().await {
        out.push(ev);
    }
    out
}

/// The tokens the stream emitted on one channel, in order.
fn channel_tokens(evs: &[SamplingEvent], channel: SamplingChannel) -> Vec<&str> {
    evs.iter()
        .filter_map(|e| match e {
            SamplingEvent::ChannelToken {
                channel: c, text, ..
            } if *c == channel => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn empty_stream_yields_started_then_completed() {
    let raw = stream::iter(Vec::<Result<MessageStreamEvent, SamplingError>>::new()).boxed();
    let events = collect(stream_messages(raw, None, rid(), Duration::from_secs(60))).await;
    assert_eq!(events.len(), 2);
    assert!(matches!(
        nth(&events, 0),
        SamplingEvent::StreamStarted { .. }
    ));
    assert!(matches!(nth(&events, 1), SamplingEvent::Completed { .. }));
}

#[tokio::test]
async fn text_block_assembles_into_completed_response() {
    let events: Vec<Result<MessageStreamEvent, SamplingError>> = vec![
        Ok(message_start()),
        Ok(text_block_start(0)),
        Ok(text_delta(0, "Hello, ")),
        Ok(text_delta(0, "world!")),
        Ok(block_stop(0)),
        Ok(message_delta_with_stop(messages::StopReason::EndTurn)),
        Ok(MessageStreamEvent::MessageStop),
    ];
    let raw = stream::iter(events).boxed();
    let evs = collect(stream_messages(raw, None, rid(), Duration::from_secs(60))).await;

    let text_tokens = channel_tokens(&evs, SamplingChannel::Text);
    assert_eq!(text_tokens, vec!["Hello, ", "world!"]);

    match evs.last().unwrap() {
        SamplingEvent::Completed { response, .. } => {
            let a = response.assistant().expect("assistant item present");
            assert_eq!(a.content.as_ref(), "Hello, world!");
            assert_eq!(a.model_id.as_deref(), Some("messages-compatible-model"));
            assert_eq!(response.stop_reason, Some(StopReason::Stop));
            // Provider message id and the verbatim wire stop reason survive onto the response (collapsed `stop_reason` loses the string)
            assert_eq!(response.message_id.as_deref(), Some("msg_1"));
            assert_eq!(response.raw_stop_reason.as_deref(), Some("end_turn"));
            let u = response.usage.as_ref().expect("usage extracted");
            assert_eq!(u.prompt_tokens, 10);
            assert_eq!(u.completion_tokens, 5);
        }
        other => panic!("expected Completed, got {other:?}"),
    }
}

#[tokio::test]
async fn thinking_block_emits_reasoning_channel_and_preserved_in_response() {
    let thinking_start = MessageStreamEvent::ContentBlockStart {
        index: 0,
        content_block: ContentBlock::Thinking {
            thinking: String::new(),
            signature: String::new(),
        },
    };
    let thinking_delta = MessageStreamEvent::ContentBlockDelta {
        index: 0,
        delta: StreamDelta::ThinkingDelta {
            thinking: "let me think...".into(),
        },
    };
    let sig_delta = MessageStreamEvent::ContentBlockDelta {
        index: 0,
        delta: StreamDelta::SignatureDelta {
            signature: "abc123".into(),
        },
    };
    let events: Vec<Result<MessageStreamEvent, SamplingError>> = vec![
        Ok(message_start()),
        Ok(thinking_start),
        Ok(thinking_delta),
        Ok(sig_delta),
        Ok(block_stop(0)),
        Ok(MessageStreamEvent::MessageStop),
    ];
    let raw = stream::iter(events).boxed();
    let evs = collect(stream_messages(raw, None, rid(), Duration::from_secs(60))).await;

    let reasoning_tokens = channel_tokens(&evs, SamplingChannel::Reasoning);
    assert_eq!(reasoning_tokens, vec!["let me think..."]);

    match evs.last().unwrap() {
        SamplingEvent::Completed { response, .. } => {
            let r = response
                .reasoning_items()
                .next()
                .expect("reasoning sibling preserved");
            let Some(part) = r.summary.first() else {
                panic!("expected a summary part");
            };
            let rs::SummaryPart::SummaryText(t) = part;
            assert_eq!(t.text, "let me think...");
            assert_eq!(r.encrypted_content.as_deref(), Some("abc123"));
        }
        other => panic!("expected Completed, got {other:?}"),
    }
}

/// `thinking(sig1) → text → thinking(sig2)` must emit each thinking block's own signature, in order, on its own `ReasoningCompleted`.
/// The event fires at the block's stop, so per-index signatures reach the headless reducer instead of collapsing to one.
#[tokio::test]
async fn multiple_thinking_blocks_emit_per_block_signatures_in_order() {
    let mut events: Vec<Result<MessageStreamEvent, SamplingError>> = vec![Ok(message_start())];
    events.extend(thinking_block(0, "first", "sig-1"));
    events.push(Ok(text_block_start(1)));
    events.push(Ok(text_delta(1, "interlude")));
    events.push(Ok(block_stop(1)));
    events.extend(thinking_block(2, "second", "sig-2"));
    events.push(Ok(MessageStreamEvent::MessageStop));

    let raw = stream::iter(events).boxed();
    let evs = collect(stream_messages(raw, None, rid(), Duration::from_secs(60))).await;

    let sigs: Vec<&str> = evs
        .iter()
        .filter_map(|e| match e {
            SamplingEvent::ReasoningCompleted { signature, .. } => Some(signature.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        sigs,
        vec!["sig-1", "sig-2"],
        "each thinking block emits its own signature in order"
    );
}

/// A base64 signature whose readable header names the block kind.
/// Real Anthropic Messages API signatures carry "thinking" or "narration" there.
fn signature_with_kind(kind: &[u8]) -> String {
    use base64::Engine as _;
    let mut bytes = vec![
        0x08, 0x04, 0x12, 0xf3, 0x06, 0x0a, 0x11, 0x08, 0x11, 0x18, 0x02, 0x38,
    ];
    bytes.extend_from_slice(&[0x01, 0x42, kind.len().try_into().expect("kind fits u8")]);
    bytes.extend_from_slice(kind);
    // A fake ciphertext tail. `signature_marks_narration` decodes only the first 48 chars
    bytes.extend_from_slice(&[0xab; 40]);
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// A narration-signed thinking block re-emits its full text on the Narration channel at its stop.
/// A "thinking"-signed block never reaches the Narration channel.
#[tokio::test]
async fn narration_signed_thinking_block_reemits_on_narration_channel() {
    let mut events: Vec<Result<MessageStreamEvent, SamplingError>> = vec![Ok(message_start())];
    events.extend(thinking_block(
        0,
        "internal reasoning",
        &signature_with_kind(b"thinking"),
    ));
    events.extend(thinking_block(
        1,
        "Found the bug; fixing auth.py next.",
        &signature_with_kind(b"narration"),
    ));
    // An empty narration-signed block must emit nothing on the Narration channel
    events.extend(thinking_block(2, "", &signature_with_kind(b"narration")));
    events.push(Ok(text_block_start(3)));
    events.push(Ok(text_delta(3, "final answer")));
    events.push(Ok(block_stop(3)));
    events.push(Ok(MessageStreamEvent::MessageStop));

    let raw = stream::iter(events).boxed();
    let evs = collect(stream_messages(raw, None, rid(), Duration::from_secs(60))).await;

    let narration_tokens = channel_tokens(&evs, SamplingChannel::Narration);
    assert_eq!(
        narration_tokens,
        vec!["Found the bug; fixing auth.py next."]
    );

    // Both non-empty blocks still stream on the Reasoning channel
    let reasoning_tokens = channel_tokens(&evs, SamplingChannel::Reasoning);
    assert_eq!(
        reasoning_tokens,
        vec!["internal reasoning", "Found the bug; fixing auth.py next."]
    );

    match evs.last().expect("stream yields events") {
        SamplingEvent::Completed { response, .. } => {
            // Narration stays out of the assistant text. On the wire it is a thinking block
            assert_eq!(response.assistant_text(), "final answer");
            // Every thinking block survives into passback in order; narration must not evict the reasoning block
            let summaries: Vec<String> = response
                .reasoning_items()
                .map(|r| {
                    r.summary
                        .iter()
                        .map(|rs::SummaryPart::SummaryText(t)| t.text.as_str())
                        .collect()
                })
                .collect();
            assert_eq!(
                summaries,
                vec![
                    "internal reasoning",
                    "Found the bug; fixing auth.py next.",
                    ""
                ]
            );
        }
        other => panic!("expected Completed, got {other:?}"),
    }
}

/// The first `SignatureDelta` replaces a start-seeded signature (a gateway sending both must not
/// double it into passback); later deltas append so a split signature survives whole.
#[tokio::test]
async fn start_seeded_signature_is_replaced_then_deltas_append() {
    let events: Vec<Result<MessageStreamEvent, SamplingError>> = vec![
        Ok(message_start()),
        Ok(MessageStreamEvent::ContentBlockStart {
            index: 0,
            content_block: ContentBlock::Thinking {
                thinking: String::new(),
                signature: "seeded".into(),
            },
        }),
        Ok(MessageStreamEvent::ContentBlockDelta {
            index: 0,
            delta: StreamDelta::SignatureDelta {
                signature: "part-a".into(),
            },
        }),
        Ok(MessageStreamEvent::ContentBlockDelta {
            index: 0,
            delta: StreamDelta::SignatureDelta {
                signature: "part-b".into(),
            },
        }),
        Ok(block_stop(0)),
        Ok(MessageStreamEvent::MessageStop),
    ];
    let raw = stream::iter(events).boxed();
    let evs = collect(stream_messages(raw, None, rid(), Duration::from_secs(60))).await;

    let sigs: Vec<&str> = evs
        .iter()
        .filter_map(|e| match e {
            SamplingEvent::ReasoningCompleted { signature, .. } => Some(signature.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(sigs, vec!["part-apart-b"]);
}

#[test]
fn signature_kind_header_classifies_narration() {
    assert!(!signature_marks_narration(""));
    assert!(!signature_marks_narration("abc123"));
    assert!(!signature_marks_narration("!!!not-base64!!!"));
    assert!(!signature_marks_narration(&signature_with_kind(
        b"thinking"
    )));
    assert!(signature_marks_narration(&signature_with_kind(
        b"narration"
    )));
}

#[tokio::test]
async fn tool_use_block_assembles_into_tool_call() {
    let tool_start = MessageStreamEvent::ContentBlockStart {
        index: 0,
        content_block: ContentBlock::ToolUse {
            id: "call_xyz".into(),
            name: "do_thing".into(),
            input: serde_json::json!({}),
            // Set: a parser matching only the absent case must fail here.
            cache_control: Some(xai_grok_sampling_types::messages::CacheControl::ephemeral()),
        },
    };
    let arg_delta_1 = MessageStreamEvent::ContentBlockDelta {
        index: 0,
        delta: StreamDelta::InputJsonDelta {
            partial_json: "{\"x\":".into(),
        },
    };
    let arg_delta_2 = MessageStreamEvent::ContentBlockDelta {
        index: 0,
        delta: StreamDelta::InputJsonDelta {
            partial_json: "1}".into(),
        },
    };
    let events: Vec<Result<MessageStreamEvent, SamplingError>> = vec![
        Ok(message_start()),
        Ok(tool_start),
        Ok(arg_delta_1),
        Ok(arg_delta_2),
        Ok(block_stop(0)),
        Ok(message_delta_with_stop(messages::StopReason::ToolUse)),
        Ok(MessageStreamEvent::MessageStop),
    ];
    let raw = stream::iter(events).boxed();
    let evs = collect(stream_messages(raw, None, rid(), Duration::from_secs(60))).await;

    let deltas: Vec<_> = evs
        .iter()
        .filter_map(|e| match e {
            SamplingEvent::ToolCallDelta {
                tool_index,
                id,
                name,
                arguments_delta,
                ..
            } => Some((
                *tool_index,
                id.clone(),
                name.clone(),
                arguments_delta.clone(),
            )),
            _ => None,
        })
        .collect();
    assert_eq!(deltas.len(), 3);
    assert_eq!(nth(&deltas, 0).0, 0);
    assert_eq!(nth(&deltas, 0).1.as_deref(), Some("call_xyz"));
    assert_eq!(nth(&deltas, 0).2.as_deref(), Some("do_thing"));
    assert_eq!(nth(&deltas, 0).3, None);
    assert_eq!(nth(&deltas, 1).3.as_deref(), Some("{\"x\":"));
    assert_eq!(nth(&deltas, 2).3.as_deref(), Some("1}"));

    match evs.last().unwrap() {
        SamplingEvent::Completed { response, .. } => {
            let calls = response.tool_calls();
            assert_eq!(calls.len(), 1);
            assert_eq!(nth(calls, 0).id.as_ref(), "call_xyz");
            assert_eq!(nth(calls, 0).name, "do_thing");
            assert_eq!(nth(calls, 0).arguments.as_ref(), "{\"x\":1}");
            assert_eq!(response.stop_reason, Some(StopReason::ToolCalls));
        }
        other => panic!("expected Completed, got {other:?}"),
    }
}

/// Regression: a stream whose terminal `message_delta` carries `stop_reason: "refusal"` must complete cleanly.
/// Erroring out would discard the already-streamed response.
#[tokio::test]
async fn refusal_stop_reason_completes_stream() {
    let events: Vec<Result<MessageStreamEvent, SamplingError>> = vec![
        Ok(message_start()),
        Ok(text_block_start(0)),
        Ok(text_delta(0, "I can't help with that.")),
        Ok(block_stop(0)),
        Ok(message_delta_with_stop(messages::StopReason::Refusal)),
        Ok(MessageStreamEvent::MessageStop),
    ];
    let raw = stream::iter(events).boxed();
    let evs = collect(stream_messages(raw, None, rid(), Duration::from_secs(60))).await;

    assert!(
        !evs.iter()
            .any(|e| matches!(e, SamplingEvent::Failed { .. })),
        "refusal stream must not yield Failed: {evs:?}"
    );
    match evs.last().unwrap() {
        SamplingEvent::Completed { response, .. } => {
            let a = response.assistant().expect("assistant item present");
            assert_eq!(a.content.as_ref(), "I can't help with that.");
            assert_eq!(response.stop_reason, Some(StopReason::ContentFilter));
        }
        other => panic!("expected Completed, got {other:?}"),
    }
}

/// A refusal `stop_details.explanation` on the terminal delta must land on the completed `ConversationResponse.stop_message`.
/// The agent loop shows the provider's reason from there; otherwise the turn ends empty and silent.
#[tokio::test]
async fn refusal_stop_message_flows_to_response() {
    let explanation = "This request was blocked by the provider's content policy.";
    let events: Vec<Result<MessageStreamEvent, SamplingError>> = vec![
        Ok(message_start()),
        Ok(message_delta_refusal_with_explanation(explanation)),
        Ok(MessageStreamEvent::MessageStop),
    ];
    let raw = stream::iter(events).boxed();
    let evs = collect(stream_messages(raw, None, rid(), Duration::from_secs(60))).await;

    match evs.last().unwrap() {
        SamplingEvent::Completed { response, .. } => {
            assert_eq!(response.stop_reason, Some(StopReason::ContentFilter));
            assert_eq!(
                response.stop_message.as_deref(),
                Some(explanation),
                "provider explanation normalized onto stop_message"
            );
        }
        other => panic!("expected Completed, got {other:?}"),
    }
}

#[tokio::test]
async fn pause_turn_and_unknown_stop_reasons_complete_as_stop() {
    for stop in [
        messages::StopReason::PauseTurn,
        messages::StopReason::Unknown("mystery_reason".to_string()),
    ] {
        let label = format!("{stop:?}");
        let events: Vec<Result<MessageStreamEvent, SamplingError>> = vec![
            Ok(message_start()),
            Ok(text_block_start(0)),
            Ok(text_delta(0, "partial answer")),
            Ok(block_stop(0)),
            Ok(message_delta_with_stop(stop)),
            Ok(MessageStreamEvent::MessageStop),
        ];
        let raw = stream::iter(events).boxed();
        let evs = collect(stream_messages(raw, None, rid(), Duration::from_secs(60))).await;
        match evs.last().unwrap() {
            SamplingEvent::Completed { response, .. } => {
                assert_eq!(
                    response.stop_reason,
                    Some(StopReason::Stop),
                    "{label} must end the turn like stop"
                );
            }
            other => panic!("{label}: expected Completed, got {other:?}"),
        }
    }
}

/// A plain `max_tokens` stop with only text completes with `stop_reason=Length` and keeps the partial text.
#[tokio::test]
async fn max_tokens_text_only_completes_with_length_stop() {
    let events: Vec<Result<MessageStreamEvent, SamplingError>> = vec![
        Ok(message_start()),
        Ok(text_block_start(0)),
        Ok(text_delta(0, "cut answ")),
        Ok(block_stop(0)),
        Ok(message_delta_with_stop(messages::StopReason::MaxTokens)),
        Ok(MessageStreamEvent::MessageStop),
    ];
    let raw = stream::iter(events).boxed();
    let evs = collect(stream_messages(raw, None, rid(), Duration::from_secs(60))).await;

    match evs.last().unwrap() {
        SamplingEvent::Completed { response, .. } => {
            assert_eq!(response.stop_reason, Some(StopReason::Length));
            assert_eq!(response.assistant_text(), "cut answ");
        }
        other => panic!("expected Completed(Length), got {other:?}"),
    }
}

/// A max_tokens stop carrying a completed tool_use block keeps `stop_reason=Length`.
/// The ToolCalls override must not mask the truncation: the block's arguments may be a silently-truncated prefix.
#[tokio::test]
async fn max_tokens_with_tool_use_keeps_length_stop() {
    let tool_start = MessageStreamEvent::ContentBlockStart {
        index: 0,
        content_block: ContentBlock::ToolUse {
            id: "call_cut".into(),
            name: "do_thing".into(),
            input: serde_json::json!({}),
            cache_control: None,
        },
    };
    let arg_delta = MessageStreamEvent::ContentBlockDelta {
        index: 0,
        delta: StreamDelta::InputJsonDelta {
            partial_json: "{\"x\": \"trunc".into(),
        },
    };
    let events: Vec<Result<MessageStreamEvent, SamplingError>> = vec![
        Ok(message_start()),
        Ok(tool_start),
        Ok(arg_delta),
        Ok(block_stop(0)),
        Ok(message_delta_with_stop(messages::StopReason::MaxTokens)),
        Ok(MessageStreamEvent::MessageStop),
    ];
    let raw = stream::iter(events).boxed();
    let evs = collect(stream_messages(raw, None, rid(), Duration::from_secs(60))).await;

    match evs.last().unwrap() {
        SamplingEvent::Completed { response, .. } => {
            assert_eq!(response.stop_reason, Some(StopReason::Length));
            assert_eq!(response.tool_calls().len(), 1, "tool call still carried");
        }
        other => panic!("expected Completed(Length), got {other:?}"),
    }
}

/// A tool_use block closed with zero argument deltas collects as an empty-arguments tool call.
/// That is the shape `LengthPolicy::verdict` salvages.
#[tokio::test]
async fn max_tokens_tool_use_without_arg_deltas_collects_empty_arguments() {
    let tool_start = MessageStreamEvent::ContentBlockStart {
        index: 0,
        content_block: ContentBlock::ToolUse {
            id: "call_no_args".into(),
            name: "do_thing".into(),
            input: serde_json::json!({}),
            cache_control: None,
        },
    };
    let events: Vec<Result<MessageStreamEvent, SamplingError>> = vec![
        Ok(message_start()),
        Ok(tool_start),
        Ok(block_stop(0)),
        Ok(message_delta_with_stop(messages::StopReason::MaxTokens)),
        Ok(MessageStreamEvent::MessageStop),
    ];
    let raw = stream::iter(events).boxed();
    let evs = collect(stream_messages(raw, None, rid(), Duration::from_secs(60))).await;

    match evs.last().unwrap() {
        SamplingEvent::Completed { response, .. } => {
            assert_eq!(response.stop_reason, Some(StopReason::Length));
            assert_eq!(response.tool_calls().len(), 1);
            let Some(call) = response.tool_calls().first() else {
                panic!("expected a tool call");
            };
            assert_eq!(call.arguments.as_ref(), "");
        }
        other => panic!("expected Completed(Length), got {other:?}"),
    }
}

/// Pins the model_context_window_exceeded decision: it maps to the Length stop class and COMPLETES with the partial preserved.
/// Fail-vs-salvage belongs to `drive_l2`, not this transform.
#[tokio::test]
async fn model_context_window_exceeded_completes_with_length_stop() {
    let events: Vec<Result<MessageStreamEvent, SamplingError>> = vec![
        Ok(message_start()),
        Ok(text_block_start(0)),
        Ok(text_delta(0, "truncated answ")),
        Ok(block_stop(0)),
        Ok(message_delta_with_stop(
            messages::StopReason::ModelContextWindowExceeded,
        )),
        Ok(MessageStreamEvent::MessageStop),
    ];
    let raw = stream::iter(events).boxed();
    let evs = collect(stream_messages(raw, None, rid(), Duration::from_secs(60))).await;

    match evs.last().unwrap() {
        SamplingEvent::Completed { response, .. } => {
            assert_eq!(response.stop_reason, Some(StopReason::Length));
            assert_eq!(
                response.assistant_text(),
                "truncated answ",
                "partial content must be preserved"
            );
        }
        other => panic!("expected Completed(Length), got {other:?}"),
    }
}

/// Pins the override: completed tool_use blocks beat a terminal Refusal, so the agent loop still resolves the calls.
#[tokio::test]
async fn refusal_after_tool_use_blocks_keeps_tool_calls_stop_reason() {
    let tool_start = MessageStreamEvent::ContentBlockStart {
        index: 0,
        content_block: ContentBlock::ToolUse {
            id: "call_refused".into(),
            name: "do_thing".into(),
            input: serde_json::json!({}),
            cache_control: None,
        },
    };
    let arg_delta = MessageStreamEvent::ContentBlockDelta {
        index: 0,
        delta: StreamDelta::InputJsonDelta {
            partial_json: "{}".into(),
        },
    };
    let events: Vec<Result<MessageStreamEvent, SamplingError>> = vec![
        Ok(message_start()),
        Ok(tool_start),
        Ok(arg_delta),
        Ok(block_stop(0)),
        Ok(message_delta_with_stop(messages::StopReason::Refusal)),
        Ok(MessageStreamEvent::MessageStop),
    ];
    let raw = stream::iter(events).boxed();
    let evs = collect(stream_messages(raw, None, rid(), Duration::from_secs(60))).await;

    match evs.last().unwrap() {
        SamplingEvent::Completed { response, .. } => {
            assert_eq!(response.tool_calls().len(), 1);
            assert_eq!(
                response.stop_reason,
                Some(StopReason::ToolCalls),
                "tool_use blocks must win over the refusal stop_reason"
            );
        }
        other => panic!("expected Completed, got {other:?}"),
    }
}

#[tokio::test]
async fn server_error_event_yields_failed_500() {
    let err_event = MessageStreamEvent::Error {
        error: StreamError {
            r#type: "overloaded_error".into(),
            message: "rate limit hit".into(),
        },
    };
    let raw = stream::iter(vec![Ok(message_start()), Ok(err_event)]).boxed();
    let evs = collect(stream_messages(raw, None, rid(), Duration::from_secs(60))).await;

    match evs.last().unwrap() {
        SamplingEvent::Failed { error, .. } => {
            assert_eq!(error.kind, crate::events::SamplingErrorKind::Api);
            assert_eq!(error.status_code, Some(500));
            assert!(error.message.contains("overloaded_error"));
            // Messages error events have no code slot; a code appearing here would make typed events eligible for a destructive image strip
            assert_eq!(error.error_code, None);
        }
        other => panic!("expected Failed, got {other:?}"),
    }
}

#[tokio::test]
async fn mid_stream_transport_error_yields_failed() {
    let raw = stream::iter(vec![
        Ok(message_start()),
        Err(SamplingError::EventStreamError("conn reset".into())),
    ])
    .boxed();
    let evs = collect(stream_messages(raw, None, rid(), Duration::from_secs(60))).await;
    assert!(
        evs.iter()
            .any(|e| matches!(e, SamplingEvent::Failed { .. }))
    );
    assert!(
        !evs.iter()
            .any(|e| matches!(e, SamplingEvent::Completed { .. }))
    );
}

#[tokio::test(start_paused = true)]
async fn idle_timeout_when_stream_stalls() {
    let raw = stream::iter(vec![Ok(message_start())])
        .chain(stream::pending())
        .boxed();
    let evs = collect(stream_messages(
        raw,
        None,
        rid(),
        Duration::from_millis(100),
    ))
    .await;

    match evs.last().unwrap() {
        SamplingEvent::Failed { error, .. } => {
            assert_eq!(error.kind, crate::events::SamplingErrorKind::IdleTimeout);
        }
        other => panic!("expected Failed(IdleTimeout), got {other:?}"),
    }
}

#[tokio::test]
async fn model_metadata_yielded_after_stream_started() {
    let raw = stream::iter(vec![Ok(MessageStreamEvent::MessageStop)]).boxed();
    let metadata = ResponseModelMetadata {
        context_window: Some(200_000),
        ..Default::default()
    };
    let evs = collect(stream_messages(
        raw,
        Some(metadata),
        rid(),
        Duration::from_secs(60),
    ))
    .await;

    assert!(matches!(nth(&evs, 0), SamplingEvent::StreamStarted { .. }));
    assert!(matches!(nth(&evs, 1), SamplingEvent::ModelMetadata { .. }));
}

#[test]
fn meaningful_content_classifier_treats_ping_as_keepalive() {
    assert!(!messages_event_has_meaningful_content(
        &MessageStreamEvent::Ping { mlx_progress: None }
    ));
    assert!(messages_event_has_meaningful_content(
        &MessageStreamEvent::MessageStop
    ));
    // mlx-node fork: a progress ping counts only when it advances, which the stream decides
    assert!(!messages_event_has_meaningful_content(&progress_ping(1)));
}

// mlx-node fork: live progress on the MLX server's keepalive ping
fn progress_ping(prefill_done: u32) -> MessageStreamEvent {
    MessageStreamEvent::Ping {
        mlx_progress: Some(xai_grok_sampling_types::StreamProgress {
            phase: Some(xai_grok_sampling_types::StreamProgressPhase::Prefill),
            prefill_total: Some(20_700),
            prefill_done: Some(prefill_done),
            ..Default::default()
        }),
    }
}

// mlx-node fork
fn spaced_pings(
    pings: Vec<MessageStreamEvent>,
    gap: Duration,
) -> BoxStream<'static, Result<MessageStreamEvent, SamplingError>> {
    stream::iter(vec![Ok(message_start())])
        .chain(stream::iter(pings).then(move |ping| async move {
            tokio::time::sleep(gap).await;
            Ok(ping)
        }))
        .chain(stream::iter(vec![Ok(MessageStreamEvent::MessageStop)]))
        .boxed()
}

// mlx-node fork
#[tokio::test]
async fn progress_ping_yields_stream_progress_before_completed() {
    let raw = stream::iter(vec![
        Ok(message_start()),
        Ok(MessageStreamEvent::Ping { mlx_progress: None }),
        Ok(progress_ping(12_300)),
        Ok(text_block_start(0)),
        Ok(text_delta(0, "hi")),
        Ok(block_stop(0)),
        Ok(MessageStreamEvent::MessageStop),
    ])
    .boxed();
    let evs = collect(stream_messages(raw, None, rid(), Duration::from_secs(60))).await;

    let progress: Vec<usize> = evs
        .iter()
        .enumerate()
        .filter(|(_, e)| matches!(e, SamplingEvent::StreamProgress { .. }))
        .map(|(i, _)| i)
        .collect();
    assert_eq!(progress.len(), 1, "only the progress ping yields: {evs:?}");
    match nth(&evs, progress[0]) {
        SamplingEvent::StreamProgress {
            request_id,
            progress,
        } => {
            assert_eq!(request_id, &rid());
            assert_eq!(progress.prefill_done, Some(12_300));
            assert_eq!(progress.prefill_total, Some(20_700));
        }
        other => panic!("expected StreamProgress, got {other:?}"),
    }
    let first_token = evs
        .iter()
        .position(|e| matches!(e, SamplingEvent::FirstToken { .. }))
        .expect("FirstToken");
    assert!(progress[0] < first_token);
    assert!(matches!(
        evs.last().unwrap(),
        SamplingEvent::Completed { .. }
    ));
}

// mlx-node fork: advancing progress pings keep a stream with no content alive past the idle timeout
#[tokio::test]
async fn advancing_progress_pings_reset_idle_check() {
    let pings = (1..=10).map(|i| progress_ping(i * 1000)).collect();
    let raw = spaced_pings(pings, Duration::from_millis(40));
    let evs = collect(stream_messages(
        raw,
        None,
        rid(),
        Duration::from_millis(200),
    ))
    .await;

    assert!(
        matches!(evs.last().unwrap(), SamplingEvent::Completed { .. }),
        "expected Completed, got {evs:?}"
    );
}

// mlx-node fork
async fn last_event_for_pings(pings: Vec<MessageStreamEvent>) -> SamplingEvent {
    let raw = spaced_pings(pings, Duration::from_millis(40));
    let mut evs = collect(stream_messages(
        raw,
        None,
        rid(),
        Duration::from_millis(200),
    ))
    .await;
    evs.pop().unwrap()
}

// mlx-node fork
fn assert_idle_timeout(last: &SamplingEvent) {
    match last {
        SamplingEvent::Failed { error, .. } => {
            assert_eq!(error.kind, crate::events::SamplingErrorKind::IdleTimeout);
        }
        other => panic!("expected Failed(IdleTimeout), got {other:?}"),
    }
}

// mlx-node fork: a stalled server repeats the same snapshot; that must not keep the stream alive
#[tokio::test]
async fn identical_progress_pings_do_not_reset_idle_check() {
    let pings = (0..10).map(|_| progress_ping(12_300)).collect();
    assert_idle_timeout(&last_event_for_pings(pings).await);
}

// mlx-node fork
#[tokio::test]
async fn empty_progress_pings_do_not_reset_idle_check() {
    let pings = (0..10)
        .map(|_| MessageStreamEvent::Ping {
            mlx_progress: Some(xai_grok_sampling_types::StreamProgress::default()),
        })
        .collect();
    assert_idle_timeout(&last_event_for_pings(pings).await);
}

// mlx-node fork
#[tokio::test]
async fn backwards_progress_pings_do_not_reset_idle_check() {
    let pings = (0..10).map(|i| progress_ping(20_000 - i * 1000)).collect();
    assert_idle_timeout(&last_event_for_pings(pings).await);
}

// mlx-node fork: a phase change resets the idle check once; the repeats after it do not
#[tokio::test]
async fn phase_change_resets_idle_check_once() {
    use xai_grok_sampling_types::{StreamProgress, StreamProgressPhase};
    let phase_ping = |phase| MessageStreamEvent::Ping {
        mlx_progress: Some(StreamProgress {
            phase: Some(phase),
            ..Default::default()
        }),
    };
    // 40 ms gaps, 200 ms idle: decode lands at ~200 ms. Without its reset the stream dies at ~240-280 ms (<= 7 pings);
    // with it, at ~440 ms (>= 11 pings); a reset on every repeat would reach Completed.
    let mut pings: Vec<_> = (0..4)
        .map(|_| phase_ping(StreamProgressPhase::Prefill))
        .collect();
    pings.extend((0..10).map(|_| phase_ping(StreamProgressPhase::Decode)));
    let raw = spaced_pings(pings, Duration::from_millis(40));
    let evs = collect(stream_messages(
        raw,
        None,
        rid(),
        Duration::from_millis(200),
    ))
    .await;

    assert_idle_timeout(evs.last().unwrap());
    let progress = evs
        .iter()
        .filter(|e| matches!(e, SamplingEvent::StreamProgress { .. }))
        .count();
    assert!(
        progress >= 10,
        "decode ping must reset the idle check: {progress} pings, {evs:?}"
    );
}

// mlx-node fork: plain pings stay keepalive-only and do not reset the idle check
#[tokio::test]
async fn plain_pings_do_not_reset_idle_check() {
    let pings = (0..10)
        .map(|_| MessageStreamEvent::Ping { mlx_progress: None })
        .collect();
    let raw = spaced_pings(pings, Duration::from_millis(40));
    let evs = collect(stream_messages(
        raw,
        None,
        rid(),
        Duration::from_millis(200),
    ))
    .await;

    match evs.last().unwrap() {
        SamplingEvent::Failed { error, .. } => {
            assert_eq!(error.kind, crate::events::SamplingErrorKind::IdleTimeout);
        }
        other => panic!("expected Failed(IdleTimeout), got {other:?}"),
    }
}

// ── Token usage: Anthropic Messages API cache-bucket accounting ────────────

fn message_start_with_cache(
    input: u32,
    cache_read: u32,
    cache_creation: u32,
) -> MessageStreamEvent {
    MessageStreamEvent::MessageStart {
        message: MessagesResponse {
            id: "msg_cache".into(),
            r#type: "message".into(),
            role: "assistant".into(),
            content: vec![],
            model: "messages-compatible-model".into(),
            stop_reason: None,
            usage: MessagesUsage {
                input_tokens: input,
                output_tokens: 0,
                cache_creation_input_tokens: cache_creation,
                cache_read_input_tokens: cache_read,
            },
        },
    }
}

fn message_delta_with_cache(
    output: u32,
    input: Option<u32>,
    cache_read: Option<u32>,
    cache_creation: Option<u32>,
) -> MessageStreamEvent {
    MessageStreamEvent::MessageDelta {
        delta: MessageDeltaBody {
            stop_reason: Some(messages::StopReason::EndTurn),
            stop_sequence: None,
            stop_details: None,
        },
        usage: MessageDeltaUsage {
            output_tokens: output,
            input_tokens: input,
            cache_read_input_tokens: cache_read,
            cache_creation_input_tokens: cache_creation,
            ..Default::default()
        },
    }
}

/// mlx-node fork: the local MLX server's terminal `message_delta.usage` carries perf counters.
fn message_delta_with_perf(perf: xai_grok_sampling_types::TurnPerf) -> MessageStreamEvent {
    MessageStreamEvent::MessageDelta {
        delta: MessageDeltaBody {
            stop_reason: Some(messages::StopReason::EndTurn),
            stop_sequence: None,
            stop_details: None,
        },
        usage: MessageDeltaUsage {
            output_tokens: 123,
            input_tokens: Some(2300),
            cache_read_input_tokens: Some(2100),
            cache_creation_input_tokens: Some(0),
            time_to_first_token_ms: perf.ttft_ms,
            prefill_tokens_per_second: perf.prefill_tokens_per_second,
            decode_tokens_per_second: perf.decode_tokens_per_second,
            prefill_input_tokens: perf.prefill_input_tokens,
            cached_prefix_tokens: perf.cached_prefix_tokens,
            prefill_ms: perf.prefill_ms,
            prefill_tokens: perf.prefill_tokens,
        },
    }
}

/// Drive a minimal stream with the supplied usage events and pluck the `TokenUsage` out of the terminal `Completed` event.
async fn usage_from_stream(events: Vec<MessageStreamEvent>) -> TokenUsage {
    let raw = stream::iter(
        events
            .into_iter()
            .map(Ok::<_, SamplingError>)
            .collect::<Vec<_>>(),
    )
    .boxed();
    let evs = collect(stream_messages(raw, None, rid(), Duration::from_secs(60))).await;
    match evs.last().expect("at least one event") {
        SamplingEvent::Completed { response, .. } => response
            .usage
            .clone()
            .expect("usage should be emitted when prompt or output tokens > 0"),
        other => panic!("expected Completed, got {other:?}"),
    }
}

#[tokio::test]
async fn prompt_tokens_sums_all_three_anthropic_buckets() {
    // cached_prompt_tokens counts cache_read only (writes aren't a hit)
    let usage = usage_from_stream(vec![
        message_start_with_cache(100, 5000, 200),
        text_block_start(0),
        text_delta(0, "ok"),
        block_stop(0),
        message_delta_with_cache(7, None, None, None),
        MessageStreamEvent::MessageStop,
    ])
    .await;

    assert_eq!(usage.prompt_tokens, 100 + 5000 + 200);
    assert_eq!(usage.cached_prompt_tokens, 5000);
    assert_eq!(usage.cache_creation_prompt_tokens, 200);
    assert_eq!(usage.completion_tokens, 7);
    assert_eq!(usage.total_tokens, 100 + 5000 + 200 + 7);
}

#[tokio::test]
async fn message_delta_cache_fields_override_message_start() {
    // Providers can report zero cache at message_start and emit the real values on the final delta; honor the delta when present
    let usage = usage_from_stream(vec![
        message_start_with_cache(10, 0, 0),
        message_delta_with_cache(4, Some(10), Some(900), Some(50)),
        MessageStreamEvent::MessageStop,
    ])
    .await;

    assert_eq!(usage.prompt_tokens, 10 + 900 + 50);
    assert_eq!(usage.cached_prompt_tokens, 900);
    assert_eq!(usage.cache_creation_prompt_tokens, 50);
    assert_eq!(usage.completion_tokens, 4);
}

#[tokio::test]
async fn pure_cache_hit_with_zero_uncached_still_emits_usage() {
    // 100% cache hit: Anthropic Messages API reports input_tokens=0 with cache_read>0.
    // Usage must still be emitted so callers see the cached cost
    let usage = usage_from_stream(vec![
        message_start_with_cache(0, 2500, 0),
        message_delta_with_cache(1, None, None, None),
        MessageStreamEvent::MessageStop,
    ])
    .await;

    assert_eq!(usage.prompt_tokens, 2500);
    assert_eq!(usage.cached_prompt_tokens, 2500);
    assert_eq!(usage.total_tokens, 2501);
}

#[tokio::test]
async fn message_delta_perf_fields_land_on_response() {
    // mlx-node fork: the MLX server's usage extension becomes `ConversationResponse::perf`.
    let perf = xai_grok_sampling_types::TurnPerf {
        ttft_ms: Some(450.2),
        prefill_tokens_per_second: Some(412.5),
        decode_tokens_per_second: Some(38.1),
        prefill_input_tokens: Some(200),
        cached_prefix_tokens: Some(2100),
        prefill_ms: None,
        prefill_tokens: None,
        prefill_calls: None,
    };
    let events = vec![
        Ok(message_start()),
        Ok(message_delta_with_perf(perf)),
        Ok(MessageStreamEvent::MessageStop),
    ];
    let raw = stream::iter(events).boxed();
    let evs = collect(stream_messages(raw, None, rid(), Duration::from_secs(60))).await;
    match evs.last().unwrap() {
        SamplingEvent::Completed { response, .. } => {
            assert_eq!(response.perf, Some(perf));
        }
        other => panic!("expected Completed, got {other:?}"),
    }
}

#[tokio::test]
async fn message_delta_measured_prefill_pair_lands_on_response() {
    let perf = xai_grok_sampling_types::TurnPerf {
        ttft_ms: Some(450.2),
        prefill_tokens_per_second: Some(412.5),
        decode_tokens_per_second: Some(38.1),
        prefill_input_tokens: Some(200),
        cached_prefix_tokens: Some(2100),
        prefill_ms: Some(410.5),
        prefill_tokens: Some(1850),
        prefill_calls: None,
    };
    let events = vec![
        Ok(message_start()),
        Ok(message_delta_with_perf(perf)),
        Ok(MessageStreamEvent::MessageStop),
    ];
    let raw = stream::iter(events).boxed();
    let evs = collect(stream_messages(raw, None, rid(), Duration::from_secs(60))).await;
    match evs.last().unwrap() {
        SamplingEvent::Completed { response, .. } => {
            assert_eq!(response.perf, Some(perf));
            assert_eq!(response.perf.unwrap().prefill_calls, None);
        }
        other => panic!("expected Completed, got {other:?}"),
    }
}

#[tokio::test]
async fn message_delta_invalid_or_unpaired_measured_prefill_is_ignored() {
    let cases = [
        (Some(410.5), None),
        (None, Some(1850)),
        (Some(0.0), Some(1850)),
        (Some(-5.0), Some(1850)),
        (Some(f64::NAN), Some(1850)),
        (Some(f64::INFINITY), Some(1850)),
        (Some(f64::NEG_INFINITY), Some(1850)),
        (Some(410.5), Some(0)),
    ];
    for (prefill_ms, prefill_tokens) in cases {
        let delta = MessageStreamEvent::MessageDelta {
            delta: MessageDeltaBody {
                stop_reason: Some(messages::StopReason::EndTurn),
                stop_sequence: None,
                stop_details: None,
            },
            usage: MessageDeltaUsage {
                output_tokens: 10,
                prefill_ms,
                prefill_tokens,
                ..Default::default()
            },
        };
        let events = vec![
            Ok(message_start()),
            Ok(delta),
            Ok(MessageStreamEvent::MessageStop),
        ];
        let raw = stream::iter(events).boxed();
        let evs = collect(stream_messages(raw, None, rid(), Duration::from_secs(60))).await;
        match evs.last().unwrap() {
            SamplingEvent::Completed { response, .. } => {
                assert_eq!(
                    response.perf, None,
                    "invalid/unpaired ({prefill_ms:?}, {prefill_tokens:?}) must not populate perf"
                );
            }
            other => panic!("expected Completed, got {other:?}"),
        }

        // Also when another perf field is present, invalid/unpaired measured prefill stays None.
        let delta_with_ttft = MessageStreamEvent::MessageDelta {
            delta: MessageDeltaBody {
                stop_reason: Some(messages::StopReason::EndTurn),
                stop_sequence: None,
                stop_details: None,
            },
            usage: MessageDeltaUsage {
                output_tokens: 10,
                time_to_first_token_ms: Some(250.0),
                prefill_ms,
                prefill_tokens,
                ..Default::default()
            },
        };
        let events = vec![
            Ok(message_start()),
            Ok(delta_with_ttft),
            Ok(MessageStreamEvent::MessageStop),
        ];
        let raw = stream::iter(events).boxed();
        let evs = collect(stream_messages(raw, None, rid(), Duration::from_secs(60))).await;
        match evs.last().unwrap() {
            SamplingEvent::Completed { response, .. } => {
                let perf = response.perf.expect("ttft populates perf");
                assert_eq!(perf.ttft_ms, Some(250.0));
                assert_eq!(perf.prefill_ms, None);
                assert_eq!(perf.prefill_tokens, None);
                assert_eq!(perf.prefill_calls, None);
            }
            other => panic!("expected Completed, got {other:?}"),
        }
    }
}

#[tokio::test]
async fn absent_perf_fields_leave_response_perf_none() {
    let events = vec![
        Ok(message_start()),
        Ok(message_delta_with_stop(messages::StopReason::EndTurn)),
        Ok(MessageStreamEvent::MessageStop),
    ];
    let raw = stream::iter(events).boxed();
    let evs = collect(stream_messages(raw, None, rid(), Duration::from_secs(60))).await;
    match evs.last().unwrap() {
        SamplingEvent::Completed { response, .. } => {
            assert_eq!(response.perf, None);
        }
        other => panic!("expected Completed, got {other:?}"),
    }
}

/// mlx-node fork: a raw SSE stream whose terminal `message_delta` carries malformed
/// `prefill_tokens` / `prefill_ms` extension values must still deserialize and complete
/// with `stop_reason` and usage intact and both measured-prefill fields `None`.
#[tokio::test]
async fn raw_sse_message_delta_with_malformed_measured_prefill_completes_stream() {
    use eventsource_stream::Eventsource;

    let cases = [
        (
            r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":5,"input_tokens":10,"prefill_tokens":-1,"prefill_ms":"bad"}}"#,
            None,
        ),
        (
            r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":5,"input_tokens":10,"time_to_first_token_ms":250.0,"prefill_tokens":-1,"prefill_ms":"bad"}}"#,
            Some(250.0),
        ),
    ];

    for (delta_json, expected_ttft) in cases {
        let sse_payload = format!(
            concat!(
                "event: message_start\n",
                "data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"msg_sse\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"messages-compatible-model\",\"stop_reason\":null,\"usage\":{{\"input_tokens\":10,\"output_tokens\":0}}}}}}\n\n",
                "event: content_block_start\n",
                "data: {{\"type\":\"content_block_start\",\"index\":0,\"content_block\":{{\"type\":\"text\",\"text\":\"\"}}}}\n\n",
                "event: content_block_delta\n",
                "data: {{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{{\"type\":\"text_delta\",\"text\":\"hello\"}}}}\n\n",
                "event: content_block_stop\n",
                "data: {{\"type\":\"content_block_stop\",\"index\":0}}\n\n",
                "event: message_delta\n",
                "data: {delta_json}\n\n",
                "event: message_stop\n",
                "data: {{\"type\":\"message_stop\"}}\n\n",
            ),
            delta_json = delta_json,
        );

        let byte_stream = stream::iter(vec![Ok::<_, std::io::Error>(sse_payload.into_bytes())]);
        let raw = byte_stream
            .eventsource()
            .map(|res| match res {
                Ok(ev) => serde_json::from_str::<MessageStreamEvent>(&ev.data)
                    .map_err(SamplingError::Serialization),
                Err(err) => Err(SamplingError::EventStreamError(err.to_string())),
            })
            .boxed();

        let evs = collect(stream_messages(raw, None, rid(), Duration::from_secs(60))).await;
        assert!(
            !evs.iter()
                .any(|e| matches!(e, SamplingEvent::Failed { .. })),
            "malformed measured-prefill extension must not fail stream: {evs:?}"
        );
        match evs.last().expect("stream yields Completed") {
            SamplingEvent::Completed { response, .. } => {
                assert_eq!(response.assistant_text(), "hello");
                assert_eq!(response.stop_reason, Some(StopReason::Stop));
                assert_eq!(response.raw_stop_reason.as_deref(), Some("end_turn"));
                let usage = response.usage.as_ref().expect("usage intact");
                assert_eq!(usage.prompt_tokens, 10);
                assert_eq!(usage.completion_tokens, 5);
                assert_eq!(usage.total_tokens, 15);
                match expected_ttft {
                    None => assert_eq!(response.perf, None),
                    Some(ttft) => {
                        let perf = response.perf.expect("ttft populates perf");
                        assert_eq!(perf.ttft_ms, Some(ttft));
                        assert_eq!(perf.prefill_ms, None);
                        assert_eq!(perf.prefill_tokens, None);
                    }
                }
            }
            other => panic!("expected Completed, got {other:?}"),
        }
    }
}

// mlx-node fork
#[test]
fn messages_event_advances_counts_only_forward_progress() {
    let mut marks = ProgressMarks::default();
    let seen: Vec<bool> = [
        progress_ping(100),
        progress_ping(100),
        progress_ping(200),
        MessageStreamEvent::Ping { mlx_progress: None },
        message_start(),
    ]
    .iter()
    .map(|event| messages_event_advances(event, &mut marks))
    .collect();
    assert_eq!(seen, [true, false, true, false, true]);
}
