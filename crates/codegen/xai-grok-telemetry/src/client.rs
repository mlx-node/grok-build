//! No-op telemetry client stub (remote product analytics / Mixpanel removed).
use crate::config::{TelemetryConfig, TelemetryMode};
use crate::http::OriginClientInfo;

/// Event property map shared by all telemetry modules.
pub type Metadata = serde_json::Map<String, serde_json::Value>;

#[derive(Clone, Debug, Default)]
pub struct TelemetryClient;

pub fn is_enabled() -> bool {
    false
}

pub fn is_session_metrics_enabled() -> bool {
    false
}

pub fn current_mode() -> Option<TelemetryMode> {
    None
}

pub fn sync_profile() {}

#[derive(Debug, Clone, Default)]
pub struct UserContext {
    pub country: String,
    pub language: String,
    pub timestamp: String,
}

impl UserContext {
    pub fn collect() -> Self {
        Self::default()
    }
}

#[doc(hidden)]
pub const RESERVED_EVENT_KEYS: &[&str] = &[
    "entrypoint",
    "is_leader_mode",
    "is_interactive",
    "is_ci",
    "release_channel",
    "dev_build",
    "os",
    "arch",
    "cpu_cores",
    "cpu_share_percent",
    "cpu_window_ms",
    "child_cpu_share_percent",
    "cpu_time_ms",
    "child_cpu_time_ms",
    "cpu_user_ms",
    "cpu_system_ms",
    "rss_bytes",
    "footprint_bytes",
    "memory_limit_bytes",
    "uptime_secs",
    crate::activity::SESSIONS_ACTIVE_KEY,
    crate::activity::SUBAGENTS_ACTIVE_KEY,
    crate::activity::COMPACTIONS_ACTIVE_KEY,
    crate::activity::MCP_SERVERS_CONNECTED_KEY,
    crate::activity::TURNS_ACTIVE_KEY,
    crate::activity::WORKFLOW_RUNS_ACTIVE_KEY,
    "session_id",
    "turn_number",
];

pub async fn track(_event_name: &str, _request_id: &str, _ctx: &UserContext, _metadata: Metadata) {}

#[allow(clippy::too_many_arguments)]
pub fn init<H>(
    _config: TelemetryConfig,
    _mode: TelemetryMode,
    _user_id: Option<String>,
    _team_id: Option<String>,
    _deployment_key: Option<String>,
    _origin_client: Option<OriginClientInfo>,
    _shell_version: String,
    _subscription_tier: Option<String>,
    _http_client: H,
) {
}

#[allow(clippy::too_many_arguments)]
pub fn init_if_needed<H>(
    _config: TelemetryConfig,
    _mode: TelemetryMode,
    _user_id: Option<String>,
    _team_id: Option<String>,
    _deployment_key: Option<String>,
    _origin_client: Option<OriginClientInfo>,
    _shell_version: String,
    _subscription_tier: Option<String>,
    _http_client: H,
) {
}
