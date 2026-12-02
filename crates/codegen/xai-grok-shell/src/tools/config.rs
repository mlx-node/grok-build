use crate::models;
use serde::{Deserialize, Serialize};
use xai_grok_sampler::SamplerConfig;

/// The tool-server binary defaults to a 5-minute foreground ceiling (`DEFAULT_MAX_TIMEOUT_MS`).
/// Production opts *up* to 10h by sending this explicitly, overridable via config.toml.
/// This bounds only foreground commands; background tasks are always unbounded.
pub const PRODUCTION_MAX_TIMEOUT_SECS: f64 = 36_000.0; // 10 hours

/// User configurable settings for the built-in bash tool (`[toolset.bash]`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BashToolConfig {
    pub timeout_secs: Option<f64>,
    /// Foreground ceiling for model-provided command timeouts (seconds).
    /// When `None`, `to_bash_params_json` emits the production default ([`PRODUCTION_MAX_TIMEOUT_SECS`], 10h).
    pub max_timeout_secs: Option<f64>,
    pub output_byte_limit: Option<usize>,
    pub cmd_prefix: Option<String>,
    /// Whether to auto-background a command when it times out (default: `true`).
    pub auto_background_on_timeout: Option<bool>,
    /// How long a command may block the foreground before auto-backgrounding, in milliseconds, when `auto_background_on_timeout` is on.
    /// `None` uses the server default of 15s.
    /// `Some(0)` disables the short budget, so auto-backgrounding happens only at the model/default timeout.
    pub foreground_block_budget_ms: Option<u64>,
    /// How long a command may block the foreground, in milliseconds, when the model omits `block_until_ms`.
    /// `None` uses the server default of 30s.
    pub default_block_until_ms: Option<u64>,
    /// Whether to allow a background `&` operator in foreground commands (default: `true`).
    /// Resolution: config.toml (this) > remote settings > `true`.
    pub allow_background_operator: Option<bool>,
    pub login_shell_capture: Option<bool>,
}

impl BashToolConfig {
    /// [`Self::to_bash_params_json`] with the fallbacks read from the remote settings snapshot.
    /// The top-level session and subagent/workflow children both resolve through here so their bash limits cannot drift.
    pub(crate) fn to_bash_params_json_with_remote(
        &self,
        remote: Option<&crate::util::config::RemoteSettings>,
    ) -> serde_json::Map<String, serde_json::Value> {
        self.to_bash_params_json(
            remote.and_then(|r| r.auto_background_on_timeout),
            remote.and_then(|r| r.allow_background_operator),
        )
    }

    /// `remote_auto_bg` is the remote settings fallback for `auto_background_on_timeout`.
    /// Resolution: local config.toml > remote fallback > `true`.
    pub(crate) fn to_bash_params_json(
        &self,
        remote_auto_bg: Option<bool>,
        remote_allow_background_operator: Option<bool>,
    ) -> serde_json::Map<String, serde_json::Value> {
        let mut map = serde_json::Map::new();
        if let Some(t) = self.timeout_secs {
            map.insert("timeout_secs".into(), t.into());
        }
        // Production grok-build opts up to 10h by sending it explicitly (overridable via config.toml)
        let max_timeout_secs = self.max_timeout_secs.unwrap_or(PRODUCTION_MAX_TIMEOUT_SECS);
        map.insert("max_timeout_secs".into(), max_timeout_secs.into());
        if let Some(limit) = self.output_byte_limit {
            map.insert("output_byte_limit".into(), limit.into());
        }
        if let Some(ref p) = self.cmd_prefix {
            map.insert("cmd_prefix".into(), p.clone().into());
        }
        let auto_bg = self
            .auto_background_on_timeout
            .or(remote_auto_bg)
            .unwrap_or(true);
        map.insert("auto_background_on_timeout".into(), auto_bg.into());
        if let Some(ms) = self.foreground_block_budget_ms {
            map.insert("foreground_block_budget_ms".into(), ms.into());
        }
        if let Some(ms) = self.default_block_until_ms {
            map.insert("default_block_until_ms".into(), ms.into());
        }
        let allow_bg_op = self
            .allow_background_operator
            .or(remote_allow_background_operator)
            .unwrap_or(true);
        map.insert("allow_background_operator".into(), allow_bg_op.into());
        map
    }
}

/// User configurable settings for the ask_user_question tool (`[toolset.ask_user_question]`). Consumed by `crate::util::config::resolve_ask_user_question_params_from_disk`, which reads the raw config layers directly.
/// That keeps the documented precedence (requirements > env > user > managed > remote). This struct exists so the keys are recognized in `config.toml` and round-trip through `AgentConfig`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AskUserQuestionToolConfig {
    /// Whether the questionnaire timeout is enabled (default: `true`).
    /// `false` waits forever for answers.
    pub timeout_enabled: Option<bool>,
    /// Wait budget in seconds when the timer is enabled (positive integer; default: 1800 / 30 minutes).
    pub timeout_secs: Option<u64>,
}

