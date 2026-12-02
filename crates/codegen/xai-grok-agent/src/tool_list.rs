//! Which toolset tools an agent's `tools` allowlist keeps and its `disallowed_tools` denylist removes

use std::collections::HashSet;

use xai_grok_tools::registry::types::ToolConfig;
use xai_grok_tools::types::tool::ToolKind;

use crate::config::{AGENT_TASK_CLASSIFIER_RE, short_tool_name, tool_id_eq, tool_id_matches};

/// An `Agent` or `Task` allowlist entry keeps the task tool and its lifecycle companions.
const TASK_DEPS: &[&str] = &["task", "get_task_output", "kill_task", "wait_tasks"];

/// Tools that existed in older versions and have been retired. Treating them as
/// known-unavailable prevents legacy allowlists from falling back to the full
/// toolset and prevents saved inline profiles from failing to load.
pub(crate) const RETIRED_TOOL_IDS: &[&str] = &[
    "GrokBuild:send_feedback",
    "GrokBuild:web_search",
    "GrokBuild:web_fetch",
    "GrokBuild:lsp",
    "GrokBuild:image_gen",
    "GrokBuild:image_edit",
    "GrokBuild:image_to_video",
    "GrokBuild:reference_to_video",
    "GrokBuild:memory_search",
    "GrokBuild:memory_get",
    "Codex:apply_patch",
    "Codex:read_file",
    "Codex:list_dir",
    "Codex:grep_files",
    "GrokBuildConcise:run_terminal_cmd",
    "GrokBuildConcise:read_file",
    "GrokBuildConcise:search_replace",
    "GrokBuildHashline:hashline_read",
    "GrokBuildHashline:hashline_edit",
    "GrokBuildHashline:hashline_grep",
    "OpenCode:bash",
    "OpenCode:edit",
    "OpenCode:glob",
    "OpenCode:grep",
    "OpenCode:read",
    "OpenCode:skill",
    "OpenCode:todowrite",
];

pub fn is_retired_tool_id(name: &str) -> bool {
    RETIRED_TOOL_IDS.iter().any(|id| tool_id_eq(name, id))
}

/// Historical `ToolKind` of each retired tool ID so requirement pruning only cascades on
/// dependencies actually broken by stripping a retired tool.
pub(crate) const RETIRED_TOOL_KINDS: &[(&str, ToolKind)] = &[
    ("GrokBuild:send_feedback", ToolKind::Feedback),
    ("GrokBuild:web_search", ToolKind::WebSearch),
    ("GrokBuild:web_fetch", ToolKind::WebFetch),
    ("GrokBuild:lsp", ToolKind::Lsp),
    ("GrokBuild:image_gen", ToolKind::ImageGen),
    ("GrokBuild:image_edit", ToolKind::ImageGen),
    ("GrokBuild:image_to_video", ToolKind::ImageToVideo),
    ("GrokBuild:reference_to_video", ToolKind::ReferenceToVideo),
    ("GrokBuild:memory_search", ToolKind::MemorySearch),
    ("GrokBuild:memory_get", ToolKind::MemoryGet),
    ("Codex:apply_patch", ToolKind::Edit),
    ("Codex:read_file", ToolKind::Read),
    ("Codex:list_dir", ToolKind::ListDir),
    ("Codex:grep_files", ToolKind::Search),
    ("GrokBuildConcise:run_terminal_cmd", ToolKind::Execute),
    ("GrokBuildConcise:read_file", ToolKind::Read),
    ("GrokBuildConcise:search_replace", ToolKind::Edit),
    ("GrokBuildHashline:hashline_read", ToolKind::Read),
    ("GrokBuildHashline:hashline_edit", ToolKind::Edit),
    ("GrokBuildHashline:hashline_grep", ToolKind::Search),
    ("OpenCode:bash", ToolKind::Execute),
    ("OpenCode:edit", ToolKind::Edit),
    ("OpenCode:glob", ToolKind::List),
    ("OpenCode:grep", ToolKind::Search),
    ("OpenCode:read", ToolKind::Read),
    ("OpenCode:skill", ToolKind::Skill),
    ("OpenCode:todowrite", ToolKind::Plan),
];

