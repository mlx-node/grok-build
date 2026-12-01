//! The compaction prompt seam.
//!
//! [`CompactionPrompt`] is the system+user prompt pair passed to
//! [`CompactionSampler`](crate::sampler::CompactionSampler). The full-replace
//! summary prompt builder lives in
//! [`crate::code_compaction::build_summary_prompt`].

/// System + user prompt pair for the compaction LLM call.
#[derive(Debug, Clone)]
pub struct CompactionPrompt {
    pub system: String,
    pub user: String,
}
