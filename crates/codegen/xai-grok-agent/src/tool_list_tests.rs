use super::*;

fn tool(id: &str, kind: ToolKind) -> ToolConfig {
    ToolConfig {
        kind: Some(kind),
        ..ToolConfig::from_id(id)
    }
}

fn entries(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

fn ids<'a>(listed: &ListedTools<'a>) -> Vec<&'a str> {
    listed.tools.iter().map(|tool| tool.id.as_str()).collect()
}

#[test]
fn denylist_matches_tool_ids_only() {
    let toolset = [
        tool("GrokBuild:read_file", ToolKind::Read),
        tool("GrokBuild:web_fetch", ToolKind::WebFetch),
    ];
    let denied = entries(&["web_fetch", "GrokBuild:read_file", "Read"]);

    let listed = listed_tools(ToolList::Denylist, &denied, &toolset);

    assert_eq!(
        (Vec::<&str>::new(), vec!["Read"]),
        (ids(&listed), listed.unmatched)
    );
}

#[test]
fn allowlist_reads_a_claude_name_as_its_kind() {
    let toolset = [
        tool("GrokBuild:read_file", ToolKind::Read),
        tool("GrokBuild:grep", ToolKind::Search),
    ];
    let allowed = entries(&["Grep"]);

    let listed = listed_tools(
        ToolList::Allowlist {
            known_tool_ids: &HashSet::new(),
        },
        &allowed,
        &toolset,
    );

    assert_eq!(vec!["GrokBuild:grep"], ids(&listed));
}

#[test]
fn allowlist_keeps_mcp_access() {
    let toolset = [
        tool("GrokBuild:read_file", ToolKind::Read),
        tool("GrokBuild:grep", ToolKind::Search),
        tool("GrokBuild:search_tool", ToolKind::SearchTool),
        tool("GrokBuild:use_tool", ToolKind::UseTool),
    ];
    let allowed = entries(&["read_file"]);

    let listed = listed_tools(
        ToolList::Allowlist {
            known_tool_ids: &HashSet::new(),
        },
        &allowed,
        &toolset,
    );

    assert_eq!(
        vec![
            "GrokBuild:read_file",
            "GrokBuild:search_tool",
            "GrokBuild:use_tool"
        ],
        ids(&listed)
    );
}

#[test]
fn allowlist_mcp_entry_restricts_and_absent_kind_is_unmatched() {
    let toolset = [
        tool("GrokBuild:read_file", ToolKind::Read),
        tool("GrokBuild:grep", ToolKind::Search),
    ];
    for (expected_ids, expected_unmatched, expected_unknown, names) in [
        (
            vec!["GrokBuild:read_file"],
            Vec::<&str>::new(),
            Vec::<&str>::new(),
            &["read_file", "mcp__server__tool"][..],
        ),
        (
            vec!["GrokBuild:read_file"],
            vec!["WebFetch"],
            Vec::<&str>::new(),
            &["read_file", "WebFetch"][..],
        ),
    ] {
        let allowed = entries(names);
        let listed = listed_tools(
            ToolList::Allowlist {
                known_tool_ids: &HashSet::new(),
            },
            &allowed,
            &toolset,
        );
        assert_eq!(
            (expected_ids, expected_unmatched, expected_unknown),
            (ids(&listed), listed.unmatched, listed.unknown),
            "{names:?}"
        );
    }
}

#[test]
fn allowlist_with_an_unknown_name_keeps_the_whole_toolset() {
    let toolset = [
        tool("GrokBuild:read_file", ToolKind::Read),
        tool("GrokBuild:grep", ToolKind::Search),
    ];
    let allowed = entries(&["read_file", "Frobnicate"]);

    let listed = listed_tools(
        ToolList::Allowlist {
            known_tool_ids: &HashSet::new(),
        },
        &allowed,
        &toolset,
    );

    assert_eq!(
        (
            vec!["GrokBuild:read_file", "GrokBuild:grep"],
            vec!["Frobnicate"]
        ),
        (ids(&listed), listed.unknown)
    );
}

