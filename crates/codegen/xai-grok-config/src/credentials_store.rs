//! `[credentials] store`: where the agent keeps MCP secrets (OAuth tokens, env and header values).

use crate::ConfigLayers;

#[cfg(test)]
#[path = "credentials_store_tests.rs"]
mod tests;

/// Dotted config path of the setting.
pub const CREDENTIALS_STORE_CONFIG_PATH: &str = "credentials.store";

/// The `[credentials] store` value. The environment can also ask for an in-memory store; config cannot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CredentialStoreSetting {
    /// The OS keychain where this build and platform support it, else the 0600 file.
    #[default]
    Auto,
    /// The OS keychain, or an error when it cannot be used. Never falls back to the file.
    Keychain,
    /// The 0600 `credentials.json` file.
    File,
}

impl CredentialStoreSetting {
    /// The value as written in config.toml.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Keychain => "keychain",
            Self::File => "file",
        }
    }

    /// Exact, case-sensitive match on the written form.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "auto" => Some(Self::Auto),
            "keychain" => Some(Self::Keychain),
            "file" => Some(Self::File),
            _ => None,
        }
    }
}

/// Why `[credentials] store` could not be read.
#[derive(Debug, thiserror::Error)]
pub enum CredentialStoreSettingError {
    #[error("[credentials] must be a table, found {found}")]
    SectionNotATable { found: &'static str },
    #[error(
        "[credentials] store must be a string (\"auto\", \"keychain\" or \"file\"), found {found}"
    )]
    NotAString { found: &'static str },
    #[error(
        "[credentials] store = \"memory\" is not accepted in config; only the \
         MLX_AGENT_CREDENTIALS_STORE environment variable can select it"
    )]
    MemoryInConfig,
    #[error("[credentials] store must be \"auto\", \"keychain\" or \"file\", found \"{value}\"")]
    Unknown { value: String },
    #[error("failed to read the config for [credentials] store: {0}")]
    Load(#[from] std::io::Error),
}

/// `[credentials] store` from a merged config value. A missing section or key is `Auto`.
pub fn credential_store_setting(
    config: &toml::Value,
) -> Result<CredentialStoreSetting, CredentialStoreSettingError> {
    let Some(section) = config.get("credentials") else {
        return Ok(CredentialStoreSetting::Auto);
    };
    let Some(table) = section.as_table() else {
        return Err(CredentialStoreSettingError::SectionNotATable {
            found: section.type_str(),
        });
    };
    let Some(store) = table.get("store") else {
        return Ok(CredentialStoreSetting::Auto);
    };
    let Some(text) = store.as_str() else {
        return Err(CredentialStoreSettingError::NotAString {
            found: store.type_str(),
        });
    };
    if text == "memory" {
        return Err(CredentialStoreSettingError::MemoryInConfig);
    }
    CredentialStoreSetting::parse(text).ok_or_else(|| CredentialStoreSettingError::Unknown {
        value: text.to_owned(),
    })
}

/// `[credentials] store` from the managed, user and requirements layers of the live `$GROK_HOME`.
/// Campaigns and the `GROK_CONFIG` overlay are left out: neither may move where secrets are kept.
pub fn load_credential_store_setting() -> Result<CredentialStoreSetting, CredentialStoreSettingError>
{
    let layers = ConfigLayers::load()?;
    credential_store_setting(&layers.effective_config_base_without_overlay())
}