pub(crate) fn retired_tool_kind(name: &str) -> Option<ToolKind> {
    RETIRED_TOOL_KINDS
        .iter()
        .find(|&&(id, _)| tool_id_eq(name, id))
        .map(|&(_, kind)| kind)
}

/// Retired replacement-tool IDs mapped to the surviving standard tool ID that
/// took their place. Used ONLY for denylists so legacy `disallowedTools` and
/// `--disallowed-tools` entries (e.g. `hashline_edit` from `[toolset]
/// file_toolset = "hashline"`) keep blocking the equivalent surviving tool;
/// NEVER used to widen allowlists.
pub(crate) const RETIRED_TOOL_DENY_ALIASES: &[(&str, &str)] = &[
    ("GrokBuildHashline:hashline_read", "GrokBuild:read_file"),
    ("GrokBuildHashline:hashline_edit", "GrokBuild:search_replace"),
    ("GrokBuildHashline:hashline_grep", "GrokBuild:grep"),
    ("GrokBuildConcise:run_terminal_cmd", "GrokBuild:run_terminal_cmd"),
    ("GrokBuildConcise:read_file", "GrokBuild:read_file"),
    ("GrokBuildConcise:search_replace", "GrokBuild:search_replace"),
    ("Codex:apply_patch", "GrokBuild:search_replace"),
    ("Codex:read_file", "GrokBuild:read_file"),
    ("Codex:list_dir", "GrokBuild:list_dir"),
    ("Codex:grep_files", "GrokBuild:grep"),
    ("OpenCode:bash", "GrokBuild:run_terminal_cmd"),
    ("OpenCode:edit", "GrokBuild:search_replace"),
    ("OpenCode:glob", "GrokBuild:list_dir"),
    ("OpenCode:grep", "GrokBuild:grep"),
    ("OpenCode:read", "GrokBuild:read_file"),
    ("OpenCode:todowrite", "GrokBuild:todo_write"),
];

fn retired_denylist_target(entry: &str) -> Option<&'static str> {
    RETIRED_TOOL_DENY_ALIASES
        .iter()
        .find(|&&(retired_id, _)| {
            tool_id_eq(entry, retired_id)
                || (entry.contains(':') && entry.eq_ignore_ascii_case(retired_id))
                || (!entry.contains(':')
                    && claude_tool_kind(entry).is_none()
                    && entry.eq_ignore_ascii_case(short_tool_name(retired_id)))
        })
        .map(|&(_, target)| target)
}

/// Whether a denylist `entry` blocks `tool_id` — either directly by ID/short name
/// or via a retired replacement-tool alias mapped to its surviving standard tool.
pub(crate) fn denylist_entry_matches_tool(entry: &str, tool_id: &str) -> bool {
    tool_id_eq(entry, tool_id)
        || retired_denylist_target(entry).is_some_and(|target| tool_id_eq(tool_id, target))
}

/// Whether any denylist entry in `entries` blocks `tool_id`.
pub(crate) fn denylist_matches(entries: &[String], tool_id: &str) -> bool {
    entries
        .iter()
        .any(|entry| denylist_entry_matches_tool(entry, tool_id))
}

/// Whether `entries` blocks `tool_id` solely via a retired replacement-tool alias
/// (not via a direct ID or short-name match).
pub(crate) fn denylist_matched_via_retired_alias(entries: &[String], tool_id: &str) -> bool {
    !tool_id_matches(entries, tool_id) && denylist_matches(entries, tool_id)
}

/// The Grok [`ToolKind`] a vendor-compat `tools:` allowlist entry resolves to, so a plugin's upstream allowlist still binds.
/// Backed by the shared vendor-to-Grok tool registry in `xai-grok-tools` (also used by the hook matcher).
fn claude_tool_kind(name: &str) -> Option<ToolKind> {
    xai_grok_tools::types::kind_for(name)
}

#[derive(Debug, Clone, Copy)]
pub enum ToolList<'a> {
    /// Keeps only the tools it names. An entry among `known_tool_ids` names a real tool the toolset lacks.
    Allowlist { known_tool_ids: &'a HashSet<String> },
    /// Removes the tools it names by id.
    Denylist,
}

