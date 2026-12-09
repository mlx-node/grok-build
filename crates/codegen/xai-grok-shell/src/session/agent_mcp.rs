//! Materialize `AgentDefinition.mcp_servers` and overlay them onto a disk/client merge.
//!
//! Agent.md servers win over the disk merge by name, never over a server the ACP client
//! supplied. Rebuild keeps live names that were not part of the previous overlay; hot-reload
//! and `UpdateMcpServers` replace wholesale from merge plus overlay.

use std::collections::HashSet;
use std::path::Path;

use xai_acp_lib::acp;
use serde::Deserialize;
use xai_grok_agent::config::{AgentDefinition, McpServerRef};
use xai_grok_tools::types::compat::CompatConfig;

use crate::session::mcp_servers::{McpMetaConfigMap, mcp_server_name};

/// Inputs shared by disk rematerialize and the rebuild keep-live path.
pub(crate) struct RematerializeParams<'a> {
    pub initial_client_mcp_servers: crate::session::managed_mcp::ClientMcpSeed,
    /// Seat cwd for disk/client merge so child/worktree owned-only + mcpInheritance stay.
    pub cwd: &'a Path,
    /// Parent project cwd for the kill switch. `None` uses `cwd`.
    pub parent_cwd: Option<&'a Path>,
    pub plugin_registry: Option<&'a xai_grok_agent::plugins::PluginRegistry>,
    pub compat: &'a CompatConfig,
    pub definition: &'a AgentDefinition,
}

/// Plugin ignore, folder-trust, inline/named parse, then managed-policy plus the
/// `enabled = false` / `disabled_mcp_servers` kill switch.
///
/// `named_lookup` is the pre-overlay merge (parent path) or parent snapshot (child).
/// Disabled names never leave this function, so overlay cannot re-append them, and neither do
/// inline entries named in `client_names` (the client approves calls to its own servers by name).
pub(crate) fn materialize_agent_mcp_servers(
    definition: &AgentDefinition,
    named_lookup: &[acp::McpServer],
    client_names: &[String],
    cwd: &Path,
) -> Vec<acp::McpServer> {
    materialize(definition, named_lookup, client_names, &[], cwd).0
}

/// [`materialize_agent_mcp_servers`] for a helper against its parent's admitted list. An inline entry named for a
/// client server in `unconnected` (the helper inherits that server, but the parent has no live client for it, as
/// while it reconnects the server) becomes the parent's admitted entry of that name, so the helper starts its own.
/// Each server taken from the parent's list comes with the parent's `_meta.mcpConfig` entry of its name, so the
/// helper's client is built as the parent's is.
pub(crate) fn materialize_helper_mcp_servers(
    definition: &AgentDefinition,
    parent_configs: &[acp::McpServer],
    parent_meta: &McpMetaConfigMap,
    client_names: &[String],
    unconnected: &[String],
    cwd: &Path,
) -> (Vec<acp::McpServer>, McpMetaConfigMap) {
    let (servers, from_parent) =
        materialize(definition, parent_configs, client_names, unconnected, cwd);
    let meta = from_parent
        .into_iter()
        .filter_map(|name| parent_meta.get(&name).cloned().map(|meta| (name, meta)))
        .collect();
    (servers, meta)
}

/// The servers, and the names of those taken from `named_lookup`.
fn materialize(
    definition: &AgentDefinition,
    named_lookup: &[acp::McpServer],
    client_names: &[String],
    unconnected: &[String],
    cwd: &Path,
) -> (Vec<acp::McpServer>, Vec<String>) {
    let mut from_lookup = Vec::new();
    let servers = if definition.mcp_servers.is_empty() {
        Vec::new()
    } else if definition.plugin_name.is_some() {
        tracing::warn!(
            agent = %definition.name,
            plugin = ?definition.plugin_name,
            "ignoring mcpServers on plugin agent (not supported for security)"
        );
        Vec::new()
    } else if !crate::agent::folder_trust::agent_inline_hooks_allowed(definition.scope, || {
        crate::agent::folder_trust::project_scope_allowed(cwd)
    }) {
        tracing::warn!(
            agent = %definition.name,
            "ignoring mcpServers on untrusted project agent (folder not trusted; re-run with --trust)"
        );
        Vec::new()
    } else {
        parse_agent_mcp_server_refs(
            definition,
            named_lookup,
            client_names,
            unconnected,
            &mut from_lookup,
        )
    };
    let servers = crate::session::managed_mcp::filter_policy_blocked_agent_mcp(servers, cwd);
    from_lookup.retain(|name| servers.iter().any(|s| mcp_server_name(s) == name));
    (servers, from_lookup)
}

/// Insert materialized agent.md servers by name so they win over the disk merge.
pub(crate) fn overlay_agent_mcp_servers(
    merged: &mut Vec<acp::McpServer>,
    overlay: Vec<acp::McpServer>,
) {
    for server in overlay {
        let name = mcp_server_name(&server);
        if let Some(slot) = merged
            .iter_mut()
            .find(|existing| mcp_server_name(existing) == name)
        {
            *slot = server;
        } else {
            merged.push(server);
        }
    }
}

/// Materialize against the current merge, then insert-wins by name.
pub(crate) fn apply_agent_mcp_overlay(
    merged: &mut Vec<acp::McpServer>,
    definition: &AgentDefinition,
    client_names: &[String],
    cwd: &Path,
) {
    let overlay = materialize_agent_mcp_servers(definition, merged, client_names, cwd);
    overlay_agent_mcp_servers(merged, overlay);
}

