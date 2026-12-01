//! Projection for the `tool.execution` tracing span.

use super::types::{
    CanonicalToolId, InvocationId, InvocationSource, ProductModelId, ReadProfile,
    ToolContractVersion, ToolOutputLimit, ToolSourceReason, ToolSourceStatus,
};
use xai_grok_tools::registry::types::{FinalizedToolset, RegisteredToolIdentity};
use xai_grok_tools::types::output::{GrepSearchOutput, ToolOutput};
use xai_grok_tools::types::source_summary::ToolSourceSummary;
use xai_grok_tools::types::tool_call_origin::ToolCallOrigin;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SourceProjection {
    pub status: ToolSourceStatus,
    pub reason: Option<ToolSourceReason>,
}

/// Grep classification uses `exit_code` only. stdout/stderr are content, and
/// match counts are not incompleteness, so there is no typed partial signal.
pub(crate) fn source_projection(output: Option<&ToolOutput>) -> SourceProjection {
    match output {
        Some(ToolOutput::GrepSearch(grep)) => grep_source(grep),
        _ => SourceProjection {
            status: ToolSourceStatus::Unknown,
            reason: Some(ToolSourceReason::NotInstrumented),
        },
    }
}

fn grep_source(grep: &GrepSearchOutput) -> SourceProjection {
    match grep.exit_code {
        0 => SourceProjection {
            status: ToolSourceStatus::Succeeded,
            reason: None,
        },
        1 => SourceProjection {
            status: ToolSourceStatus::Empty,
            reason: None,
        },
        _ => SourceProjection {
            status: ToolSourceStatus::Failed,
            reason: Some(ToolSourceReason::SearchUnclassifiedExit),
        },
    }
}

pub(crate) fn coarse_span_outcome(legacy: &'static str, source: &SourceProjection) -> &'static str {
    if source.status.is_failure() && legacy == "success" {
        "error"
    } else {
        legacy
    }
}

pub(crate) struct PreparedToolFacts<'a> {
    pub requested_model: Option<&'a str>,
    pub invocation_id: &'a str,
    pub tool_id: &'a str,
    pub tool_version: Option<&'a str>,
}

pub(crate) struct ToolExecutionInput<'a> {
    pub prepared: PreparedToolFacts<'a>,
    pub output: Option<&'a ToolOutput>,
    pub legacy_outcome: &'static str,
    pub legacy_success: bool,
    pub result_size: i64,
    pub summary: Option<&'a ToolSourceSummary>,
    pub origin: Option<&'a ToolCallOrigin>,
}

#[derive(Clone, Debug)]
pub(crate) struct ToolCallProjection {
    pub model_id: Option<ProductModelId>,
    pub invocation_id: InvocationId,
    pub tool_id: CanonicalToolId,
    pub tool_version: Option<ToolContractVersion>,
    pub source: SourceProjection,
    pub invocation_source: Option<InvocationSource>,
    pub output_limit: Option<ToolOutputLimit>,
    pub read: Option<ReadProfile>,
}

