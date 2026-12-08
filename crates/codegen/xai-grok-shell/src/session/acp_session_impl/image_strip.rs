//! Shell policy for sampler image strips: which strips may rewrite stored history, when, and what the user is told.
//!
//! - Only `ServerRejected` with unambiguous blame (exactly one unique URL in the rejected request), or any strip
//!   when the catalog says the model the request was sent to takes no images, may touch history.
//!   The server's verdict names the request, not an image; a text-only model makes every image the cause.
//!   That verdict is captured at submit ([`StreamOwnership::text_only`]), so a model switch mid-request cannot change it.
//! - The rewrite waits for that request to terminal (`Completed` or `Failed`). The write is awaited
//!   before the drain barrier releases so the next prompt cannot reread the image. Heuristic strips stay request-local
//!   unless the model takes no images.
//! - The backup is asked first and the live history is stripped only once it exists; the write is acknowledged
//!   from disk ([`StripOutcome`]); only `Applied` claims the stored conversation changed.
//! - Scope: `chat_history.jsonl` only.
//!   A rebuild replaying `updates.jsonl` (e.g. a remote pull) restores the image and pays one more strip cycle.

use xai_chat_state::StripOutcome;
use xai_grok_sampler::{RequestId, StripReason};

use crate::extensions::notification::SessionUpdate as XaiSessionUpdate;
use crate::session::acp_session::{PendingImageStrip, SessionActor, StreamOwnership};
use crate::session::persistence::PersistenceMsg;

const MAX_PENDING_IMAGE_STRIPS: usize = 16;

fn enforce_pending_image_strip_bound(
    pending: &mut std::collections::HashMap<RequestId, PendingImageStrip>,
    preferred: Option<&RequestId>,
) {
    if pending.len() <= MAX_PENDING_IMAGE_STRIPS {
        return;
    }
    let applying = pending.values().filter(|strip| strip.applying).count();
    let preferred_slots =
        usize::from(preferred.is_some_and(|request_id| {
            pending.get(request_id).is_some_and(|strip| !strip.applying)
        }));
    let remaining = MAX_PENDING_IMAGE_STRIPS
        .saturating_sub(applying)
        .saturating_sub(preferred_slots);
    let other_url_limit = pending
        .iter()
        .filter(|(request_id, strip)| {
            !strip.applying
                && !strip.urls.is_empty()
                && preferred.is_none_or(|preferred| preferred != *request_id)
        })
        .count()
        .min(remaining);
    let other_placeholder_limit = remaining.saturating_sub(other_url_limit);
    let mut retained_urls = 0usize;
    let mut retained_placeholders = 0usize;
    let before = pending.len();
    pending.retain(|request_id, strip| {
        strip.applying
            || preferred == Some(request_id)
            || if strip.urls.is_empty() {
                let retain = retained_placeholders < other_placeholder_limit;
                retained_placeholders += usize::from(retain);
                retain
            } else {
                let retain = retained_urls < other_url_limit;
                retained_urls += usize::from(retain);
                retain
            }
    });
    tracing::warn!(
        maximum = MAX_PENDING_IMAGE_STRIPS,
        applying,
        dropped = before.saturating_sub(pending.len()),
        "dropping excess timed-out image strips after pending-state bound was exceeded"
    );
}

fn timed_out_placeholder(ownership: &StreamOwnership) -> PendingImageStrip {
    PendingImageStrip {
        urls: Vec::new(),
        timed_out: true,
        applying: false,
        text_only: ownership.text_only,
        history_len: ownership.history_len,
    }
}

impl SessionActor {
    pub(crate) fn should_defer_image_strip(
        text_only: bool,
        stripped_urls: &[std::sync::Arc<str>],
        reason: &StripReason,
    ) -> bool {
        let Some(first) = stripped_urls.first() else {
            return false;
        };
        if text_only {
            return true;
        }
        reason == &StripReason::ServerRejected
            && stripped_urls
                .iter()
                .all(|url| url.as_ref() == first.as_ref())
    }

    /// The verdict captured when the request was submitted, kept by its pending strip once ownership ends.
    pub(crate) fn request_model_is_text_only(&self, request_id: &RequestId) -> bool {
        self.submitted_request(request_id).0
    }

