//! User-message construction for `SessionActor`.
//! Covers the templated prefix, rules partitioning, and image payload preparation; large-prompt offload lives in `prompt_offload`.
#![allow(clippy::items_after_test_module)]
use super::*;
/// Replaces anything outside `[A-Za-z0-9._-]` with `_` so the result is a portable directory name on macOS/Linux.
/// Whether `url` is an `http://` or `https://` URL, one the upstream API can fetch directly.
/// `file://` and other local schemes are rejected by the API and must be inlined as a `data:` URL instead.
pub(super) fn is_remote_image_url(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}
/// The remote API accepts only a base64 `data:` URL or an HTTP(S) URL; `file://` and other local schemes return 400.
/// Inline bytes win when present (the canonical payload); `uri` is forwarded directly only when it is a remote URL with no inline bytes.
/// Extracted so production and the regression tests assert against the same selector, and a rule change cannot drift past the tests.
pub(super) fn pick_user_image_url(image: &agent_client_protocol::ImageContent) -> String {
    if let Some(uri) = image.uri.as_deref()
        && image.data.is_empty()
        && is_remote_image_url(uri)
    {
        uri.to_owned()
    } else {
        format!("data:{};base64,{}", image.mime_type, image.data)
    }
}
/// A `Configured` file is a user rule wherever its dir sits; everything else is scoped by path.
fn partition_rules_by_scope(
    files: Vec<xai_grok_agent::prompt::agents_md::AgentConfigFile>,
    grok_home: &std::path::Path,
    vendor_homes: &[(std::path::PathBuf, bool)],
    workspace_roots: &[&std::path::Path],
) -> (
    Vec<xai_grok_agent::prompt::user_message::RuleEntry>,
    Vec<xai_grok_agent::prompt::user_message::RuleEntry>,
) {
    let mut workspace = Vec::new();
    let mut user = Vec::new();
    for file in files {
        let is_user_rule = file.source
            == xai_grok_agent::prompt::agents_md::InstructionSource::Configured
            || crate::util::is_user_instruction_path(
                std::path::Path::new(&file.file_path),
                grok_home,
                vendor_homes,
                workspace_roots,
            );
        let entry = xai_grok_agent::prompt::user_message::RuleEntry::from(file);
        if is_user_rule {
            user.push(entry);
        } else {
            workspace.push(entry);
        }
    }
    (workspace, user)
}
#[cfg(test)]
mod partition_rules_by_scope_tests {
    use super::partition_rules_by_scope;
    use std::path::Path;
    use xai_grok_agent::prompt::agents_md::AgentConfigFile;
    fn file(path: &str) -> AgentConfigFile {
        AgentConfigFile {
            file_name: Path::new(path)
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            file_path: path.to_string(),
            content: path.to_string(),
            source: Default::default(),
        }
    }
    #[test]
    fn configured_rule_dir_is_a_user_rule_wherever_it_sits() {
        use xai_grok_agent::prompt::agents_md::InstructionSource;
        let configured = |path: &str| AgentConfigFile {
            source: InstructionSource::Configured,
            ..file(path)
        };
        let files = vec![
            configured("/home/user/team-rules/a.md"),
            // A configured dir under the workspace that a project root also covers
            configured("/repo/.claude/rules/b.md"),
            file("/repo/src/AGENTS.md"),
        ];
        let (workspace, user) = partition_rules_by_scope(
            files,
            Path::new("/home/user/.grok"),
            &[],
            &[Path::new("/repo")],
        );
        assert_eq!(vec!["/repo/src/AGENTS.md"], paths(&workspace));
        assert_eq!(
            vec!["/home/user/team-rules/a.md", "/repo/.claude/rules/b.md"],
            paths(&user)
        );
    }
    fn paths(entries: &[xai_grok_agent::prompt::user_message::RuleEntry]) -> Vec<&str> {
        entries.iter().map(|entry| entry.content.as_str()).collect()
    }
    #[test]
    fn partitions_custom_grok_and_vendor_home_rules_as_user_scope() {
        let files = vec![
            file("/custom/config/rules/a.md"),
            file("/home/user/.cursor/rules/b.md"),
            file("/repo/.cursor/rules/c.md"),
            file("/repo/src/AGENTS.md"),
            file("/custom/config/rules/d.md"),
        ];
        let vendor_homes = vec![
            (Path::new("/home/user/.claude").to_path_buf(), true),
            (Path::new("/home/user/.cursor").to_path_buf(), true),
        ];
        let (workspace, user) = partition_rules_by_scope(
            files,
            Path::new("/custom/config"),
            &vendor_homes,
            &[Path::new("/repo")],
        );
        assert_eq!(
            paths(&user),
            vec![
                "/custom/config/rules/a.md",
                "/home/user/.cursor/rules/b.md",
                "/custom/config/rules/d.md",
            ]
        );
        assert_eq!(
            paths(&workspace),
            vec!["/repo/.cursor/rules/c.md", "/repo/src/AGENTS.md"]
        );
    }
    #[test]
    fn grok_home_nested_in_workspace_keeps_direct_surfaces_user_scoped() {
        let files = vec![
            file("/repo/config/AGENTS.md"),
            file("/repo/config/rules/global.md"),
            file("/repo/config/.grok/rules/project.md"),
            file("/repo/config/src/AGENTS.md"),
        ];
        let (workspace, user) =
            partition_rules_by_scope(files, Path::new("/repo/config"), &[], &[Path::new("/repo")]);
        assert_eq!(
            paths(&user),
            vec!["/repo/config/AGENTS.md", "/repo/config/rules/global.md"]
        );
        assert_eq!(
            paths(&workspace),
            vec![
                "/repo/config/.grok/rules/project.md",
                "/repo/config/src/AGENTS.md",
            ]
        );
    }
    #[test]
    fn vendor_home_nested_in_workspace_keeps_direct_surfaces_user_scoped() {
        let files = vec![
            file("/repo/.claude/rules/global.md"),
            file("/repo/.claude/CLAUDE.md"),
            file("/repo/.claude/.claude/rules/project.md"),
            file("/repo/.claude/src/AGENTS.md"),
        ];
        let vendor_homes = vec![(Path::new("/repo/.claude").to_path_buf(), true)];
        let (workspace, user) = partition_rules_by_scope(
            files,
            Path::new("/other/grok"),
            &vendor_homes,
            &[Path::new("/repo")],
        );
        assert_eq!(
            paths(&user),
            vec!["/repo/.claude/rules/global.md", "/repo/.claude/CLAUDE.md"]
        );
        assert_eq!(
            paths(&workspace),
            vec![
                "/repo/.claude/.claude/rules/project.md",
                "/repo/.claude/src/AGENTS.md",
            ]
        );
    }
    #[test]
    fn nested_grok_home_workspace_files_stay_workspace_scoped() {
        let files = vec![
            file("/custom/grok/rules/global.md"),
            file("/custom/grok/worktrees/repo/.cursor/rules/project.md"),
            file("/custom/grok/worktrees/repo/src/AGENTS.md"),
        ];
        let (workspace, user) = partition_rules_by_scope(
            files,
            Path::new("/custom/grok"),
            &[],
            &[Path::new("/custom/grok/worktrees/repo")],
        );
        assert_eq!(paths(&user), vec!["/custom/grok/rules/global.md"]);
        assert_eq!(
            paths(&workspace),
            vec![
                "/custom/grok/worktrees/repo/.cursor/rules/project.md",
                "/custom/grok/worktrees/repo/src/AGENTS.md",
            ]
        );
    }
    #[test]
    fn partitioned_snapshot_bodies_match_rules_and_old_reminder() {
        let files = vec![
            AgentConfigFile {
                file_name: "AGENTS.md".into(),
                file_path: "/repo/AGENTS.md".into(),
                content: "repo-agents-body".into(),
                source: Default::default(),
            },
            AgentConfigFile {
                file_name: "CLAUDE.md".into(),
                file_path: "/repo/CLAUDE.md".into(),
                content: "repo-claude-body".into(),
                source: Default::default(),
            },
            AgentConfigFile {
                file_name: "AGENTS.md".into(),
                file_path: "/home/user/.grok/AGENTS.md".into(),
                content: "home-grok-body".into(),
                source: Default::default(),
            },
            AgentConfigFile {
                file_name: "CLAUDE.md".into(),
                file_path: "/home/user/.claude/CLAUDE.md".into(),
                content: "home-claude-body".into(),
                source: Default::default(),
            },
            AgentConfigFile {
                file_name: "x.md".into(),
                file_path: "/repo/.grok/rules/x.md".into(),
                content: "repo-grok-rules-x".into(),
                source: Default::default(),
            },
        ];
        let vendor_homes = vec![(Path::new("/home/user/.claude").to_path_buf(), true)];
        let (workspace, user) = partition_rules_by_scope(
            files.clone(),
            Path::new("/home/user/.grok"),
            &vendor_homes,
            &[Path::new("/repo")],
        );
        let rules =
            xai_grok_agent::prompt::user_message::format_rules_section(&workspace, &user).unwrap();
        let reminder = xai_grok_agent::prompt::agents_md::format_agents_md_section(&files).unwrap();
        for body in [
            "repo-agents-body",
            "repo-claude-body",
            "home-grok-body",
            "home-claude-body",
            "repo-grok-rules-x",
        ] {
            assert!(rules.contains(body), "rules missing {body}");
            assert!(reminder.contains(body), "reminder missing {body}");
        }
        assert!(rules.contains("name=\"/repo/AGENTS.md\""));
        assert!(rules.contains("name=\"/repo/CLAUDE.md\""));
        assert!(rules.contains("name=\"/repo/.grok/rules/x.md\""));
        assert!(rules.contains("<user_rule>\nhome-grok-body\n</user_rule>"));
        assert!(rules.contains("<user_rule>\nhome-claude-body\n</user_rule>"));
        assert!(!rules.contains("## From:"));
        assert!(!rules.contains("<system-reminder>"));
    }
    #[test]
    fn fork_ondisk_and_display_prefixes_both_count_as_workspace() {
        let files = vec![
            file("/home/user/.grok/worktrees/repo/AGENTS.md"),
            file("/home/user/repo/crates/foo/AGENTS.md"),
            file("/home/user/.grok/AGENTS.md"),
        ];
        let (workspace, user) = partition_rules_by_scope(
            files,
            Path::new("/home/user/.grok"),
            &[],
            &[
                Path::new("/home/user/.grok/worktrees/repo"),
                Path::new("/home/user/repo/crates/foo"),
            ],
        );
        assert_eq!(
            paths(&workspace),
            vec![
                "/home/user/.grok/worktrees/repo/AGENTS.md",
                "/home/user/repo/crates/foo/AGENTS.md",
            ]
        );
        assert_eq!(paths(&user), vec!["/home/user/.grok/AGENTS.md"]);
    }
}
/// True iff `conversation` already contains a project-instructions reminder (see [`is_project_instructions`]).
/// `spawn_session_actor` uses this for idempotent AGENTS.md injection, so resumed sessions and forks don't duplicate the message.
pub(super) fn conversation_has_project_instructions(conversation: &[ConversationItem]) -> bool {
    conversation.iter().any(is_project_instructions)
}
/// A project-instructions (AGENTS.md) reminder is a `User` item tagged [`SyntheticReason::ProjectInstructions`], or a legacy untagged copy.
/// The legacy copy's first text part starts with [`LEGACY_AGENTS_MD_REMINDER_PREFIX`].
/// Single source of truth for both spawn-time idempotent injection and the compaction de-dup.
pub(super) fn is_project_instructions(item: &ConversationItem) -> bool {
    let ConversationItem::User(u) = item else {
        return false;
    };
    if u.synthetic_reason == SyntheticReason::ProjectInstructions {
        return true;
    }
    u.content
        .first()
        .and_then(|p| match p {
            ContentPart::Text { text } => Some(text.as_ref()),
            _ => None,
        })
        .is_some_and(|t| t.starts_with(LEGACY_AGENTS_MD_REMINDER_PREFIX))
}
/// Subagent spawns (including `resume_from`) overwrite the leading System with the fresh prompt; top-level user-resumed sessions keep theirs.
/// When no System is present, insert one and grow the preserved prefix.
pub(super) fn install_system_prompt(
    conversation: &mut Vec<ConversationItem>,
    inherited_prefix_len: &mut Option<usize>,
    is_subagent_spawn: bool,
    preserve_inherited_system: bool,
    system_prompt: &str,
) {
    if let Some(ConversationItem::System(sys)) = conversation.first_mut() {
        if is_subagent_spawn && !preserve_inherited_system {
            sys.content = std::sync::Arc::<str>::from(system_prompt);
        }
    } else {
        conversation.insert(0, ConversationItem::system(system_prompt.to_string()));
        if let Some(len) = inherited_prefix_len {
            *len += 1;
        }
    }
}

