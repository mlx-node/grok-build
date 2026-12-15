//! ConversationRequest assembly — image compaction, pruning, repair.

use std::num::NonZeroU64;

use xai_grok_sampling_types::{ConversationItem, ConversationRequest, ToolSpec, TraceContext};

use super::ChatStateActor;
use super::mutations::HistoryRewrite;
use crate::events::ChatStateEvent;
use crate::image_budget::{
    ImageBudgetOutcome, apply_image_budget_with_limits, image_budget_limits,
};
use crate::types::PruningConfig;

/// Placeholder inserted when a tool result is hard-cleared.
/// `pub(super)` so `mutations.rs` can use the same string on the retained conversation.
pub(super) const HARD_CLEAR_PLACEHOLDER: &str = "[Tool result omitted — too old]";

/// Separator inserted between head and tail in soft-trimmed results.
const SOFT_TRIM_SEPARATOR: &str = "\n\n[…trimmed…]\n\n";

impl ChatStateActor {
    /// Build a `ConversationRequest` from current actor state (image eviction, prune).
    /// The command handler already ran integrity repair on the actor conversation before this clone.
    /// Do not re-run dangling/dedup repair on the clone — those would be O(n) no-ops.
    pub(super) fn build_conversation_request(
        &mut self,
        tool_definitions: Vec<ToolSpec>,
        trace: Option<Box<dyn TraceContext>>,
        conv_id: String,
        req_id: String,
    ) -> ConversationRequest {
        // Step 1: Tool-result pruning (in-place, batch-hysteresis, savings-gated).
        // Runs before image budgeting so committed tool-result prunes persist in canonical
        // history while image evictions remain strictly request-copy-only.
        self.maybe_commit_tool_result_pruning();

        // Step 2: Image budget (request-copy-only so user/tool images are never stripped from
        // canonical history ahead of server-confirmed backup/strip handling).
        let (trigger_bytes, reclaim_target_bytes) =
            image_budget_limits(self.state.sampling_config.max_request_bytes);
        let budgeted = apply_image_budget_with_limits(
            self.state.conversation.clone(),
            trigger_bytes,
            reclaim_target_bytes,
        );
        let ImageBudgetOutcome {
            body_bytes,
            body_bytes_after,
            inline_images,
            needs_image_compaction,
            evicted,
        } = budgeted.outcome;
        let mut items = budgeted.items;
        if inline_images > 0 {
            self.send_event(ChatStateEvent::ImageBudget {
                body_bytes,
                trigger_bytes,
                reclaim_target_bytes,
                inline_images,
                needs_image_compaction,
                evicted,
                body_bytes_after,
            });
        }

        // Step 3: Filter/format for model request.
        items = crate::compaction_utils::ModelRequestHistory::from_raw(items).into_items();

        // Step 4: Assemble request
        ConversationRequest {
            items,
            tools: tool_definitions,
            hosted_tools: vec![],
            tool_choice: None,
            model: Some(self.state.sampling_config.model.clone()),
            temperature: self.state.sampling_config.temperature,
            max_output_tokens: self.state.sampling_config.max_completion_tokens,
            top_p: self.state.sampling_config.top_p,
            x_grok_conv_id: Some(conv_id),
            x_grok_req_id: Some(req_id),
            x_grok_session_id: None,
            x_grok_turn_idx: None,
            x_grok_transient_retry: None,
            x_grok_agent_id: None,
            x_grok_deployment_id: None,
            x_grok_user_id: None,
            trace,
            traceparent: None,
            prompt_cache_key: None,
            reasoning_effort: self.state.sampling_config.reasoning_effort,
            thinking_budget_tokens: None,
            json_schema: None,
            // Execute completed tool calls on a Length-truncated turn instead
            // of failing it; text-only salvage stays behind `CompletePartial`.
            length_policy: xai_grok_sampling_types::LengthPolicy::CompleteToolCalls,
        }
    }

    /// Current effective context tokens (provider-reported total plus unmeasured pushes
    /// minus in-place prunes committed since the last model response).
    pub(super) fn effective_pruning_tokens(&self) -> u64 {
        self.state.estimated_total_tokens()
    }

    /// Whether `effective_tokens` exceeds both the 50% base trigger and any active
    /// post-prune hysteresis watermark (bypassing the watermark once `effective_tokens`
    /// reaches the usable context limit so pruning is never blocked near overflow).
    pub(super) fn should_check_pruning(&self, effective_tokens: u64) -> bool {
        let cw = self.state.sampling_config.context_window;
        if !should_prune(effective_tokens, cw) {
            return false;
        }
        let usable_limit =
            usable_context_limit(cw, self.state.sampling_config.max_completion_tokens);
        if effective_tokens >= usable_limit {
            return true;
        }
        self.state
            .next_prune_tokens
            .is_none_or(|next| effective_tokens > next)
    }

