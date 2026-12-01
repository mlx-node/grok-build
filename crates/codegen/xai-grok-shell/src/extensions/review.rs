//! `x.ai/review/*` extension handlers: inline code review storage is unavailable in this build.

use agent_client_protocol as acp;

use super::{ExtResult, parse_params};
use crate::agent::MvpAgent;
use crate::session::{CommentDeleteRequest, CommentRequest};

/// Handle inline code review events.
/// Cloud review storage is removed in this build, so valid requests return an explicit error
/// instead of falsely acknowledging unpersisted writes.
pub(super) async fn handle_review(_agent: &MvpAgent, args: &acp::ExtRequest) -> ExtResult {
    match args.method.as_ref() {
        "x.ai/review/comment" => {
            let _request: CommentRequest = parse_params(args)?;
            Err(acp::Error::internal_error().data("review storage is not available in this build"))
        }
        "x.ai/review/comment/delete" => {
            let _request: CommentDeleteRequest = parse_params(args)?;
            Err(acp::Error::internal_error().data("review storage is not available in this build"))
        }
        _ => Err(acp::Error::method_not_found()),
    }
}