/// User configurable settings for the web_fetch tool (`[toolset.web_fetch]`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct WebFetchToolConfig {
    /// When set, all HTTP requests are routed through this URL.
    /// Resolution: TOML > `GROK_WEB_FETCH_PROXY` env > remote settings > None.
    pub proxy_endpoint: Option<String>,
    /// When set, it overrides the built-in default allowlist.
    /// An explicit empty list blocks all fetches.
    /// Resolution: TOML > remote settings > built-in defaults.
    pub allowed_domains: Option<Vec<String>>,
    /// Allow fetches to explicit loopback hosts only (`localhost` / `127.0.0.0/8` / `::1`).
    /// Private and metadata ranges stay blocked.
    /// Resolution: TOML > `GROK_WEB_FETCH_ALLOW_LOCAL` env > false.
    pub allow_local: Option<bool>,
}

/// This is the *shell-side* config that holds sampling-level settings (e.g., web search API key from the sampling client).
/// It is distinct from `xai_grok_tools::registry::types::ToolsetConfig` which holds tool-implementation-level config (bash limits, web search mode).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ShellToolsetConfig {
    pub bash: BashToolConfig,
    pub web_search: SamplerConfig,
    #[serde(default)]
    pub web_fetch: WebFetchToolConfig,
    #[serde(default)]
    pub ask_user_question: AskUserQuestionToolConfig,
    /// Which file-operation toolset to use: `"standard"` (default) or `"hashline"`.
    #[serde(default)]
    pub file_toolset: FileToolset,
    /// Only used when `file_toolset = "hashline"`.
    #[serde(default)]
    pub hashline: HashlineSchemeConfig,
}

impl Default for ShellToolsetConfig {
    fn default() -> Self {
        Self::new(None, None)
    }
}

pub(crate) fn web_search_sampling_config(base: SamplerConfig) -> SamplerConfig {
    let model = if base.model.is_empty() {
        models::default_web_search_model().to_string()
    } else {
        base.model.clone()
    };
    SamplerConfig {
        model,
        max_completion_tokens: Some(8192),
        temperature: Some(0.1),
        top_p: Some(0.95),
        force_http1: false,
        max_retries: None,
        ..base
    }
}

impl ShellToolsetConfig {
    /// Optionally layers sampling credentials onto the web search config.
    pub fn new(base: Option<Self>, sampling_config: Option<SamplerConfig>) -> Self {
        let default_base = SamplerConfig {
            api_key: None,
            base_url: "https://api.x.ai/v1".to_string(),
            mtls_cert_dir: None,
            model: String::new(),
            max_completion_tokens: None,
            temperature: None,
            top_p: None,
            api_backend: Default::default(),
            auth_scheme: Default::default(),
            request_compression: Default::default(),
            extra_headers: indexmap::IndexMap::new(),
            extra_response_includes: Vec::new(),
            query_params: indexmap::IndexMap::new(),
            env_http_headers: indexmap::IndexMap::new(),
            context_window: 256_000,
            max_request_bytes: None,
            client_version: None,
            reasoning_effort: None,
            reasoning_summary: None,
            force_http1: false,
            max_retries: None,
            rate_limit_retry_threshold: None,
            stream_tool_calls: false,
            idle_timeout_secs: None,
            client_identifier: None,
            deployment_id: None,
            user_id: None,
            conversation_group_id: None,
            origin_client: None,
            // Leaving the callback `None` here is fine; this base is only the placeholder for the "no base provided" path
            // Production `SamplerConfig`s in agent/config.rs and acp_session.rs set the real attribution callback
            attribution_callback: None,
            bearer_resolver: None,
            supports_backend_search: false,
            compactions_remaining: None,
            compaction_at_tokens: None,
            doom_loop_recovery: None,
            extra_body_effort_gate: None,
            header_injector: None,
        };
        let mut toolset = base.unwrap_or_else(|| Self {
            bash: BashToolConfig::default(),
            web_search: web_search_sampling_config(default_base),
            web_fetch: WebFetchToolConfig::default(),
            ask_user_question: AskUserQuestionToolConfig::default(),
            file_toolset: FileToolset::default(),
            hashline: HashlineSchemeConfig::default(),
        });
        if let Some(sc) = sampling_config {
            toolset.web_search = web_search_sampling_config(sc);
        }
        toolset
    }
}

// ---------------------------------------------------------------------------
// File toolset selection
// ---------------------------------------------------------------------------

/// Configurable in `config.toml` under `[toolset.hashline]`:
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct HashlineSchemeConfig {
    /// Active scheme: `"chunk"` (default) or `"content_only"`.
    pub scheme: String,
    /// Anchor hash length in characters (1-4).
    pub hash_len: usize,
    /// Chunk size for the chunk scheme.
    pub chunk_size: usize,
}

