//! In-process registry of type-erased tool handles keyed by [`ToolId`].

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, RwLock};

use crate::tool::{ArcTool, Tool};
use xai_tool_protocol::ToolId;

/// Thread-safe in-process registry mapping [`ToolId`] to [`ArcTool`].
#[derive(Clone, Default)]
pub struct LocalRegistry {
    tools: Arc<RwLock<HashMap<ToolId, ArcTool>>>,
}

impl fmt::Debug for LocalRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let len = self.tools.read().unwrap_or_else(|e| e.into_inner()).len();
        f.debug_struct("LocalRegistry").field("tools", &len).finish()
    }
}

impl LocalRegistry {
    /// Construct an empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a typed [`Tool`] implementation by value, returning any displaced handle.
    pub fn register<T: Tool + 'static>(&self, tool: T) -> Option<ArcTool> {
        let id = tool.id();
        let handle: ArcTool = Arc::new(tool);
        self.tools
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, handle)
    }

    /// Resolve `tool_id` to its registered handle, if present.
    pub fn find(&self, tool_id: &ToolId) -> Option<ArcTool> {
        self.tools
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(tool_id)
            .cloned()
    }

    /// Remove the handle bound to `tool_id`, returning `true` if one was present.
    pub fn unregister(&self, tool_id: &ToolId) -> bool {
        self.tools
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(tool_id)
            .is_some()
    }

    /// Number of registered tools.
    pub fn len(&self) -> usize {
        self.tools.read().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// Whether the registry contains no tools.
    pub fn is_empty(&self) -> bool {
        self.tools
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
    }

    /// Whether `tool_id` is currently registered.
    pub fn contains(&self, tool_id: &ToolId) -> bool {
        self.tools
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(tool_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ListToolsContext, ToolCallContext, ToolError, ToolOutput};
    use schemars::JsonSchema;
    use serde::{Deserialize, Serialize};
    use xai_tool_types::ToolDescription;

    #[derive(Debug, Deserialize, JsonSchema)]
    struct EchoArgs {
        msg: String,
    }

    #[derive(Debug, Serialize)]
    struct EchoOut {
        msg: String,
    }

    impl ToolOutput for EchoOut {}

    #[derive(Debug)]
    struct EchoTool(&'static str);

    impl Tool for EchoTool {
        type Args = EchoArgs;
        type Output = EchoOut;

        fn id(&self) -> ToolId {
            ToolId::new(self.0).expect("valid tool id")
        }

        fn description(&self, _ctx: &ListToolsContext) -> ToolDescription {
            ToolDescription::new(self.0, "echo")
        }

        async fn run(&self, _ctx: ToolCallContext, args: Self::Args) -> Result<EchoOut, ToolError> {
            Ok(EchoOut { msg: args.msg })
        }
    }

    #[test]
    fn register_find_replace_and_unregister() {
        let registry = LocalRegistry::new();
        assert!(registry.is_empty());

        let id = ToolId::new("echo").unwrap();
        assert!(registry.register(EchoTool("echo")).is_none());
        assert_eq!(registry.len(), 1);
        assert!(registry.contains(&id));
        assert!(registry.find(&id).is_some());

        // Re-registering returns the displaced handle.
        assert!(registry.register(EchoTool("echo")).is_some());
        assert_eq!(registry.len(), 1);

        assert!(registry.unregister(&id));
        assert!(!registry.unregister(&id));
        assert!(registry.is_empty());
        assert!(registry.find(&id).is_none());
    }
}
