//! Extension handler for `x.ai/compact_conversation`.

use agent_client_protocol as acp;
use tokio::sync::oneshot;

use super::{ExtResult, parse_params, to_raw_response};
use crate::agent::MvpAgent;
use crate::session::{CompactConversationRequest, CompactConversationResponse, SessionCommand};

#[tracing::instrument(skip_all, fields(method = %args.method))]
pub async fn handle(agent: &MvpAgent, args: &acp::ExtRequest) -> ExtResult {
    match args.method.as_ref() {
        m if m.starts_with("x.ai/compact_conversation") => handle_compact(agent, args).await,
        _ => Err(acp::Error::method_not_found()),
    }
}

async fn handle_compact(agent: &MvpAgent, args: &acp::ExtRequest) -> ExtResult {
    let req: CompactConversationRequest = parse_params(args)?;
    let sid: acp::SessionId = req.session_id.into();
    let session_handle = agent.resident_handle(&sid);
    let (tx, rx) = oneshot::channel();
    if let Some(session) = session_handle {
        let _ = session
            .cmd_tx
            .send(SessionCommand::CompactSession { respond_to: tx });
    }
    // Pass the session error through; rewrapping buries the detail in a Debug dump.
    rx.await
        .map_err(|_| acp::Error::internal_error().data("session failed to respond"))??;
    to_raw_response(&CompactConversationResponse {})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_request_deserializes_session_id() {
        let req: CompactConversationRequest =
            serde_json::from_str(r#"{"sessionId":"sess-1"}"#).expect("valid request");
        assert_eq!(req.session_id, "sess-1");
    }
}
