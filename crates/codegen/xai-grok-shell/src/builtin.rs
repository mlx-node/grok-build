//! Built-in files extracted to the agent home on startup.

const BUILTIN_FILES: &[(&str, &str)] = &[("README.md", include_str!("../README.md"))];

/// Bundled skills embedded in the binary and extracted to `<grok_home>/bundled/skills/<name>/SKILL.md`.
/// Never written into `<grok_home>/skills/`, so user skills always take precedence.
const BUNDLED_SKILLS: &[(&str, &str)] = &[
    (
        "resume-claude",
        include_str!("../bundled_skills/resume-claude/SKILL.md"),
    ),
    (
        "resume-codex",
        include_str!("../bundled_skills/resume-codex/SKILL.md"),
    ),
    (
        "resume-cursor",
        include_str!("../bundled_skills/resume-cursor/SKILL.md"),
    ),
];

/// Extract built-in metadata files and bundled skills to the agent home on startup, with grok-build's paths named as this agent's.
/// User skills under `~/.grok/skills/` are never managed here. Platform skills are delivered separately through the bundled skill cache.
pub fn extract_builtin_files(grok_home: &std::path::Path) {
    // Always ensure bundled skills exist and are up-to-date even when
    // `.metadata_version` already matches `VERSION` (e.g. dev rebuilds or
    // deleted files). Unchanged files perform zero writes.
    extract_bundled_skills(grok_home);

    let version = xai_grok_version::VERSION;
    let marker = grok_home.join(".metadata_version");

    if let Ok(existing) = std::fs::read_to_string(&marker)
        && existing.trim() == version
    {
        return;
    }

    let _ = std::fs::create_dir_all(grok_home);

    let display_home = xai_dirs::display_grok_home();
    for &(filename, content) in BUILTIN_FILES {
        let content = xai_dirs::rewrite_doc_paths(content, &display_home);
        if let Err(e) = std::fs::write(grok_home.join(filename), content) {
            tracing::debug!(error = %e, filename, "Failed to extract built-in file");
        }
    }

    let _ = std::fs::write(&marker, version);
    tracing::debug!(version, "Extracted built-in files");
}

/// Extract embedded bundled skills into `<grok_home>/bundled/skills/<name>/SKILL.md`.
///
/// Symlink-safe and atomic: refuses to traverse symlinked parent directories or
/// write through destination symlinks, skips writes when on-disk bytes already
/// match, and writes updates via a unique `create_new(true)` sibling temp file
/// followed by atomic rename. Never touches `<grok_home>/skills/`.
pub fn extract_bundled_skills(grok_home: &std::path::Path) {
    if let Err(e) = std::fs::create_dir_all(grok_home) {
        tracing::debug!(
            error = %e,
            path = %grok_home.display(),
            "Failed to create agent home directory for bundled skills"
        );
        return;
    }

    let bundled_root = grok_home.join("bundled");
    if let Err(e) = ensure_real_dir(&bundled_root) {
        tracing::warn!(
            error = %e,
            path = %bundled_root.display(),
            "Refusing to extract bundled skills into unsafe bundled directory"
        );
        return;
    }

    let skills_root = bundled_root.join("skills");
    if let Err(e) = ensure_real_dir(&skills_root) {
        tracing::warn!(
            error = %e,
            path = %skills_root.display(),
            "Refusing to extract bundled skills into unsafe bundled/skills directory"
        );
        return;
    }

    for &(name, content) in BUNDLED_SKILLS {
        let skill_dir = skills_root.join(name);
        if let Err(e) = ensure_real_dir(&skill_dir) {
            tracing::warn!(
                error = %e,
                skill = name,
                path = %skill_dir.display(),
                "Refusing to extract bundled skill into unsafe directory"
            );
            continue;
        }
        let dest = skill_dir.join("SKILL.md");
        if let Err(e) = write_bundled_file_if_changed(&dest, content.as_bytes()) {
            tracing::debug!(
                error = %e,
                skill = name,
                path = %dest.display(),
                "Failed to extract bundled skill"
            );
        }
    }
}

#[cfg(windows)]
fn is_symlink_or_reparse(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt as _;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    meta.file_type().is_symlink() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
}