const RETIRED_MEMORY_CONTEXT_OPEN_TAG: &str = "<memory-context>";
const RETIRED_MEMORY_CONTEXT_CLOSE_TAG: &str = "</memory-context>";
const RETIRED_MEMORY_SECTION_OPEN_TAG: &str = "<memory>";
const RETIRED_MEMORY_SECTION_CLOSE_TAG: &str = "</memory>";
const AGENT_MEMORY_OPEN_TAG: &str = "<agent-memory>";
const AGENT_MEMORY_CLOSE_TAG: &str = "</agent-memory>";

/// Remove `text[start..end]` and normalize the newline seam around the removed block.
fn splice_removed_block(text: &str, start: usize, end: usize) -> String {
    let before = text.get(..start).unwrap_or("");
    let after = text.get(end..).unwrap_or("");
    let before_trimmed = before.trim_end_matches(['\r', '\n']);
    let after_trimmed = after.trim_start_matches(['\r', '\n']);
    let before_nl = before
        .get(before_trimmed.len()..)
        .unwrap_or("")
        .bytes()
        .filter(|&b| b == b'\n')
        .count();
    let after_nl = after
        .get(..after.len() - after_trimmed.len())
        .unwrap_or("")
        .bytes()
        .filter(|&b| b == b'\n')
        .count();

    if before_trimmed.is_empty() {
        after_trimmed.to_string()
    } else if after_trimmed.is_empty() {
        before_trimmed.to_string()
    } else if before_trimmed.ends_with("<system-reminder>")
        || before_trimmed.ends_with("<system_reminder>")
        || after_trimmed.starts_with("</system-reminder>")
        || after_trimmed.starts_with("</system_reminder>")
    {
        format!("{before_trimmed}\n{after_trimmed}")
    } else if before_nl >= 2 || after_nl >= 2 {
        format!("{before_trimmed}\n\n{after_trimmed}")
    } else if before_nl >= 1 || after_nl >= 1 {
        format!("{before_trimmed}\n{after_trimmed}")
    } else {
        format!("{before_trimmed}{after_trimmed}")
    }
}