    /// The verdict and history length captured at submit; an unknown request strips nothing.
    fn submitted_request(&self, request_id: &RequestId) -> (bool, usize) {
        if let Some(ownership) = self.turn_stream_drained.lock().get(request_id) {
            return (ownership.text_only, ownership.history_len);
        }
        self.pending_image_strip
            .lock()
            .get(request_id)
            .map_or((false, 0), |strip| (strip.text_only, strip.history_len))
    }

    /// Drop abandoned strips at a turn boundary while retaining timed-out requests whose terminal event still owes one request-scoped side effect.
    pub(crate) fn retain_timed_out_image_strips_for_new_turn(&self) {
        let ownership = self.turn_stream_drained.lock();
        let mut pending = self.pending_image_strip.lock();
        pending.retain(|request_id, strip| match ownership.get(request_id) {
            Some(o) if o.waiter.is_none() => {
                strip.timed_out = true;
                true
            }
            Some(_) => false,
            None => strip.timed_out || strip.applying,
        });
        for (request_id, o) in ownership.iter().filter(|(_, o)| o.waiter.is_none()) {
            pending
                .entry(request_id.clone())
                .or_insert_with(|| timed_out_placeholder(o));
            enforce_pending_image_strip_bound(&mut pending, Some(request_id));
        }
    }

    /// Drop the ordering waiter while retaining request-scoped strip ownership.
    pub(crate) fn mark_stream_drain_timed_out(&self, request_id: &RequestId) {
        let mut ownership = self.turn_stream_drained.lock();
        let Some(o) = ownership.get_mut(request_id) else {
            return;
        };
        o.waiter.take();
        let mut pending = self.pending_image_strip.lock();
        pending
            .entry(request_id.clone())
            .or_insert_with(|| timed_out_placeholder(o))
            .timed_out = true;
        enforce_pending_image_strip_bound(&mut pending, Some(request_id));
    }

    /// Relinquish normal stream ownership immediately when cancellation claims a turn.
    /// Retain only work still owned by a timeout from older turns; late events for the cancelled request are otherwise stale.
    pub(crate) fn cancel_active_sampling_requests(&self) {
        self.close_stream_apply_span_any();
        {
            let mut ownership = self.turn_stream_drained.lock();
            let mut cancelled = self.cancelled_sampling_requests.lock();
            for (request_id, _) in ownership.drain() {
                cancelled.record(request_id);
            }
        }
        self.pending_image_strip
            .lock()
            .retain(|_, strip| strip.timed_out || strip.applying);
    }

    /// Invalidate queued strip work synchronously when rewind claims history.
    pub(crate) fn cancel_pending_image_strips_for_rewind(&self) {
        self.pending_image_strip.lock().clear();
    }

    /// Wait for any active strip write before validating and restoring history.
    pub(crate) async fn prepare_image_strips_for_rewind(
        &self,
    ) -> tokio::sync::OwnedRwLockWriteGuard<()> {
        self.image_strip_rewrite_barrier.lock_rewind().await
    }

    /// Handle `SamplingEvent::ImagesStripped`: buffer a persistable strip for [`Self::apply_pending_image_strip`].
    /// A request-local strip instead notifies the user immediately.
    pub(crate) async fn handle_images_stripped(
        &self,
        request_id: RequestId,
        stripped_urls: Vec<std::sync::Arc<str>>,
        reason: StripReason,
    ) {
        let stripped = stripped_urls.len();
        // Blame is judged on unique URLs: the same image attached twice is still one suspect
        // Distinct images are ambiguous, so the strip stays request-local, unless the model takes no images at all
        let (text_only, history_len) = self.submitted_request(&request_id);
        let persist_deferred = Self::should_defer_image_strip(text_only, &stripped_urls, &reason);
        let mut unique = stripped_urls;
        unique.sort();
        unique.dedup();
        if persist_deferred {
            let mut pending = self.pending_image_strip.lock();
            let timed_out = pending
                .get(&request_id)
                .is_some_and(|strip| strip.timed_out);
            pending.insert(
                request_id.clone(),
                PendingImageStrip {
                    urls: unique,
                    timed_out,
                    applying: false,
                    text_only,
                    history_len,
                },
            );
            enforce_pending_image_strip_bound(&mut pending, Some(&request_id));
        }
        xai_grok_telemetry::unified_log::warn(
            "shell.turn.images_stripped",
            Some(self.session_info.id.0.as_ref()),
            Some(serde_json::json!({
                "sampler_request_id": request_id.as_str(),
                "stripped": stripped,
                "reason": reason.as_ref(),
                "persist_deferred": persist_deferred,
            })),
        );
        if !persist_deferred {
            // Request-local only: tell the user now, on the same channel as load-time image drops, rendered as a system scrollback note
            self.send_xai_notification(XaiSessionUpdate::ImageDropped {
                notes: vec![format!(
                    "This request failed over its images (or was too large); \
                     {stripped} image(s) were left out of the retry."
                )],
            })
            .await;
        }
    }

