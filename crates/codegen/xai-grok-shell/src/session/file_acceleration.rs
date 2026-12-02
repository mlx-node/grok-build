//! File acceleration for local sessions: the gate built from the feature flag, and the
//! session's file system choice.
//!
//! An ACP session is never offered to the accelerator: the client owns its files.

use std::sync::Arc;

use xai_grok_config_types::{
    ENV_FILE_ACCELERATION_ROUTES, Feature, resolve_file_acceleration_routes,
};
use xai_grok_tools::computer::{
    file_acceleration::{self, AcceleratedFs, AccelerationContext, FileAccelerationGate},
    types::AsyncFileSystem,
};

use crate::agent::config::Config;

/// The `file_acceleration` feature and route override a session spawns with.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct FileAccelerationSettings {
    pub(crate) is_enabled: bool,
    pub(crate) routes: Option<Arc<str>>,
}

pub(crate) fn settings(config: &Config) -> FileAccelerationSettings {
    FileAccelerationSettings {
        is_enabled: config.is_feature_enabled(Feature::FileAcceleration),
        routes: resolve_file_acceleration_routes(
            std::env::var(ENV_FILE_ACCELERATION_ROUTES).ok().as_deref(),
            config.file_acceleration.routes.as_deref(),
            config
                .remote_settings
                .as_ref()
                .and_then(|remote| remote.file_acceleration_routes.as_deref()),
        ),
    }
}

/// The session's file system and the owner of its accelerator summary. `acp_fs` is the client-backed file system
/// when the client serves files; `None` means the local disk. Only the local disk reaches the accelerator, and
/// `gate` is not built at all for an ACP session.
pub(crate) fn select_session_fs(
    acp_fs: Option<Arc<dyn AsyncFileSystem>>,
    gate: impl FnOnce() -> FileAccelerationGate,
) -> AcceleratedFs {
    match acp_fs {
        Some(fs) => AcceleratedFs { fs, session: None },
        None => file_acceleration::local_fs(gate()),
    }
}

/// The gate for one local session.
pub(crate) fn gate(settings: FileAccelerationSettings, _session_id: &str) -> FileAccelerationGate {
    match decide_gate(GateInputs {
        is_feature_enabled: settings.is_enabled,
    }) {
        GateDecision::Enabled => FileAccelerationGate::Enabled(AccelerationContext {
            routes: settings.routes,
            sink: Arc::new(|_| {}),
        }),
        GateDecision::FeatureOff => FileAccelerationGate::Disabled,
    }
}

/// What the gate reads, passed in so [`decide_gate`] depends on nothing else.
#[derive(Debug, Clone, Copy)]
struct GateInputs {
    is_feature_enabled: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GateDecision {
    Enabled,
    FeatureOff,
}

fn decide_gate(inputs: GateInputs) -> GateDecision {
    if inputs.is_feature_enabled {
        GateDecision::Enabled
    } else {
        GateDecision::FeatureOff
    }
}

#[cfg(test)]
#[path = "file_acceleration_tests.rs"]
mod tests;
