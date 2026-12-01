//! Tool-execution span projection types (local tracing spans only).

use serde::Serialize;

/// Host invocation id. Only a UUID is representable, so a provider call id or a path cannot be written here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub(crate) struct InvocationId(String);

impl InvocationId {
    pub(crate) fn generate() -> Self {
        Self(uuid::Uuid::now_v7().to_string())
    }

    pub(crate) fn from_host(id: &str) -> Option<Self> {
        uuid::Uuid::parse_str(id).ok().map(|_| Self(id.to_owned()))
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

/// Qualified registry id, or the one opaque class for unknown, custom, and dynamic names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub(crate) struct CanonicalToolId(String);

impl CanonicalToolId {
    pub(crate) const OPAQUE: &'static str = "opaque";

    pub(crate) fn opaque() -> Self {
        Self(Self::OPAQUE.to_owned())
    }

    /// `Namespace:id` from a finalized registration. Rejects aliases, MCP names, and paths.
    pub(crate) fn from_qualified(id: &str) -> Option<Self> {
        let (namespace, tool) = id.split_once(':')?;
        if namespace.is_empty()
            || tool.is_empty()
            || namespace == "MCP"
            || tool.contains(':')
            || id.contains("__")
            || id.contains('/')
            || id.contains('\\')
            || id.contains(' ')
            || !namespace.chars().all(|c| c.is_ascii_alphanumeric())
            || !tool.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            return None;
        }
        Some(Self(id.to_owned()))
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

/// Managed behavior version. Anything else is omitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub(crate) struct ToolContractVersion(&'static str);

impl ToolContractVersion {
    pub(crate) const ALLOWED: &'static [&'static str] = &["current", "legacy-0.4.10"];

    pub(crate) fn from_registered(version: &str) -> Option<Self> {
        Self::ALLOWED
            .iter()
            .find(|known| **known == version)
            .map(|known| Self(known))
    }

    pub(crate) fn as_str(self) -> &'static str {
        self.0
    }
}

/// Approved grok model id for span recording. Custom names stay absent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub(crate) struct ProductModelId(String);

impl ProductModelId {
    pub(crate) fn from_requested(model: &str) -> Option<Self> {
        if !is_approved_model_id(model) || looks_like_credential(model) {
            return None;
        }
        Some(Self(model.to_owned()))
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

fn looks_like_credential(model: &str) -> bool {
    static CREDENTIAL_PATTERNS: std::sync::LazyLock<regex::RegexSet> =
        std::sync::LazyLock::new(|| {
            regex::RegexSet::new([
                r"\b(?:sk-|xai-)[A-Za-z0-9-]{20,}",
                r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b",
                r"\b(?:glpat-|xox[abp]-|xapp-)[A-Za-z0-9-]{10,}",
                r"\bAIza[0-9A-Za-z-]{35}",
                r"\beyJ[A-Za-z0-9-]{8,}\.[A-Za-z0-9-]{8,}\.[A-Za-z0-9-]{8,}\b",
            ])
            .expect("valid credential patterns")
        });
    CREDENTIAL_PATTERNS.is_match(model)
}

fn is_approved_model_id(model: &str) -> bool {
    if model == "grok" {
        return true;
    }
    let Some(rest) = model.strip_prefix("grok-") else {
        return false;
    };
    !rest.is_empty()
        && rest.len() <= 64
        && !rest.starts_with('-')
        && !rest.ends_with('-')
        && !rest.contains("--")
        && rest
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, strum::AsRefStr, strum::IntoStaticStr)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub(crate) enum ToolSourceStatus {
    Unknown,
    Succeeded,
    Empty,
    Failed,
    Partial,
}

impl ToolSourceStatus {
    pub(crate) fn is_failure(self) -> bool {
        matches!(self, Self::Failed)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, strum::AsRefStr, strum::IntoStaticStr)]
pub(crate) enum ToolSourceReason {
    #[serde(rename = "not_instrumented")]
    #[strum(serialize = "not_instrumented")]
    NotInstrumented,
    #[serde(rename = "search.unclassified_exit")]
    #[strum(serialize = "search.unclassified_exit")]
    SearchUnclassifiedExit,
    #[serde(rename = "read.not_found")]
    #[strum(serialize = "read.not_found")]
    ReadNotFound,
    #[serde(rename = "read.directory")]
    #[strum(serialize = "read.directory")]
    ReadDirectory,
    #[serde(rename = "read.denied")]
    #[strum(serialize = "read.denied")]
    ReadDenied,
    #[serde(rename = "read.ignored")]
    #[strum(serialize = "read.ignored")]
    ReadIgnored,
    #[serde(rename = "read.binary")]
    #[strum(serialize = "read.binary")]
    ReadBinary,
    #[serde(rename = "read.token_limit")]
    #[strum(serialize = "read.token_limit")]
    ReadTokenLimit,
    #[serde(rename = "read.io")]
    #[strum(serialize = "read.io")]
    ReadIo,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, strum::AsRefStr, strum::IntoStaticStr)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub(crate) enum InvocationSource {
    Model,
    UserDirect,
    System,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, strum::AsRefStr, strum::IntoStaticStr)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub(crate) enum ToolOutputLimit {
    Unobserved,
    NotLimited,
    Limited,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, strum::AsRefStr, strum::IntoStaticStr)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub(crate) enum ReadFileRole {
    SkillEntry,
    SkillSupport,
    Instruction,
    Memory,
    Ordinary,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, strum::AsRefStr, strum::IntoStaticStr)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub(crate) enum ReadSkillMatch {
    Registered,
    Unregistered,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, strum::AsRefStr, strum::IntoStaticStr)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub(crate) enum ReadSkillSource {
    Local,
    Repo,
    User,
    Server,
    Bundled,
    Plugin,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, strum::AsRefStr, strum::IntoStaticStr)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub(crate) enum ReadSelection {
    Full,
    ModelWindow,
    DefaultWindow,
    SkillFullRead,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, strum::AsRefStr, strum::IntoStaticStr)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub(crate) enum ReadLimitKind {
    None,
    Lines,
    Bytes,
    Tokens,
    Multiple,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, strum::AsRefStr, strum::IntoStaticStr)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub(crate) enum CapApplicability {
    Applies,
    NotApplicable,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, strum::AsRefStr, strum::IntoStaticStr)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub(crate) enum CapDisposition {
    Unobserved,
    WithinLimit,
    Truncated,
    Rejected,
    Exempt,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct ReadProfile {
    pub read_file_role: ReadFileRole,
    pub read_skill_match: ReadSkillMatch,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_skill_source: Option<ReadSkillSource>,
    pub read_selection: ReadSelection,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_source_bytes: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_returned_lines: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_returned_bytes: Option<i64>,
    pub read_limit_kind: ReadLimitKind,
    pub read_lines_applicability: CapApplicability,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_lines_limit: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_lines_observed: Option<i64>,
    pub read_lines_disposition: CapDisposition,
    pub read_bytes_applicability: CapApplicability,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_bytes_limit: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_bytes_observed: Option<i64>,
    pub read_bytes_disposition: CapDisposition,
    pub read_tokens_applicability: CapApplicability,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_tokens_limit: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_tokens_observed: Option<i64>,
    pub read_tokens_disposition: CapDisposition,
}

#[cfg(test)]
mod tests {
    use super::ProductModelId;

    #[test]
    fn product_model_id_accepts_known_shapes_and_rejects_credentials() {
        assert_eq!(
            ProductModelId::from_requested("grok-4.1-fast")
                .as_ref()
                .map(ProductModelId::as_str),
            Some("grok-4.1-fast")
        );
        assert!(ProductModelId::from_requested("custom-local-model").is_none());
        let xai_key_like = format!("grok-xai-{}", "A".repeat(24));
        assert!(ProductModelId::from_requested(&xai_key_like).is_none());
        let sk_key_like = format!("grok-sk-{}", "B".repeat(24));
        assert!(ProductModelId::from_requested(&sk_key_like).is_none());
        assert!(ProductModelId::from_requested("grok-AKIA1234567890ABCDEF").is_none());
        assert!(
            ProductModelId::from_requested("grok-eyJabcdefgh.eyJijklmnop.qrstuvwxyz")
                .is_none()
        );
    }
}
