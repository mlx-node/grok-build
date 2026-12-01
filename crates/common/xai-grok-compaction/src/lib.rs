//! Transport-agnostic full-replace compaction sampling and reminder helpers.
//!
//! Host-specific trigger wiring, transport, input-ladder sizing, history
//! assembly, persistence / replay / rewind, state commit, and metrics backends
//! stay in the product host (for example `xai-grok-shell`).
//!
//! The crate depends on **neither** a conversation-type crate nor
//! `xai-grok-sampling-types`. It is decoupled from the host through a small
//! set of trait seams:
//!
//! - [`CompactionSampler`] — the LLM call.
//! - [`FullReplaceObserver`] — per-attempt and terminal host telemetry.
//!
//! Modules:
//!
//! - [`code_compaction`] — full-replace summary sampling, prompt building,
//!   summary validation/cleaning, and context-length overflow detection.
//! - [`prompt`] — [`CompactionPrompt`] system+user prompt pair.
//! - [`sampler`] — [`CompactionSampler`], [`LlmCompactionOutput`], and
//!   [`CompactionSampleError`].
//! - [`reminder`] — active-agent-state `<system-reminder>` formatting.

pub mod code_compaction;
pub mod prompt;
pub mod reminder;
pub mod sampler;

pub use code_compaction::{
    FullReplaceAttemptOutcome, FullReplaceConfig, FullReplaceError, FullReplaceObserver,
    FullReplaceSummary, MIN_SUMMARY_SEED_CHARS, build_summary_prompt, format_compact_summary,
    is_context_length_error, is_degenerate_summary, sample_full_replace_summary,
};
pub use prompt::CompactionPrompt;
pub use sampler::{CompactionSampleError, CompactionSampler, LlmCompactionOutput};
