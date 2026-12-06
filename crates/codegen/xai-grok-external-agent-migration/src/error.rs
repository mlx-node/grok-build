use std::path::{Path, PathBuf};

#[derive(Debug, thiserror::Error)]
pub enum MigrationError {
    #[error("failed to {operation} {path}: {source}")]
    Io {
        operation: &'static str,
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error(
        "{action}: existing config at {path} is not valid TOML ({source}). Fix the file (or move it aside) and retry."
    )]
    InvalidToml {
        action: &'static str,
        path: PathBuf,
        #[source]
        source: xai_grok_config::toml_de::ParseError,
    },

    #[error("{section} is not a table")]
    NotATable { section: &'static str },

    #[error("{path} is the home folder, which has no project folder; run the import in a project")]
    NoProjectFolder { path: PathBuf },

    #[error("{section} is not an array")]
    NotAnArray { section: String },

    #[error("{place} is not a JSON object")]
    NotAJsonObject { place: String },

    #[error("{path}: hooks.{event} is not a JSON array")]
    NotAJsonArray { path: PathBuf, event: String },

    #[error("failed to serialize MCP server {name}: {source}")]
    McpSerialize {
        name: String,
        #[source]
        source: toml::ser::Error,
    },

    #[error("failed to serialize {path}: {source}")]
    TomlSerialize {
        path: PathBuf,
        #[source]
        source: toml::ser::Error,
    },

    #[error("could not store the secret values of the imported MCP servers: {0}")]
    Secrets(#[from] xai_grok_secrets::SecretsError),

    #[error("a new secret id for an imported MCP server is already taken; import again")]
    SecretIdTaken,

    #[error("failed to serialize {path}: {source}")]
    JsonSerialize {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
}

impl MigrationError {
    pub(crate) fn io(operation: &'static str, path: &Path, source: std::io::Error) -> Self {
        Self::Io {
            operation,
            path: path.to_path_buf(),
            source,
        }
    }
}
