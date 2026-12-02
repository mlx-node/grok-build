//! In-app how-to documentation data (embedded markdown).
//!
//! Single source of truth: two static arrays (`USER_GUIDE`, `REFERENCE_DOCS`) hold every doc.
//! All lookups are zero-allocation; `DocEntry` exists only for backward compatibility with the TUI doc picker.

/// A compile-time document entry. All fields are `&'static str`.
#[derive(Debug)]
pub struct Doc {
    pub filename: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub content: &'static str,
}

impl Doc {
    /// The markdown with agent home paths formatted for this process's `$GROK_HOME`.
    pub fn display_content(&self) -> String {
        xai_dirs::rewrite_doc_paths(self.content, &xai_dirs::display_grok_home())
    }
}

/// Owned variant for the TUI doc picker (backward compat).
#[derive(Debug, Clone)]
pub struct DocEntry {
    pub title: String,
    pub description: String,
    /// [`Doc::display_content`].
    pub content: String,
}

impl From<&Doc> for DocEntry {
    fn from(d: &Doc) -> Self {
        Self {
            title: d.title.into(),
            description: d.description.into(),
            content: d.display_content(),
        }
    }
}

// ── Static doc tables ────────────────────────────────────────────────────────

macro_rules! guide {
    ($file:literal, $title:literal, $desc:literal) => {
        Doc {
            filename: $file,
            title: $title,
            description: $desc,
            content: include_str!(concat!("../docs/user-guide/", $file)),
        }
    };
}

pub static USER_GUIDE: &[Doc] = &[
    guide!(
        "01-getting-started.md",
        "Getting Started",
        "Installation, first launch, and basic interaction"
    ),
    guide!(
        "02-authentication.md",
        "Authentication",
        "Local MLX endpoints, API keys, and external credential helpers"
    ),
    guide!(
        "03-keyboard-shortcuts.md",
        "Keyboard Shortcuts",
        "Complete reference for all TUI key bindings"
    ),
    guide!(
        "04-slash-commands.md",
        "Slash Commands",
        "All / commands, including goals, research, and workflow management"
    ),
    guide!(
        "05-configuration.md",
        "Configuration",
        "config.toml, pager.toml, environment variables, file locations"
    ),
    guide!(
        "06-theming.md",
        "Theming and Appearance",
        "Themes, color support, pager.toml customization"
    ),
    guide!(
        "07-mcp-servers.md",
        "MCP Servers",
        "Setting up external tool integrations via MCP"
    ),
    guide!(
        "08-skills.md",
        "Skills",
        "Creating and using reusable prompt packages"
    ),
    guide!(
        "09-plugins.md",
        "Plugins and Marketplace",
        "Installing, managing, and creating plugin packages"
    ),
    guide!(
        "10-hooks.md",
        "Hooks",
        "Project lifecycle scripts for pre/post tool-use events"
    ),
    guide!(
        "11-custom-models.md",
        "Custom Models",
        "Local MLX discovery, BYOK, Anthropic & OpenAI-compatible endpoints"
    ),
    guide!(
        "12-project-rules.md",
        "Project Rules (AGENTS.md)",
        "Per-directory instructions and precedence rules"
    ),
    guide!(
        "14-headless-mode.md",
        "Headless Mode and Scripting",
        "Non-interactive CLI for automation and CI/CD"
    ),
    guide!(
        "15-agent-mode.md",
        "Agent Mode and IDE Integration",
        "ACP stdio transport, local server mode, and SDK integration"
    ),
    guide!(
        "16-subagents.md",
        "Subagents and Personas",
        "Spawning parallel child agents with specialized roles"
    ),
    guide!(
        "17-sessions.md",
        "Session Management",
        "Save, load, resume, rewind, and compact sessions"
    ),
    guide!(
        "19-plan-mode.md",
        "Plan Mode",
        "Structured planning with approval dialogs"
    ),
    guide!(
        "20-background-tasks.md",
        "Background Tasks and Monitoring",
        "Background commands, /loop, monitor, scheduler"
    ),
    guide!(
        "21-terminal-support.md",
        "Terminal Support and Troubleshooting",
        "tmux, Byobu, Zellij, SSH, truecolor, clipboard, and diagnostics"
    ),
    guide!(
        "22-permissions-and-safety.md",
        "Permissions and Safety",
        "Modes, authorization order, allow/ask/deny rules, matching, and hooks"
    ),
    guide!(
        "23-dashboard.md",
        "Agent Dashboard",
        "Live multi-session roster: peek, dispatch, pin, stop, and search"
    ),
    guide!(
        "25-status-line.md",
        "Status Line",
        "A bottom row of live session context, or the output of your own script"
    ),
    guide!(
        "26-config-reference.md",
        "Configuration Reference",
        "Field list for config.toml, managed_config.toml, and requirements.toml"
    ),
];