    /// Whether reclaiming `reclaimed_tokens` justifies busting the KV prefix cache.
    pub(super) fn prune_savings_justify_commit(
        &self,
        effective_tokens: u64,
        reclaimed_tokens: u64,
    ) -> bool {
        if reclaimed_tokens == 0 {
            return false;
        }
        let cw = self.state.sampling_config.context_window;
        let high_pressure = effective_tokens >= high_pressure_prune_tokens(cw);
        high_pressure || reclaimed_tokens >= min_prune_savings_tokens(cw)
    }

    /// Update token deltas and advance the hysteresis watermark after an in-place prune commits.
    pub(super) fn record_committed_prune(&mut self, effective_tokens: u64, reclaimed_tokens: u64) {
        let prev_added = self.state.estimated_tokens_since_model;
        self.state.estimated_tokens_since_model = prev_added.saturating_sub(reclaimed_tokens);
        let leftover = reclaimed_tokens.saturating_sub(prev_added);
        self.state.pruned_tokens_since_model = self
            .state
            .pruned_tokens_since_model
            .saturating_add(leftover);
        let cw = self.state.sampling_config.context_window;
        let trigger = cw.get() / 2;
        let post_prune = effective_tokens.saturating_sub(reclaimed_tokens);
        self.state.next_prune_tokens = Some(
            post_prune
                .saturating_add(prune_step_tokens(cw))
                .max(trigger),
        );
    }

    /// Run batch tool-result pruning against canonical conversation and commit in place
    /// when the watermark and savings gate pass. Leaves `self.state.conversation` completely
    /// untouched otherwise so the KV prefix stays byte-stable.
    fn maybe_commit_tool_result_pruning(&mut self) {
        if !self.pruning_config.enabled {
            return;
        }
        let effective_tokens = self.effective_pruning_tokens();
        if !self.should_check_pruning(effective_tokens) {
            return;
        }

        let before_est = super::state::estimate_conversation_tokens(&self.state.conversation);
        let mut candidate = self.state.conversation.clone();
        let changed = prune_conversation(&mut candidate, &self.pruning_config);
        if changed == 0 {
            return;
        }
        let after_est = super::state::estimate_conversation_tokens(&candidate);
        let reclaimed = before_est.saturating_sub(after_est);
        if !self.prune_savings_justify_commit(effective_tokens, reclaimed) {
            return;
        }

        let mut replacement = Some(candidate);
        self.rewrite_history(HistoryRewrite::RetainedPrune, |conversation| {
            if let Some(next) = replacement.take() {
                *conversation = next;
            }
            changed
        });
        self.record_committed_prune(effective_tokens, reclaimed);
        tracing::debug!(
            pruned_items = changed,
            reclaimed_tokens = reclaimed,
            effective_tokens,
            next_prune_tokens = ?self.state.next_prune_tokens,
            "ChatState: committed in-place tool-result batch prune"
        );
    }

    /// Read-only preview of what `build_conversation_request` would prune right now.
    /// Does not mutate actor state (used by compaction input preparation).
    pub(super) fn prune_items_for_turn_request(
        &self,
        items: Vec<ConversationItem>,
    ) -> Vec<ConversationItem> {
        if !self.pruning_config.enabled {
            return items;
        }
        let effective_tokens = self.effective_pruning_tokens();
        if !self.should_check_pruning(effective_tokens) {
            return items;
        }

        let before_est = super::state::estimate_conversation_tokens(&items);
        let mut candidate = items.clone();
        let changed = prune_conversation(&mut candidate, &self.pruning_config);
        if changed == 0 {
            return items;
        }
        let after_est = super::state::estimate_conversation_tokens(&candidate);
        let reclaimed = before_est.saturating_sub(after_est);
        if !self.prune_savings_justify_commit(effective_tokens, reclaimed) {
            return items;
        }
        candidate
    }
}

// ============================================================================
// Pruning (standalone functions, no actor state needed)
// ============================================================================

