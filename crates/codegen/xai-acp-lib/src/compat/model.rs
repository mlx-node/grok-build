//! Model-selection compatibility types preserved from `agent-client-protocol-schema` 0.11.4.
//!
//! `agent-client-protocol-schema` 0.13.5+ removed the legacy `unstable_session_model`
//! types (`ModelId`, `ModelInfo`, `SessionModelState`, `SetSessionModelRequest`,
//! `SetSessionModelResponse`, and `AGENT_METHOD_NAMES.session_set_model`) in favor of
//! `SessionConfigOption`. `grok-build` and external clients (e.g. `mlx-node`) still
//! exchange these fields and `session/set_model` over JSON-RPC, so this module retains
//! their exact wire format and Rust API.

use std::{ops::Deref, sync::Arc};

use agent_client_protocol::{
    schema::IntoOption,
    v1::schema::{AGENT_METHOD_NAMES as V1_AGENT_METHOD_NAMES, Meta, SessionId},
};
use derive_more::Display;
use serde::{Deserialize, Serialize};

/// A unique identifier for a model.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash, Display)]
#[serde(transparent)]
pub struct ModelId(pub Arc<str>);

impl ModelId {
    /// Wraps a string as a typed [`ModelId`].
    #[must_use]
    pub fn new(id: impl Into<Arc<str>>) -> Self {
        Self(id.into())
    }
}

impl From<Arc<str>> for ModelId {
    fn from(id: Arc<str>) -> Self {
        Self(id)
    }
}

impl From<String> for ModelId {
    fn from(id: String) -> Self {
        Self(Arc::from(id))
    }
}

impl From<&str> for ModelId {
    fn from(id: &str) -> Self {
        Self(Arc::from(id))
    }
}

impl Deref for ModelId {
    type Target = str;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl AsRef<str> for ModelId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

/// Information about a selectable model.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ModelInfo {
    /// Unique identifier for the model.
    pub model_id: ModelId,
    /// Human-readable name of the model.
    pub name: String,
    /// Optional description of the model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Extension metadata (`_meta`).
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "_meta")]
    pub meta: Option<Meta>,
}

impl ModelInfo {
    #[must_use]
    pub fn new(model_id: impl Into<ModelId>, name: impl Into<String>) -> Self {
        Self {
            model_id: model_id.into(),
            name: name.into(),
            description: None,
            meta: None,
        }
    }

    /// Optional description of the model.
    #[must_use]
    pub fn description(mut self, description: impl IntoOption<String>) -> Self {
        self.description = description.into_option();
        self
    }

    /// Extension metadata (`_meta`).
    #[must_use]
    pub fn meta(mut self, meta: impl IntoOption<Meta>) -> Self {
        self.meta = meta.into_option();
        self
    }
}

/// The set of models and the one currently active for a session.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SessionModelState {
    /// The current model the agent is using.
    pub current_model_id: ModelId,
    /// The set of models that the agent can use.
    pub available_models: Vec<ModelInfo>,
    /// Extension metadata (`_meta`).
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "_meta")]
    pub meta: Option<Meta>,
}

impl SessionModelState {
    #[must_use]
    pub fn new(current_model_id: impl Into<ModelId>, available_models: Vec<ModelInfo>) -> Self {
        Self {
            current_model_id: current_model_id.into(),
            available_models,
            meta: None,
        }
    }

    /// Extension metadata (`_meta`).
    #[must_use]
    pub fn meta(mut self, meta: impl IntoOption<Meta>) -> Self {
        self.meta = meta.into_option();
        self
    }
}

/// Request parameters for `session/set_model`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SetSessionModelRequest {
    /// The ID of the session to set the model for.
    pub session_id: SessionId,
    /// The ID of the model to set.
    pub model_id: ModelId,
    /// Extension metadata (`_meta`).
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "_meta")]
    pub meta: Option<Meta>,
}

