//! Session-close timing: a closed table of `session_end.*` spans plus a per-session [`SessionEndTimer`].

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::region::Region;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    SessionFlush,
    Workflows,
    WorkflowsDrain,
    WorkflowsPersist,
    Hooks,
    HooksDispatch,
    HooksStop,
    Memory,
    MemorySave,
    /// Intentionally unpopulated; retained as a named phase slot.
    MemoryConsolidate,
    Feedback,
    FeedbackDrain,
    BackgroundTasksSave,
}

crate::startup::span_table!(fn phase_span, fn phase_span_under(Phase) {
    SessionFlush => "session_end.session_flush",
    Workflows => "session_end.workflows",
    WorkflowsDrain => "session_end.workflows_drain",
    WorkflowsPersist => "session_end.workflows_persist",
    Hooks => "session_end.hooks",
    HooksDispatch => "session_end.hooks_dispatch",
    HooksStop => "session_end.hooks_stop",
    Memory => "session_end.memory",
    MemorySave => "session_end.memory_save",
    MemoryConsolidate => "session_end.memory_consolidate",
    Feedback => "session_end.feedback",
    FeedbackDrain => "session_end.feedback_drain",
    BackgroundTasksSave => "session_end.background_tasks_save",
});

pub fn span(phase: Phase) -> Region {
    Region::from_span(phase_span(phase))
}

pub fn child(phase: Phase, parent: &tracing::Span) -> Region {
    Region::from_span(phase_span_under(phase, parent))
}

pub fn join_span() -> Region {
    Region::from_span(tracing::info_span!(
        parent: None,
        "session_end.worker_join",
        outcome = tracing::field::Empty,
        elapsed_ms = tracing::field::Empty,
        notice_shown = tracing::field::Empty,
    ))
}

pub fn record_join(span: &Region, outcome: &str, elapsed_ms: u64, notice_shown: bool) {
    let s = span.span();
    s.record("outcome", outcome);
    s.record("elapsed_ms", elapsed_ms);
    s.record("notice_shown", notice_shown);
}

#[derive(Debug)]
pub struct SessionEndTimer {
    start: Instant,
    phases: Mutex<Vec<(Phase, u64)>>,
}

impl Default for SessionEndTimer {
    fn default() -> Self {
        Self {
            start: Instant::now(),
            phases: Mutex::default(),
        }
    }
}

pub type SharedSessionEndTimer = Arc<SessionEndTimer>;

impl SessionEndTimer {
    pub fn new_shared() -> SharedSessionEndTimer {
        Arc::new(Self::default())
    }

    /// Wall-clock since the timer was created (session-end teardown start).
    pub fn elapsed_ms(&self) -> u64 {
        u64::try_from(self.start.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    pub fn record(&self, phase: Phase, elapsed: Duration) {
        let ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
        let mut phases = self
            .phases
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(slot) = phases.iter_mut().find(|(p, _)| *p == phase) {
            slot.1 = ms;
        } else {
            phases.push((phase, ms));
        }
    }
}

#[must_use = "bind the guard for the phase's scope; dropping it immediately records ~0ms"]
pub struct TimedPhase {
    region: Region,
    timer: SharedSessionEndTimer,
    phase: Phase,
    start: Instant,
    done: bool,
}

impl TimedPhase {
    pub fn span(&self) -> &tracing::Span {
        self.region.span()
    }

    pub fn close(mut self) {
        self.finish();
    }

    fn finish(&mut self) {
        if !self.done {
            self.timer.record(self.phase, self.start.elapsed());
            self.done = true;
        }
    }
}

impl Drop for TimedPhase {
    fn drop(&mut self) {
        self.finish();
    }
}

pub fn timed_child(
    timer: &SharedSessionEndTimer,
    phase: Phase,
    parent: &tracing::Span,
) -> TimedPhase {
    TimedPhase {
        region: child(phase, parent),
        timer: Arc::clone(timer),
        phase,
        start: Instant::now(),
        done: false,
    }
}