/// Whether a conversation item counts as a real user-turn boundary for pruning age.
///
/// Synthetic mid-turn `User` items (`SystemReminder`, `Interjection`, `StopHookFeedback`,
/// `WorkingDirectorySwitch`, `LengthContinue`, etc.) with `prompt_index: None` do not start
/// a new turn and must never shift `turn_from_end`.
pub(super) fn is_turn_boundary_user(item: &ConversationItem) -> bool {
    matches!(
        item,
        ConversationItem::User(u) if u.synthetic_reason.is_human() || u.prompt_index.is_some()
    )
}

/// Check whether pruning should run based on context utilization.
///
/// Returns `true` when `total_tokens` exceeds 50% of `context_window`.
pub(crate) fn should_prune(total_tokens: u64, context_window: NonZeroU64) -> bool {
    total_tokens > context_window.get() / 2
}

/// Hysteresis step between consecutive batch prunes (10% of `context_window`).
pub(crate) fn prune_step_tokens(context_window: NonZeroU64) -> u64 {
    (context_window.get() / 10).max(1)
}

/// Minimum estimated token savings required before busting the KV prefix cache
/// (5% of `context_window`), unless context utilization is under high pressure.
pub(crate) fn min_prune_savings_tokens(context_window: NonZeroU64) -> u64 {
    (context_window.get() / 20).max(1)
}

/// High-pressure threshold (75% of `context_window`) above which any positive
/// token reclamation is worthwhile even if below `min_prune_savings_tokens`.
pub(crate) fn high_pressure_prune_tokens(context_window: NonZeroU64) -> u64 {
    ((u128::from(context_window.get()) * 3) / 4) as u64
}

/// Usable context ceiling before completion reserve, floored at `high_pressure_prune_tokens`
/// and capped at `context_window`. Reaching this limit bypasses any active `next_prune_tokens`
/// watermark so hysteresis never prevents pruning near context overflow.
pub(crate) fn usable_context_limit(
    context_window: NonZeroU64,
    max_completion_tokens: Option<u32>,
) -> u64 {
    let cw = context_window.get();
    let reserve = u64::from(max_completion_tokens.unwrap_or(0));
    cw.saturating_sub(reserve)
        .max(high_pressure_prune_tokens(context_window))
        .min(cw)
}

/// Prune old, large tool results from the conversation in place.
/// Turn age is estimated by walking backward and counting real turn-boundary `User` items.
/// Returns the number of tool results modified.
pub(crate) fn prune_conversation(
    conversation: &mut [ConversationItem],
    config: &PruningConfig,
) -> usize {
    if !config.enabled {
        return 0;
    }

    let mut pruned = 0usize;
    let mut turn_from_end: usize = 0;
    let mut seen_first_user = false;
    let soft_trim_overhead = config
        .soft_trim_head
        .saturating_add(config.soft_trim_tail)
        .saturating_add(SOFT_TRIM_SEPARATOR.chars().count());

    for item in conversation.iter_mut().rev() {
        if is_turn_boundary_user(item) {
            if seen_first_user {
                turn_from_end += 1;
            }
            seen_first_user = true;
            continue;
        }

        let ConversationItem::ToolResult(tool_result) = item else {
            continue;
        };

        // Never prune recent turns.
        if turn_from_end < config.keep_last_n_turns {
            continue;
        }

        // Hard clear: very old tool results → replace entirely.
        if turn_from_end >= config.hard_clear_age_turns {
            if tool_result.content.as_ref() != HARD_CLEAR_PLACEHOLDER {
                tool_result.content = std::sync::Arc::<str>::from(HARD_CLEAR_PLACEHOLDER);
                pruned += 1;
            }
            continue;
        }

        // Soft trim: large tool results → keep head + tail.
        let content_len = tool_result.content.chars().count();
        if content_len > config.soft_trim_threshold && content_len > soft_trim_overhead {
            let head = safe_char_slice(&tool_result.content, 0, config.soft_trim_head);
            let tail = safe_char_slice_tail(&tool_result.content, config.soft_trim_tail);
            tool_result.content =
                std::sync::Arc::<str>::from(format!("{head}{SOFT_TRIM_SEPARATOR}{tail}"));
            pruned += 1;
        }
    }

    pruned
}

// ============================================================================
// String helpers
// ============================================================================

fn safe_char_slice(s: &str, start: usize, count: usize) -> String {
    s.chars().skip(start).take(count).collect()
}

