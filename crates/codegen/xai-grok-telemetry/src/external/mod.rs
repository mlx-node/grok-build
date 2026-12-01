//! Zero-dependency no-op external telemetry surface (OTLP exporters removed).
//! Retains config types, truncation helpers, and the process-local settings gate
//! so downstream config/gate callers and tests keep compiling without OTel deps.

pub mod config;
pub mod truncate;

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

pub use config::{ContentGates, ExternalOtelConfig, ExternalOtelFileConfig};

/// Identity attributes (plain id strings, never tokens).
#[derive(Debug, Clone, Default)]
pub struct IdentityAttrs {
    pub user_id: Option<String>,
    pub email: Option<String>,
    pub organization_id: Option<String>,
    pub team_id: Option<String>,
    pub deployment_id: Option<String>,
}

impl IdentityAttrs {
    pub fn from_snapshot(snapshot: &xai_grok_auth::CredentialSnapshot) -> Self {
        Self {
            user_id: snapshot.user_id.clone(),
            email: None,
            organization_id: snapshot.organization_id.clone(),
            team_id: snapshot.team_id.clone(),
            deployment_id: snapshot.deployment_id.clone(),
        }
    }
}

/// Remote-settings policy for the external stream.
#[derive(Debug, Clone, Copy, Default)]
pub struct ExternalOtelRemotePolicy {
    pub force_disable: bool,
    pub lock_content_gates: bool,
}

/// Snapshot of export-health counters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ExportHealthSnapshot {
    pub records_dropped: u64,
    pub metric_exports_dropped: u64,
    pub export_failures: u64,
    pub export_successes: u64,
}

static SETTINGS_RESOLVED: AtomicBool = AtomicBool::new(true);

const DEFAULT_SETTINGS_GATE_MAX_WAIT: Duration = Duration::from_secs(30);

static SETTINGS_GATE_MAX_WAIT_MS: AtomicU64 =
    AtomicU64::new(DEFAULT_SETTINGS_GATE_MAX_WAIT.as_millis() as u64);

static GATE_CLOSED_AT_MS: AtomicU64 = AtomicU64::new(0);

fn process_uptime_ms() -> u64 {
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    u64::try_from(
        START
            .get_or_init(std::time::Instant::now)
            .elapsed()
            .as_millis(),
    )
    .unwrap_or(u64::MAX)
}

pub fn set_settings_gate_max_wait(max_wait: Duration) {
    SETTINGS_GATE_MAX_WAIT_MS.store(
        u64::try_from(max_wait.as_millis()).unwrap_or(u64::MAX),
        Ordering::Relaxed,
    );
}

pub fn settings_gate_max_wait() -> Duration {
    Duration::from_millis(SETTINGS_GATE_MAX_WAIT_MS.load(Ordering::Relaxed))
}

pub fn suppress_external_otel_until_settings() {
    GATE_CLOSED_AT_MS.store(process_uptime_ms(), Ordering::Relaxed);
    SETTINGS_RESOLVED.store(false, Ordering::Release);
}

pub fn mark_external_otel_settings_resolved() {
    SETTINGS_RESOLVED.swap(true, Ordering::Release);
}

#[inline]
pub fn is_settings_gate_open() -> bool {
    SETTINGS_RESOLVED.load(Ordering::Acquire) || settings_gate_window_expired()
}

#[cold]
fn settings_gate_window_expired() -> bool {
    let waited = process_uptime_ms().saturating_sub(GATE_CLOSED_AT_MS.load(Ordering::Relaxed));
    waited >= SETTINGS_GATE_MAX_WAIT_MS.load(Ordering::Relaxed)
}

pub fn init(cfg: Option<ExternalOtelConfig>) {
    if cfg.is_some() {
        tracing::warn!(
            "External OTLP monitoring is disabled in this build; ignoring configured OTLP collector"
        );
    }
}

pub fn is_active() -> bool {
    false
}

pub fn emit<T: crate::events::TelemetryEvent>(_data: &T) {}

pub fn set_identity(_attrs: IdentityAttrs) {}

pub fn apply_remote_policy(_policy: ExternalOtelRemotePolicy) {}

pub fn flush() {}

pub fn shutdown() {}

pub fn export_health() -> Option<ExportHealthSnapshot> {
    None
}
