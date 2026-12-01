//! grok-build's full-replace compaction sampling subsystem.
//!
//! grok-build does not select a tail to keep; it summarizes the whole
//! conversation and rebuilds a fresh history from scratch (the *full-replace*
//! strategy). This module groups the transport-agnostic sampling and policy
//! layer:
//!
//! - **Policy & content**: [`prompt`] (summarization prompt), [`summary`]
//!   (summary cleaning + degeneracy check), [`failure`] (context-length
//!   overflow detection), [`config`] (tunables + minimum seed threshold).
//! - **Retry & observation**: [`sample`] (bounded retry + classification loop),
//!   [`observer`] (per-attempt and terminal telemetry seam).
//! - **Orchestration**: [`compact`] (`build prompt → sample → classify`).
//!
//! Host-specific concerns (triggers, transport, input-ladder sizing, history
//! assembly, persistence/replay, state commit, metrics backends) stay in the
//! product host (for example `xai-grok-shell`).

pub mod compact;
pub mod config;
pub mod failure;
pub mod observer;
pub mod prompt;
pub mod sample;
pub mod summary;

pub use compact::{FullReplaceError, FullReplaceSummary, sample_full_replace_summary};
pub use config::{FullReplaceConfig, MIN_SUMMARY_SEED_CHARS};
pub use failure::is_context_length_error;
pub use observer::{FullReplaceAttemptOutcome, FullReplaceObserver};
pub use prompt::build_summary_prompt;
pub use sample::{SampleRetryError, SampledSummary, sample_summary_with_retries};
pub use summary::{format_compact_summary, is_degenerate_summary};