#[test]
fn known_tool_the_toolset_lacks_is_unmatched_not_unknown() {
    let toolset = [tool("GrokBuild:read_file", ToolKind::Read)];
    let known_tool_ids = HashSet::from(["GrokBuild:web_search".to_owned()]);
    let allowed = entries(&["read_file", "web_search"]);

    let listed = listed_tools(
        ToolList::Allowlist {
            known_tool_ids: &known_tool_ids,
        },
        &allowed,
        &toolset,
    );

    assert_eq!(
        (
            vec!["GrokBuild:read_file"],
            vec!["web_search"],
            Vec::<&str>::new()
        ),
        (ids(&listed), listed.unmatched, listed.unknown)
    );
}

#[test]
fn spawn_directive_keeps_the_task_tool_and_its_companions() {
    let toolset = [
        tool("GrokBuild:task", ToolKind::Task),
        tool("GrokBuild:get_task_output", ToolKind::BackgroundTaskAction),
        tool("GrokBuild:read_file", ToolKind::Read),
    ];
    let allowed = entries(&["Agent"]);

    let listed = listed_tools(
        ToolList::Allowlist {
            known_tool_ids: &HashSet::new(),
        },
        &allowed,
        &toolset,
    );

    assert_eq!(
        (
            vec!["GrokBuild:task", "GrokBuild:get_task_output"],
            vec!["Agent"]
        ),
        (ids(&listed), listed.spawn_directives)
    );
}

#[test]
fn spawn_directive_names_its_subagent_types_lowercased() {
    for (entry, expected) in [
        ("Agent", Vec::<&str>::new()),
        ("Task()", Vec::new()),
        ("Agent( , )", Vec::new()),
        ("Agent(Explore, plan)", vec!["explore", "plan"]),
        ("read_file", Vec::new()),
    ] {
        assert_eq!(
            expected,
            subagent_types(entry).collect::<Vec<_>>(),
            "{entry}"
        );
    }
}

#[test]
fn shell_lsp_ask_and_task_tool_names_map() {
    assert_eq!(claude_tool_kind("PowerShell"), Some(ToolKind::Execute));
    assert_eq!(claude_tool_kind("LSP"), Some(ToolKind::Lsp));
    assert_eq!(claude_tool_kind("AskUserQuestion"), Some(ToolKind::AskUser));
    for name in ["TaskOutput", "BashOutputTool", "AgentOutputTool"] {
        assert_eq!(claude_tool_kind(name), Some(ToolKind::BackgroundTaskAction));
    }
    assert_eq!(claude_tool_kind("TaskStop"), Some(ToolKind::KillTaskAction));
    assert_eq!(claude_tool_kind("EnterPlanMode"), None);
    assert_eq!(claude_tool_kind("ExitPlanMode"), None);
}

#[test]
fn retired_send_feedback_in_allowlist_does_not_widen_toolset() {
    let toolset = vec![
        ToolConfig::from_id("GrokBuild:read_file"),
        ToolConfig::from_id("GrokBuild:run_terminal_cmd"),
    ];
    for retired in ["send_feedback", "GrokBuild:send_feedback"] {
        let allowed = vec!["read_file".to_string(), retired.to_string()];
        let listed = listed_tools(
            ToolList::Allowlist {
                known_tool_ids: &HashSet::new(),
            },
            &allowed,
            &toolset,
        );
        assert_eq!(
            vec!["GrokBuild:read_file"],
            ids(&listed),
            "retired {retired} must not widen allowlist to shell tools"
        );
        assert!(listed.unknown.is_empty());
        assert_eq!(vec![retired], listed.unmatched);
    }
}

