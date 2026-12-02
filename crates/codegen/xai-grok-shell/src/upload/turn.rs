use tokio::sync::oneshot;

/// A turn with this stop reason committed its assistant content: `EndTurn` naturally, `MaxTokens` via Length salvage.
/// The result drives [`take_streaming_partial`]'s `committed`.
pub(crate) fn stop_reason_commits_turn(stop_reason: agent_client_protocol::StopReason) -> bool {
    matches!(
        stop_reason,
        agent_client_protocol::StopReason::EndTurn | agent_client_protocol::StopReason::MaxTokens
    )
}
/// Take the out-of-band streaming capture for `prompt_id`, returning it only when the turn did NOT commit its assistant message. The live slot is always drained (even when committed) so a later turn cannot inherit it.
/// A committed turn's reasoning is already in `afterStateHistory`, so its capture is dropped. Stamps `model_id` (when absent); the caller stamps the site-specific `reason` lazily on the returned `Some`.
pub(crate) async fn take_streaming_partial(
    cmd_tx: &tokio::sync::mpsc::UnboundedSender<crate::session::SessionCommand>,
    prompt_id: String,
    committed: bool,
    model_id: Option<String>,
) -> Option<crate::session::acp_session::StreamingTurnCapture> {
    use crate::session::SessionCommand;
    let (tx, rx) = oneshot::channel();
    if cmd_tx
        .send(SessionCommand::TakeStreamingCapture {
            prompt_id,
            respond_to: tx,
        })
        .is_err()
    {
        return None;
    }
    let taken = rx.await.ok().flatten();
    if committed {
        return taken
            .filter(|cap| cap.has_doom_loop_segments())
            .map(|mut cap| {
                if cap.model_id.is_none() {
                    cap.model_id = model_id;
                }
                cap.reason
                    .get_or_insert_with(|| "doom_loop_recovered".to_string());
                cap
            });
    }
    taken.map(|mut cap| {
        if cap.model_id.is_none() {
            cap.model_id = model_id;
        }
        cap
    })
}
/// Parsed `_meta.agentProfile`: either a deserialized inline JSON profile or a raw string name
/// preserved for built-in-first discovery and retired-profile validation.
#[derive(Debug, Clone)]
pub(crate) enum ParsedAgentProfileMeta {
    Inline(xai_grok_agent::AgentDefinition),
    Name(String),
}
/// Parse `_meta.agentProfile` as a JSON object or raw string name.
/// Returns `None` if absent, empty, or malformed.
pub(crate) fn parse_agent_profile_from_meta(
    meta: Option<&agent_client_protocol::Meta>,
) -> Option<ParsedAgentProfileMeta> {
    let value = meta?.get("agentProfile")?;
    if value.is_object() {
        return match xai_grok_agent::AgentDefinition::from_json(value) {
            Ok(def) => {
                tracing::info!(
                    agent_name = %def.name,
                    "Using ACP agent profile from _meta.agentProfile (JSON object)"
                );
                Some(ParsedAgentProfileMeta::Inline(def))
            }
            Err(e) => {
                tracing::error!(
                    error = %e,
                    "Failed to parse _meta.agentProfile JSON object, falling back to default agent"
                );
                None
            }
        };
    }
    if let Some(name) = value.as_str() {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return None;
        }
        return Some(ParsedAgentProfileMeta::Name(trimmed.to_string()));
    }
    tracing::warn!(
        "Ignoring _meta.agentProfile: expected a JSON object or string, got {:?}",
        value
    );
    None
}
/// Parse `_meta.askUserQuestion` as a boolean. `Some(false)` means the pager set `--no-ask-user`.
/// The shell passes it to `AgentBuilder::with_ask_user_question_enabled(false)` so the tool is stripped from the model's advertised tool list. `Some(true)` explicitly enables the tool for this session.
/// `None` means the field is absent; the caller falls back to the `ask_user_question` feature (default ON).
pub(crate) fn parse_ask_user_question_from_meta(
    meta: Option<&agent_client_protocol::Meta>,
) -> Option<bool> {
    let value = meta?.get("askUserQuestion")?;
    match value.as_bool() {
        Some(b) => Some(b),
        None => {
            tracing::warn!(
                "Ignoring _meta.askUserQuestion: expected a bool, got {:?}",
                value
            );
            None
        }
    }
}
pub(crate) fn lookup_session_model(
    session_model: Option<agent_client_protocol::ModelId>,
    default_model_id: &agent_client_protocol::ModelId,
) -> agent_client_protocol::ModelId {
    session_model.unwrap_or_else(|| default_model_id.clone())
}
pub(crate) fn apply_yolo_mode_to_matching_sessions<'a>(
    sessions: impl IntoIterator<Item = &'a mut crate::session::SessionHandle>,
    sender_id: Option<&str>,
    yolo_mode: bool,
) -> usize {
    let matches_sender = |h: &crate::session::SessionHandle| -> bool {
        sender_id.is_none() || h.origin_client.as_ref().map(|c| c.product.as_str()) == sender_id
    };
    let mut updated = 0;
    for handle in sessions {
        if matches_sender(handle) {
            handle.yolo_mode = yolo_mode;
            let _ = handle
                .cmd_tx
                .send(crate::session::SessionCommand::SetYoloMode { enabled: yolo_mode });
            updated += 1;
        }
    }
    updated
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stop_reason_commits_turn_matches_contract() {
        use agent_client_protocol::StopReason;
        assert!(stop_reason_commits_turn(StopReason::EndTurn));
        assert!(stop_reason_commits_turn(StopReason::MaxTokens));
        assert!(!stop_reason_commits_turn(StopReason::Cancelled));
        assert!(!stop_reason_commits_turn(StopReason::Refusal));
        assert!(!stop_reason_commits_turn(StopReason::MaxTurnRequests));
    }
    #[test]
    fn parse_ask_user_question_returns_false_when_disabled() {
        let meta = serde_json::json!({ "askUserQuestion": false });
        assert_eq!(
            parse_ask_user_question_from_meta(meta.as_object()),
            Some(false)
        );
    }
    #[test]
    fn parse_ask_user_question_returns_true_when_enabled() {
        let meta = serde_json::json!({ "askUserQuestion": true });
        assert_eq!(
            parse_ask_user_question_from_meta(meta.as_object()),
            Some(true)
        );
    }
    #[test]
    fn parse_ask_user_question_returns_none_when_absent() {
        let meta = serde_json::json!({ "agentProfile": "grok-build-plan" });
        assert_eq!(parse_ask_user_question_from_meta(meta.as_object()), None);
    }
    #[test]
    fn parse_ask_user_question_returns_none_for_empty_meta() {
        assert_eq!(parse_ask_user_question_from_meta(None), None);
    }
    /// Non-bool values are ignored: the shell falls back to the resolved `ask_user_question` feature rather than panicking on malformed input.
    #[test]
    fn parse_ask_user_question_ignores_non_bool() {
        let meta = serde_json::json!({ "askUserQuestion": "no" });
        assert_eq!(parse_ask_user_question_from_meta(meta.as_object()), None);
    }
    #[test]
    fn parse_agent_profile_from_meta_preserves_raw_string_name() {
        let meta = serde_json::json!({ "agentProfile": "  codex  " });
        match parse_agent_profile_from_meta(meta.as_object()) {
            Some(ParsedAgentProfileMeta::Name(name)) => assert_eq!(name, "codex"),
            other => panic!("expected raw string name, got {other:?}"),
        }
        let empty = serde_json::json!({ "agentProfile": "   " });
        assert!(parse_agent_profile_from_meta(empty.as_object()).is_none());
    }
}
