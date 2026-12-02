#[derive(Debug, Clone)]
pub struct CompactionPolicy {
    /// Auto-compaction triggers when this percentage of the context window is used.
    pub auto_compact_threshold_percent: u32,

    /// Model to use for generating the compaction summary.
    /// None means use the session's current model.
    pub compact_model: Option<String>,

    /// Per-compaction wall-clock budget (seconds); a generation exceeding it is cut and retried.
    /// This is the backstop for runaway reasoning that token limits miss.
    pub wall_clock_budget_secs: u64,

    /// Two-pass compaction: when usage approaches the threshold, the earlier history is speculatively summarized in the background (pass 1).
    /// At compaction, that note and the recent tail are summarized together (pass 2).
    /// Resolved from the `two_pass_compaction` config flag at session build; `false` keeps the legacy single-pass path.
    pub two_pass_enabled: bool,
}

impl Default for CompactionPolicy {
    fn default() -> Self {
        Self {
            auto_compact_threshold_percent: 85,
            compact_model: None,
            wall_clock_budget_secs: 0,
            two_pass_enabled: false,
        }
    }
}
