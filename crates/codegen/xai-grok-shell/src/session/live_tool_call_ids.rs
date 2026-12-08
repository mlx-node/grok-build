//! The ACP ids of the tool calls live in one agent, across all its sessions. The client binds a grant to the id it sees in
//! `session/request_permission` and in `tools/call` `_meta`, and a parent and its helper share one MCP client, so two
//! live calls must never share an id, even when a provider names every call `call_0`.

use std::collections::HashSet;
use std::sync::Arc;

use xai_acp_lib::acp;

/// One per agent; every session it spawns, helpers included, holds a clone.
#[derive(Clone, Debug, Default)]
pub(crate) struct LiveToolCallIds(Arc<parking_lot::Mutex<HashSet<Arc<str>>>>);

impl LiveToolCallIds {
    /// The provider's id, or a fresh one when the provider gave none or the id is live.
    pub(crate) fn claim(&self, provider_id: &str) -> LiveToolCallId {
        let mut live = self.0.lock();
        let id: Arc<str> = if provider_id.is_empty() || live.contains(provider_id) {
            Arc::from(xai_tool_protocol::ToolCallId::new_v7().into_inner())
        } else {
            Arc::from(provider_id)
        };
        live.insert(Arc::clone(&id));
        LiveToolCallId {
            id,
            ids: self.clone(),
        }
    }
}

/// Live until dropped.
#[derive(Debug)]
pub(crate) struct LiveToolCallId {
    id: Arc<str>,
    ids: LiveToolCallIds,
}

impl LiveToolCallId {
    pub(crate) fn tool_call_id(&self) -> acp::ToolCallId {
        acp::ToolCallId::new(Arc::clone(&self.id))
    }
}

impl Drop for LiveToolCallId {
    fn drop(&mut self) {
        self.ids.0.lock().remove(&self.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_live_id_is_never_given_twice_and_frees_when_its_call_ends() {
        let ids = LiveToolCallIds::default();
        let parent = ids.claim("call_0");
        assert_eq!("call_0", &*parent.tool_call_id().0);
        let helper = ids.claim("call_0");
        assert_ne!("call_0", &*helper.tool_call_id().0);
        assert!(!helper.tool_call_id().0.is_empty());
        let other_agent = LiveToolCallIds::default().claim("call_0");
        assert_eq!("call_0", &*other_agent.tool_call_id().0);
        drop(parent);
        assert_eq!("call_0", &*ids.claim("call_0").tool_call_id().0);
        let unnamed = ids.claim("");
        assert!(!unnamed.tool_call_id().0.is_empty());
        drop(helper);
        drop(unnamed);
        assert!(ids.0.lock().is_empty());
    }
}
