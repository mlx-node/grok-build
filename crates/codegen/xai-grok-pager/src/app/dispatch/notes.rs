//! Btw and recap dispatchers.

use super::ctx::NO_SESSION_NOTICE;
use agent_client_protocol as acp;

use crate::app::actions::Effect;
use crate::app::agent::AgentId;
use crate::app::app_view::{ActiveView, AppView};
use crate::scrollback::block::RenderBlock;
use crate::scrollback::blocks::SessionEvent;

/// Send a /btw side question.
/// Bypasses the prompt queue, so it works even while the agent is mid-turn.
/// Fires an ACP ext method and shows a loading overlay.
pub(super) fn dispatch_send_btw(
    app: &mut AppView,
    question: String,
    images: Vec<crate::prompt_images::PastedImage>,
) -> Vec<Effect> {
    // Drop deletes staged and session files. A side question does not keep them.
    let images = BtwImages::new(images);
    // Slash submit strips image chips before the command runs. Put `[Image]`
    // back so the panel title shows the attachment.
    let question = question_with_image_chips(&question, images.as_slice());
    let ActiveView::Agent(id) = app.active_view else {
        return vec![];
    };
    let minimal = app.screen_mode.is_minimal();
    let (session_id, minimal_request_id, cwd) = {
        let Some(agent) = app.agents.get_mut(&id) else {
            return vec![];
        };
        let Some(session_id) = agent.session.session_id.clone() else {
            if minimal {
                agent
                    .scrollback
                    .push_block(crate::scrollback::block::RenderBlock::system(
                        NO_SESSION_NOTICE,
                    ));
            } else {
                agent.show_toast(NO_SESSION_NOTICE);
            }
            return vec![];
        };
        let cwd = std::path::PathBuf::from(&agent.session.cwd);

        // Composer clearing belongs to the submit funnel: `dispatch_send_prompt_inner` clears it when `consume_input` is set
        // Draft-preserving callers (the palette, an edited queue row) keep theirs
        let minimal_request_id = if minimal {
            Some(crate::minimal_api::start_minimal_btw(
                agent,
                question.clone(),
            ))
        } else {
            agent.clear_btw_owned_selection();
            agent.btw_state = Some(crate::views::btw_overlay::BtwOverlayState::Loading {
                question: question.clone(),
            });
            // Prompt keeps focus while the answer is in flight (panel focuses on Done).
            agent.btw_focused = false;
            None
        };
        (session_id, minimal_request_id, cwd)
    };

    vec![Effect::SendBtw {
        agent_id: id,
        session_id,
        question,
        images: images.into_inner(),
        cwd,
        minimal_request_id,
    }]
}

/// Owns `/btw` attachments until they are handed to the send effect.
/// Drop unlinks staged temps and session copies.
struct BtwImages(Vec<crate::prompt_images::PastedImage>);

impl BtwImages {
    fn new(images: Vec<crate::prompt_images::PastedImage>) -> Self {
        Self(images)
    }

    fn as_slice(&self) -> &[crate::prompt_images::PastedImage] {
        &self.0
    }

    fn into_inner(mut self) -> Vec<crate::prompt_images::PastedImage> {
        std::mem::take(&mut self.0)
    }
}

/// Prefix a single `[Image]` chip. The `/btw` title does not number attachments.
/// Text-only questions are returned unchanged so newlines survive.
fn question_with_image_chips(
    question: &str,
    images: &[crate::prompt_images::PastedImage],
) -> String {
    if images.is_empty() {
        return question.to_string();
    }
    let question = strip_numbered_image_chips(question.trim());
    if question.contains("[Image]") {
        return question;
    }
    if question.is_empty() {
        "[Image]".to_string()
    } else {
        format!("[Image] {question}")
    }
}

/// Remove `[Image #N]` tokens without collapsing newlines.
fn strip_numbered_image_chips(question: &str) -> String {
    let mut out = String::new();
    let mut rest = question;
    while let Some(start) = rest.find("[Image #") {
        out.push_str(&rest[..start]);
        let after = &rest[start + "[Image #".len()..];
        let Some(end) = after.find(']') else {
            out.push_str(&rest[start..]);
            return out;
        };
        rest = &after[end + 1..];
        if out.ends_with(' ') && rest.starts_with(' ') {
            rest = rest.trim_start_matches(' ');
        }
    }
    out.push_str(rest);
    out
}