impl Default for HashlineSchemeConfig {
    fn default() -> Self {
        Self {
            scheme: "chunk".to_owned(),
            hash_len: 3,
            chunk_size: 8,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileToolset {
    /// Standard toolset: read_file, search_replace, grep.
    #[default]
    Standard,
    /// Legacy hashline setting retained for `config.toml` backward compatibility.
    Hashline,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_toolset_default_is_standard() {
        assert_eq!(FileToolset::default(), FileToolset::Standard);
    }

    #[test]
    fn file_toolset_deserializes_from_string() {
        let standard: FileToolset = serde_json::from_str("\"standard\"").unwrap();
        assert_eq!(standard, FileToolset::Standard);
        let hashline: FileToolset = serde_json::from_str("\"hashline\"").unwrap();
        assert_eq!(hashline, FileToolset::Hashline);
    }

    // -- to_bash_params_json allow_background_operator precedence (local > remote > true) --

    fn allow_bg_op(map: &serde_json::Map<String, serde_json::Value>) -> Option<bool> {
        map.get("allow_background_operator")
            .and_then(|v| v.as_bool())
    }

    #[test]
    fn allow_background_operator_local_wins_over_remote() {
        let local = BashToolConfig {
            allow_background_operator: Some(false),
            ..BashToolConfig::default()
        };
        assert_eq!(
            allow_bg_op(&local.to_bash_params_json(None, Some(true))),
            Some(false)
        );
    }

    #[test]
    fn allow_background_operator_remote_used_when_local_absent() {
        let local = BashToolConfig::default();
        assert_eq!(
            allow_bg_op(&local.to_bash_params_json(None, Some(false))),
            Some(false)
        );
    }

    #[test]
    fn allow_background_operator_defaults_true_when_unset() {
        let local = BashToolConfig::default();
        assert_eq!(
            allow_bg_op(&local.to_bash_params_json(None, None)),
            Some(true)
        );
    }

    // -- max_timeout_secs: production sets the 10h foreground ceiling explicitly (also the binary default); overridable via config.toml --

    fn max_timeout(map: &serde_json::Map<String, serde_json::Value>) -> Option<f64> {
        map.get("max_timeout_secs").and_then(|v| v.as_f64())
    }

    #[test]
    fn max_timeout_secs_defaults_to_production_10h() {
        let local = BashToolConfig::default();
        assert_eq!(
            max_timeout(&local.to_bash_params_json(None, None)),
            Some(PRODUCTION_MAX_TIMEOUT_SECS),
            "production grok-build must set the 10h foreground ceiling"
        );
    }

    #[test]
    fn max_timeout_secs_local_override_wins() {
        let local = BashToolConfig {
            max_timeout_secs: Some(300.0),
            ..BashToolConfig::default()
        };
        assert_eq!(
            max_timeout(&local.to_bash_params_json(None, None)),
            Some(300.0),
        );
    }

    // -- foreground_block_budget_ms: only emitted when set (server defaults to 15s) --

    fn fg_budget(map: &serde_json::Map<String, serde_json::Value>) -> Option<u64> {
        map.get("foreground_block_budget_ms")
            .and_then(|v| v.as_u64())
    }

    #[test]
    fn foreground_block_budget_ms_omitted_by_default() {
        let local = BashToolConfig::default();
        assert!(
            fg_budget(&local.to_bash_params_json(None, None)).is_none(),
            "unset budget must not be sent (server keeps 15s default)"
        );
    }

    #[test]
    fn foreground_block_budget_ms_local_override_emitted() {
        let local = BashToolConfig {
            foreground_block_budget_ms: Some(0),
            ..BashToolConfig::default()
        };
        assert_eq!(fg_budget(&local.to_bash_params_json(None, None)), Some(0),);
        let local = BashToolConfig {
            foreground_block_budget_ms: Some(30_000),
            ..BashToolConfig::default()
        };
        assert_eq!(
            fg_budget(&local.to_bash_params_json(None, None)),
            Some(30_000),
        );
    }

    // -- default_block_until_ms: only emitted when set (server defaults to 30s) --

    fn default_block_until(map: &serde_json::Map<String, serde_json::Value>) -> Option<u64> {
        map.get("default_block_until_ms").and_then(|v| v.as_u64())
    }

    #[test]
    fn default_block_until_ms_emitted_only_when_set() {
        assert!(
            default_block_until(&BashToolConfig::default().to_bash_params_json(None, None))
                .is_none()
        );

        let local = BashToolConfig {
            default_block_until_ms: Some(15_000),
            ..BashToolConfig::default()
        };
        assert_eq!(
            default_block_until(&local.to_bash_params_json(None, None)),
            Some(15_000)
        );
    }
}
