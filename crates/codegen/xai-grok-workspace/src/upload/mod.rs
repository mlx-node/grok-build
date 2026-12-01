pub(crate) mod environment;

use prometheus::{IntCounterVec, IntGauge, register_int_counter_vec, register_int_gauge};
use std::sync::LazyLock;

/// `…_pending_bytes` is the series the mandatory queue-memory alert fires on.
static UPLOAD_QUEUE_PENDING_BYTES: LazyLock<IntGauge> = LazyLock::new(|| {
    register_int_gauge!(
        "grok_workspace_upload_queue_pending_bytes",
        "Bytes spilled to the upload queue and not yet uploaded"
    )
    .unwrap()
});
static UPLOAD_QUEUE_PENDING: LazyLock<IntGauge> = LazyLock::new(|| {
    register_int_gauge!(
        "grok_workspace_upload_queue_pending",
        "Items in the upload queue not yet uploaded"
    )
    .unwrap()
});
/// Per-phase terminal upload outcome: `succeeded` / `failed` / `skipped`.
static UPLOAD_OUTCOME_TOTAL: LazyLock<IntCounterVec> = LazyLock::new(|| {
    register_int_counter_vec!(
        "grok_workspace_upload_outcome_total",
        "Workspace upload terminal outcomes, by phase and outcome",
        &["phase", "outcome"]
    )
    .unwrap()
});
/// Per-phase upload failures, by error category (`archive_failed` / `enqueue_failed` / `upload_failed`).
static UPLOAD_FAILED_TOTAL: LazyLock<IntCounterVec> = LazyLock::new(|| {
    register_int_counter_vec!(
        "grok_workspace_upload_failed_total",
        "Workspace upload failures, by phase and error category",
        &["phase", "error_category"]
    )
    .unwrap()
});
/// Per-phase deliberate upload skips (policy / missing-config only).
/// Failure declines are counted as failures, not here.
static UPLOAD_SKIPPED_TOTAL: LazyLock<IntCounterVec> = LazyLock::new(|| {
    register_int_counter_vec!(
        "grok_workspace_upload_skipped_total",
        "Workspace uploads deliberately skipped, by phase and skip reason",
        &["phase", "skip_reason"]
    )
    .unwrap()
});

/// Record a terminal upload outcome; call sites pair it with the matching [`record_upload_failed`] / [`record_upload_skipped`] when one applies.
pub(crate) fn record_upload_outcome(phase: &str, outcome: &str) {
    UPLOAD_OUTCOME_TOTAL
        .with_label_values(&[phase, outcome])
        .inc();
}
pub(crate) fn record_upload_failed(phase: &str, error_category: &str) {
    UPLOAD_FAILED_TOTAL
        .with_label_values(&[phase, error_category])
        .inc();
}
pub(crate) fn record_upload_skipped(phase: &str, skip_reason: &str) {
    UPLOAD_SKIPPED_TOTAL
        .with_label_values(&[phase, skip_reason])
        .inc();
}

/// Zero-init this module's metric families. See [`crate::init_metrics`].
pub(crate) fn init_metrics() {
    UPLOAD_QUEUE_PENDING_BYTES.set(UPLOAD_QUEUE_PENDING_BYTES.get());
    UPLOAD_QUEUE_PENDING.set(UPLOAD_QUEUE_PENDING.get());
    for outcome in ["succeeded", "failed", "skipped"] {
        UPLOAD_OUTCOME_TOTAL
            .with_label_values(&["tool_state", outcome])
            .inc_by(0);
    }
    UPLOAD_FAILED_TOTAL
        .with_label_values(&["tool_state", "enqueue_failed"])
        .inc_by(0);
    for reason in ["no_upload_queue", "no_session"] {
        UPLOAD_SKIPPED_TOTAL
            .with_label_values(&["tool_state", reason])
            .inc_by(0);
    }
    for outcome in ["succeeded", "failed"] {
        UPLOAD_OUTCOME_TOTAL
            .with_label_values(&["workspace_environment", outcome])
            .inc_by(0);
    }
    UPLOAD_FAILED_TOTAL
        .with_label_values(&["workspace_environment", "enqueue_failed"])
        .inc_by(0);
}

