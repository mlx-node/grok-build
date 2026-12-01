//! A closed phase schema in the spirit of [`crate::startup::StartupPhase`].
//! Time anything else with a `tracing` span, or extend the enum deliberately.
#![deny(clippy::too_many_arguments, clippy::fn_params_excessive_bools)]

/// Phases are hierarchical: `AgentBuild` and `ToolSetup` are measured inside `SessionBootstrap`, so summing all phases double-counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SubagentSpawnPhase {
    /// Time waiting for a concurrency slot before the run started.
    QueueWait,
    /// Preparing the spawn before the session exists: type resolution, worktree creation, context bootstrap, metadata persist.
    SpawnPrepare,
    /// Child session construction wall time: thread, runtime, and actor build.
    SessionBootstrap,
    /// Agent construction inside the bootstrap (toolset and prompt render).
    AgentBuild,
    /// Post-build tool setup inside the bootstrap: resource seeding, context collection, workspace toolset bind.
    ToolSetup,
    /// From session ready to the first child turn submitted.
    ReadyToFirstTurn,
}

/// A phase region parented contextually.
pub fn phase_region(phase: SubagentSpawnPhase) -> crate::region::Region {
    crate::region::Region::from_span(phase_span(phase))
}

/// A phase region parented under an explicit span, for phases recorded on the session thread where the spawning task's context cannot reach.
pub fn phase_region_under(
    phase: SubagentSpawnPhase,
    parent: &tracing::Span,
) -> crate::region::Region {
    crate::region::Region::from_span(phase_span_under(phase, parent))
}

crate::startup::span_table!(fn phase_span, fn phase_span_under(SubagentSpawnPhase) {
    QueueWait => "subagent_spawn.queue_wait",
    SpawnPrepare => "subagent_spawn.spawn_prepare",
    SessionBootstrap => "subagent_spawn.session_bootstrap",
    AgentBuild => "subagent_spawn.agent_build",
    ToolSetup => "subagent_spawn.tool_setup",
    ReadyToFirstTurn => "subagent_spawn.ready_to_first_turn",
});

/// The per-spawn profiling context a subagent spawn threads onto the session thread.
/// It carries the span the thread-side phases parent under.
/// It is absent for top-level sessions, which record no phases.
pub struct SpawnPhaseContext {
    pub parent: tracing::Span,
}