/// Outcome fields are declared `Empty` because `record` on an undeclared field is dropped.
fn declare_tool_execution_span(
    parent: &tracing::Span,
    session_id: &str,
    tool_name: &str,
    hook_tool_name: &str,
    tool_call_id: &str,
    raw_arguments_len: usize,
    retry: bool,
) -> tracing::Span {
    let mcp_server =
        crate::session::mcp_servers::parse_mcp_tool_name(hook_tool_name).map(|(server, _)| server);
    let span = tracing::info_span!(
        parent: parent,
        "tool.execution",
        session_id = %session_id,
        tool_name = %tool_name,
        model_id = tracing::field::Empty,
        invocation_id = tracing::field::Empty,
        tool_id = tracing::field::Empty,
        tool_version = tracing::field::Empty,
        source_status = tracing::field::Empty,
        source_reason = tracing::field::Empty,
        invocation_source = tracing::field::Empty,
        output_limit = tracing::field::Empty,
        read_file_role = tracing::field::Empty,
        read_skill_match = tracing::field::Empty,
        read_skill_source = tracing::field::Empty,
        read_selection = tracing::field::Empty,
        read_limit_kind = tracing::field::Empty,
        read_lines_applicability = tracing::field::Empty,
        read_lines_limit = tracing::field::Empty,
        read_lines_observed = tracing::field::Empty,
        read_lines_disposition = tracing::field::Empty,
        read_bytes_applicability = tracing::field::Empty,
        read_bytes_limit = tracing::field::Empty,
        read_bytes_observed = tracing::field::Empty,
        read_bytes_disposition = tracing::field::Empty,
        read_tokens_applicability = tracing::field::Empty,
        read_tokens_limit = tracing::field::Empty,
        read_tokens_observed = tracing::field::Empty,
        read_tokens_disposition = tracing::field::Empty,
        read_source_bytes = tracing::field::Empty,
        read_returned_lines = tracing::field::Empty,
        read_returned_bytes = tracing::field::Empty,
        // Same value under both names: `tool_call_id` is the join key, `tool_use_id` is kept for existing queries
        tool_use_id = %tool_call_id,
        tool_call_id = %tool_call_id,
        retry,
        server_name = tracing::field::Empty,
        success = tracing::field::Empty,
        outcome = tracing::field::Empty,
        tool_input_size_bytes = raw_arguments_len as i64,
        tool_result_size_bytes = tracing::field::Empty,
    );
    if let Some(id) = mcp_server.as_deref() {
        span.record("server_name", id);
    }
    span
}

#[cfg(feature = "test-support")]
pub fn tool_execution_span(
    parent: &tracing::Span,
    session_id: &str,
    tool_name: &str,
    hook_tool_name: &str,
    tool_call_id: &str,
    raw_arguments_len: usize,
    retry: bool,
) -> tracing::Span {
    declare_tool_execution_span(
        parent,
        session_id,
        tool_name,
        hook_tool_name,
        tool_call_id,
        raw_arguments_len,
        retry,
    )
}

#[cfg(not(feature = "test-support"))]
pub(crate) fn tool_execution_span(
    parent: &tracing::Span,
    session_id: &str,
    tool_name: &str,
    hook_tool_name: &str,
    tool_call_id: &str,
    raw_arguments_len: usize,
    retry: bool,
) -> tracing::Span {
    declare_tool_execution_span(
        parent,
        session_id,
        tool_name,
        hook_tool_name,
        tool_call_id,
        raw_arguments_len,
        retry,
    )
}

pub(crate) fn record_tool_execution(
    span: tracing::Span,
    input: ToolExecutionInput<'_>,
) -> (ToolCallProjection, bool) {
    let projection = project_tool_call(input.prepared, input.output, input.summary, input.origin);
    let success = input.legacy_success && !projection.source.status.is_failure();
    span.record("success", success);
    span.record(
        "outcome",
        coarse_span_outcome(input.legacy_outcome, &projection.source),
    );
    span.record("tool_result_size_bytes", input.result_size);
    // Approved grok ids only. Unknown stays absent.
    if let Some(model) = projection.model_id.as_ref() {
        span.record("model_id", model.as_str());
    }
    span.record("invocation_id", projection.invocation_id.as_str());
    span.record("tool_id", projection.tool_id.as_str());
    if let Some(version) = projection.tool_version {
        span.record("tool_version", version.as_str());
    }
    span.record("source_status", projection.source.status.as_ref());
    if let Some(reason) = projection.source.reason {
        span.record("source_reason", reason.as_ref());
    }
    super::read_profile::record_read_fields(
        &span,
        projection.invocation_source,
        projection.output_limit,
        projection.read.as_ref(),
    );
    (projection, success)
}