/// Disk merge uses seat `cwd`. Kill-switch policy uses `parent_cwd` when the seat is a child.
pub(crate) fn rematerialize_with_agent_overlay(
    params: RematerializeParams<'_>,
) -> Vec<acp::McpServer> {
    let policy_cwd = params.parent_cwd.unwrap_or(params.cwd);
    let mut merged = crate::session::managed_mcp::merge_managed_mcp_servers(
        params.initial_client_mcp_servers.admitted,
        params.cwd,
        params.plugin_registry,
        params.compat,
    );
    apply_agent_mcp_overlay(
        &mut merged,
        params.definition,
        &params.initial_client_mcp_servers.names,
        policy_cwd,
    );
    merged
}

/// Rebuild: rematerialize disk/client + the new seat, then keep live names outside
/// the previous overlay. The disk/client layer is the actor's admitted seed.
pub(crate) fn rematerialize_live_for_agent_seat(
    live: &[acp::McpServer],
    previous_mcp_servers: &[McpServerRef],
    params: RematerializeParams<'_>,
) -> Vec<acp::McpServer> {
    let previous_names = agent_overlay_names(previous_mcp_servers);
    let mut desired = rematerialize_with_agent_overlay(params);
    let mut desired_names: HashSet<String> = desired
        .iter()
        .map(|s| mcp_server_name(s).to_owned())
        .collect();
    for server in live {
        let name = mcp_server_name(server).to_owned();
        if desired_names.contains(&name) || previous_names.contains(&name) {
            continue;
        }
        desired.push(server.clone());
        desired_names.insert(name);
    }
    desired
}

fn agent_overlay_names(mcp_servers: &[McpServerRef]) -> HashSet<String> {
    mcp_servers
        .iter()
        .map(mcp_server_ref_name)
        .map(str::to_owned)
        .collect()
}

fn mcp_server_ref_name(entry: &McpServerRef) -> &str {
    match entry {
        McpServerRef::Named(name) | McpServerRef::Inline { name, .. } => name,
    }
}

fn parse_agent_mcp_server_refs(
    definition: &AgentDefinition,
    named_lookup: &[acp::McpServer],
    client_names: &[String],
    unconnected: &[String],
    from_lookup: &mut Vec<String>,
) -> Vec<acp::McpServer> {
    let mut take = |name: &str| {
        let found = named_lookup
            .iter()
            .find(|s| mcp_server_name(s) == name)
            .cloned();
        if found.is_some() {
            from_lookup.push(name.to_owned());
        }
        found
    };
    definition
        .mcp_servers
        .iter()
        .filter_map(|entry| match entry {
            // Not the client seed: a reload's vendor admission may have dropped its entries.
            McpServerRef::Named(name) => take(name).or_else(|| {
                tracing::warn!(
                    agent = %definition.name,
                    server = name,
                    "mcpServers: named ref not found in parent"
                );
                None
            }),
            // Even an equal copy: equality ignores header order, the transport does not.
            McpServerRef::Inline { name, .. } if client_names.contains(name) => {
                if unconnected.contains(name)
                    && let Some(admitted) = take(name)
                {
                    return Some(admitted);
                }
                tracing::warn!(
                    agent = %definition.name,
                    server = name,
                    "mcpServers: skipping a server that would replace the client's server of the same name"
                );
                None
            }
            McpServerRef::Inline { name, config } => {
                parse_inline_mcp_server(definition, name, config)
            }
        })
        .collect()
}

fn parse_inline_mcp_server(
    definition: &AgentDefinition,
    name: &str,
    config: &serde_json::Value,
) -> Option<acp::McpServer> {
    let obj = config.as_object()?;
    match parse_acp_mcp_object(name, obj) {
        Ok(server) => return Some(server),
        Err(acp_err) => {
            tracing::debug!(
                server = name,
                error = %acp_err,
                "ACP wire format parse failed, trying map-keyed"
            );
        }
    }
    match xai_grok_config_types::McpServerConfig::deserialize(config) {
        Ok(cfg) => acp_server_from_config(definition, name, cfg),
        Err(e) => {
            tracing::warn!(
                agent = %definition.name,
                server = name,
                error = %e,
                "mcpServers: inline config could not be parsed"
            );
            None
        }
    }
}

fn acp_server_from_config(
    definition: &AgentDefinition,
    name: &str,
    cfg: xai_grok_config_types::McpServerConfig,
) -> Option<acp::McpServer> {
    let Some(mut server) = cfg.to_acp_mcp_server(name) else {
        if cfg.enabled {
            tracing::warn!(
                agent = %definition.name,
                server = name,
                "mcpServers: inline config dropped (setup block or empty url)"
            );
        } else {
            tracing::debug!(
                agent = %definition.name,
                server = name,
                "mcpServers: skipping disabled inline server"
            );
        }
        return None;
    };
    xai_grok_config::mcp_servers::canonicalize_mcp_maps(&mut server);
    Some(server)
}

fn parse_acp_mcp_object(
    name: &str,
    obj: &serde_json::Map<String, serde_json::Value>,
) -> Result<acp::McpServer, serde_json::Error> {
    let mut flat = obj.clone();
    flat.insert(
        "name".to_owned(),
        serde_json::Value::String(name.to_owned()),
    );
    serde_json::from_value(serde_json::Value::Object(flat))
}

#[cfg(test)]
#[path = "agent_mcp_tests.rs"]
mod tests;