impl Drop for BtwImages {
    fn drop(&mut self) {
        crate::prompt_images::drain_and_cleanup(
            crate::prompt_images::SessionPathPolicy::Delete,
            &mut self.0,
        );
    }
}

/// Side-question payload cap. Matches the per-image send limit so one screenshot
/// under 50MB is never dropped; extra images past this total are omitted.
const BTW_IMAGE_AGGREGATE_CAP: usize = 50_000_000;

pub(crate) struct BtwImageEncode {
    pub blocks: Option<Vec<acp::ContentBlock>>,
    /// Every attachment that did not encode: the aggregate-cap drops plus the unreadable ones.
    pub omitted: usize,
    /// Attachments the aggregate cap dropped before any load was attempted.
    pub omitted_by_cap: usize,
    /// Display numbers of attachments whose bytes could not be loaded (a subset of `omitted`).
    pub skipped_display_numbers: Vec<usize>,
}

/// Encode composer images into `x.ai/btw` content blocks.
/// `blocks: None` keeps the text-only wire. `omitted` is how many attachments did not encode.
/// Caller unlinks the image files after this returns.
pub(crate) fn encode_btw_images(
    question: &str,
    images: &[crate::prompt_images::PastedImage],
    cwd: &std::path::Path,
) -> BtwImageEncode {
    if images.is_empty() {
        return BtwImageEncode {
            blocks: None,
            omitted: 0,
            omitted_by_cap: 0,
            skipped_display_numbers: Vec::new(),
        };
    }
    let kept = images_within_aggregate_cap(images);
    let omitted_by_cap = images.len() - kept.len();
    if kept.is_empty() {
        return BtwImageEncode {
            blocks: None,
            omitted: images.len(),
            omitted_by_cap,
            skipped_display_numbers: Vec::new(),
        };
    }
    let build = crate::prompt_images::build_content_blocks_with_workspace_report_ref(
        question.to_string(),
        &kept,
        Some(cwd),
    );
    let produced = build
        .blocks
        .iter()
        .filter(|block| matches!(block, acp::ContentBlock::Image(_)))
        .count();
    let omitted = omitted_by_cap + build.skipped_display_numbers.len();
    BtwImageEncode {
        blocks: (produced > 0).then_some(build.blocks),
        omitted,
        omitted_by_cap,
        skipped_display_numbers: build.skipped_display_numbers,
    }
}

fn images_within_aggregate_cap(
    images: &[crate::prompt_images::PastedImage],
) -> Vec<crate::prompt_images::PastedImage> {
    let mut kept = Vec::new();
    let mut total = 0usize;
    for image in images {
        let size = image.byte_len;
        if total.saturating_add(size) > BTW_IMAGE_AGGREGATE_CAP {
            tracing::warn!(
                bytes = size,
                total,
                cap = BTW_IMAGE_AGGREGATE_CAP,
                "skipping /btw image: aggregate payload cap"
            );
            continue;
        }
        total += size;
        kept.push(image.clone());
    }
    kept
}

/// Toast when a manual `/recap` produces no summary.
/// Empty sessions get a clear empty-state message; anything else (model failure, empty summary, etc.) keeps the generic failure toast.
pub(crate) fn recap_unavailable_toast(has_user_messages: bool) -> &'static str {
    if has_user_messages {
        "Couldn't generate recap"
    } else {
        "No messages yet"
    }
}

/// Whether scrollback already has a user prompt.
/// Scans entries rather than `turn_count` so it stays correct during `begin_batch`/`end_batch` session load.
/// There `push` defers `rebuild_turns`, so `turn_count` can stay 0 while replayed prompts are already present.
pub(crate) fn scrollback_has_user_messages(
    scrollback: &crate::scrollback::state::ScrollbackState,
) -> bool {
    scrollback
        .iter_entries()
        .any(|(_, entry)| entry.block.is_user_prompt())
}