#[derive(Debug)]
#[must_use]
pub struct ListedTools<'a> {
    /// The toolset tools that remain, for an allowlist and a denylist alike.
    pub tools: Vec<&'a ToolConfig>,
    /// The `Agent` and `Task` entries, which restrict spawning instead of naming a tool.
    pub spawn_directives: Vec<&'a str>,
    /// Recognized names with no enabled tool.
    /// A vendor name that resolves to a kind the toolset enables does not land here, and neither does an `mcp__*` entry.
    /// A denylist entry that matches no tool id does.
    pub unmatched: Vec<&'a str>,
    /// Allowlist entries that name no tool this build knows. Any one keeps the whole toolset.
    pub unknown: Vec<&'a str>,
}

/// The subagent types a spawn directive such as `Agent(explore, plan)` names, lowercased; a bare `Agent` names none.
pub fn subagent_types(entry: &str) -> impl Iterator<Item = String> {
    AGENT_TASK_CLASSIFIER_RE
        .captures(entry)
        .and_then(|directive| directive.get(1))
        .into_iter()
        .flat_map(|types| types.as_str().split(','))
        .map(|name| name.trim().to_lowercase())
        .filter(|name| !name.is_empty())
}

pub fn listed_tools<'a>(
    list: ToolList<'_>,
    entries: &'a [String],
    toolset: &'a [ToolConfig],
) -> ListedTools<'a> {
    let (spawn_directives, names): (Vec<&str>, Vec<&str>) = entries
        .iter()
        .map(String::as_str)
        .partition(|entry| AGENT_TASK_CLASSIFIER_RE.is_match(entry));
    let in_toolset = |name: &str| toolset.iter().any(|tool| tool_id_eq(name, &tool.id));

    match list {
        ToolList::Denylist => ListedTools {
            tools: toolset
                .iter()
                .filter(|tool| !denylist_matches(entries, &tool.id))
                .collect(),
            unmatched: names
                .into_iter()
                .filter(|name| {
                    !toolset
                        .iter()
                        .any(|tool| denylist_entry_matches_tool(name, &tool.id))
                })
                .collect(),
            spawn_directives,
            unknown: Vec::new(),
        },
        ToolList::Allowlist { known_tool_ids } => {
            let present_kinds: HashSet<ToolKind> =
                toolset.iter().filter_map(|tool| tool.kind).collect();
            let mut allow_kinds = HashSet::new();
            let mut unmatched = Vec::new();
            let mut unknown = Vec::new();
            // `mcp__*` is always-on: never unknown, cannot trip the full-toolset fallback
            for name in names
                .into_iter()
                .filter(|name| !name.starts_with("mcp__") && !in_toolset(name))
            {
                match claude_tool_kind(name) {
                    // A recognized name must restrict, not restore the full toolset; an unavailable one (e.g. disabled web search) is a no-op.
                    Some(kind) if present_kinds.contains(&kind) => {
                        allow_kinds.insert(kind);
                    }
                    Some(_) => unmatched.push(name),
                    None if known_tool_ids.iter().any(|id| tool_id_eq(name, id))
                        || is_retired_tool_id(name) =>
                    {
                        unmatched.push(name);
                    }
                    None => unknown.push(name),
                }
            }

            let spawns = !spawn_directives.is_empty();
            let tools = toolset
                .iter()
                .filter(|tool| {
                    // An unknown name (typo / a tool we don't model): keep the full toolset rather than cripple the agent
                    !unknown.is_empty()
                        || tool_id_matches(entries, &tool.id)
                        || tool.kind.is_some_and(|kind| allow_kinds.contains(&kind))
                        || (spawns && TASK_DEPS.contains(&short_tool_name(&tool.id)))
                        // MCP access is always-on under a `tools:` allowlist (compat parity): keep the `search_tool`/`use_tool` meta-tools
                        // To remove it, deny them via `disallowed_tools`; the denylist runs first and wins
                        || matches!(tool.kind, Some(ToolKind::SearchTool | ToolKind::UseTool))
                })
                .collect();
            ListedTools {
                tools,
                spawn_directives,
                unmatched,
                unknown,
            }
        }
    }
}

#[cfg(test)]
#[path = "tool_list_tests.rs"]
mod tests;