impl SetSessionModelRequest {
    #[must_use]
    pub fn new(session_id: impl Into<SessionId>, model_id: impl Into<ModelId>) -> Self {
        Self {
            session_id: session_id.into(),
            model_id: model_id.into(),
            meta: None,
        }
    }

    /// Extension metadata (`_meta`).
    #[must_use]
    pub fn meta(mut self, meta: impl IntoOption<Meta>) -> Self {
        self.meta = meta.into_option();
        self
    }
}

/// Response to `session/set_model`.
///
/// Accepts JSON `null` as [`Default::default()`] (matching `schema 1.22.0` default-on-null
/// semantics for empty response objects).
#[derive(Default, Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SetSessionModelResponse {
    /// Extension metadata (`_meta`).
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "_meta")]
    pub meta: Option<Meta>,
}

impl SetSessionModelResponse {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Extension metadata (`_meta`).
    #[must_use]
    pub fn meta(mut self, meta: impl IntoOption<Meta>) -> Self {
        self.meta = meta.into_option();
        self
    }
}

impl<'de> Deserialize<'de> for SetSessionModelResponse {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Wire {
            #[serde(default, rename = "_meta")]
            meta: Option<Meta>,
        }

        match Option::<Wire>::deserialize(deserializer)? {
            Some(wire) => Ok(Self { meta: wire.meta }),
            None => Ok(Self::default()),
        }
    }
}

/// Names of all methods that agents handle, including the legacy `session/set_model` method.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentMethodNames {
    /// Method for initializing the connection.
    pub initialize: &'static str,
    /// Method for authenticating with the agent.
    pub authenticate: &'static str,
    /// Method for creating a new session.
    pub session_new: &'static str,
    /// Method for loading an existing session.
    pub session_load: &'static str,
    /// Method for setting the mode for a session.
    pub session_set_mode: &'static str,
    /// Method for setting a configuration option for a session.
    pub session_set_config_option: &'static str,
    /// Method for sending a prompt to the agent.
    pub session_prompt: &'static str,
    /// Notification for cancelling operations.
    pub session_cancel: &'static str,
    /// Method for selecting a model for a given session (compat).
    pub session_set_model: &'static str,
    /// Method for listing existing sessions.
    pub session_list: &'static str,
    /// Method for deleting an existing session.
    pub session_delete: &'static str,
    /// Method for resuming an existing session.
    pub session_resume: &'static str,
    /// Method for closing an active session.
    pub session_close: &'static str,
    /// Method for logging out of an authenticated session.
    pub logout: &'static str,
}

/// Wire method name for `session/set_model`.
pub(crate) const SESSION_SET_MODEL_METHOD_NAME: &str = "session/set_model";

/// Constant containing all agent method names, including `session_set_model`.
pub const AGENT_METHOD_NAMES: AgentMethodNames = AgentMethodNames {
    initialize: V1_AGENT_METHOD_NAMES.initialize,
    authenticate: V1_AGENT_METHOD_NAMES.authenticate,
    session_new: V1_AGENT_METHOD_NAMES.session_new,
    session_load: V1_AGENT_METHOD_NAMES.session_load,
    session_set_mode: V1_AGENT_METHOD_NAMES.session_set_mode,
    session_set_config_option: V1_AGENT_METHOD_NAMES.session_set_config_option,
    session_prompt: V1_AGENT_METHOD_NAMES.session_prompt,
    session_cancel: V1_AGENT_METHOD_NAMES.session_cancel,
    session_set_model: SESSION_SET_MODEL_METHOD_NAME,
    session_list: V1_AGENT_METHOD_NAMES.session_list,
    session_delete: V1_AGENT_METHOD_NAMES.session_delete,
    session_resume: V1_AGENT_METHOD_NAMES.session_resume,
    session_close: V1_AGENT_METHOD_NAMES.session_close,
    logout: V1_AGENT_METHOD_NAMES.logout,
};