/// Request a session recap.
/// Bypasses the prompt queue, so it works even while the agent is mid-turn.
/// The auto path is best-effort and silently no-ops without an active session.
pub(super) fn dispatch_send_recap(app: &mut AppView, auto: bool) -> Vec<Effect> {
    let ActiveView::Agent(id) = app.active_view else {
        return vec![];
    };
    let Some(agent) = app.agents.get_mut(&id) else {
        return vec![];
    };

    // The shell is authoritative (remote settings, config, env)
    // Skip client requests entirely when the feature is off so we never hit `x.ai/recap`
    if !app.session_recap_available {
        if !auto {
            agent.show_toast("Session recap is not enabled");
        }
        return vec![];
    }

    let Some(session_id) = agent.session.session_id.clone() else {
        if !auto {
            agent.show_toast(NO_SESSION_NOTICE);
        }
        return vec![];
    };

    if !auto {
        agent.prompt.set_text("");
        // Nothing to summarize yet: show a clear empty-state toast instead of a spinner that ends in "Couldn't generate recap"
        // Skip the short-circuit while session replay is still loading (prompts may not have arrived yet)
        // Prefer an entry scan over `turn_count()` so mid-batch resume (deferred `rebuild_turns`) still sees history
        if !agent.session.loading_replay && !scrollback_has_user_messages(&agent.scrollback) {
            agent.show_toast(recap_unavailable_toast(false));
            return vec![];
        }
        // Show an immediate loading block with the animated "running" sidebar so the user has feedback that a recap is being generated
        // The `SessionRecap` handler fills this entry in and stops the animation
        // Reuse an existing in-flight loading block instead of stacking spinners when `/recap` is pressed repeatedly
        let already_loading = agent.pending_recap_entry.is_some_and(|eid| {
            agent
                .scrollback
                .get_by_id(eid)
                .is_some_and(|entry| entry.is_running)
        });
        if !already_loading {
            let entry_id =
                agent
                    .scrollback
                    .push(crate::scrollback::entry::ScrollbackEntry::running(
                        RenderBlock::session_event(SessionEvent::Recap {
                            summary: String::new(),
                            auto: false,
                        }),
                    ));
            agent.pending_recap_entry = Some(entry_id);
        }
    } else {
        // Retry backoff only: do not consume the away period on dispatch
        // The shell often no-ops auto recap until at least 3 min since the last main turn
        // mark_recap_shown runs when any SessionRecap arrives (auto or manual `/recap`)
        app.notification_service
            .focus_tracker
            .note_auto_recap_attempt();
    }

    vec![Effect::SendRecap { session_id, auto }]
}

// TaskResult handlers.

pub(super) fn handle_btw_response(
    app: &mut AppView,
    agent_id: AgentId,
    result: Result<String, String>,
    minimal_request_id: Option<uuid::Uuid>,
    image_notice: Option<String>,
    skipped_image_numbers: &[usize],
) -> Vec<Effect> {
    if let Some(agent) = app.agents.get_mut(&agent_id) {
        use crate::views::btw_overlay::BtwOverlayState;
        if let Some(request_id) = minimal_request_id {
            // A dismissed or stale request ignores the answer. Don't toast either.
            if crate::minimal_api::finish_minimal_btw(agent, request_id, result) {
                app.pending_image_notices.extend(image_notice);
                app.pending_image_notices
                    .extend(agent.skipped_image_send_notice(skipped_image_numbers));
            }
            return vec![];
        }
        // Cap drops and read failures are disjoint sets; the flush shows them as one message.
        app.pending_image_notices.extend(image_notice);
        app.pending_image_notices
            .extend(agent.skipped_image_send_notice(skipped_image_numbers));
        let question = match &agent.btw_state {
            Some(BtwOverlayState::Loading { question }) => question.clone(),
            _ => String::new(),
        };
        match result {
            Ok(response) => {
                // Answer arrived: show it (until Esc) and focus the panel so Up/Down scroll it until the user returns to the prompt
                agent.btw_state = Some(BtwOverlayState::done(question, response));
                agent.btw_focused = true;
            }
            Err(error) => {
                // Error stays until Esc; nothing to scroll, keep prompt focus.
                agent.btw_state = Some(BtwOverlayState::Error { question, error });
                agent.btw_focused = false;
            }
        }
    }
    vec![]
}