#[cfg(not(windows))]
fn is_symlink_or_reparse(meta: &std::fs::Metadata) -> bool {
    meta.file_type().is_symlink()
}

fn ensure_real_dir(path: &std::path::Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if is_symlink_or_reparse(&meta) => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!("refusing to traverse symlink directory: {}", path.display()),
            ));
        }
        Ok(meta) if meta.file_type().is_dir() => return Ok(()),
        Ok(_) => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!("path exists and is not a directory: {}", path.display()),
            ));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }

    match std::fs::create_dir(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let meta = std::fs::symlink_metadata(path)?;
            if !is_symlink_or_reparse(&meta) && meta.file_type().is_dir() {
                Ok(())
            } else {
                Err(std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    format!(
                        "refusing to use non-directory or symlink: {}",
                        path.display()
                    ),
                ))
            }
        }
        Err(e) => Err(e),
    }
}

fn read_regular_file_nofollow(path: &std::path::Path) -> std::io::Result<Vec<u8>> {
    use std::io::Read as _;

    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.custom_flags(libc::O_NOFOLLOW);
    }

    let mut file = opts.open(path)?;
    let meta = file.metadata()?;
    if !meta.file_type().is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("path is not a regular file: {}", path.display()),
        ));
    }
    let mut buf = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0));
    file.read_to_end(&mut buf)?;
    Ok(buf)
}