#[test]
fn all_retired_tools_in_legacy_allowlist_stay_bounded() {
    let toolset = vec![
        ToolConfig::from_id("GrokBuild:read_file"),
        ToolConfig::from_id("GrokBuild:run_terminal_cmd"),
        ToolConfig::from_id("GrokBuild:update_goal"),
    ];
    for &retired in RETIRED_TOOL_IDS {
        let allowed = vec!["GrokBuild:read_file".to_string(), retired.to_string()];
        let listed = listed_tools(
            ToolList::Allowlist {
                known_tool_ids: &HashSet::new(),
            },
            &allowed,
            &toolset,
        );
        assert_eq!(
            vec!["GrokBuild:read_file"],
            ids(&listed),
            "retired {retired} must not widen allowlist to unrelated tools"
        );
        assert!(
            listed.unknown.is_empty(),
            "retired {retired} must not be classified as unknown: {:?}",
            listed.unknown
        );
        assert_eq!(vec![retired], listed.unmatched);
    }

    // Legacy allowlist containing every retired tool ID at once stays bounded to `read_file`.
    let mut combined = vec!["GrokBuild:read_file".to_string()];
    combined.extend(RETIRED_TOOL_IDS.iter().map(|id| (*id).to_string()));
    let listed = listed_tools(
        ToolList::Allowlist {
            known_tool_ids: &HashSet::new(),
        },
        &combined,
        &toolset,
    );
    assert_eq!(vec!["GrokBuild:read_file"], ids(&listed));
    assert!(listed.unknown.is_empty());
    assert_eq!(RETIRED_TOOL_IDS.len(), listed.unmatched.len());
}

#[test]
fn retired_hashline_and_alt_names_in_denylist_block_surviving_equivalents() {
    let toolset = [
        tool("GrokBuild:read_file", ToolKind::Read),
        tool("GrokBuild:search_replace", ToolKind::Edit),
        tool("OpenCode:write", ToolKind::Write),
        tool("GrokBuild:grep", ToolKind::Search),
        tool("GrokBuild:list_dir", ToolKind::List),
        tool("GrokBuild:run_terminal_cmd", ToolKind::Execute),
        tool("GrokBuild:todo_write", ToolKind::Plan),
    ];

    for edit_alias in [
        "hashline_edit",
        "GrokBuildHashline:hashline_edit",
        "grokbuildhashline:hashline_edit",
        "HASHLINE_EDIT",
        "apply_patch",
        "Codex:apply_patch",
        "edit",
        "OpenCode:edit",
        "GrokBuildConcise:search_replace",
    ] {
        let denied = entries(&[edit_alias, "write"]);
        let listed = listed_tools(ToolList::Denylist, &denied, &toolset);
        let remaining = ids(&listed);
        assert!(
            !remaining.contains(&"GrokBuild:search_replace"),
            "denying {edit_alias} must block GrokBuild:search_replace; remaining={remaining:?}"
        );
        assert!(
            !remaining.contains(&"OpenCode:write"),
            "denying write must block OpenCode:write; remaining={remaining:?}"
        );
        assert!(
            remaining.contains(&"GrokBuild:read_file"),
            "denying {edit_alias} must keep unrelated GrokBuild:read_file; remaining={remaining:?}"
        );
        assert!(
            listed.unmatched.is_empty(),
            "matched retired alias {edit_alias} must not be reported unmatched: {:?}",
            listed.unmatched
        );
    }

    for (retired_entry, expected_blocked) in [
        ("hashline_read", "GrokBuild:read_file"),
        ("GrokBuildHashline:hashline_read", "GrokBuild:read_file"),
        ("Codex:read_file", "GrokBuild:read_file"),
        ("GrokBuildConcise:read_file", "GrokBuild:read_file"),
        ("OpenCode:read", "GrokBuild:read_file"),
        ("read", "GrokBuild:read_file"),
        ("hashline_grep", "GrokBuild:grep"),
        ("GrokBuildHashline:hashline_grep", "GrokBuild:grep"),
        ("grep_files", "GrokBuild:grep"),
        ("Codex:grep_files", "GrokBuild:grep"),
        ("OpenCode:grep", "GrokBuild:grep"),
        ("Codex:list_dir", "GrokBuild:list_dir"),
        ("OpenCode:glob", "GrokBuild:list_dir"),
        ("glob", "GrokBuild:list_dir"),
        ("GrokBuildConcise:run_terminal_cmd", "GrokBuild:run_terminal_cmd"),
        ("OpenCode:bash", "GrokBuild:run_terminal_cmd"),
        ("bash", "GrokBuild:run_terminal_cmd"),
        ("OpenCode:todowrite", "GrokBuild:todo_write"),
        ("todowrite", "GrokBuild:todo_write"),
    ] {
        let denied = entries(&[retired_entry]);
        let listed = listed_tools(ToolList::Denylist, &denied, &toolset);
        assert!(
            !ids(&listed).contains(&expected_blocked),
            "denying {retired_entry} must block {expected_blocked}; remaining={:?}",
            ids(&listed)
        );
        assert!(
            listed.unmatched.is_empty(),
            "denying {retired_entry} should match {expected_blocked}, not land in unmatched: {:?}",
            listed.unmatched
        );
    }
}

