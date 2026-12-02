//! Tool-result pruning configuration value types (`[compaction.pruning]`).

use serde::{Deserialize, Serialize};
use xai_grok_config::RemoteSettings;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PruningSettings {
    pub enabled: Option<bool>,
    pub keep_last_n_turns: Option<usize>,
    pub soft_trim_threshold: Option<usize>,
    pub soft_trim_head: Option<usize>,
    pub soft_trim_tail: Option<usize>,
    pub hard_clear_age_turns: Option<usize>,
}

/// Tool-result pruning configuration (`[compaction.pruning]`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PruningConfig {
    /// Whether pruning is enabled.
    pub enabled: bool,
    /// Number of recent turns whose tool results are never pruned.
    pub keep_last_n_turns: usize,
    /// Character threshold above which old tool results are soft-trimmed.
    pub soft_trim_threshold: usize,
    /// Characters to keep from the start of a soft-trimmed result.
    pub soft_trim_head: usize,
    /// Characters to keep from the end of a soft-trimmed result.
    pub soft_trim_tail: usize,
    /// Turn age after which tool results are hard-cleared (replaced with placeholder).
    pub hard_clear_age_turns: usize,
}

impl Default for PruningConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            keep_last_n_turns: 3,
            soft_trim_threshold: 4000,
            soft_trim_head: 1500,
            soft_trim_tail: 1500,
            hard_clear_age_turns: 10,
        }
    }
}

impl PruningConfig {
    /// Resolve effective pruning configuration from local `[compaction.pruning]` settings and optional remote settings.
    #[must_use]
    pub fn resolve(settings: &PruningSettings, remote: Option<&RemoteSettings>) -> Self {
        let defaults = Self::default();
        Self {
            enabled: settings
                .enabled
                .or_else(|| remote.and_then(|s| s.pruning_enabled))
                .unwrap_or(defaults.enabled),
            keep_last_n_turns: settings
                .keep_last_n_turns
                .or_else(|| {
                    remote
                        .and_then(|s| s.pruning_keep_last_n_turns)
                        .map(|value| value as usize)
                })
                .unwrap_or(defaults.keep_last_n_turns),
            soft_trim_threshold: settings
                .soft_trim_threshold
                .or_else(|| {
                    remote
                        .and_then(|s| s.pruning_soft_trim_threshold)
                        .map(|value| value as usize)
                })
                .unwrap_or(defaults.soft_trim_threshold),
            soft_trim_head: settings.soft_trim_head.unwrap_or(defaults.soft_trim_head),
            soft_trim_tail: settings.soft_trim_tail.unwrap_or(defaults.soft_trim_tail),
            hard_clear_age_turns: settings
                .hard_clear_age_turns
                .unwrap_or(defaults.hard_clear_age_turns),
        }
    }
}