/// Non-user-guide reference docs. Bundled via `include_str!` so they are available at runtime without a docs path.
static REFERENCE_DOCS: &[Doc] = &[
    Doc {
        filename: "hooks-and-plugins.md",
        title: "Hooks & Plugins Guide",
        description: "Using hooks, plugins, and marketplace",
        content: include_str!("../docs/hooks-and-plugins.md"),
    },
    Doc {
        filename: "custom-hooks.md",
        title: "Creating Custom Hooks",
        description: "Writing your own hooks and matchers",
        content: include_str!("../docs/custom-hooks.md"),
    },
];

// ── Public API ───────────────────────────────────────────────────────────────

/// Find a doc by title (case-insensitive). Returns the static entry.
pub fn find_doc(title: &str) -> Option<&'static Doc> {
    USER_GUIDE
        .iter()
        .chain(REFERENCE_DOCS.iter())
        .find(|d| d.title.eq_ignore_ascii_case(title))
}

/// All doc titles, zero allocation.
pub fn all_titles() -> impl Iterator<Item = &'static str> {
    USER_GUIDE
        .iter()
        .chain(REFERENCE_DOCS.iter())
        .map(|d| d.title)
}

/// Returns the content of a how-to document by exact title match (case-insensitive).
pub fn get_howto_doc(title: &str) -> Option<&'static str> {
    find_doc(title).map(|d| d.content)
}

/// Returns a list of available how-to titles for the model to choose from.
pub fn list_howto_titles() -> Vec<String> {
    all_titles().map(String::from).collect()
}

/// Returns all docs as owned `DocEntry` values for the TUI doc picker.
pub fn default_howto_entries() -> Vec<DocEntry> {
    USER_GUIDE
        .iter()
        .chain(REFERENCE_DOCS.iter())
        .map(DocEntry::from)
        .collect()
}

fn is_symlink_path(path: &std::path::Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
}

/// Atomically write an extracted doc without following a destination symlink.
///
/// Refuses to write if `dest` already exists as a symlink (leaving both the
/// symlink and its target untouched). Otherwise writes to a unique sibling temp
/// file with `create_new(true)` and renames it into place, which never follows
/// a destination symlink even under a race.
fn write_doc_safely(dest: &std::path::Path, content: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

    match std::fs::symlink_metadata(dest) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!("refusing to follow destination symlink: {}", dest.display()),
            ));
        }
        Ok(meta) if !meta.file_type().is_file() => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("destination is not a regular file: {}", dest.display()),
            ));
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }

    let parent = dest.parent().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("destination has no parent directory: {}", dest.display()),
        )
    })?;
    let name = dest
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("doc.md");
    let pid = std::process::id();

    let (tmp_path, mut file) = loop {
        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".{name}.{pid}.{seq}.tmp"));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(f) => break (candidate, f),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    };

    if let Err(e) = file.write_all(content.as_bytes()) {
        drop(file);
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e);
    }
    drop(file);

    if let Err(e) = std::fs::rename(&tmp_path, dest) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e);
    }
    Ok(())
}