fn at_line_start(text: &str, pos: usize) -> bool {
    pos == 0 || text.as_bytes().get(pos - 1) == Some(&b'\n')
}

fn at_line_end(text: &str, pos: usize) -> bool {
    match text.as_bytes().get(pos) {
        None | Some(b'\n') => true,
        Some(b'\r') => text.as_bytes().get(pos + 1) == Some(&b'\n'),
        _ => false,
    }
}

/// Find byte spans of `<agent-memory>...</agent-memory>` blocks that must never be modified.
fn protected_agent_memory_ranges(text: &str) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut search_from = 0;
    while let Some(rel_start) = text
        .get(search_from..)
        .and_then(|s| s.find(AGENT_MEMORY_OPEN_TAG))
    {
        let start = search_from + rel_start;
        let after_open = start + AGENT_MEMORY_OPEN_TAG.len();
        if at_line_start(text, start) && at_line_end(text, after_open) {
            let mut close_from = after_open;
            let mut matched_end = None;
            while let Some(rel_close) = text
                .get(close_from..)
                .and_then(|s| s.find(AGENT_MEMORY_CLOSE_TAG))
            {
                let close_start = close_from + rel_close;
                let end = close_start + AGENT_MEMORY_CLOSE_TAG.len();
                if at_line_start(text, close_start) && at_line_end(text, end) {
                    matched_end = Some(end);
                    break;
                }
                close_from = end;
            }
            if let Some(end) = matched_end {
                ranges.push((start, end));
                search_from = end;
                continue;
            }
        }
        // Also protect same-line `<agent-memory>...</agent-memory>` blocks.
        let line_end = text
            .get(after_open..)
            .and_then(|s| s.find('\n'))
            .map(|rel| after_open + rel)
            .unwrap_or(text.len());
        if let Some(rel_close) = text
            .get(after_open..line_end)
            .and_then(|s| s.find(AGENT_MEMORY_CLOSE_TAG))
        {
            let end = after_open + rel_close + AGENT_MEMORY_CLOSE_TAG.len();
            ranges.push((start, end));
            search_from = end;
            continue;
        }
        search_from = after_open;
    }
    ranges
}

fn range_containing(ranges: &[(usize, usize)], pos: usize) -> Option<(usize, usize)> {
    ranges
        .iter()
        .copied()
        .find(|&(start, end)| pos >= start && pos < end)
}

fn overlaps_any_range(ranges: &[(usize, usize)], start: usize, end: usize) -> bool {
    ranges
        .iter()
        .any(|&(r_start, r_end)| start < r_end && end > r_start)
}

fn is_inside_markdown_fence(prefix: &str) -> bool {
    let mut in_fence = false;
    for line in prefix.lines() {
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
        }
    }
    in_fence
}

/// Recognize historical runtime-emitted `<memory>\n...\n</memory>` prompt sections
/// from `templates/prompt.md` (v2 and legacy) and `templates/subagent_prompt.md` (legacy).
/// Custom user instructions containing literal `<memory>...</memory>` blocks do not match.
fn is_runtime_retired_memory_section(inner: &str) -> bool {
    let trimmed = inner.trim();
    trimmed.starts_with(
        "Memory is a user-controlled filesystem knowledge base of what earlier sessions learned.",
    ) || (trimmed.contains("Global memory, shared across workspaces:")
        && trimmed.contains("Workspace memory, specific to this workspace:")
        && trimmed.contains("observations/_inbox/"))
        || (trimmed.starts_with("Use `")
            && trimmed.contains("to recall past decisions and context."))
}

/// Recognize historical runtime-emitted `<memory-context>...</memory-context>` blocks
/// from `memory_context::format_memory_reminder` (legacy) and
/// `memory_context::format_v2_memory_context` (v2).
fn is_runtime_retired_memory_context(inner: &str) -> bool {
    let trimmed = inner.trim_start();
    trimmed.starts_with("## Relevant Memory from Past Sessions")
        || trimmed.starts_with("## Global memory manifest")
        || trimmed.starts_with("## Workspace memory manifest")
}

/// Find the byte span `(start, end)` of the first line-delimited `<tag>...</tag>` block
/// outside `protected_ranges` whose body satisfies `predicate`.
/// When `allow_same_line` is false, both open and close tags must occupy their own lines
/// (used for `<memory>\n...\n</memory>` so inline mentions are never matched).
fn find_matching_line_tag_block(
    text: &str,
    open_tag: &str,
    close_tag: &str,
    allow_same_line: bool,
    protected_ranges: &[(usize, usize)],
    predicate: impl Fn(&str) -> bool,
) -> Option<(usize, usize)> {
    let mut search_from = 0;
    while let Some(rel_start) = text.get(search_from..).and_then(|s| s.find(open_tag)) {
        let start = search_from + rel_start;
        let after_open = start + open_tag.len();
        if let Some((_, protected_end)) = range_containing(protected_ranges, start) {
            search_from = protected_end;
            continue;
        }
        if !at_line_start(text, start) {
            search_from = after_open;
            continue;
        }
        if !allow_same_line && !at_line_end(text, after_open) {
            search_from = after_open;
            continue;
        }
        let mut close_from = after_open;
        let mut matched_close = None;
        while let Some(rel_close) = text.get(close_from..).and_then(|s| s.find(close_tag)) {
            let close_start = close_from + rel_close;
            let end = close_start + close_tag.len();
            if let Some((_, protected_end)) = range_containing(protected_ranges, close_start) {
                close_from = protected_end;
                continue;
            }
            let close_ok = at_line_end(text, end)
                && (allow_same_line || at_line_start(text, close_start))
                && !is_inside_markdown_fence(text.get(after_open..close_start).unwrap_or(""));
            if close_ok {
                matched_close = Some((close_start, end));
                break;
            }
            close_from = end;
        }
        let Some((close_start, end)) = matched_close else {
            return None;
        };
        if overlaps_any_range(protected_ranges, start, end) {
            search_from = after_open;
            continue;
        }
        // If an earlier unclosed `<memory>` line precedes a real `<memory>\n...\n</memory>` block,
        // skip the unclosed one so intervening custom text is preserved.
        if !allow_same_line
            && let Some(inner_start) = text
                .get(after_open..close_start)
                .and_then(|inner| {
                    let mut pos = 0;
                    while let Some(rel) = inner.get(pos..).and_then(|s| s.find(open_tag)) {
                        let abs = after_open + pos + rel;
                        let abs_after = abs + open_tag.len();
                        if range_containing(protected_ranges, abs).is_none()
                            && at_line_start(text, abs)
                            && at_line_end(text, abs_after)
                        {
                            return Some(abs);
                        }
                        pos += rel + open_tag.len();
                    }
                    None
                })
        {
            search_from = inner_start;
            continue;
        }
        let inner = text.get(after_open..close_start).unwrap_or("");
        if predicate(inner) {
            return Some((start, end));
        }
        search_from = end;
    }
    None
}

