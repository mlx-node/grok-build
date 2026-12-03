//! Session response compatibility types carrying both `models` and `config_options`.
//!
//! `agent-client-protocol-schema` 1.22.0 removed the `models` field from
//! `NewSessionResponse`, `LoadSessionResponse`, and `ResumeSessionResponse`.
//! These compatibility structs preserve the exact `0.11.4` + `1.22.0` wire schema
//! (including `models`, `configOptions`, `modes`, and `_meta`), as well as JSON `null`
//! deserialization tolerance for `LoadSessionResponse` and `ResumeSessionResponse`.

use agent_client_protocol::{
    schema::IntoOption,
    v1::schema::{Meta, SessionConfigOption, SessionId, SessionModeState},
};
use serde::{Deserialize, Serialize};

use super::model::SessionModelState;

/// Response from creating a new session (`session/new`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct NewSessionResponse {
    /// Unique identifier for the created session.
    pub session_id: SessionId,
    /// Initial mode state if supported by the agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modes: Option<SessionModeState>,
    /// Initial model state if supported by the agent (compat).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub models: Option<SessionModelState>,
    /// Initial session configuration options if supported by the agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_options: Option<Vec<SessionConfigOption>>,
    /// Extension metadata (`_meta`).
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "_meta")]
    pub meta: Option<Meta>,
}

impl NewSessionResponse {
    #[must_use]
    pub fn new(session_id: impl Into<SessionId>) -> Self {
        Self {
            session_id: session_id.into(),
            modes: None,
            models: None,
            config_options: None,
            meta: None,
        }
    }

    /// Initial mode state if supported by the agent.
    #[must_use]
    pub fn modes(mut self, modes: impl IntoOption<SessionModeState>) -> Self {
        self.modes = modes.into_option();
        self
    }

    /// Initial model state if supported by the agent.
    #[must_use]
    pub fn models(mut self, models: impl IntoOption<SessionModelState>) -> Self {
        self.models = models.into_option();
        self
    }

    /// Initial session configuration options if supported by the agent.
    #[must_use]
    pub fn config_options(
        mut self,
        config_options: impl IntoOption<Vec<SessionConfigOption>>,
    ) -> Self {
        self.config_options = config_options.into_option();
        self
    }

    /// Extension metadata (`_meta`).
    #[must_use]
    pub fn meta(mut self, meta: impl IntoOption<Meta>) -> Self {
        self.meta = meta.into_option();
        self
    }
}

/// Response from loading an existing session (`session/load`).
///
/// Accepts JSON `null` as [`Default::default()`].
#[derive(Default, Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LoadSessionResponse {
    /// Initial mode state if supported by the agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modes: Option<SessionModeState>,
    /// Initial model state if supported by the agent (compat).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub models: Option<SessionModelState>,
    /// Initial session configuration options if supported by the agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_options: Option<Vec<SessionConfigOption>>,
    /// Extension metadata (`_meta`).
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "_meta")]
    pub meta: Option<Meta>,
}

impl LoadSessionResponse {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Initial mode state if supported by the agent.
    #[must_use]
    pub fn modes(mut self, modes: impl IntoOption<SessionModeState>) -> Self {
        self.modes = modes.into_option();
        self
    }

    /// Initial model state if supported by the agent.
    #[must_use]
    pub fn models(mut self, models: impl IntoOption<SessionModelState>) -> Self {
        self.models = models.into_option();
        self
    }

    /// Initial session configuration options if supported by the agent.
    #[must_use]
    pub fn config_options(
        mut self,
        config_options: impl IntoOption<Vec<SessionConfigOption>>,
    ) -> Self {
        self.config_options = config_options.into_option();
        self
    }

    /// Extension metadata (`_meta`).
    #[must_use]
    pub fn meta(mut self, meta: impl IntoOption<Meta>) -> Self {
        self.meta = meta.into_option();
        self
    }
}

impl<'de> Deserialize<'de> for LoadSessionResponse {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Wire {
            #[serde(default)]
            modes: Option<SessionModeState>,
            #[serde(default)]
            models: Option<SessionModelState>,
            #[serde(default)]
            config_options: Option<Vec<SessionConfigOption>>,
            #[serde(default, rename = "_meta")]
            meta: Option<Meta>,
        }

        match Option::<Wire>::deserialize(deserializer)? {
            Some(wire) => Ok(Self {
                modes: wire.modes,
                models: wire.models,
                config_options: wire.config_options,
                meta: wire.meta,
            }),
            None => Ok(Self::default()),
        }
    }
}

/// Response from resuming an existing session (`session/resume`).
///
/// Accepts JSON `null` as [`Default::default()`].
#[derive(Default, Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ResumeSessionResponse {
    /// Initial mode state if supported by the agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modes: Option<SessionModeState>,
    /// Initial model state if supported by the agent (compat).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub models: Option<SessionModelState>,
    /// Initial session configuration options if supported by the agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_options: Option<Vec<SessionConfigOption>>,
    /// Extension metadata (`_meta`).
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "_meta")]
    pub meta: Option<Meta>,
}

impl ResumeSessionResponse {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Initial mode state if supported by the agent.
    #[must_use]
    pub fn modes(mut self, modes: impl IntoOption<SessionModeState>) -> Self {
        self.modes = modes.into_option();
        self
    }

    /// Initial model state if supported by the agent.
    #[must_use]
    pub fn models(mut self, models: impl IntoOption<SessionModelState>) -> Self {
        self.models = models.into_option();
        self
    }

    /// Initial session configuration options if supported by the agent.
    #[must_use]
    pub fn config_options(
        mut self,
        config_options: impl IntoOption<Vec<SessionConfigOption>>,
    ) -> Self {
        self.config_options = config_options.into_option();
        self
    }

    /// Extension metadata (`_meta`).
    #[must_use]
    pub fn meta(mut self, meta: impl IntoOption<Meta>) -> Self {
        self.meta = meta.into_option();
        self
    }
}

impl<'de> Deserialize<'de> for ResumeSessionResponse {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Wire {
            #[serde(default)]
            modes: Option<SessionModeState>,
            #[serde(default)]
            models: Option<SessionModelState>,
            #[serde(default)]
            config_options: Option<Vec<SessionConfigOption>>,
            #[serde(default, rename = "_meta")]
            meta: Option<Meta>,
        }

        match Option::<Wire>::deserialize(deserializer)? {
            Some(wire) => Ok(Self {
                modes: wire.modes,
                models: wire.models,
                config_options: wire.config_options,
                meta: wire.meta,
            }),
            None => Ok(Self::default()),
        }
    }
}
