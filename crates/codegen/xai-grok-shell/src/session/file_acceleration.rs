//! File acceleration for local sessions: the gate built from the feature and the process's sandbox state, and the
//! session's file system choice.
//!
//! A session is accelerated only on a positive signal that nothing confines this process, because an accelerator
//! could read files the sandbox denies. An ACP session is never offered to the accelerator: the client owns its files.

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

/// The gate for one local session, reading the process's sandbox state.
pub(crate) fn gate(settings: FileAccelerationSettings, _session_id: &str) -> FileAccelerationGate {
    let decision = decide_gate(GateInputs {
        is_feature_enabled: settings.is_enabled,
        configured_profile: xai_grok_sandbox::configured_profile_name(),
        requested_confinement: xai_grok_sandbox::requested_confinement_profile(),
        is_inside_bwrap: xai_grok_sandbox::is_inside_bwrap(),
    });
    match decision {
        GateDecision::Enabled => FileAccelerationGate::Enabled(AccelerationContext {
            routes: settings.routes,
            sink: Arc::new(|_| {}),
        }),
        GateDecision::FeatureOff => FileAccelerationGate::Disabled,
        GateDecision::SandboxUnknown
        | GateDecision::SandboxRequested
        | GateDecision::InsideBwrap => {
            tracing::debug!(reason = ?decision, "file acceleration refused for this session");
            FileAccelerationGate::Disabled
        }
    }
}

/// What the gate reads, passed in so [`decide_gate`] depends on nothing else.
#[derive(Debug, Clone, Copy)]
struct GateInputs<'a> {
    is_feature_enabled: bool,
    /// The profile recorded at startup, `off` included; `None` when startup recorded none.
    configured_profile: Option<&'a str>,
    /// The confining profile this process was started with, if any.
    requested_confinement: Option<&'a str>,
    /// This process is the child of a sandbox's bwrap re-exec.
    is_inside_bwrap: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GateDecision {
    Enabled,
    FeatureOff,
    /// No profile was recorded, so there is no positive signal that nothing confines this process.
    SandboxUnknown,
    SandboxRequested,
    InsideBwrap,
}

fn decide_gate(inputs: GateInputs<'_>) -> GateDecision {
    if !inputs.is_feature_enabled {
        return GateDecision::FeatureOff;
    }
    if inputs.is_inside_bwrap {
        return GateDecision::InsideBwrap;
    }
    match (inputs.configured_profile, inputs.requested_confinement) {
        (None, _) => GateDecision::SandboxUnknown,
        (Some(_), Some(_)) => GateDecision::SandboxRequested,
        (Some(_), None) => GateDecision::Enabled,
    }
}

#[cfg(test)]
#[path = "file_acceleration_tests.rs"]
mod tests;
