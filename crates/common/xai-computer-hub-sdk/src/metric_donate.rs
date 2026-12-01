//! No-op metric donation stubs (OTLP export removed).

use crate::server::ToolServer;

/// No-op metrics sink.
pub struct DonatedMetricsSink;

impl DonatedMetricsSink {
    pub fn export_text_exposition(&self, _text: &str, _prefix: &str) -> usize {
        0
    }
}

pub fn active_metrics_sink() -> Option<DonatedMetricsSink> {
    None
}

/// No-op shutdown fence.
pub struct MetricDonationPump;

impl MetricDonationPump {
    pub async fn drain(&self) {}
}

impl ToolServer {
    pub fn metric_donation_reporter(&self, _service_name: impl Into<String>) -> MetricDonationPump {
        MetricDonationPump
    }
}
