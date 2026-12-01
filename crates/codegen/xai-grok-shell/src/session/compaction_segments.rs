//! Shell-side dispatch on [`CompactionMode`].
//! Split into two methods so the write isn't hidden behind a text-producing name.
//!
//! Layering (do NOT collapse): the mode decision and hint text sit in [`CompactionMode`].
//! The markdown render sits in `xai-compaction-transcript`, disk I/O in `StorageAdapter`.
use super::SessionActor;
use crate::extensions::notification::CompactionSegmentFile;
use xai_chat_state::CompactionMode;
use xai_chat_state::compaction_utils::format_compact_summary;
use xai_compaction_transcript::COMPACTION_DIR;
use xai_grok_sampling_types::ConversationItem;
impl SessionActor {
    /// Build the per-segment store payload (`Segments` only; `None` for `Summary` and `Transcript`).
    /// Storage assigns the index and renders the markdown once the caller commits and enqueues it.
    pub(crate) fn build_compaction_segment(
        &self,
        simplified_messages: &[ConversationItem],
        summary: &str,
    ) -> Option<CompactionSegmentFile> {
        let detail = self.compaction.compaction_mode.segment_detail()?;
        let cleaned_summary = format_compact_summary(summary);
        let timestamp = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
        Some(CompactionSegmentFile {
            items: simplified_messages.to_vec(),
            summary: cleaned_summary,
            detail,
            timestamp,
        })
    }
    /// Pointer appended to the summary: where pre-compaction history lives (`updates.jsonl` for `Transcript`, the `compaction/` store otherwise).
    /// No writes; pair with [`SessionActor::build_compaction_segment`].
    pub(crate) fn transcript_hint(&self) -> Option<String> {
        let mode = self.compaction.compaction_mode;
        let location = match mode {
            CompactionMode::Summary => None,
            CompactionMode::Transcript => self.get_transcript_path(),
            CompactionMode::Segments(_) => Some(
                crate::session::persistence::session_dir(&self.session_info)
                    .join(COMPACTION_DIR)
                    .to_string_lossy()
                    .into_owned(),
            ),
        };
        mode.transcript_hint(location.as_deref())
    }
}