/// Extract user-guide docs to `<grok_home>/docs/user-guide/` and reference docs to
/// `<grok_home>/docs/`.
///
/// Called from the pager binary startup so the model can read them from disk and relative
/// links between guides and reference docs (such as `../custom-hooks.md`) resolve cleanly.
pub fn extract_user_guide_docs(grok_home: &std::path::Path) {
    let docs_root = grok_home.join("docs");
    let docs_dir = docs_root.join("user-guide");
    if is_symlink_path(&docs_root) {
        tracing::warn!(
            path = %docs_root.display(),
            "Refusing to extract docs through symlinked docs directory"
        );
        return;
    }
    if let Err(e) = std::fs::create_dir_all(&docs_root) {
        tracing::warn!(error = %e, "Failed to create docs directory");
        return;
    }
    if is_symlink_path(&docs_dir) {
        tracing::warn!(
            path = %docs_dir.display(),
            "Refusing to extract docs through symlinked user-guide directory"
        );
        return;
    }
    if let Err(e) = std::fs::create_dir_all(&docs_dir) {
        tracing::warn!(error = %e, "Failed to create user-guide docs directory");
        return;
    }
    for doc in USER_GUIDE {
        if let Err(e) = write_doc_safely(&docs_dir.join(doc.filename), &doc.display_content()) {
            tracing::debug!(error = %e, filename = doc.filename, "Failed to extract user-guide doc");
        }
    }
    for doc in REFERENCE_DOCS {
        if let Err(e) = write_doc_safely(&docs_root.join(doc.filename), &doc.display_content()) {
            tracing::debug!(error = %e, filename = doc.filename, "Failed to extract reference doc");
        }
    }
    // Clean up stale managed docs (files removed from USER_GUIDE since last run).
    // Only remove files matching the managed naming pattern (NN-*.md).
    if let Ok(entries) = std::fs::read_dir(&docs_dir) {
        let valid: std::collections::HashSet<&str> =
            USER_GUIDE.iter().map(|d| d.filename).collect();
        for dir_entry in entries.flatten() {
            if let Some(name) = dir_entry.file_name().to_str() {
                let bytes = name.as_bytes();
                let is_managed = name.len() > 3
                    && bytes.first().is_some_and(|b| b.is_ascii_digit())
                    && bytes.get(1).is_some_and(|b| b.is_ascii_digit())
                    && bytes.get(2) == Some(&b'-')
                    && name.ends_with(".md");
                if is_managed
                    && !valid.contains(name)
                    && let Err(e) = std::fs::remove_file(dir_entry.path())
                {
                    tracing::debug!(error = %e, filename = name, "Failed to remove stale user-guide doc");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_guide_entries_are_valid() {
        for doc in USER_GUIDE {
            assert!(!doc.content.is_empty(), "Doc {} is empty", doc.filename);
            assert!(
                !doc.title.is_empty(),
                "Doc {} has empty title",
                doc.filename
            );
            assert!(
                !doc.description.is_empty(),
                "Doc {} has empty description",
                doc.filename
            );
            assert!(
                doc.content.starts_with('#'),
                "Doc {} should start with a markdown header",
                doc.filename
            );
        }
    }

    #[test]
    fn user_guide_entries_have_no_duplicates() {
        let mut seen = std::collections::HashSet::new();
        for doc in USER_GUIDE {
            assert!(
                seen.insert(doc.filename),
                "Duplicate doc in list: {}",
                doc.filename
            );
        }
    }

    #[test]
    fn default_howto_entries_includes_all_user_guide_docs() {
        let entries = default_howto_entries();
        assert_eq!(entries.len(), USER_GUIDE.len() + REFERENCE_DOCS.len());
        for (i, (entry, doc)) in entries.iter().zip(USER_GUIDE.iter()).enumerate() {
            assert_eq!(entry.title, doc.title, "Entry {} title mismatch", i);
        }
    }

    #[test]
    fn find_doc_is_case_insensitive() {
        let doc = find_doc("getting started").expect("should find Getting Started");
        assert_eq!(doc.title, "Getting Started");
        assert!(find_doc("nonexistent guide").is_none());
    }

    #[test]
    fn all_titles_covers_both_tables() {
        let titles: Vec<_> = all_titles().collect();
        assert_eq!(titles.len(), USER_GUIDE.len() + REFERENCE_DOCS.len());
    }

    #[test]
    fn get_howto_doc_delegates_to_find_doc() {
        assert!(get_howto_doc("Getting Started").is_some());
        assert!(get_howto_doc("Hooks & Plugins Guide").is_some());
        assert!(get_howto_doc("no such doc").is_none());
    }

    #[test]
    fn list_howto_titles_returns_all() {
        let titles = list_howto_titles();
        assert_eq!(titles.len(), USER_GUIDE.len() + REFERENCE_DOCS.len());
    }

    #[serial_test::serial(GROK_HOME)]
    #[test]
    fn extract_writes_docs_and_cleans_stale() {
        let tmp = tempfile::tempdir().unwrap();
        let docs_dir = tmp.path().join("docs").join("user-guide");

        std::fs::create_dir_all(&docs_dir).unwrap();
        std::fs::write(docs_dir.join("99-removed.md"), "stale").unwrap();
        std::fs::write(docs_dir.join("notes.md"), "user notes").unwrap();

        extract_user_guide_docs(tmp.path());

        for doc in USER_GUIDE {
            let path = docs_dir.join(doc.filename);
            assert!(path.exists(), "Expected doc {} to exist", doc.filename);
            let got = std::fs::read_to_string(&path).unwrap();
            assert_eq!(
                got,
                doc.display_content(),
                "Content mismatch for {}",
                doc.filename
            );
        }
        for doc in REFERENCE_DOCS {
            let path = tmp.path().join("docs").join(doc.filename);
            assert!(
                path.exists(),
                "Expected reference doc {} to exist",
                doc.filename
            );
            let got = std::fs::read_to_string(&path).unwrap();
            assert_eq!(
                got,
                doc.display_content(),
                "Content mismatch for {}",
                doc.filename
            );
        }
        assert!(
            !docs_dir.join("99-removed.md").exists(),
            "Stale doc should be cleaned up"
        );
        assert!(
            docs_dir.join("notes.md").exists(),
            "User file should not be deleted"
        );
    }

    #[cfg(unix)]
    #[serial_test::serial(GROK_HOME)]
    #[test]
    fn extract_does_not_write_through_destination_symlinks() {
        use std::os::unix::fs::symlink;

        let tmp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let docs_root = tmp.path().join("docs");
        let docs_dir = docs_root.join("user-guide");
        std::fs::create_dir_all(&docs_dir).unwrap();

        let ref_doc = &REFERENCE_DOCS[0];
        let guide_doc = &USER_GUIDE[0];
        let ref_victim = outside.path().join("victim-ref.md");
        let guide_victim = outside.path().join("victim-guide.md");
        std::fs::write(&ref_victim, "sentinel-ref").unwrap();
        std::fs::write(&guide_victim, "sentinel-guide").unwrap();

        let ref_link = docs_root.join(ref_doc.filename);
        let guide_link = docs_dir.join(guide_doc.filename);
        symlink(&ref_victim, &ref_link).unwrap();
        symlink(&guide_victim, &guide_link).unwrap();

        extract_user_guide_docs(tmp.path());

        assert_eq!(
            std::fs::read_to_string(&ref_victim).unwrap(),
            "sentinel-ref",
            "Reference doc extraction must not write through destination symlink"
        );
        assert_eq!(
            std::fs::read_to_string(&guide_victim).unwrap(),
            "sentinel-guide",
            "User-guide doc extraction must not write through destination symlink"
        );
        assert!(
            std::fs::symlink_metadata(&ref_link)
                .unwrap()
                .file_type()
                .is_symlink(),
            "Reference destination symlink should stay untouched"
        );
        assert!(
            std::fs::symlink_metadata(&guide_link)
                .unwrap()
                .file_type()
                .is_symlink(),
            "User-guide destination symlink should stay untouched"
        );

        // Non-symlink docs are still extracted normally and leave no .tmp files behind.
        for doc in USER_GUIDE.iter().skip(1) {
            let path = docs_dir.join(doc.filename);
            assert_eq!(
                std::fs::read_to_string(&path).unwrap(),
                doc.display_content(),
                "Non-symlink user-guide doc {} should be extracted",
                doc.filename
            );
        }
        for doc in REFERENCE_DOCS.iter().skip(1) {
            let path = docs_root.join(doc.filename);
            assert_eq!(
                std::fs::read_to_string(&path).unwrap(),
                doc.display_content(),
                "Non-symlink reference doc {} should be extracted",
                doc.filename
            );
        }
        for dir in [&docs_root, &docs_dir] {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                assert!(
                    !name.ends_with(".tmp"),
                    "Unexpected leftover temp file {name} in {}",
                    dir.display()
                );
            }
        }
    }

    #[cfg(unix)]
    #[serial_test::serial(GROK_HOME)]
    #[test]
    fn extract_refuses_symlinked_docs_directories() {
        use std::os::unix::fs::symlink;

        // Symlinked <grok_home>/docs directory
        let tmp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        symlink(outside.path(), tmp.path().join("docs")).unwrap();
        extract_user_guide_docs(tmp.path());
        assert_eq!(
            std::fs::read_dir(outside.path()).unwrap().count(),
            0,
            "Extraction must not write into a symlinked docs directory"
        );

        // Symlinked <grok_home>/docs/user-guide directory
        let tmp2 = tempfile::tempdir().unwrap();
        let outside2 = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp2.path().join("docs")).unwrap();
        symlink(outside2.path(), tmp2.path().join("docs").join("user-guide")).unwrap();
        extract_user_guide_docs(tmp2.path());
        assert_eq!(
            std::fs::read_dir(outside2.path()).unwrap().count(),
            0,
            "Extraction must not write into a symlinked user-guide directory"
        );
    }

    #[test]
    fn extracted_docs_relative_markdown_links_resolve() {
        let tmp = tempfile::tempdir().unwrap();
        extract_user_guide_docs(tmp.path());
        let docs_root = tmp.path().join("docs");
        let canonical_root = std::fs::canonicalize(&docs_root).unwrap();
        let docs_dir = docs_root.join("user-guide");

        let mut files: Vec<std::path::PathBuf> = USER_GUIDE
            .iter()
            .map(|doc| docs_dir.join(doc.filename))
            .collect();
        files.extend(REFERENCE_DOCS.iter().map(|doc| docs_root.join(doc.filename)));

        for file in files {
            let content = std::fs::read_to_string(&file).unwrap();
            let mut rest = content.as_str();
            while let Some(idx) = rest.find("](") {
                rest = &rest[idx + 2..];
                let Some(end) = rest.find(')') else {
                    break;
                };
                let target = &rest[..end];
                rest = &rest[end + 1..];
                if target.starts_with("http://")
                    || target.starts_with("https://")
                    || target.starts_with("mailto:")
                    || target.starts_with('#')
                {
                    continue;
                }
                let path_part = target.split(['#', '?']).next().unwrap_or("");
                if path_part.is_empty() {
                    continue;
                }
                let resolved = file.parent().unwrap().join(path_part);
                assert!(
                    resolved.exists(),
                    "Broken relative markdown link `{target}` in {} (resolved to {})",
                    file.display(),
                    resolved.display()
                );
                let canonical_resolved = std::fs::canonicalize(&resolved).unwrap();
                assert!(
                    canonical_resolved.starts_with(&canonical_root),
                    "Relative markdown link `{target}` in {} escapes extracted docs root {}",
                    file.display(),
                    canonical_root.display()
                );
            }
        }
    }

    #[test]
    fn extracted_docs_name_the_agent_home_and_folder() {
        let tmp = tempfile::tempdir().unwrap();
        extract_user_guide_docs(tmp.path());
        let docs_dir = tmp.path().join("docs").join("user-guide");
        let all: String = USER_GUIDE
            .iter()
            .map(|doc| std::fs::read_to_string(docs_dir.join(doc.filename)).unwrap())
            .collect();
        for needle in ["~/.grok", ".grok/", "`.grok`", "\\.grok\\"] {
            assert!(
                !all.contains(needle),
                "{needle:?} left in the extracted docs"
            );
        }
        for kept in [
            ".mlx-agent/",
            "`.grok-plugin/marketplace.json`",
            "GROK_HOME",
        ] {
            assert!(
                all.contains(kept),
                "{kept:?} missing from the extracted docs"
            );
        }
    }

    #[test]
    fn agent_mode_task_completed_example_deserializes() {
        let doc = find_doc("Agent Mode and IDE Integration").expect("15-agent-mode.md");
        let marker = "```json\n{\n  \"jsonrpc\": \"2.0\",\n  \"method\": \"_x.ai/task_completed\"";
        let start = doc
            .content
            .find(marker)
            .expect("expected _x.ai/task_completed JSON example in 15-agent-mode.md");
        let json_start = start + "```json\n".len();
        let rest = doc.content.get(json_start..).expect("slice");
        let end = rest.find("\n```").expect("closing fence");
        let raw = rest.get(..end).expect("json body");
        let envelope: serde_json::Value =
            serde_json::from_str(raw).expect("valid JSON-RPC notification");
        assert_eq!(envelope["method"], "_x.ai/task_completed");
        let notif: xai_grok_shell::extensions::notification::SessionNotification =
            serde_json::from_value(envelope["params"].clone())
                .expect("params must deserialize as SessionNotification");
        assert!(matches!(
            notif.update,
            xai_grok_shell::extensions::notification::SessionUpdate::TaskCompleted { .. }
        ));
    }
}
