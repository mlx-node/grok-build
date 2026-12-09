//! The MCP server a call's permission was asked for. A call whose server changed, or changed hands, before it runs is
//! not sent: its arguments and the ACP tool call id the client approved go to no other server.

use super::*;
use crate::session::mcp_servers::{McpServerBinding, mcp_server_name, parse_mcp_tool_name};
use xai_grok_agent::config::McpServerRef;

/// Who declared the server a session holds under a name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum McpOwner {
    Client,
    AgentFile,
    DiskOrPlugin,
}

/// What an MCP call's permission was asked for: the server's registration and who declared it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct McpCallBinding {
    pub(super) registration: McpServerBinding,
    owner: McpOwner,
}

impl SessionActor {
    /// `None` for a call whose target names no MCP server.
    pub(super) async fn mcp_call_binding(&self, target: &str) -> Option<McpCallBinding> {
        let (server, _) = parse_mcp_tool_name(target)?;
        Some(self.bind_mcp_server(&server).await)
    }

    pub(super) async fn mcp_binding_holds(&self, binding: &McpCallBinding) -> bool {
        self.bind_mcp_server(&binding.registration.server).await == *binding
    }

    async fn bind_mcp_server(&self, server: &str) -> McpCallBinding {
        let registration = self.mcp_state.lock().await.server_binding(server);
        McpCallBinding {
            registration,
            owner: self.mcp_owner(server),
        }
    }

    fn mcp_owner(&self, server: &str) -> McpOwner {
        let seed = self.initial_client_mcp_servers.borrow();
        if seed.names.iter().any(|name| name == server) {
            // An agent file never takes a name the client sent, even one whose entries admission dropped.
            return if seed
                .admitted
                .iter()
                .any(|entry| mcp_server_name(entry) == server)
            {
                McpOwner::Client
            } else {
                McpOwner::DiskOrPlugin
            };
        }
        let inline = self
            .agent
            .borrow()
            .definition()
            .mcp_servers
            .iter()
            .any(|entry| matches!(entry, McpServerRef::Inline { name, .. } if name == server));
        if inline {
            McpOwner::AgentFile
        } else {
            McpOwner::DiskOrPlugin
        }
    }
}