/// Remove `<system-reminder>` / `<system_reminder>` wrappers whose body is now empty/whitespace,
/// never modifying anything inside `<agent-memory>...</agent-memory>`.
/// Only called after stripping a `<memory-context>` block from the same string.
fn strip_empty_reminder_wrappers(mut text: String) -> String {
    for (open, close) in [
        ("<system-reminder>", "</system-reminder>"),
        ("<system_reminder>", "</system_reminder>"),
    ] {
        let mut search_from = 0;
        while let Some(rel_start) = text.get(search_from..).and_then(|s| s.find(open)) {
            let start = search_from + rel_start;
            let protected = protected_agent_memory_ranges(&text);
            if let Some((_, protected_end)) = range_containing(&protected, start) {
                search_from = protected_end;
                continue;
            }
            let inner_start = start + open.len();
            let Some(rel_end) = text.get(inner_start..).and_then(|s| s.find(close)) else {
                break;
            };
            let inner_end = inner_start + rel_end;
            let end = inner_end + close.len();
            if overlaps_any_range(&protected, start, end) {
                search_from = inner_start;
                continue;
            }
            if text
                .get(inner_start..inner_end)
                .is_some_and(|inner| inner.trim().is_empty())
            {
                text = splice_removed_block(&text, start, end);
                search_from = 0;
            } else {
                search_from = end;
            }
        }
    }
    text
}

/// Strip retired runtime-emitted cross-session `<memory-context>...</memory-context>` and
/// `<memory>...</memory>` blocks from a persisted system message. Returns `None` if nothing
/// changed. Strictly preserves custom system instructions and `<agent-memory>...</agent-memory>`.
fn strip_retired_memory_from_system(text: &str) -> Option<String> {
    let mut current = text.to_owned();
    let mut stripped_context = false;
    loop {
        let protected = protected_agent_memory_ranges(&current);
        let Some((start, end)) = find_matching_line_tag_block(
            &current,
            RETIRED_MEMORY_CONTEXT_OPEN_TAG,
            RETIRED_MEMORY_CONTEXT_CLOSE_TAG,
            true,
            &protected,
            is_runtime_retired_memory_context,
        ) else {
            break;
        };
        current = splice_removed_block(&current, start, end);
        stripped_context = true;
    }
    if stripped_context {
        current = strip_empty_reminder_wrappers(current);
    }
    let mut stripped_section = false;
    loop {
        let protected = protected_agent_memory_ranges(&current);
        let Some((start, end)) = find_matching_line_tag_block(
            &current,
            RETIRED_MEMORY_SECTION_OPEN_TAG,
            RETIRED_MEMORY_SECTION_CLOSE_TAG,
            false,
            &protected,
            is_runtime_retired_memory_section,
        ) else {
            break;
        };
        current = splice_removed_block(&current, start, end);
        stripped_section = true;
    }
    (stripped_context || stripped_section).then_some(current)
}

/// Strip retired runtime-emitted cross-session `<memory-context>...</memory-context>` blocks from
/// a synthetic `SystemReminder` user message (post-compaction recovery reminders). Returns `None`
/// if nothing changed. Never strips `<memory>` or `<agent-memory>`.
fn strip_retired_memory_from_synthetic_reminder(text: &str) -> Option<String> {
    let mut current = text.to_owned();
    let mut stripped_context = false;
    loop {
        let protected = protected_agent_memory_ranges(&current);
        let Some((start, end)) = find_matching_line_tag_block(
            &current,
            RETIRED_MEMORY_CONTEXT_OPEN_TAG,
            RETIRED_MEMORY_CONTEXT_CLOSE_TAG,
            true,
            &protected,
            is_runtime_retired_memory_context,
        ) else {
            break;
        };
        current = splice_removed_block(&current, start, end);
        stripped_context = true;
    }
    if stripped_context {
        current = strip_empty_reminder_wrappers(current);
        Some(current)
    } else {
        None
    }
}

/// Strip retired runtime-emitted cross-session memory blocks from restored session history
/// (on resume or compaction-checkpoint rewind) before persistence, sampling, or compaction.
///
/// - In `System` items: removes runtime-emitted `<memory-context>...</memory-context>` and
///   `<memory>...</memory>` prompt sections outside `<agent-memory>...</agent-memory>`.
/// - In `User` items: ONLY inspects `SyntheticReason::SystemReminder` (historical post-compaction
///   memory recovery reminders); human prompts (`SyntheticReason::Human`) and all other user items
///   are never modified.
/// - Strictly preserves custom/user system instructions and `<agent-memory>...</agent-memory>`.
/// - Decrements `inherited_prefix_len` for any removed item within the inherited prefix.
pub(super) fn sanitize_resumed_memory_history(
    conversation: &mut Vec<ConversationItem>,
    inherited_prefix_len: &mut Option<usize>,
) -> bool {
    let mut changed = false;
    let mut removed_in_prefix = 0usize;
    let prefix_len = inherited_prefix_len.unwrap_or(0);
    let mut kept = Vec::with_capacity(conversation.len());

    for (idx, item) in std::mem::take(conversation).into_iter().enumerate() {
        match item {
            ConversationItem::System(mut sys) => {
                if let Some(cleaned) = strip_retired_memory_from_system(&sys.content) {
                    changed = true;
                    if cleaned.trim().is_empty() {
                        if idx < prefix_len {
                            removed_in_prefix += 1;
                        }
                        continue;
                    }
                    sys.content = std::sync::Arc::<str>::from(cleaned);
                }
                kept.push(ConversationItem::System(sys));
            }
            ConversationItem::User(mut user)
                if user.synthetic_reason == SyntheticReason::SystemReminder =>
            {
                let mut new_parts = Vec::with_capacity(user.content.len());
                let mut user_changed = false;
                for part in user.content {
                    match part {
                        ContentPart::Text { text } => {
                            if let Some(cleaned) =
                                strip_retired_memory_from_synthetic_reminder(&text)
                            {
                                user_changed = true;
                                if !cleaned.trim().is_empty() {
                                    new_parts.push(ContentPart::Text {
                                        text: std::sync::Arc::<str>::from(cleaned),
                                    });
                                }
                            } else {
                                new_parts.push(ContentPart::Text { text });
                            }
                        }
                        other => new_parts.push(other),
                    }
                }
                if user_changed {
                    changed = true;
                    if new_parts.is_empty() {
                        if idx < prefix_len {
                            removed_in_prefix += 1;
                        }
                        continue;
                    }
                }
                user.content = new_parts;
                kept.push(ConversationItem::User(user));
            }
            other => kept.push(other),
        }
    }

    *conversation = kept;
    if let Some(len) = inherited_prefix_len {
        *len = len.saturating_sub(removed_in_prefix);
    }
    changed
}

#[cfg(test)]
mod sanitize_resumed_memory_history_tests {
    use super::{
        install_system_prompt, sanitize_resumed_memory_history,
        strip_retired_memory_from_synthetic_reminder, strip_retired_memory_from_system,
    };
    use xai_grok_sampling_types::conversation::{
        ContentPart, ConversationItem, SyntheticReason, UserItem,
    };

    fn system_text(item: &ConversationItem) -> &str {
        match item {
            ConversationItem::System(s) => s.content.as_ref(),
            _ => panic!("expected System item"),
        }
    }

