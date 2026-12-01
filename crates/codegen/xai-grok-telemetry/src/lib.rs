//! Local observability for Grok Build sessions:
//! debug/hooks/memory/sampling/unified logs, span profiling, startup phases, and session tracing context.
#![deny(clippy::indexing_slicing)]

pub mod config;
pub mod enums;
pub mod id;
mod logs;
mod session;
mod spans;

pub(crate) use logs::appender;
pub use logs::{debug_log, hooks_log, memory_log, sampling_log, unified_log};
pub use session::session_ctx::{
    TelemetryCtx, spawn_local_in_session_ctx, with_session_ctx,
};
pub use session::{session_ctx, session_end, subagent_spawn};
pub use spans::{instrumentation, region, span_profile, startup, turn_phases};