    /// Persist a buffered strip (`ServerRejected`, or any strip on a text-only model) once the stripped retry terminals
    /// (`Completed` or `Failed`).
    pub(crate) async fn apply_pending_image_strip(&self, request_id: &RequestId) {
        // Acquire rewrite ownership before claiming URLs
        // Rewind either clears queued work first, or waits until this proven strip finishes
        let _rewrite_guard = self.image_strip_rewrite_barrier.lock_strip().await;
        let (urls, text_only, history_len) = {
            let mut pending = self.pending_image_strip.lock();
            let Some(strip) = pending.get_mut(request_id) else {
                return;
            };
            if strip.urls.is_empty() {
                if !strip.applying {
                    pending.remove(request_id);
                }
                return;
            }
            strip.applying = true;
            (
                std::mem::take(&mut strip.urls),
                strip.text_only,
                strip.history_len,
            )
        };
        // Chat-state strips its live history before it writes; without a backup first, a failed backup would
        // leave that history stripped for later requests and for the next ordinary rewrite to save
        let outcome = match self.backup_chat_history_before_strip().await {
            Ok(()) => Some(
                self.chat_state_handle
                    .strip_conversation_images(urls, history_len)
                    .await,
            ),
            Err(error) => {
                tracing::warn!(?error, "image strip skipped: history backup failed");
                None
            }
        };
        let still_owned = self
            .pending_image_strip
            .lock()
            .remove(request_id)
            .is_some_and(|strip| strip.applying);
        if !still_owned {
            return;
        }
        let (outcome_label, persisted) = match outcome {
            Some(StripOutcome::Applied { stripped }) => ("applied", stripped),
            Some(StripOutcome::NoMatch) => ("no_match", 0),
            Some(StripOutcome::WriteFailed { .. }) => ("write_failed", 0),
            Some(StripOutcome::ActorUnavailable) => ("actor_unavailable", 0),
            None => ("backup_failed", 0),
        };
        xai_grok_telemetry::unified_log::warn(
            "shell.turn.images_strip_persisted",
            Some(self.session_info.id.0.as_ref()),
            Some(serde_json::json!({
                "sampler_request_id": request_id.as_str(),
                "outcome": outcome_label,
                "persisted": persisted,
            })),
        );
        // Every outcome answered without the user's image, so every outcome says so
        // Only `Applied` may also claim the stored conversation changed (a failed or missed write leaves the image on disk)
        let notes = match outcome {
            Some(StripOutcome::Applied { stripped }) if text_only => {
                vec![format!(
                    "The current model does not take images, so {stripped} image(s) were \
                     removed from the conversation. Re-attach them after switching to a model \
                     that takes images."
                )]
            }
            Some(StripOutcome::Applied { .. }) => vec![
                "The server could not process an image, so it was removed from \
                 the conversation. Re-attach it if it is still needed."
                    .to_string(),
            ],
            Some(
                StripOutcome::NoMatch
                | StripOutcome::WriteFailed { .. }
                | StripOutcome::ActorUnavailable,
            )
            | None => vec![
                "The server could not process an image, so it was left out of \
                 this request."
                    .to_string(),
            ],
        };
        self.send_xai_notification(XaiSessionUpdate::ImageDropped { notes })
            .await;
    }

    /// Ask the session store for the pre-strip backup; a closed store or a lost ack is a failed backup.
    async fn backup_chat_history_before_strip(&self) -> std::io::Result<()> {
        let (respond_to, ack) = tokio::sync::oneshot::channel();
        self.notifications
            .persistence_tx
            .send(PersistenceMsg::BackupChatHistoryBeforeStripAndAck { respond_to })
            .map_err(|_| std::io::Error::other("session persistence actor unavailable"))?;
        ack.await
            .map_err(|_| std::io::Error::other("strip backup acknowledgement dropped"))?
    }
}
