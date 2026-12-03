//! Compatibility facade over `agent-client-protocol` 5.6.1 preserving the 0.10.4
//! `?Send` `Agent` / `Client` traits, `AgentSideConnection` / `ClientSideConnection`,
//! and legacy model-selection wire types.

mod connection;
mod model;
mod session_responses;
#[cfg(test)]
mod tests;
mod traits;

pub use agent_client_protocol::schema::{
    IndexMap, IntoMaybeUndefined, IntoOption, MaybeUndefined, MethodDispatchError, ProtocolVersion,
};
pub use agent_client_protocol::v1::schema::*;

// Explicit re-exports shadow colliding symbols from `agent_client_protocol::v1::schema::*`.
pub use self::connection::{AgentSideConnection, ClientSideConnection};
pub use self::model::{
    AGENT_METHOD_NAMES, AgentMethodNames, ModelId, ModelInfo, SessionModelState,
    SetSessionModelRequest, SetSessionModelResponse,
};
pub use self::session_responses::{LoadSessionResponse, NewSessionResponse, ResumeSessionResponse};
pub use self::traits::{Agent, AgentSide, Client, ClientSide};