#[test]
fn retired_hashline_edit_in_allowlist_stays_empty_and_never_widens() {
    let toolset = [
        tool("GrokBuild:read_file", ToolKind::Read),
        tool("GrokBuild:search_replace", ToolKind::Edit),
        tool("OpenCode:write", ToolKind::Write),
    ];

    for retired in [
        "hashline_edit",
        "GrokBuildHashline:hashline_edit",
        "apply_patch",
        "OpenCode:edit",
    ] {
        let allowed = entries(&[retired]);
        let listed = listed_tools(
            ToolList::Allowlist {
                known_tool_ids: &HashSet::new(),
            },
            &allowed,
            &toolset,
        );
        assert!(
            ids(&listed).is_empty(),
            "allowlist [{retired}] must stay empty and never widen to GrokBuild:search_replace; got {:?}",
            ids(&listed)
        );
        assert!(listed.unknown.is_empty());
        assert_eq!(vec![retired], listed.unmatched);
    }
}

#[test]
fn retired_denylist_aliases_reference_known_retired_sources_and_registered_targets() {
    let registered = xai_grok_tools::registry::types::ToolRegistryBuilder::new().known_tool_ids();
    assert_eq!(RETIRED_TOOL_KINDS.len(), RETIRED_TOOL_IDS.len());
    for &retired_id in RETIRED_TOOL_IDS {
        assert!(
            retired_tool_kind(retired_id).is_some(),
            "retired tool {retired_id} must map to its historical ToolKind"
        );
    }
    for &(retired_id, surviving_id) in RETIRED_TOOL_DENY_ALIASES {
        assert!(
            RETIRED_TOOL_IDS.contains(&retired_id),
            "alias source {retired_id} must also be in RETIRED_TOOL_IDS"
        );
        assert!(
            registered.contains(surviving_id),
            "alias target {surviving_id} for {retired_id} must be a registered surviving tool ID"
        );
    }
}

#[test]
fn denylist_matched_via_retired_alias_distinguishes_direct_and_retired_matches() {
    // Direct short-name or full-id matches must NOT count as retired-alias matches,
    // even when a retired namespace shared the same short name (e.g. GrokBuildConcise:read_file).
    for direct in ["read_file", "GrokBuild:read_file"] {
        assert!(
            !denylist_matched_via_retired_alias(&entries(&[direct]), "GrokBuild:read_file"),
            "direct denylist entry {direct} must not be classified as a retired alias"
        );
    }
    assert!(
        !denylist_matched_via_retired_alias(
            &entries(&["read_file", "hashline_read"]),
            "GrokBuild:read_file"
        ),
        "when a direct match is also present, the tool is already directly denied"
    );
    for retired in [
        "hashline_read",
        "GrokBuildHashline:hashline_read",
        "OpenCode:read",
        "read",
        "Codex:read_file",
        "GrokBuildConcise:read_file",
    ] {
        assert!(
            denylist_matched_via_retired_alias(&entries(&[retired]), "GrokBuild:read_file"),
            "retired denylist entry {retired} must match GrokBuild:read_file via retired alias"
        );
        assert!(
            !denylist_matched_via_retired_alias(&entries(&[retired]), "GrokBuild:list_dir"),
            "retired denylist entry {retired} must not match unrelated GrokBuild:list_dir"
        );
    }
}
