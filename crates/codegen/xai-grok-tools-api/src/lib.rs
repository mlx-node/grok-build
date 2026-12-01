//! Shared API definitions for Grok tools: wire config types, config validation,
//! and canonical slash-command wording.
//!
//! Used by the tools library and host services that must not depend on the
//! tools implementation crate.

#![deny(clippy::indexing_slicing)]

pub mod config_validation;
pub mod slash_commands;

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ToolConfigEntry {
    pub id: String,
    #[serde(default)]
    pub params_json: Option<String>,
    #[serde(default)]
    pub name_override: Option<String>,
    #[serde(default)]
    pub params_name_overrides: std::collections::HashMap<String, String>,
    #[serde(default)]
    pub behavior_version: Option<String>,
    #[serde(default)]
    pub description_override: Option<String>,
}

/// Default client-facing tool name derived from a namespaced tool id. Tool ids are colon-separated `Namespace:tool`
/// (e.g. `GrokBuild:grep`); the default name is the segment after the FIRST colon, so an id with embedded colons
/// (`ns:a:b`) resolves to `a`. Ids without a colon are returned as-is.
pub fn default_client_name(id: &str) -> &str {
    id.split(':').nth(1).unwrap_or(id)
}

#[cfg(test)]
mod default_client_name_tests {
    use super::default_client_name;

    #[test]
    fn pins_first_colon_derivation() {
        assert_eq!(default_client_name("GrokBuild:grep"), "grep");
        assert_eq!(default_client_name("ns:a:b"), "a");
        assert_eq!(default_client_name("bare"), "bare");
        assert_eq!(default_client_name(""), "");
    }
}