fn safe_char_slice_tail(s: &str, count: usize) -> String {
    let total = s.chars().count();
    if count >= total {
        return s.to_string();
    }
    s.chars().skip(total - count).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use xai_grok_sampling_types::{SyntheticReason, UserItem};

    #[test]
    fn should_prune_gating() {
        let cw = NonZeroU64::new(10000).unwrap();
        assert!(!should_prune(1000, cw)); // 10%
        assert!(should_prune(6000, cw)); // 60%
        assert!(!should_prune(5000, cw)); // 50% exact (> not >=)
    }

    #[test]
    fn prune_hysteresis_and_savings_thresholds() {
        let cw = NonZeroU64::new(100_000).unwrap();
        assert_eq!(prune_step_tokens(cw), 10_000);
        assert_eq!(min_prune_savings_tokens(cw), 5_000);
        assert_eq!(high_pressure_prune_tokens(cw), 75_000);
        assert_eq!(usable_context_limit(cw, None), 100_000);
        assert_eq!(usable_context_limit(cw, Some(10_000)), 90_000);
        assert_eq!(usable_context_limit(cw, Some(50_000)), 75_000);

        let tiny = NonZeroU64::new(1).unwrap();
        assert_eq!(prune_step_tokens(tiny), 1);
        assert_eq!(min_prune_savings_tokens(tiny), 1);
        assert_eq!(usable_context_limit(tiny, None), 1);
    }

    #[test]
    fn prune_disabled_is_noop() {
        let mut conv = vec![ConversationItem::tool_result("c1", "x".repeat(10_000))];
        let config = PruningConfig {
            enabled: false,
            ..Default::default()
        };
        assert_eq!(prune_conversation(&mut conv, &config), 0);
        let [ConversationItem::ToolResult(tr)] = conv.as_slice() else {
            panic!("expected one tool result: {conv:?}")
        };
        assert_eq!(tr.content.len(), 10_000);
    }

    #[test]
    fn turn_boundary_excludes_unindexed_synthetic_users() {
        use xai_grok_sampling_types::ContentPart;

        let make_user = |text: &str, reason: SyntheticReason, prompt_index: Option<usize>| {
            ConversationItem::User(UserItem {
                content: vec![ContentPart::Text { text: text.into() }],
                synthetic_reason: reason,
                prompt_index,
                ..Default::default()
            })
        };

        assert!(is_turn_boundary_user(&ConversationItem::user("hi")));
        assert!(is_turn_boundary_user(&make_user(
            "task done",
            SyntheticReason::TaskCompleted,
            Some(3),
        )));

        for reason in [
            SyntheticReason::SystemReminder,
            SyntheticReason::Interjection,
            SyntheticReason::StopHookFeedback,
            SyntheticReason::WorkingDirectorySwitch,
            SyntheticReason::LengthContinue,
            SyntheticReason::AutoRecovery,
        ] {
            assert!(
                !is_turn_boundary_user(&make_user("synthetic", reason.clone(), None)),
                "synthetic reason {reason:?} with prompt_index=None must not be a turn boundary"
            );
        }
    }

    #[test]
    fn prune_conversation_ignores_synthetic_mid_turn_users() {
        use xai_grok_sampling_types::ContentPart;

        let make_synthetic = |reason: SyntheticReason| {
            ConversationItem::User(UserItem {
                content: vec![ContentPart::Text {
                    text: "mid-turn synthetic".into(),
                }],
                synthetic_reason: reason,
                prompt_index: None,
                ..Default::default()
            })
        };

        let mut conv = vec![
            ConversationItem::user("q0"),
            ConversationItem::assistant("a0"),
            ConversationItem::tool_result("c0", "x".repeat(10_000)),
            make_synthetic(SyntheticReason::SystemReminder),
            make_synthetic(SyntheticReason::Interjection),
            make_synthetic(SyntheticReason::StopHookFeedback),
            make_synthetic(SyntheticReason::WorkingDirectorySwitch),
            make_synthetic(SyntheticReason::LengthContinue),
            ConversationItem::user("q1"),
            ConversationItem::assistant("a1"),
            ConversationItem::tool_result("c1", "y".repeat(10_000)),
        ];
        let config = PruningConfig {
            keep_last_n_turns: 2,
            soft_trim_threshold: 4_000,
            soft_trim_head: 20,
            soft_trim_tail: 20,
            hard_clear_age_turns: 5,
            ..Default::default()
        };

        // Only 2 real user turns exist (q0, q1), so c0 has turn_from_end=0 < keep_last_n_turns=2.
        // Without ignoring synthetic users, the 5 synthetic items would push turn_from_end to 5 and hard-clear c0!
        assert_eq!(prune_conversation(&mut conv, &config), 0);
        let Some(ConversationItem::ToolResult(tr0)) = conv.get(2) else {
            panic!("expected tool result at index 2");
        };
        assert_eq!(tr0.content.len(), 10_000);
    }
}
