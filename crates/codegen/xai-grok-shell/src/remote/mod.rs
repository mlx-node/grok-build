//! Model catalog discovery and response parsing.
pub mod client;
mod model_source;
pub(crate) use client::DEFAULT_CONTEXT_WINDOW;
pub use client::{BackendError, FetchModelsResult};
pub(crate) use model_source::{ModelSource, active_model_source};
