//! No-op trace donation stubs (OTLP export removed).

use fastrace::collector::{Reporter, SpanRecord};

use crate::server::ToolServer;

/// No-op fastrace [`Reporter`].
pub struct HubDonatingReporter;

impl Reporter for HubDonatingReporter {
    fn report(&mut self, _spans: Vec<SpanRecord>) {}
}

/// No-op shutdown fence.
pub struct TraceDonationPump;

impl TraceDonationPump {
    pub async fn drain(&self) {}
}

impl ToolServer {
    pub fn trace_donation_reporter(
        &self,
        _service_name: impl Into<String>,
    ) -> (HubDonatingReporter, TraceDonationPump) {
        (HubDonatingReporter, TraceDonationPump)
    }
}