fn project_tool_call(
    prepared: PreparedToolFacts<'_>,
    output: Option<&ToolOutput>,
    summary: Option<&ToolSourceSummary>,
    origin: Option<&ToolCallOrigin>,
) -> ToolCallProjection {
    let tool_id =
        CanonicalToolId::from_qualified(prepared.tool_id).unwrap_or_else(CanonicalToolId::opaque);
    let (read_source, output_limit, read) = super::read_profile::read_projection(&tool_id, summary);
    ToolCallProjection {
        model_id: prepared
            .requested_model
            .and_then(ProductModelId::from_requested),
        invocation_id: InvocationId::from_host(prepared.invocation_id)
            .unwrap_or_else(InvocationId::generate),
        tool_id,
        tool_version: prepared
            .tool_version
            .and_then(ToolContractVersion::from_registered),
        source: read_source.unwrap_or_else(|| source_projection(output)),
        invocation_source: super::read_profile::invocation_source(origin),
        output_limit,
        read,
    }
}

pub(crate) fn tool_identity(
    toolset: &FinalizedToolset,
    client_name: &str,
) -> (String, Option<String>) {
    match toolset.registered_identity(client_name) {
        Some(RegisteredToolIdentity { tool_id, version }) => {
            let id =
                CanonicalToolId::from_qualified(&tool_id).unwrap_or_else(CanonicalToolId::opaque);
            let version = version
                .as_deref()
                .and_then(ToolContractVersion::from_registered)
                .map(|version| version.as_str().to_owned());
            (id.as_str().to_owned(), version)
        }
        None => (CanonicalToolId::OPAQUE.to_owned(), None),
    }
}

