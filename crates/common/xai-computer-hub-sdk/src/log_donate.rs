//! No-op log donation stubs (OTLP export removed).

use tracing_subscriber::Layer;

use crate::server::ToolServer;

/// No-op activation handle.
pub struct LogDonationSender;

/// No-op [`tracing_subscriber::Layer`].
#[derive(Clone, Default)]
pub struct DonatingLogLayer;

impl DonatingLogLayer {
    pub fn new_inert() -> Self {
        Self
    }

    pub fn activate(&self, _sender: LogDonationSender) {}
}

impl<S: tracing::Subscriber> Layer<S> for DonatingLogLayer {}

/// No-op flush.
pub fn flush_log_layer() {}

/// No-op shutdown fence.
pub struct LogDonationPump;

impl LogDonationPump {
    pub async fn drain(&self) {}
}

impl ToolServer {
    pub fn log_donation_layer(
        &self,
        _service_name: impl Into<String>,
    ) -> (LogDonationSender, LogDonationPump) {
        (LogDonationSender, LogDonationPump)
    }
}