    #[test]
    fn legacy_system_and_user_memory_context_blocks_are_stripped() {
        let legacy_system = "Base instructions\n\nCustom user rule: keep terse.\n\n<agent-memory>\nMemory directory: /repo/.mlx-agent/agent-memory/reviewer\n\nKeep reviewer notes.\n</agent-memory>\n\n<memory-context>\n## Relevant Memory from Past Sessions\n\n### Result 1 (score: 0.91, source: daily)\n**File:** memory/2026-01-01.md (lines 1-5)\n```\nold secret note\n```\n\n</memory-context>";
        let mixed_user_reminder = "<system-reminder>\n## Active TODOs\n- [pending] Ship fix\n\n<memory-context>\n## Relevant Memory from Past Sessions\n\nold recalled fact\n</memory-context>\n</system-reminder>";
        let memory_only_user_reminder = "<system-reminder>\n<memory-context>\n## Relevant Memory from Past Sessions\n\nonly memory here\n</memory-context>\n</system-reminder>";

        let mut conv = vec![
            ConversationItem::system(legacy_system),
            ConversationItem::user("<user_query>\ncontinue\n</user_query>"),
            ConversationItem::system_reminder(mixed_user_reminder),
            ConversationItem::system_reminder(memory_only_user_reminder),
        ];
        let mut prefix = Some(4);

        assert!(sanitize_resumed_memory_history(&mut conv, &mut prefix));
        assert_eq!(conv.len(), 3, "memory-only reminder item should be dropped");
        assert_eq!(prefix, Some(3), "inherited_prefix_len must track dropped item");

        let sys = system_text(&conv[0]);
        assert!(!sys.contains("<memory-context>"));
        assert!(!sys.contains("old secret note"));
        assert!(sys.contains("Custom user rule: keep terse."));
        assert!(sys.contains("<agent-memory>\nMemory directory: /repo/.mlx-agent/agent-memory/reviewer\n\nKeep reviewer notes.\n</agent-memory>"));

        let reminder_text = conv[2].text_content();
        assert_eq!(
            reminder_text,
            "<system-reminder>\n## Active TODOs\n- [pending] Ship fix\n</system-reminder>"
        );
    }

    #[test]
    fn v2_system_memory_section_and_manifests_are_stripped_preserving_custom_and_agent_memory() {
        let v2_system = "<work_policy>\nFollow user instructions.\n</work_policy>\n\n<memory>\nMemory is a user-controlled filesystem knowledge base of what earlier sessions learned.\n</memory>\n\n<background_tasks>\nUse background tasks.\n</background_tasks>\n\nCustom org policy: never push without asking.\n\n<agent-memory>\nMemory directory: /home/u/.mlx-agent/agent-memory/helper\n\nHelper note.\n</agent-memory>\n\n<memory-context>\n## Global memory manifest\n**Scope root:** `/tmp/global`\n\n- topic: stale-fact\n## Workspace memory manifest\n**Scope root:** `/tmp/workspace`\n\n- topic: stale-ws\n</memory-context>";
        let v2_user_compaction_reminder = "<system-reminder>\n## Files You Edited\n- src/lib.rs\n</system-reminder>\n\n<memory-context>\n## Global memory manifest\n**Scope root:** `/tmp/global`\n\n- topic: stale-fact\n</memory-context>";

        let mut conv = vec![
            ConversationItem::system(v2_system),
            ConversationItem::system_reminder(v2_user_compaction_reminder),
        ];
        let mut prefix = None;

        assert!(sanitize_resumed_memory_history(&mut conv, &mut prefix));
        assert_eq!(conv.len(), 2);

        let sys = system_text(&conv[0]);
        assert!(!sys.contains("<memory>"));
        assert!(!sys.contains("</memory>"));
        assert!(!sys.contains("<memory-context>"));
        assert!(!sys.contains("stale-fact"));
        assert!(sys.contains("<work_policy>\nFollow user instructions.\n</work_policy>\n\n<background_tasks>\nUse background tasks.\n</background_tasks>"));
        assert!(sys.contains("Custom org policy: never push without asking."));
        assert!(sys.contains("<agent-memory>\nMemory directory: /home/u/.mlx-agent/agent-memory/helper\n\nHelper note.\n</agent-memory>"));

        assert_eq!(
            conv[1].text_content(),
            "<system-reminder>\n## Files You Edited\n- src/lib.rs\n</system-reminder>"
        );
    }

    #[test]
    fn legacy_subagent_memory_tool_section_is_stripped_without_touching_inline_prose_or_user_xml() {
        let legacy_tool_system = "<user_info>\nOS: macos\n</user_info>\n\n<memory>\nUse `memory_search` and `memory_get` to recall past decisions and context.\n</memory>\n\nCustom instruction mentioning <memory> tags inline.";
        let cleaned = strip_retired_memory_from_system(legacy_tool_system)
            .expect("legacy <memory> section should be stripped");
        assert_eq!(
            cleaned,
            "<user_info>\nOS: macos\n</user_info>\n\nCustom instruction mentioning <memory> tags inline."
        );

        let user_with_xml = "Please explain this XML:\n<memory>\n<slot>1</slot>\n</memory>";
        assert_eq!(
            strip_retired_memory_from_synthetic_reminder(user_with_xml),
            None,
            "user messages discussing <memory> XML must not be stripped"
        );
    }

    #[test]
    fn human_prompt_quoting_memory_context_survives_untouched() {
        let human_quoted = "<user_query>\nWhy did an old log contain this block?\n<memory-context>\n## Relevant Memory from Past Sessions\n\n### Result 1 (score: 0.90, source: daily)\nold quoted snippet\n</memory-context>\n</user_query>";
        let mut conv = vec![
            ConversationItem::system("Base prompt"),
            ConversationItem::user(human_quoted),
        ];
        let mut prefix = Some(2);

        assert!(
            !sanitize_resumed_memory_history(&mut conv, &mut prefix),
            "human prompt quoting <memory-context> must never be modified"
        );
        assert_eq!(conv.len(), 2);
        assert_eq!(prefix, Some(2));
        assert_eq!(conv[1].text_content(), human_quoted);
    }

    #[test]
    fn custom_system_memory_tag_and_agent_memory_nested_tags_survive_untouched() {
        let custom_memory = "<memory>\nuser custom note\n</memory>";
        let custom_policy_naming_tools =
            "<memory>\nNever call memory_search or memory_get in this workspace.\n</memory>";
        let agent_memory = "<agent-memory>\nMemory directory: /repo/.mlx-agent/agent-memory/reviewer\nMemory file: /repo/.mlx-agent/agent-memory/reviewer/MEMORY.md\n\nDocumented historical tags:\n<memory>\nMemory is a user-controlled filesystem knowledge base of what earlier sessions learned.\n</memory>\n<memory-context>\n## Global memory manifest\n**Scope root:** `/tmp/example`\n</memory-context>\n</agent-memory>";
        let retired_runtime_section = "<memory>\nMemory is a user-controlled filesystem knowledge base of what earlier sessions learned.\n</memory>";
        let retired_runtime_manifest = "<memory-context>\n## Global memory manifest\n**Scope root:** `/tmp/live-global`\n\n```xml\n</memory-context>\n```\n- topic: stale\n</memory-context>";

        // System prompt containing ONLY custom <memory> (incl. naming memory_search/memory_get) and <agent-memory>: untouched.
        let preserved_only = format!(
            "Base prompt\n\n{custom_memory}\n\n{custom_policy_naming_tools}\n\n{agent_memory}"
        );
        assert_eq!(
            strip_retired_memory_from_system(&preserved_only),
            None,
            "custom <memory> and tags inside <agent-memory> must never be modified"
        );

        // System prompt containing BOTH preserved blocks AND real retired runtime blocks (incl. fenced </memory-context>):
        // only the real retired runtime blocks are stripped completely; custom + <agent-memory> survive verbatim.
        let mixed = format!(
            "Base prompt\n\n{custom_memory}\n\n{custom_policy_naming_tools}\n\n{retired_runtime_section}\n\n{agent_memory}\n\n{retired_runtime_manifest}"
        );
        let cleaned = strip_retired_memory_from_system(&mixed)
            .expect("retired runtime blocks should be stripped");
        assert!(
            cleaned.contains(custom_memory) && cleaned.contains(custom_policy_naming_tools),
            "custom <memory> blocks must survive: {cleaned}"
        );
        assert!(
            cleaned.contains(agent_memory),
            "<agent-memory> block with nested tags must survive verbatim: {cleaned}"
        );
        assert!(
            !cleaned.contains("/tmp/live-global") && !cleaned.contains("topic: stale"),
            "entire retired manifest incl. text after fenced </memory-context> must be stripped: {cleaned}"
        );
        assert_eq!(
            cleaned.matches("Memory is a user-controlled filesystem knowledge base").count(),
            1,
            "only the copy quoted inside <agent-memory> should remain: {cleaned}"
        );
    }