#[cfg(test)]
mod tests {
    use crate::telemetry::dc_log;
    use std::sync::Arc;

    /// The closed field vocabulary; only fields in this set are emitted (never the free-form `reason`/`error`/`*_path`).
    const APPROVED_DC_FIELDS: &[&str] = &[
        "session_id",
        "turn_number",
        "phase",
        "bytes",
        "file_count",
        "pending",
        "pending_bytes",
        "sample_period_secs",
        "error_category",
        "outcome",
        "skip_reason",
        "drain_reason",
        "grace_ms",
        "active_at_start",
        "pending_at_start",
        "producers_at_start",
    ];
    #[derive(Clone)]
    struct CapturedEvent {
        level: tracing::Level,
        target: String,
        message: String,
        fields: Vec<String>,
    }
    #[derive(Default)]
    struct FieldVisitor {
        message: String,
        fields: Vec<String>,
    }
    impl tracing::field::Visit for FieldVisitor {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            if field.name() == "message" {
                self.message = format!("{value:?}");
            } else {
                self.fields.push(field.name().to_string());
            }
        }
    }
    #[derive(Clone)]
    struct CaptureLayer {
        events: Arc<std::sync::Mutex<Vec<CapturedEvent>>>,
    }
    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for CaptureLayer {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _ctx: tracing_subscriber::layer::Context<'_, S>,
        ) {
            let mut v = FieldVisitor::default();
            event.record(&mut v);
            let meta = event.metadata();
            self.events.lock().unwrap().push(CapturedEvent {
                level: *meta.level(),
                target: meta.target().to_string(),
                message: v.message,
                fields: v.fields,
            });
        }
    }
    /// Run `f` with a thread-local capturing subscriber; returns only the events on the `workspace::telemetry` target.
    fn capture_dc(f: impl FnOnce()) -> Vec<CapturedEvent> {
        use tracing_subscriber::layer::SubscriberExt;
        let events = Arc::new(std::sync::Mutex::new(Vec::new()));
        let layer = CaptureLayer {
            events: events.clone(),
        };
        let subscriber = tracing_subscriber::registry().with(layer);
        tracing::subscriber::with_default(subscriber, f);
        let out = events.lock().unwrap().clone();
        out.into_iter()
            .filter(|e| e.target == crate::telemetry::TELEMETRY_TARGET)
            .collect()
    }
    /// `dc_log!` pins the target, honors the level, keeps the message a verbatim literal, and only ever carries the approved field vocabulary.
    #[test]
    fn dc_log_pins_target_level_and_vocabulary() {
        let events = capture_dc(|| {
            dc_log!(
                info,
                session_id = %"s",
                turn_number = 1u64,
                bytes = 5usize,
                "constant info message"
            );
            dc_log!(
                warn,
                session_id = %"s",
                outcome = "skipped",
                skip_reason = "no_upload_queue",
                "constant warn message"
            );
        });
        assert_eq!(events.len(), 2, "both events land on the target");
        assert!(
            events
                .iter()
                .all(|e| e.target == crate::telemetry::TELEMETRY_TARGET)
        );
        let [e0, e1] = events.as_slice() else {
            panic!("expected two events, got {}", events.len());
        };
        assert_eq!(e0.level, tracing::Level::INFO);
        assert_eq!(e0.message, "constant info message");
        assert_eq!(e1.level, tracing::Level::WARN);
        for e in &events {
            for f in &e.fields {
                assert!(
                    APPROVED_DC_FIELDS.contains(&f.as_str()),
                    "field {f:?} is not in the approved field vocabulary"
                );
            }
        }
    }
}