/// Atomically write `expected` to `dest` without following destination symlinks.
/// Performs zero writes if `dest` is already a regular file with identical bytes.
fn write_bundled_file_if_changed(dest: &std::path::Path, expected: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

    match std::fs::symlink_metadata(dest) {
        Ok(meta) if is_symlink_or_reparse(&meta) => {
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
        Ok(meta) => {
            if meta.len() == expected.len() as u64 {
                match read_regular_file_nofollow(dest) {
                    Ok(existing) if existing == expected => return Ok(()),
                    Ok(_) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                }
            }
        }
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
        .unwrap_or("SKILL.md");
    let pid = std::process::id();

    let (tmp_path, mut file) = loop {
        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".{name}.{pid}.{seq}.tmp"));
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.custom_flags(libc::O_NOFOLLOW);
        }
        match opts.open(&candidate) {
            Ok(f) => break (candidate, f),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    };

    if let Err(e) = file.write_all(expected) {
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

/// `(name, sha256)` of every `SKILL.md` body ever extracted into `$GROK_HOME/skills/`; `help` rows hash the pre-substitution bytes.
const FORMER_PLATFORM_SKILL_HASHES: &[(&str, &str)] = &[
    (
        "create-skill",
        "bee1d45089c6374a3349b2db7ed1b9e209878ebe031d651f410212746173bd81",
    ),
    (
        "create-skill",
        "e383b0013d4b595c141de64b111027f443bf6375c0e8ba1b90c23cd118b2ffd3",
    ),
    (
        "create-skill",
        "fead9243b902177003c6f0a9d51c6768e20ddcb388be15d68769950d440bfd61",
    ),
    (
        "code-review",
        "df6f708a5207f34e1d8b7775982788406d7c46e722d50aedde2d0300f420a10a",
    ),
    (
        "imagine",
        "1754ff52d1d043841fde3cd9ed0f715315b8f06dc18bf2995be59bcde5960def",
    ),
    (
        "imagine",
        "34f024b6636495bf1d453072fde41fd7cb8726d57436c8b1d4773fbe1c112a56",
    ),
    (
        "imagine",
        "ced79ca46b183e21c3ef484f199870c265d0a6c5f3a4f25470079816af2bcb20",
    ),
    (
        "create-workflow",
        "51345342753d1c7b0e8d3a671458df4a3bc0b1c94e683ab5dc1c3c97c2bf652e",
    ),
    (
        "help",
        "f1e921dbd64725e801d25f2b8879dd49490ff47a7e64a23fb7ac6f765f726b4d",
    ),
    (
        "help",
        "cdd34d84b40f2fdccb74893939751e2ec9ef2463149ec8d001840f151e317491",
    ),
    (
        "help",
        "7c507f7095b2b80188a994de476012cfb876f186aadab959ed546df0c0f6a42d",
    ),
    (
        "help",
        "4595c5fc67cb8d9159f45b18516a6aa4fa092cd5e5cd996688c4faa2dfb17c62",
    ),
    (
        "help",
        "2811d78c10d4983c0b1083579fc6ae7cc399d70b67ff4f2efc3ca98fd882ca70",
    ),
    (
        "check-work",
        "1d9044a4f02c3abcb4153783d451611731f669643ba371bb6069a1e1c2d3e95d",
    ),
    (
        "check-work",
        "fcc1b642413af11e8077c3eda96f412a1d3894c2ef8ee06b597012b9e912f213",
    ),
    (
        "check-work",
        "51a57345db2b6c393bcd83c635b586bf4e821e680ae96c4f7b2d34c43ea00582",
    ),
    (
        "best-of-n",
        "e0e1849ead8d884030e1d34bb651517c9961918f6e1ec62457c68dd2be06636b",
    ),
    (
        "check",
        "5ddcd2f42eaeb6efc27dc1a651ad36be71e331e58da8ed16ec7a28b2f8bb0d4e",
    ),
    (
        "check",
        "feeab8afc3040071229e0ff0803795f25b180dd1f8f8e697caa09953fcffc300",
    ),
    (
        "docx",
        "cfbabd72b1aec7dfaad988fb6e5e16b27dc744b9a00cae15db9045e95f53903e",
    ),
    (
        "pptx",
        "e5b0df918cbe9d62508b3cf808d73899633f82fc19f6258a25ef9f0de7e62125",
    ),
    (
        "xlsx",
        "dd316db7785a6be12966c2a2d848931fbf5f518b3cdb0a66fa62ee835ead1cfc",
    ),
];

/// Remove platform-skill leftovers extracted into `$GROK_HOME/skills/` by pre-bundle binaries, where they shadow `bundled/skills/`.
/// Only dirs whose `SKILL.md` byte-matches a known shipped body are removed; user skills and edits are kept.
/// Runs every startup so restored backups get re-cleaned.
pub fn purge_stale_extracted_skills(grok_home: &std::path::Path) {
    purge_skill_dirs_matching(grok_home, FORMER_PLATFORM_SKILL_HASHES);
}

fn purge_skill_dirs_matching(grok_home: &std::path::Path, known: &[(&str, &str)]) {
    // For reversing the extract-time `~/.grok/` -> home rewrite (help only).
    let home_prefix = format!("{}/", grok_home.to_string_lossy());

    let mut names: Vec<&str> = known.iter().map(|&(name, _)| name).collect();
    names.dedup();

    for name in names {
        let dir = grok_home.join("skills").join(name);
        // Absent or unreadable: nothing provably ours.
        let Ok(content) = std::fs::read_to_string(dir.join("SKILL.md")) else {
            continue;
        };
        let on_disk = sha256_hex(content.as_bytes());
        let unrewritten = sha256_hex(content.replace(&home_prefix, "~/.grok/").as_bytes());
        let managed = known
            .iter()
            .any(|&(n, hash)| n == name && (hash == on_disk || hash == unrewritten));
        if !managed {
            continue;
        }
        match std::fs::remove_dir_all(&dir) {
            Ok(()) => {
                tracing::info!(name, "removed stale extracted platform skill");
            }
            Err(e) => {
                tracing::warn!(name, error = %e, "failed to remove stale extracted platform skill");
            }
        }
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    use std::fmt::Write as _;
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        let _ = write!(out, "{b:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_bump_reextracts_metadata_without_touching_skills() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();

        extract_builtin_files(home);
        std::fs::write(home.join("README.md"), "old").unwrap();
        std::fs::write(home.join(".metadata_version"), "0.0.0-stale").unwrap();

        let skill_names = [
            "help",
            "create-skill",
            "code-review",
            "imagine",
            "check-work",
            "check",
            "best-of-n",
            "docx",
            "pptx",
            "xlsx",
        ];
        for name in skill_names {
            let dir = home.join("skills").join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("SKILL.md"), format!("custom {name}")).unwrap();
            std::fs::write(dir.join("user-file.txt"), "keep").unwrap();
        }

        extract_builtin_files(home);

        assert_ne!(
            std::fs::read_to_string(home.join("README.md")).unwrap(),
            "old"
        );
        for name in skill_names {
            let dir = home.join("skills").join(name);
            assert_eq!(
                std::fs::read_to_string(dir.join("SKILL.md")).unwrap(),
                format!("custom {name}")
            );
            assert_eq!(
                std::fs::read_to_string(dir.join("user-file.txt")).unwrap(),
                "keep"
            );
        }
    }

    #[test]
    fn extracted_readme_names_the_agent_home() {
        let tmp = tempfile::tempdir().unwrap();
        extract_builtin_files(tmp.path());
        let readme = std::fs::read_to_string(tmp.path().join("README.md")).unwrap();
        assert!(include_str!("../README.md").contains("~/.mlx-agent/config.toml"));
        let config = format!("{}/config.toml", xai_dirs::display_grok_home());
        let docs = format!("{}/docs/user-guide/", xai_dirs::display_grok_home());
        assert!(readme.contains(&config), "{config} missing");
        assert!(readme.contains(&docs), "{docs} missing");
        assert!(readme.contains("mlx agent"), "`mlx agent` missing");
        assert!(
            readme.contains("mlx-agent agent stdio") && readme.contains("mlx agent agent stdio"),
            "ACP stdio launch commands missing in README.md"
        );
        assert!(
            readme.contains("[mcp_servers.<name>]"),
            "MCP config section missing in README.md"
        );
        assert!(
            readme.contains("MLX_AGENT_HOME") && readme.contains("GROK_HOME"),
            "home env var guidance missing in README.md"
        );
        for needle in [
            "~/.grok",
            ".grok/",
            "`.grok`",
            "~/.mlx-agent/mcp.json",
            "\nmlx agent stdio\n",
            "$MLX_AGENT_HOME` / `$GROK_HOME",
        ] {
            assert!(!readme.contains(needle), "{needle:?} left in README.md");
        }
    }

    #[test]
    fn same_version_does_not_restore_missing_or_delete_legacy_skills() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        std::fs::create_dir_all(home.join("skills/check")).unwrap();
        std::fs::write(home.join("skills/check/SKILL.md"), "custom check").unwrap();
        std::fs::write(home.join(".metadata_version"), xai_grok_version::VERSION).unwrap();

        extract_builtin_files(home);

        assert!(!home.join("skills/help/SKILL.md").exists());
        assert_eq!(
            std::fs::read_to_string(home.join("skills/check/SKILL.md")).unwrap(),
            "custom check"
        );
    }

    const EXTRACTED_BODY: &str = "old platform skill body\n";
    const OLDER_EXTRACTED_BODY: &str = "even older platform skill body\n";

    /// Purge against a table with two create-skill generations and one help body.
    fn purge_with_test_table(home: &std::path::Path) {
        let current = sha256_hex(EXTRACTED_BODY.as_bytes());
        let older = sha256_hex(OLDER_EXTRACTED_BODY.as_bytes());
        purge_skill_dirs_matching(
            home,
            &[
                ("create-skill", current.as_str()),
                ("create-skill", older.as_str()),
                ("help", current.as_str()),
            ],
        );
    }

    fn write_skill(home: &std::path::Path, name: &str, body: &str) -> std::path::PathBuf {
        let dir = home.join("skills").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("SKILL.md"), body).unwrap();
        dir
    }

    #[test]
    fn purge_removes_any_managed_generation_with_companions() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let dir = write_skill(home, "create-skill", OLDER_EXTRACTED_BODY);
        std::fs::create_dir_all(dir.join("scripts")).unwrap();
        std::fs::write(dir.join("scripts/gen.py"), "print()").unwrap();

        purge_with_test_table(home);

        assert!(!dir.exists());
    }

    #[test]
    fn purge_fails_closed_on_anything_not_provably_ours() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();

        // Missing skills/ is a no-op and must not create it.
        purge_with_test_table(home);
        assert!(!home.join("skills").exists());

        let edited = write_skill(home, "create-skill", "my customized body\n");
        // Managed bytes under a name we never extracted.
        let unknown = write_skill(home, "my-custom", EXTRACTED_BODY);
        // Former platform name without a SKILL.md: unknown layout.
        let no_manifest = home.join("skills/help");
        std::fs::create_dir_all(&no_manifest).unwrap();
        std::fs::write(no_manifest.join("notes.txt"), "user data").unwrap();

        purge_with_test_table(home);

        assert!(edited.join("SKILL.md").exists());
        assert!(unknown.join("SKILL.md").exists());
        assert!(no_manifest.join("notes.txt").exists());
    }

    #[test]
    fn purge_reverses_home_rewrite_before_hashing() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        // help's on-disk bytes are machine-dependent (home substituted in).
        let raw = EXTRACTED_BODY.replace("platform", "read ~/.grok/docs/user-guide then platform");
        let body = raw.replace("~/.grok/", &format!("{}/", home.to_string_lossy()));
        let raw_hash = sha256_hex(raw.as_bytes());
        let dir = write_skill(home, "help", &body);

        purge_skill_dirs_matching(home, &[("help", raw_hash.as_str())]);

        assert!(!dir.exists());
    }

    #[test]
    fn shipped_hash_table_is_well_formed() {
        let mut names: Vec<&str> = FORMER_PLATFORM_SKILL_HASHES
            .iter()
            .map(|&(n, _)| n)
            .collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(
            names,
            [
                "best-of-n",
                "check",
                "check-work",
                "code-review",
                "create-skill",
                "create-workflow",
                "docx",
                "help",
                "imagine",
                "pptx",
                "xlsx",
            ]
        );
        for &(_, hash) in FORMER_PLATFORM_SKILL_HASHES {
            assert_eq!(hash.len(), 64);
            assert!(hash.bytes().all(|b| b.is_ascii_hexdigit()));
        }
    }

    #[test]
    fn extract_bundled_skills_writes_and_parses_all_resume_skills() {
        use xai_grok_tools::implementations::skills::discovery::{
            parse_skill_files, parse_skill_frontmatter,
        };
        use xai_grok_tools::implementations::skills::skill::{
            SubstitutionContext, apply_substitutions, extract_skill_body,
        };
        use xai_grok_tools::implementations::skills::types::SkillScope;

        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();

        extract_bundled_skills(home);

        let expected_names = ["resume-claude", "resume-codex", "resume-cursor"];
        let mut discovered_paths = Vec::new();
        for &(name, embedded) in BUNDLED_SKILLS {
            assert!(expected_names.contains(&name), "unexpected skill {name}");
            let skill_dir = home.join("bundled").join("skills").join(name);
            let skill_path = skill_dir.join("SKILL.md");
            let on_disk = std::fs::read_to_string(&skill_path).unwrap();
            assert_eq!(on_disk, embedded);

            for entry in std::fs::read_dir(&skill_dir).unwrap().flatten() {
                let fname = entry.file_name();
                assert!(
                    !fname.to_string_lossy().ends_with(".tmp"),
                    "unexpected leftover temp file {:?} in {}",
                    fname,
                    skill_dir.display()
                );
            }

            let parsed = parse_skill_frontmatter(&on_disk, Some(name)).unwrap();
            assert_eq!(parsed.name, name);
            assert!(!parsed.description.is_empty());
            assert!(parsed.has_user_specified_description);
            assert!(
                parsed.argument_hint.is_some(),
                "{name} should declare argument-hint"
            );
            assert!(parsed.user_invocable, "{name} must be user-invocable");
            assert!(
                parsed.disable_model_invocation,
                "{name} must set disable-model-invocation: true"
            );

            let body = extract_skill_body(&on_disk);
            assert!(body.contains("$ARGUMENTS"), "{name} must use $ARGUMENTS");
            for accidental in ["$0", "$1", "$2", "$3"] {
                assert!(
                    !body.contains(accidental),
                    "{name} must not contain positional arg token {accidental}"
                );
            }

            let mut expanded = body.to_string();
            apply_substitutions(
                &mut expanded,
                Some("11111111-2222-3333-4444-555555555555 continue"),
                &SubstitutionContext::default(),
            );
            assert!(expanded.contains("11111111-2222-3333-4444-555555555555 continue"));
            assert!(!expanded.contains("$ARGUMENTS"));
            assert!(!expanded.contains("**ARGUMENTS:**"));

            discovered_paths.push((skill_path, SkillScope::Bundled));
        }

        let parsed_skills = parse_skill_files(discovered_paths);
        assert_eq!(parsed_skills.len(), 3);
        for skill in &parsed_skills {
            assert_eq!(skill.scope, SkillScope::Bundled);
            assert!(skill.user_invocable);
            assert!(skill.disable_model_invocation);
            assert!(skill.enabled);
        }
    }

    #[test]
    fn extract_bundled_skills_is_idempotent_and_restores_on_same_version() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();

        extract_builtin_files(home);

        let old_mtime = filetime::FileTime::from_unix_time(1_700_000_000, 0);
        for &(name, _) in BUNDLED_SKILLS {
            let path = home.join("bundled/skills").join(name).join("SKILL.md");
            filetime::set_file_mtime(&path, old_mtime).unwrap();
        }

        // Second call with identical content must perform zero writes (preserving mtime).
        extract_bundled_skills(home);
        for &(name, _) in BUNDLED_SKILLS {
            let path = home.join("bundled/skills").join(name).join("SKILL.md");
            let mtime = filetime::FileTime::from_last_modification_time(
                &std::fs::metadata(&path).unwrap(),
            );
            assert_eq!(
                mtime, old_mtime,
                "unchanged bundled skill {name} should not be rewritten"
            );
        }

        // Corrupt one skill and delete another while `.metadata_version == VERSION`.
        let claude_path = home.join("bundled/skills/resume-claude/SKILL.md");
        let codex_path = home.join("bundled/skills/resume-codex/SKILL.md");
        let cursor_path = home.join("bundled/skills/resume-cursor/SKILL.md");
        std::fs::write(&claude_path, "stale content").unwrap();
        std::fs::remove_file(&codex_path).unwrap();
        assert_eq!(
            std::fs::read_to_string(home.join(".metadata_version")).unwrap(),
            xai_grok_version::VERSION
        );

        extract_builtin_files(home);

        for &(name, embedded) in BUNDLED_SKILLS {
            let path = home.join("bundled/skills").join(name).join("SKILL.md");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), embedded);
        }
        let cursor_mtime = filetime::FileTime::from_last_modification_time(
            &std::fs::metadata(&cursor_path).unwrap(),
        );
        assert_eq!(
            cursor_mtime, old_mtime,
            "unchanged resume-cursor should still skip writing"
        );
    }

    #[cfg(unix)]
    #[test]
    fn extract_bundled_skills_refuses_symlinks() {
        use std::os::unix::fs::symlink;

        // 1. Symlinked <grok_home>/bundled
        let tmp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        symlink(outside.path(), tmp.path().join("bundled")).unwrap();
        extract_bundled_skills(tmp.path());
        assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);

        // 2. Symlinked <grok_home>/bundled/skills
        let tmp2 = tempfile::tempdir().unwrap();
        let outside2 = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp2.path().join("bundled")).unwrap();
        symlink(outside2.path(), tmp2.path().join("bundled/skills")).unwrap();
        extract_bundled_skills(tmp2.path());
        assert_eq!(std::fs::read_dir(outside2.path()).unwrap().count(), 0);

        // 3. Symlinked <grok_home>/bundled/skills/resume-claude (siblings still extract)
        let tmp3 = tempfile::tempdir().unwrap();
        let outside3 = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp3.path().join("bundled/skills")).unwrap();
        symlink(
            outside3.path(),
            tmp3.path().join("bundled/skills/resume-claude"),
        )
        .unwrap();
        extract_bundled_skills(tmp3.path());
        assert_eq!(std::fs::read_dir(outside3.path()).unwrap().count(), 0);
        assert!(
            tmp3.path()
                .join("bundled/skills/resume-codex/SKILL.md")
                .is_file()
        );
        assert!(
            tmp3.path()
                .join("bundled/skills/resume-cursor/SKILL.md")
                .is_file()
        );

        // 4. Symlinked destination SKILL.md (victim and symlink stay untouched; siblings extract)
        let tmp4 = tempfile::tempdir().unwrap();
        let outside4 = tempfile::tempdir().unwrap();
        let victim = outside4.path().join("victim.md");
        std::fs::write(&victim, "sentinel").unwrap();
        let claude_dir = tmp4.path().join("bundled/skills/resume-claude");
        std::fs::create_dir_all(&claude_dir).unwrap();
        let link = claude_dir.join("SKILL.md");
        symlink(&victim, &link).unwrap();

        extract_bundled_skills(tmp4.path());

        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "sentinel");
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(
            tmp4.path()
                .join("bundled/skills/resume-codex/SKILL.md")
                .is_file()
        );
        assert!(
            tmp4.path()
                .join("bundled/skills/resume-cursor/SKILL.md")
                .is_file()
        );
        for entry in std::fs::read_dir(&claude_dir).unwrap().flatten() {
            assert!(
                !entry.file_name().to_string_lossy().ends_with(".tmp"),
                "no leftover temp files in {}",
                claude_dir.display()
            );
        }
    }

    fn compat_without_vendor_skills() -> xai_grok_agent::prompt::skills::CompatConfig {
        let mut compat = xai_grok_agent::prompt::skills::CompatConfig::default();
        compat.claude.skills = false;
        compat.cursor.skills = false;
        compat
    }

    fn isolated_skills_config(
        home: &std::path::Path,
        include_user_dir: bool,
    ) -> xai_grok_agent::prompt::skills::SkillsConfig {
        let canonical_home = dunce::canonicalize(home).unwrap_or_else(|_| home.to_path_buf());
        let mut ignore = Vec::new();
        for candidate in std::iter::once(xai_grok_tools::util::grok_home::grok_home())
            .chain(xai_dirs::home_dir().map(|h| h.join(".agents")))
        {
            let canonical_candidate =
                dunce::canonicalize(&candidate).unwrap_or_else(|_| candidate.clone());
            if !canonical_home.starts_with(&canonical_candidate) {
                ignore.push(candidate.to_string_lossy().into_owned());
            }
        }
        xai_grok_agent::prompt::skills::SkillsConfig {
            paths: if include_user_dir {
                vec![home.join("skills").to_string_lossy().into_owned()]
            } else {
                Vec::new()
            },
            bundled_skill_dirs: vec![home.join("bundled/skills").to_string_lossy().into_owned()],
            ignore,
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn user_skill_shadows_bundled_resume_skill_and_stays_untouched() {
        use xai_grok_agent::prompt::skills::{SkillScope, list_skills};

        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();

        let user_dir = home.join("skills/resume-claude");
        std::fs::create_dir_all(&user_dir).unwrap();
        let user_skill = "\
---
name: resume-claude
description: Custom user override for resuming Claude sessions.
disable-model-invocation: true
user-invocable: true
---

Custom user body for $ARGUMENTS
";
        let user_path = user_dir.join("SKILL.md");
        std::fs::write(&user_path, user_skill).unwrap();

        extract_bundled_skills(home);
        extract_bundled_skills(home);

        // User skill file is never overwritten or modified by bundled extraction.
        assert_eq!(std::fs::read_to_string(&user_path).unwrap(), user_skill);
        // Bundled copy is still extracted under bundled/skills/.
        assert!(home.join("bundled/skills/resume-claude/SKILL.md").is_file());

        // Verify the default `<grok_home>/bundled` discovery path finds all 3 bundled skills.
        let bundled_paths =
            xai_grok_tools::implementations::skills::discovery::find_skill_paths(
                &home.join("bundled"),
            );
        assert_eq!(bundled_paths.len(), 3);

        let config = isolated_skills_config(home, true);
        let skills = list_skills(None, &config, compat_without_vendor_skills(), false).await;

        let claude = skills
            .iter()
            .find(|s| s.name == "resume-claude")
            .expect("resume-claude discovered");
        assert_eq!(claude.scope, SkillScope::User);
        assert_eq!(
            dunce::canonicalize(&claude.path).unwrap(),
            dunce::canonicalize(&user_path).unwrap()
        );
        assert_eq!(
            claude.description,
            "Custom user override for resuming Claude sessions."
        );

        for name in ["resume-codex", "resume-cursor"] {
            let skill = skills
                .iter()
                .find(|s| s.name == name)
                .unwrap_or_else(|| panic!("{name} discovered"));
            assert_eq!(skill.scope, SkillScope::Bundled);
        }
    }

    #[tokio::test]
    async fn bundled_resume_skills_are_slash_invocable_and_excluded_from_model_listing() {
        use crate::session::slash_commands::{
            CommandAvailability, list_commands, parse_skill_references,
        };
        use xai_grok_agent::prompt::skills::{SkillInfo, SkillScope, list_skills};
        use xai_grok_tools::types::skill_discovery_tracker::SkillManager;

        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();

        extract_bundled_skills(home);

        let config = isolated_skills_config(home, false);
        let skills = list_skills(None, &config, compat_without_vendor_skills(), false).await;
        assert_eq!(skills.len(), 3);

        // All 3 appear in EffectiveSkillCatalog / list_commands and resolve as slash commands.
        let listed = list_commands(
            None,
            &config,
            None,
            CommandAvailability::default(),
            compat_without_vendor_skills(),
            false,
            None,
        )
        .await
        .expect("list_commands succeeds");
        for name in ["resume-claude", "resume-codex", "resume-cursor"] {
            assert!(
                listed.commands.iter().any(|cmd| cmd.name == name),
                "/{name} must be advertised in list_commands / EffectiveSkillCatalog"
            );
            let parsed = parse_skill_references(
                &format!("/{name} 12345678-1234-1234-1234-123456789abc follow up"),
                &skills,
                CommandAvailability::default(),
            )
            .unwrap_or_else(|| panic!("/{name} must resolve via parse_skill_references"));
            assert_eq!(parsed.len(), 1);
            assert_eq!(parsed[0].name, name);
            assert_eq!(
                parsed[0].args,
                "12345678-1234-1234-1234-123456789abc follow up"
            );
            assert_eq!(parsed[0].scope, SkillScope::Bundled);
        }

        // SkillManager::listing_snapshot excludes all 3 (both standard and XML formats),
        // keeping zero prompt-token cost on normal turns and preserving Portato Chat's skill count.
        let mut mgr = SkillManager::new();
        mgr.seed(None, None, skills.clone(), None, None, None);
        assert!(
            mgr.listing_snapshot().is_none(),
            "disable-model-invocation bundled skills must not appear in listing_snapshot"
        );
        mgr.set_xml_format(true);
        assert!(
            mgr.listing_snapshot().is_none(),
            "disable-model-invocation bundled skills must not appear in XML listing_snapshot"
        );

        // Simulate Portato Chat (1 model-invocable chat skill + 3 bundled resume skills):
        // listing_snapshot skill_count must stay 1.
        let mut with_chat_skill = skills;
        with_chat_skill.push(SkillInfo {
            name: "chat-web".to_string(),
            description: "Search the web for current information".to_string(),
            has_user_specified_description: true,
            path: home
                .join("plugins/chat-web/skills/chat-web/SKILL.md")
                .to_string_lossy()
                .into_owned(),
            scope: SkillScope::User,
            plugin_name: Some("chat-web".to_string()),
            user_invocable: true,
            disable_model_invocation: false,
            enabled: true,
            ..SkillInfo::default()
        });

        let mut chat_mgr = SkillManager::new();
        chat_mgr.seed(None, None, with_chat_skill.clone(), None, None, None);
        let snap = chat_mgr
            .listing_snapshot()
            .expect("chat-web skill should appear in listing_snapshot");
        assert_eq!(snap.skill_count, 1);
        for name in ["resume-claude", "resume-codex", "resume-cursor"] {
            assert!(
                !snap.text.contains(name),
                "listing_snapshot must not mention {name}"
            );
        }

        chat_mgr.set_xml_format(true);
        let xml_snap = chat_mgr
            .listing_snapshot()
            .expect("chat-web skill should appear in XML listing_snapshot");
        assert_eq!(xml_snap.skill_count, 1);
        for name in ["resume-claude", "resume-codex", "resume-cursor"] {
            assert!(
                !xml_snap.text.contains(name),
                "XML listing_snapshot must not mention {name}"
            );
        }
    }
}