    #[test]
    fn memory_tag_inside_memory_context_manifest_is_stripped_cleanly() {
        let system = "Custom header\n\n<memory-context>\n## Global memory manifest\n**Scope root:** `/tmp/global`\n\nnote quotes\n<memory>\n</memory-context>";
        assert_eq!(
            strip_retired_memory_from_system(system).as_deref(),
            Some("Custom header")
        );
    }

    #[test]
    fn system_item_with_only_memory_context_is_dropped_so_install_inserts_fresh_prompt() {
        let mut conv = vec![
            ConversationItem::system(
                "<memory-context>\n## Global memory manifest\n**Scope root:** `/tmp/global`\n\nonly retired index\n</memory-context>",
            ),
            ConversationItem::user("hello"),
        ];
        let mut prefix = Some(2);

        assert!(sanitize_resumed_memory_history(&mut conv, &mut prefix));
        assert_eq!(conv.len(), 1);
        assert_eq!(prefix, Some(1));

        install_system_prompt(&mut conv, &mut prefix, false, false, "fresh prompt");
        assert_eq!(system_text(&conv[0]), "fresh prompt");
        assert_eq!(prefix, Some(2));
    }

    #[test]
    fn synthetic_reminder_with_image_survives_when_text_part_had_only_memory_context() {
        let mut conv = vec![ConversationItem::User(UserItem {
            content: vec![
                ContentPart::Text {
                    text: "<memory-context>\n## Relevant Memory from Past Sessions\n\nstale\n</memory-context>".into(),
                },
                ContentPart::Image {
                    url: "data:image/png;base64,AA==".into(),
                },
            ],
            synthetic_reason: SyntheticReason::SystemReminder,
            ..Default::default()
        })];
        let mut prefix = None;

        assert!(sanitize_resumed_memory_history(&mut conv, &mut prefix));
        assert_eq!(conv.len(), 1);
        match &conv[0] {
            ConversationItem::User(u) => {
                assert_eq!(u.content.len(), 1);
                assert!(matches!(u.content[0], ContentPart::Image { .. }));
            }
            other => panic!("expected User item, got {other:?}"),
        }
    }
}
#[cfg(test)]
mod install_system_prompt_tests {
    use super::install_system_prompt;
    use xai_grok_sampling_types::conversation::ConversationItem;
    fn system_text(item: &ConversationItem) -> &str {
        match item {
            ConversationItem::System(s) => s.content.as_ref(),
            _ => panic!("first item is not System"),
        }
    }
    #[test]
    fn subagent_spawn_overwrites_leading_system() {
        let mut conv = vec![
            ConversationItem::system("old"),
            ConversationItem::user("hi"),
        ];
        let mut prefix = Some(1);
        install_system_prompt(&mut conv, &mut prefix, true, false, "fresh");
        assert_eq!(conv.first().map(system_text), Some("fresh"));
        assert_eq!(prefix, Some(1), "prefix unchanged — System already present");
    }
    #[test]
    fn preserve_inherited_system_keeps_head_untouched() {
        let mut conv = vec![
            ConversationItem::system("parent system verbatim"),
            ConversationItem::user("hi"),
        ];
        let mut prefix = Some(2);
        install_system_prompt(&mut conv, &mut prefix, true, true, "child fresh prompt");
        assert_eq!(
            conv.first().map(system_text),
            Some("parent system verbatim"),
            "preserve_inherited_system must not overwrite the inherited head"
        );
        assert_eq!(prefix, Some(2), "prefix unchanged — System already present");
    }
    #[test]
    fn summarized_fork_system_placeholder_is_overwritten() {
        let mut conv = vec![
            ConversationItem::system("parent system placeholder"),
            ConversationItem::user("<background_context>…</background_context>"),
        ];
        let mut prefix = Some(2);
        install_system_prompt(&mut conv, &mut prefix, true, false, "child subagent system");
        assert_eq!(
            conv.first().map(system_text),
            Some("child subagent system"),
            "summarized fork (preserve=false) must overwrite [0] with the child system"
        );
    }
    #[test]
    fn top_level_resume_keeps_stored_system() {
        let mut conv = vec![
            ConversationItem::system("stored"),
            ConversationItem::user("hi"),
        ];
        let mut prefix = None;
        install_system_prompt(&mut conv, &mut prefix, false, false, "fresh");
        assert_eq!(conv.first().map(system_text), Some("stored"));
    }
    #[test]
    fn inserts_system_and_bumps_prefix_when_absent() {
        let mut conv = vec![ConversationItem::user("hi")];
        let mut prefix = Some(0);
        install_system_prompt(&mut conv, &mut prefix, true, false, "fresh");
        assert_eq!(conv.first().map(system_text), Some("fresh"));
        assert_eq!(
            prefix,
            Some(1),
            "inserted System grows the preserved prefix"
        );
    }
}
#[cfg(test)]
mod rewrite_zero_turn_prefix_tests {
    use super::*;
    use xai_grok_sampling_types::SyntheticReason;
    #[test]
    fn replaces_a_tagged_or_untagged_prefix_in_place() {
        for old in [
            ConversationItem::session_prefix("old"),
            ConversationItem::user("old"),
        ] {
            let mut conv = vec![
                ConversationItem::system("s"),
                old,
                ConversationItem::project_instructions("agents"),
            ];
            SessionActor::rewrite_zero_turn_prefix(&mut conv, "new".into(), false);
            assert_eq!(conv.len(), 3, "{conv:?}");
            assert_eq!(conv[1].text_content(), "new");
            assert_eq!(
                conv[1].synthetic_reason(),
                Some(&SyntheticReason::SessionPrefix)
            );
        }
    }
}
impl SessionActor {
    /// Rewrite the user-message prefix at conversation index 1.
    /// Caller must guarantee zero turns.
    /// When `drop_startup_skill_reminder` is true, also strips the synthetic `<system-reminder>` user item.
    pub(super) fn rewrite_zero_turn_prefix(
        conversation: &mut Vec<ConversationItem>,
        new_prefix: String,
        drop_startup_skill_reminder: bool,
    ) {
        let is_prefix_slot = matches!(
            conversation.get(1),
            Some(ConversationItem::User(u)) if u.synthetic_reason.may_be_session_prefix()
        );
        if is_prefix_slot {
            if let Some(slot) = conversation.get_mut(1) {
                *slot = ConversationItem::session_prefix(new_prefix);
            }
        } else {
            let insert_at = conversation.len().min(1);
            conversation.insert(insert_at, ConversationItem::session_prefix(new_prefix));
        }
        if drop_startup_skill_reminder {
            conversation.retain(|item| {
                !matches!(
                    item,
                    ConversationItem::User(u)
                        if u.synthetic_reason
                            == xai_grok_sampling_types::SyntheticReason::SystemReminder
                )
            });
        }
    }
    #[tracing::instrument(skip_all)]
    pub(super) async fn build_user_message_prefix(&self) -> String {
        let display_path = self
            .display_cwd
            .get()
            .map(|s| s.as_str())
            .unwrap_or(&self.session_info.cwd);
        let cwd = std::path::Path::new(display_path);
        use xai_grok_agent::prompt::user_message::UserMessageTemplate;
        let (template, include_verification) = {
            let agent = self.agent.borrow();
            let def = agent.definition();
            (
                def.user_message_template.clone(),
                def.include_browser_verification(),
            )
        };
        let mut prefix_carries_fallback_date = false;
        let (mut out, uses_legacy_prefix) = if !matches!(template, UserMessageTemplate::Default) {
            if let Some(rendered) = self
                .build_templated_user_message(cwd, template.clone())
                .await
            {
                (rendered, false)
            } else {
                tracing::warn!(
                    "templated user message render failed; falling back to legacy prefix"
                );
                prefix_carries_fallback_date = !template.surfaces_local_date();
                (self.construct_legacy_prefix(cwd), true)
            }
        } else {
            (self.construct_legacy_prefix(cwd), true)
        };
        if uses_legacy_prefix {
            let (workspace_rules, discovered_user_rules) = if include_verification {
                self.gather_partitioned_rules()
            } else {
                (Vec::new(), Vec::new())
            };
            let mut user_rules = xai_grok_agent::prompt::user_message::built_in_user_rules();
            if include_verification {
                user_rules
                    .extend(xai_grok_agent::prompt::browser_verification::synthetic_user_rules());
                user_rules.extend(discovered_user_rules);
            }
            xai_grok_agent::prompt::user_message::append_rules_section(
                &mut out,
                &workspace_rules,
                &user_rules,
            );
        }
        self.last_announced_local_date
            .set(chrono::Local::now().date_naive());
        self.prefix_carries_fallback_date
            .set(prefix_carries_fallback_date);
        out
    }
    fn gather_partitioned_rules(
        &self,
    ) -> (
        Vec<xai_grok_agent::prompt::user_message::RuleEntry>,
        Vec<xai_grok_agent::prompt::user_message::RuleEntry>,
    ) {
        let files = self.agent.borrow().prompt_context().agents_md_files.clone();
        let grok_home = xai_grok_config::grok_home();
        let vendor_homes = xai_dirs::home_dir()
            .map(|home_dir| {
                vec![
                    (
                        home_dir.join(".claude"),
                        self.rebuild_spec.compat.claude.agents,
                    ),
                    (
                        home_dir.join(".cursor"),
                        self.rebuild_spec.compat.cursor.agents,
                    ),
                ]
            })
            .unwrap_or_default();
        let on_disk_cwd = std::path::Path::new(&self.session_info.cwd);
        let on_disk_root = git2::Repository::discover(on_disk_cwd)
            .ok()
            .and_then(|repo| repo.workdir().map(std::path::Path::to_path_buf))
            .unwrap_or_else(|| on_disk_cwd.to_path_buf());
        let display_root = self
            .display_cwd
            .get()
            .map(|s| std::path::PathBuf::from(s.as_str()));
        let workspace_roots: Vec<&std::path::Path> = display_root
            .as_deref()
            .into_iter()
            .chain(std::iter::once(on_disk_root.as_path()))
            .collect();
        partition_rules_by_scope(files, &grok_home, &vendor_homes, &workspace_roots)
    }
    /// Build the custom-templated first user message.
    /// Gathers session-scoped inputs: today's date, VCS root, AGENTS.md rules, skill registry, and MCP servers.
    /// Dispatches through `UserMessageContext::render`.
    async fn build_templated_user_message(
        &self,
        cwd: &std::path::Path,
        template: xai_grok_agent::prompt::user_message::UserMessageTemplate,
    ) -> Option<String> {
        use xai_grok_agent::prompt::user_message::UserMessageContext;
        self.wait_for_mcp_startup_grace().await;
        let bridge = self.agent.borrow().tool_bridge().clone();
        let vcs_root = self.vcs_root.clone();
        let (workspace_rules, discovered_user_rules) = self.gather_partitioned_rules();
        let mut user_rules = xai_grok_agent::prompt::user_message::built_in_user_rules();
        let skills = self.slash_skills_for_resolve().await;
        let mcp_servers = self.gather_mcp_servers(cwd).await;
        if self
            .agent
            .borrow()
            .definition()
            .include_browser_verification()
        {
            user_rules.extend(xai_grok_agent::prompt::browser_verification::synthetic_user_rules());
        }
        user_rules.extend(discovered_user_rules);
        let shell = resolve_session_shell();
        let today_local = chrono::Local::now().date_naive();
        let mcps_root = Self::workspace_mcps_root(cwd).map(|p| p.to_string_lossy().to_string());
        #[allow(unused_variables)]
        let is_cursor_template = crate::session::is_cursor_user_template(&template);
        let terminals_folder = None;
        let skill_listing_budget_chars = None;
        let ctx = UserMessageContext {
            template: template.clone(),
            workspace_path: cwd.to_path_buf(),
            os_family: crate::util::uname::os_kernel_and_release(),
            shell,
            vcs_root,
            today_local: Some(today_local),
            terminals_folder,
            workspace_rules,
            user_rules,
            skills,
            skill_listing_budget_chars,
            mcp_servers,
            mcps_root,
            read_tool_name: bridge
                .render_prompt(
                    "${{ tools.by_kind.read }}",
                    &serde_json::Value::Object(Default::default()),
                )
                .await
                .unwrap_or_else(|| "Read".to_string()),
        };
        ctx.render(&bridge).await
    }
    fn construct_legacy_prefix(&self, cwd: &std::path::Path) -> String {
        construct_user_message_minimal(cwd, None)
    }
    /// `None` twin: descriptor materialization is unavailable in this build.
    fn workspace_mcps_root(_cwd: &std::path::Path) -> Option<std::path::PathBuf> {
        None
    }
    /// Only servers that expose tools or resources get files; models read these before issuing `CallMcpTool` or `FetchMcpResource` calls.
    /// The model then sees an empty descriptor directory rather than a missing one.
    /// No-op when the descriptor root is unavailable (`workspace_mcps_root` is `None`).
    async fn gather_mcp_servers(
        &self,
        workspace: &std::path::Path,
    ) -> Vec<xai_grok_agent::prompt::user_message::McpServerEntry> {
        use xai_grok_agent::prompt::user_message::McpServerEntry;
        let mcps_root = Self::workspace_mcps_root(workspace);
        let clients: Vec<(
            String,
            std::sync::Arc<crate::session::mcp_servers::McpClient>,
        )> = {
            let state = self.mcp_state.lock().await;
            tracing::debug!(
                session_id = %self.session_info.id.0,
                client_count = state.owned_clients.len() + state.shared_clients.len(),
                initializing_count = state.handshaking_servers_count(),
                finished_init = state.has_finished_init(),
                config_count = state.configs.len(),
                "gather_mcp_servers: snapshotting MCP state for user preamble render"
            );
            state
                .all_clients()
                .filter(|(n, _)| !state.has_failure_record(n))
                .map(|(n, c)| (n.clone(), std::sync::Arc::clone(c)))
                .collect()
        };
        let mut ready_clients = Vec::with_capacity(clients.len());
        for (name, client) in clients {
            if client.is_ready().await {
                ready_clients.push((name, client));
            }
        }
        let clients = ready_clients;
        let mut entries: Vec<McpServerEntry> = Vec::with_capacity(clients.len());
        for (name, client) in &clients {
            let instructions = client.server_instructions().await;
            let server_dir = mcps_root
                .as_deref()
                .map(|root| crate::session::mcp_descriptors::server_descriptor_dir(root, name));
            entries.push(McpServerEntry {
                name: name.clone(),
                server_use_instructions: instructions.filter(|s: &String| !s.trim().is_empty()),
                folder_path: server_dir.map(|d| d.to_string_lossy().to_string()),
            });
        }
        let gateway_entries = self.gather_gateway_mcp_servers(mcps_root.as_deref()).await;
        entries.extend(gateway_entries);
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        entries
    }
    async fn gather_gateway_mcp_servers(
        &self,
        mcps_root: Option<&std::path::Path>,
    ) -> Vec<xai_grok_agent::prompt::user_message::McpServerEntry> {
        use xai_grok_agent::prompt::user_message::McpServerEntry;
        let disabled_gateway_tools = crate::util::config::get_all_mcp_disabled_tools(
            std::path::Path::new(&self.session_info.cwd),
        );
        let catalog = {
            let state = self.managed_mcp_handle.lock().await;
            if state.gateway_tools_active {
                match &state.gateway_tool_cache {
                    crate::session::managed_mcp::GatewayToolCatalogCache::Ready(catalog) => {
                        Some(catalog.clone())
                    }
                    _ => None,
                }
            } else {
                None
            }
        };
        let Some(catalog) = catalog else {
            return Vec::new();
        };
        let mut connectors = std::collections::BTreeMap::<String, String>::new();
        let mut gateway_connectors: Vec<String> = catalog
            .tools
            .iter()
            .map(|tool| tool.connector_id.clone())
            .collect();
        gateway_connectors.sort_unstable();
        gateway_connectors.dedup();
        let mut descriptors = Vec::new();
        for tool in &catalog.tools {
            if gateway_tool_is_disabled(tool, &disabled_gateway_tools) {
                continue;
            }
            connectors
                .entry(tool.connector_id.clone())
                .or_insert_with(|| tool.connector_name.clone());
            descriptors.push(crate::session::mcp_descriptors::GatewayToolDescriptor {
                connector_id: tool.connector_id.clone(),
                tool_id: tool.tool_id.clone(),
                description: tool.description.clone(),
                json_schema: tool.json_schema.clone(),
            });
        }
        connectors
            .into_iter()
            .map(|(connector_id, connector_name)| McpServerEntry {
                folder_path: mcps_root.map(|root| {
                    crate::session::mcp_descriptors::server_descriptor_dir(root, &connector_id)
                        .to_string_lossy()
                        .to_string()
                }),
                name: connector_id,
                server_use_instructions: (!connector_name.trim().is_empty())
                    .then_some(connector_name),
            })
            .collect()
    }
    /// Build a `PathRewriter` for sanitizing overlay paths in model-facing text.
    /// Returns `None` when `display_cwd` is unset (no rewriting needed).
    /// Tool-result handlers use it to rewrite prompt_text, error messages, and any other model-visible content that may embed the real worktree cwd.
    pub(super) fn path_rewriter(&self) -> Option<crate::session::acp_conversion::PathRewriter> {
        crate::session::acp_conversion::PathRewriter::new(
            &self.session_info.cwd,
            self.display_cwd.get().map(|s| s.as_str()),
        )
    }
    /// Add a followup message from the permission panel as a user turn in the conversation.
    /// This sends the message to the scrollback and adds it to the conversation context.
    pub(super) async fn add_followup_message_as_user_turn(&self, message: &str) {
        self.inject_synthetic_user_message(
            message,
            ConversationItem::user(message.to_string()),
            true,
            &[],
        )
        .await;
    }
    /// Run the image-transcription pipeline for a turn that contains user-supplied images.
    /// Returns the new `user_message` text with the `<image>` and `<image_files>` envelopes prepended.
    /// On any failure returns an `acp::Error` so the entire turn is aborted; we never silently drop image context.
    pub(super) async fn transcribe_user_images(
        &self,
        original_user_message: String,
        images: &[agent_client_protocol::ImageContent],
    ) -> Result<String, acp::Error> {
        let prior = self.chat_state_handle.get_conversation().await;
        let outline = crate::session::image_describe::build_conversation_outline(&prior);
        let session_dir = crate::session::persistence::ensure_owner_only_session_dir(
            &crate::session::info::Info {
                id: self.session_info.id.clone(),
                cwd: self.session_info.cwd.clone(),
            },
        )
        .map_err(|e| {
            acp::Error::internal_error().data(format!("failed to create session dir: {e}"))
        })?;
        let persisted = crate::session::image_describe::persist_user_images(&session_dir, images)
            .map_err(|e| {
            acp::Error::internal_error()
                .data(format!("failed to save user images to assets dir: {e}"))
        })?;
        let image_paths: Vec<String> = persisted
            .iter()
            .map(|p| p.path.to_string_lossy().into_owned())
            .collect();
        let current_query = crate::session::image_describe::strip_template_context_tags(
            &xai_chat_state::compaction_utils::extract_user_query(&original_user_message),
        );
        let active_session_config = self.reconstruct_full_config().await;
        let resolved_describe = self
            .resolve_aux_sampler_config(&self.image_description_model)
            .await;
        let (describe_model, sampler_config) =
            crate::agent::config::finalize_image_describe_sampler_config(
                resolved_describe,
                &active_session_config,
                self.client_identifier.clone(),
                Some(self.max_retries),
            );
        let client = xai_grok_sampler::SamplingClient::new(sampler_config).map_err(|e| {
            acp::Error::internal_error().data(format!(
                "failed to build image-describe sampling client: {e}"
            ))
        })?;
        let model = &describe_model;
        let limit = crate::session::image_describe::IMAGE_DESCRIPTION_PROCESSING_LIMIT;
        let skip_count = persisted.len().saturating_sub(limit);
        if skip_count > 0 {
            tracing::info!(
                session_id = %self.session_info.id,
                total = persisted.len(),
                skipped = skip_count,
                limit,
                "image transcription: skipping oldest images due to processing limit",
            );
        }
        let mut description_parts = Vec::with_capacity(persisted.len());
        for (i, p) in persisted.iter().enumerate() {
            let part = if i < skip_count {
                crate::session::image_describe::SKIPPED_IMAGE_MARKER.to_owned()
            } else {
                self.image_describe_cache
                    .get_or_describe(
                        client.clone(),
                        model,
                        &p.raw_bytes,
                        &p.mime_type,
                        outline.as_deref(),
                        &current_query,
                        crate::session::image_describe::ImageDescribeSource::UserAttachment,
                        "",
                    )
                    .await
                    .map_err(|e| {
                        acp::Error::internal_error()
                            .data(format!("image transcription failed: {e}"))
                    })?
            };
            if persisted.len() > 1 {
                description_parts.push(format!("Image {}: {}", i + 1, part));
            } else {
                description_parts.push(part);
            }
        }
        let description = description_parts.join("\n\n");
        Ok(crate::session::image_describe::render_image_user_message(
            &description,
            &image_paths,
            &original_user_message,
        ))
    }
}