pub(crate) fn requested_model_snapshot(model: Option<&str>) -> Option<String> {
    model
        .map(str::trim)
        .filter(|model| !model.is_empty())
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use xai_grok_tools::types::output::{GrepSearchOutput, TextOutput};

    const VALID_INVOCATION_ID: &str = "018f6b6c-7b3a-7c3a-8c3a-000000000001";

    fn projected(
        requested_model: Option<&str>,
        invocation_id: &str,
        tool_id: &str,
        tool_version: Option<&str>,
        output: Option<&ToolOutput>,
        legacy_success: bool,
    ) -> (ToolCallProjection, bool) {
        record_tool_execution(
            tracing::Span::none(),
            ToolExecutionInput {
                prepared: PreparedToolFacts {
                    requested_model,
                    invocation_id,
                    tool_id,
                    tool_version,
                },
                output,
                legacy_outcome: "success",
                legacy_success,
                result_size: 8,
                summary: None,
                origin: None,
            },
        )
    }

    fn grep_result(exit_code: i32) -> ToolOutput {
        ToolOutput::GrepSearch(GrepSearchOutput {
            stdout: b"CANARY_STDOUT /tmp/secret-project/main.rs".to_vec(),
            stderr: b"CANARY_STDERR".to_vec(),
            exit_code,
            match_count: 4,
            file_matches: Vec::new(),
        })
    }

    #[test]
    fn grep_projection_uses_exit_code_and_does_not_invent_span_reasons() {
        let cases = [
            (0, ToolSourceStatus::Succeeded, None),
            (1, ToolSourceStatus::Empty, None),
            (
                2,
                ToolSourceStatus::Failed,
                Some(ToolSourceReason::SearchUnclassifiedExit),
            ),
            (
                -1,
                ToolSourceStatus::Failed,
                Some(ToolSourceReason::SearchUnclassifiedExit),
            ),
        ];
        assert_eq!(
            ToolSourceReason::SearchUnclassifiedExit.as_ref(),
            "search.unclassified_exit"
        );
        assert_eq!(
            serde_json::to_value(ToolSourceReason::SearchUnclassifiedExit).unwrap(),
            serde_json::json!("search.unclassified_exit")
        );
        assert_eq!(ToolSourceStatus::Failed.as_ref(), "failed");
        for (exit_code, status, reason) in cases {
            let projected = source_projection(Some(&grep_result(exit_code)));
            assert_eq!(projected.status, status);
            assert_eq!(projected.reason, reason);
            assert_ne!(
                projected
                    .reason
                    .map(|reason| -> &'static str { reason.into() }),
                Some("timeout")
            );
            assert_ne!(
                projected
                    .reason
                    .map(|reason| -> &'static str { reason.into() }),
                Some("early_stop")
            );
            assert_ne!(
                projected
                    .reason
                    .map(|reason| -> &'static str { reason.into() }),
                Some("spawn_failure")
            );
        }
        assert!(!grep_result(-1).is_error());
        assert!(grep_result(2).is_error());
        let failed = source_projection(Some(&grep_result(-1)));
        assert_eq!(coarse_span_outcome("success", &failed), "error");
        assert_eq!(
            coarse_span_outcome("permission_rejected", &failed),
            "permission_rejected"
        );
        let empty = source_projection(Some(&grep_result(1)));
        assert_eq!(coarse_span_outcome("success", &empty), "success");
        let other = source_projection(Some(&ToolOutput::Text(TextOutput::from(
            "CANARY_BODY".to_owned(),
        ))));
        assert_eq!(other.status, ToolSourceStatus::Unknown);
        assert_eq!(other.reason, Some(ToolSourceReason::NotInstrumented));

        let (failed_projection, failed_success) = projected(
            Some("grok-4.6"),
            VALID_INVOCATION_ID,
            "GrokBuild:grep",
            Some("current"),
            Some(&grep_result(-1)),
            true,
        );
        assert!(!failed_success);
        assert_eq!(failed_projection.source.status, ToolSourceStatus::Failed);
        assert_eq!(
            failed_projection.source.reason,
            Some(ToolSourceReason::SearchUnclassifiedExit)
        );
        assert_eq!(
            coarse_span_outcome("success", &failed_projection.source),
            "error"
        );

        let (empty_projection, empty_success) = projected(
            Some("grok-4.6"),
            VALID_INVOCATION_ID,
            "GrokBuild:grep",
            Some("current"),
            Some(&grep_result(1)),
            true,
        );
        assert!(empty_success);
        assert_eq!(empty_projection.source.status, ToolSourceStatus::Empty);
        assert_eq!(
            coarse_span_outcome("success", &empty_projection.source),
            "success"
        );
    }

    #[test]
    fn projection_filters_model_id_tool_id_tool_version_and_invocation_id() {
        let (known, _) = projected(
            Some("grok-4.6"),
            VALID_INVOCATION_ID,
            "GrokBuild:read_file",
            Some("current"),
            None,
            true,
        );
        assert_eq!(
            known.model_id.as_ref().map(ProductModelId::as_str),
            Some("grok-4.6")
        );
        assert_eq!(known.invocation_id.as_str(), VALID_INVOCATION_ID);
        assert_eq!(known.tool_id.as_str(), "GrokBuild:read_file");
        assert_eq!(
            known.tool_version.map(ToolContractVersion::as_str),
            Some("current")
        );

        let (opaque, _) = projected(
            Some("grok-4.6"),
            VALID_INVOCATION_ID,
            "opaque",
            None,
            None,
            true,
        );
        assert_eq!(opaque.tool_id.as_str(), CanonicalToolId::OPAQUE);

        let (custom, _) = projected(
            Some("/tmp/secret-project"),
            "provider-call-not-a-uuid",
            "search_code",
            Some("nope"),
            None,
            true,
        );
        assert_eq!(custom.model_id, None);
        assert_eq!(custom.tool_id.as_str(), CanonicalToolId::OPAQUE);
        assert_eq!(custom.tool_version, None);
        assert_ne!(custom.invocation_id.as_str(), "provider-call-not-a-uuid");
        assert!(uuid::Uuid::parse_str(custom.invocation_id.as_str()).is_ok());

        let (mcp, _) = projected(
            Some("grok"),
            VALID_INVOCATION_ID,
            "MCP:server_tool",
            Some("legacy-0.4.10"),
            None,
            true,
        );
        assert_eq!(
            mcp.model_id.as_ref().map(ProductModelId::as_str),
            Some("grok")
        );
        assert_eq!(mcp.tool_id.as_str(), CanonicalToolId::OPAQUE);
        assert_eq!(
            mcp.tool_version.map(ToolContractVersion::as_str),
            Some("legacy-0.4.10")
        );
    }
}
