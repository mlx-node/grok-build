//! `x.ai/feedback/upload-trace` extension handler: trace upload is unavailable in this build.
use super::{ExtResult, parse_params};
use crate::agent::MvpAgent;
use crate::session::FeedbackTraceUploadIntent;
use agent_client_protocol as acp;
pub(super) async fn handle_upload_trace(agent: &MvpAgent, args: &acp::ExtRequest) -> ExtResult {
    handle_upload_trace_with_session_dir(agent, args, None).await
}
#[cfg(test)]
pub(crate) async fn handle_upload_trace_for_test(
    agent: &MvpAgent,
    args: &acp::ExtRequest,
    session_dir: Option<std::path::PathBuf>,
) -> ExtResult {
    handle_upload_trace_with_session_dir(agent, args, session_dir).await
}
async fn handle_upload_trace_with_session_dir(
    _agent: &MvpAgent,
    args: &acp::ExtRequest,
    _session_dir_override: Option<std::path::PathBuf>,
) -> ExtResult {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct UploadTraceRequest {
        #[allow(dead_code)]
        session_id: String,
        /// Absent on legacy trace-card uploads; an unknown value fails the parse.
        #[serde(default)]
        #[allow(dead_code)]
        intent: Option<FeedbackTraceUploadIntent>,
        /// Shell-issued by the successful feedback POST and consumed before archive I/O.
        #[serde(default)]
        #[allow(dead_code)]
        trace_upload_token: Option<String>,
    }
    let _req: UploadTraceRequest = parse_params(args)?;
    Err(acp::Error::internal_error().data("trace upload is not available"))
}
