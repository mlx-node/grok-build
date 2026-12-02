//! Home-directory resolution generally: USERPROFILE-first `home_dir`, plus
//! the agent home (`$GROK_HOME` or `<home>/.mlx-agent`) and the project agent
//! folder (`<project>/.mlx-agent`). Shared by `xai-grok-config` and
//! `xai-fast-worktree`.
//!
//! Which function to call:
//! - [`grok_home`]: the usual choice, a cached, created path to build on.
//! - [`user_grok_home`]: `None` instead of a cwd fallback when no home resolves.
//! - [`default_grok_home`]: the `<home>/.mlx-agent` default, ignoring `$GROK_HOME`, so callers can detect an override.
//! - [`resolve_grok_home`]: a fresh, uncached resolve.
//! - [`resolve_grok_home_with_source`]: [`resolve_grok_home`] plus where the path came from.
//! - [`home_dir`]: the home directory itself, for sibling dot dirs (`~/.claude`, `~/.agents`, ...).
//! - [`project_agent_dir`]: the agent folder of a project, `None` where that folder would be the agent home.
//! - [`ensure_project_agent_dir`]: the same folder, created with a `.gitignore` of `*` when the agent makes it.
//!
//! The agent never reads or writes grok-build's `~/.grok` or a project's `.grok/`.
//!
//! TODO: collapse these getters by threading the path through config as an
//! explicit value.

#![deny(clippy::indexing_slicing)]

pub mod workspace_classifier;
pub use workspace_classifier::is_project_dir;

use std::ffi::OsStr;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Name of the agent's own folder, both the home (`~/.mlx-agent`) and a project's (`<project>/.mlx-agent`).
pub const AGENT_DIR_NAME: &str = ".mlx-agent";

/// What the agent writes as `.gitignore` in a project folder it creates, so the folder stays out of git.
const PROJECT_AGENT_GITIGNORE: &[u8] = b"*\n";

/// Where a resolved grok home came from, so "why did grok pick this
/// directory?" is answerable in diagnostics without re-reading the
/// environment at the asking site.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrokHomeSource {
    /// A non-empty `$GROK_HOME` override.
    EnvOverride,
    /// `<home>/.mlx-agent` derived from the home directory.
    HomeDefault,
}

/// The user's home directory via [`std::env::home_dir`]: `HOME` on Unix, `USERPROFILE` on Windows.
/// Not `dirs::home_dir()`: on Windows `dirs` ignores a redirected `USERPROFILE`.
/// Every home-anchored path must come from this one function.
#[allow(deprecated, clippy::disallowed_methods)] // the one sanctioned std::env::home_dir call
pub fn home_dir() -> Option<PathBuf> {
    std::env::home_dir()
}

/// `<home>/.mlx-agent`, canonicalized via `dunce` (not `std::fs::canonicalize`,
/// which yields Windows `\\?\` verbatim paths).
fn grok_home_in(home: &Path) -> PathBuf {
    dunce::canonicalize(home)
        .unwrap_or_else(|_| home.to_path_buf())
        .join(AGENT_DIR_NAME)
}

/// `$GROK_HOME` verbatim when non-empty, else `<home>/.mlx-agent`.
/// Used as-is (not canonicalized) so literal prefix checks and symlink guards still see original components.
fn resolve_grok_home_from(
    grok_home_env: Option<&OsStr>,
    os_home: Option<&Path>,
) -> Option<(PathBuf, GrokHomeSource)> {
    if let Some(env) = grok_home_env.filter(|env| !env.is_empty()) {
        return Some((PathBuf::from(env), GrokHomeSource::EnvOverride));
    }
    os_home.map(|home| (grok_home_in(home), GrokHomeSource::HomeDefault))
}

/// Resolve the grok home from the environment (fresh, no cache); `None` if neither resolves.
pub fn resolve_grok_home() -> Option<PathBuf> {
    resolve_grok_home_with_source().map(|(home, _)| home)
}

/// [`resolve_grok_home`] plus the [`GrokHomeSource`] the path came from.
pub fn resolve_grok_home_with_source() -> Option<(PathBuf, GrokHomeSource)> {
    resolve_grok_home_from(
        std::env::var_os("GROK_HOME").as_deref(),
        home_dir().as_deref(),
    )
}

/// The default `<home>/.mlx-agent`, used when `$GROK_HOME` is unset.
pub fn default_grok_home() -> PathBuf {
    grok_home_in(&home_dir().unwrap_or_else(|| PathBuf::from(".")))
}

/// The grok home, created if missing and cached for the process; falls back to
/// [`default_grok_home`] when neither `$GROK_HOME` nor a home resolves.
pub fn grok_home() -> PathBuf {
    static GROK_HOME: OnceLock<PathBuf> = OnceLock::new();
    GROK_HOME
        .get_or_init(|| {
            let home = resolve_grok_home().unwrap_or_else(default_grok_home);
            if let Err(err) = std::fs::create_dir_all(&home) {
                tracing::warn!(path = %home.display(), %err, "failed to create grok home");
            }
            home
        })
        .clone()
}

/// Like [`grok_home`], but `None` when no home resolves (no cwd fallback).
pub fn user_grok_home() -> Option<PathBuf> {
    resolve_grok_home().is_some().then(grok_home)
}

/// The agent home as text for the user and the model: `~/.mlx-agent` for the default home, else the absolute path.
pub fn display_grok_home() -> String {
    display_grok_home_in(resolve_grok_home().as_deref(), home_dir().as_deref())
}

fn display_grok_home_in(agent_home: Option<&Path>, home: Option<&Path>) -> String {
    let is_default =
        |agent_home: &Path| home.is_some_and(|home| same_path(agent_home, &grok_home_in(home)));
    match agent_home {
        Some(agent_home) if !is_default(agent_home) => agent_home.display().to_string(),
        _ => format!("~/{AGENT_DIR_NAME}"),
    }
}

/// True for the agent folder's name, `.mlx-agent`.
pub fn is_agent_dir_name(name: &OsStr) -> bool {
    name == AGENT_DIR_NAME
}

/// `<dir>/.mlx-agent` in `dir`'s own spelling, or `None` when `dir` is the home folder or that folder is the agent home.
/// Every project path the agent reads or writes is built from this.
pub fn project_agent_dir(dir: &Path) -> Option<PathBuf> {
    project_agent_dir_in(dir, home_dir().as_deref(), resolve_grok_home().as_deref())
}

/// [`project_agent_dir`] against an injected home folder and agent home.
pub fn project_agent_dir_in(
    dir: &Path,
    home: Option<&Path>,
    agent_home: Option<&Path>,
) -> Option<PathBuf> {
    if home.is_some_and(|home| same_path(dir, home)) {
        return None;
    }
    let folder = dir.join(AGENT_DIR_NAME);
    if agent_home.is_some_and(|agent_home| same_path(&folder, agent_home)) {
        return None;
    }
    Some(folder)
}

/// [`project_agent_dir`], creating the folder when it is missing.
/// Only a folder this call creates gets the `.gitignore` of `*`; an existing one, or a symlink, is left as it is.
///
/// # Errors
/// Creating the folder (its parent must exist) or writing the `.gitignore` fails.
pub fn ensure_project_agent_dir(dir: &Path) -> std::io::Result<Option<PathBuf>> {
    ensure_project_agent_dir_in(dir, home_dir().as_deref(), resolve_grok_home().as_deref())
}

/// [`ensure_project_agent_dir`] against an injected home folder and agent home.
///
/// # Errors
/// As [`ensure_project_agent_dir`].
pub fn ensure_project_agent_dir_in(
    dir: &Path,
    home: Option<&Path>,
    agent_home: Option<&Path>,
) -> std::io::Result<Option<PathBuf>> {
    let Some(folder) = project_agent_dir_in(dir, home, agent_home) else {
        return Ok(None);
    };
    match std::fs::symlink_metadata(&folder) {
        Ok(_) => return Ok(Some(folder)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    // Built in a private sibling and renamed in, so the folder is never visible without its `.gitignore`.
    static NEXT_TEMP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let temp = dir.join(format!(
        "{AGENT_DIR_NAME}.tmp-{}-{}",
        std::process::id(),
        NEXT_TEMP.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::create_dir(&temp)?;
    let published =
        write_project_agent_gitignore(&temp).and_then(|()| rename_no_replace(&temp, &folder));
    match published {
        Ok(()) => Ok(Some(folder)),
        Err(error) => {
            let _ = std::fs::remove_dir_all(&temp);
            if std::fs::symlink_metadata(&folder).is_ok() {
                Ok(Some(folder))
            } else {
                Err(error)
            }
        }
    }
}

/// Give a project agent folder that something else just created (the model's `mkdir`) the same `.gitignore`.
/// The caller knows the folder was absent before; here it must now be a real directory, not a symlink.
///
/// # Errors
/// Reading the folder's metadata or writing the `.gitignore` fails.
pub fn adopt_created_project_agent_dir(folder: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(folder) {
        Ok(meta) if meta.is_dir() => write_project_agent_gitignore(folder),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// `create_new`, so a `.gitignore` already there (or a symlink in its place) is never overwritten.
fn write_project_agent_gitignore(folder: &Path) -> std::io::Result<()> {
    let opened = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(folder.join(".gitignore"));
    match opened {
        Ok(mut file) => file.write_all(PROJECT_AGENT_GITIGNORE),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error),
    }
}

/// Rename `from` to `to` unless `to` exists (`AlreadyExists`).
/// A plain rename would replace an empty folder created in the meantime and lose its mode and inode.
/// Falls back to a plain rename where the platform or file system has no exclusive rename.
#[cfg(target_os = "macos")]
fn rename_no_replace(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let from_c = std::ffi::CString::new(from.as_os_str().as_bytes())?;
    let to_c = std::ffi::CString::new(to.as_os_str().as_bytes())?;
    // SAFETY: both pointers are NUL-terminated strings that live across the call.
    if unsafe { libc::renamex_np(from_c.as_ptr(), to_c.as_ptr(), libc::RENAME_EXCL) } == 0 {
        return Ok(());
    }
    let error = std::io::Error::last_os_error();
    match error.raw_os_error() {
        Some(libc::EINVAL | libc::ENOTSUP | libc::ENOSYS) => std::fs::rename(from, to),
        _ => Err(error),
    }
}

/// As the macOS variant, through `renameat2(RENAME_NOREPLACE)`.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn rename_no_replace(from: &Path, to: &Path) -> std::io::Result<()> {
    use nix::errno::Errno;
    use nix::fcntl::{AT_FDCWD, RenameFlags, renameat2};
    match renameat2(AT_FDCWD, from, AT_FDCWD, to, RenameFlags::RENAME_NOREPLACE) {
        Ok(()) => Ok(()),
        Err(Errno::EINVAL | Errno::ENOTSUP | Errno::ENOSYS) => std::fs::rename(from, to),
        Err(errno) => Err(errno.into()),
    }
}

#[cfg(not(any(target_os = "macos", all(target_os = "linux", target_env = "gnu"))))]
fn rename_no_replace(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::rename(from, to)
}

/// Same file or folder, through symlinks. A missing leaf is compared through its canonical parent.
fn same_path(a: &Path, b: &Path) -> bool {
    a == b || canonical_leaf(a) == canonical_leaf(b)
}

fn canonical_leaf(path: &Path) -> PathBuf {
    if let Ok(canonical) = dunce::canonicalize(path) {
        return canonical;
    }
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => dunce::canonicalize(parent)
            .map(|parent| parent.join(name))
            .unwrap_or_else(|_| path.to_path_buf()),
        _ => path.to_path_buf(),
    }
}

/// Rewrite agent home paths in the shipped docs: `~/.grok` and `~/.mlx-agent` become `display_home`,
/// and a `.grok` folder name followed by `/`, `` ` ``, `\`, `,`, a space, a line end or the end becomes
/// `.mlx-agent`. Names such as `.grok-plugin` and dotted names such as `ai.x.grok` are kept.
///
/// Inside shell fenced code blocks (`sh`, `bash`, `zsh`, `shell`), when `display_home` contains
/// whitespace or shell metacharacters, unquoted rewritten path tokens are POSIX single-quoted so
/// copy-pasted commands keep working.
pub fn rewrite_doc_paths(text: &str, display_home: &str) -> String {
    let quote_needed = needs_shell_quoting(display_home);
    let mut out = String::with_capacity(text.len());
    let mut active_fence: Option<(char, usize, bool)> = None;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim();
        let in_shell_fence = match active_fence {
            Some((ch, count, is_shell)) => {
                if is_fence_close(trimmed, ch, count) {
                    active_fence = None;
                    false
                } else {
                    is_shell
                }
            }
            None => {
                if let Some((ch, count, info)) = parse_fence_open(trimmed) {
                    active_fence = Some((ch, count, is_shell_fence_lang(info)));
                }
                false
            }
        };
        out.push_str(&rewrite_doc_line(
            line,
            display_home,
            quote_needed && in_shell_fence,
        ));
    }
    out
}

fn needs_shell_quoting(path: &str) -> bool {
    if path == format!("~/{AGENT_DIR_NAME}") {
        return false;
    }
    path.is_empty()
        || path.chars().any(|c| {
            c.is_whitespace()
                || matches!(
                    c,
                    '\'' | '"'
                        | '\\'
                        | '$'
                        | '`'
                        | '*'
                        | '?'
                        | '['
                        | ']'
                        | '('
                        | ')'
                        | '{'
                        | '}'
                        | ';'
                        | '&'
                        | '|'
                        | '<'
                        | '>'
                        | '#'
                        | '~'
                        | '!'
                )
        })
}

fn posix_single_quote(s: &str) -> String {
    let mut quoted = String::with_capacity(s.len() + 2);
    quoted.push('\'');
    for ch in s.chars() {
        if ch == '\'' {
            quoted.push_str("'\\''");
        } else {
            quoted.push(ch);
        }
    }
    quoted.push('\'');
    quoted
}

fn parse_fence_open(trimmed: &str) -> Option<(char, usize, &str)> {
    let fence_char = trimmed.chars().next()?;
    if fence_char != '`' && fence_char != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|&c| c == fence_char).count();
    if count < 3 {
        return None;
    }
    let info = trimmed.trim_start_matches(fence_char).trim();
    if fence_char == '`' && info.contains('`') {
        return None;
    }
    Some((fence_char, count, info))
}

fn is_fence_close(trimmed: &str, fence_char: char, min_count: usize) -> bool {
    let count = trimmed.chars().take_while(|&c| c == fence_char).count();
    count >= min_count && trimmed.trim_start_matches(fence_char).trim().is_empty()
}

fn is_shell_fence_lang(info: &str) -> bool {
    let lang = info.split_whitespace().next().unwrap_or("");
    matches!(lang, "sh" | "bash" | "zsh" | "shell")
}

fn is_shell_token_delim(c: char) -> bool {
    c.is_whitespace() || matches!(c, ';' | '|' | '&' | '(' | ')' | '<' | '>' | '\'' | '"' | '`')
}

fn rewrite_doc_line(line: &str, display_home: &str, quote_shell_paths: bool) -> String {
    const LEGACY_HOME: &str = "~/.grok";
    const AGENT_HOME: &str = "~/.mlx-agent";
    const NAME: &str = ".grok";
    let ends_name = |rest: &str| {
        rest.chars()
            .next()
            .is_none_or(|c| matches!(c, '/' | '`' | '\\' | ',' | ' ' | '\n' | '\r'))
    };
    let is_shell_comment = quote_shell_paths && line.trim_start().starts_with('#');
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    let mut in_single_quote = false;
    let mut in_double_quote = false;
    let mut escaped = false;
    while let Some(c) = rest.chars().next() {
        let unquoted_shell = quote_shell_paths
            && !is_shell_comment
            && !in_single_quote
            && !in_double_quote
            && !escaped;
        if let Some(after) = rest
            .strip_prefix(LEGACY_HOME)
            .or_else(|| rest.strip_prefix(AGENT_HOME))
            && ends_name(after)
        {
            if unquoted_shell {
                let split_at = after.find(is_shell_token_delim).unwrap_or(after.len());
                if let Some((token_tail, remaining)) = after.split_at_checked(split_at) {
                    let mut full_path =
                        String::with_capacity(display_home.len() + token_tail.len());
                    full_path.push_str(display_home);
                    full_path.push_str(token_tail);
                    out.push_str(&posix_single_quote(&full_path));
                    rest = remaining;
                    continue;
                }
            }
            out.push_str(display_home);
            rest = after;
        } else if let Some(after) = rest.strip_prefix(NAME)
            && !out.chars().next_back().is_some_and(char::is_alphanumeric)
            && ends_name(after)
        {
            out.push_str(AGENT_DIR_NAME);
            rest = after;
        } else {
            if quote_shell_paths && !is_shell_comment {
                if escaped {
                    escaped = false;
                } else if c == '\\' && !in_single_quote {
                    escaped = true;
                } else if c == '\'' && !in_double_quote {
                    in_single_quote = !in_single_quote;
                } else if c == '"' && !in_single_quote {
                    in_double_quote = !in_double_quote;
                }
            }
            out.push(c);
            let mut chars = rest.chars();
            chars.next();
            rest = chars.as_str();
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use std::ffi::OsString;

    #[test]
    fn env_wins_over_os_home() {
        let resolved =
            resolve_grok_home_from(Some(OsStr::new("/custom/home")), Some(Path::new("/home/u")));
        assert_eq!(
            resolved,
            Some((PathBuf::from("/custom/home"), GrokHomeSource::EnvOverride))
        );
    }

    #[test]
    fn env_used_verbatim_even_when_it_exists() {
        // A real, existing dir whose canonical form differs (macOS symlinks
        // `/var` -> `/private/var`): the env value must come back unchanged.
        let tmp = tempfile::tempdir().unwrap();
        let resolved = resolve_grok_home_from(Some(tmp.path().as_os_str()), None);
        assert_eq!(
            resolved,
            Some((tmp.path().to_path_buf(), GrokHomeSource::EnvOverride))
        );
    }

    #[test]
    fn empty_env_falls_through_to_os_home() {
        let tmp = tempfile::tempdir().unwrap();
        let resolved = resolve_grok_home_from(Some(&OsString::new()), Some(tmp.path()));
        assert_eq!(
            resolved,
            Some((
                dunce::canonicalize(tmp.path()).unwrap().join(".mlx-agent"),
                GrokHomeSource::HomeDefault
            ))
        );
    }

    #[test]
    fn default_grok_home_has_no_verbatim_prefix() {
        // The reason we canonicalize via dunce: std::fs::canonicalize yields
        // `\\?\` verbatim paths on Windows that break git and byte-exact
        // comparisons. No-op assertion on Unix.
        let home = default_grok_home();
        assert!(!home.to_string_lossy().starts_with(r"\\?\"));
        assert!(home.ends_with(".mlx-agent"));
    }

    fn canonical_tempdir() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let path = dunce::canonicalize(tmp.path()).unwrap();
        (tmp, path)
    }

    #[test]
    fn project_agent_dir_skips_home_and_agent_home() {
        let (_tmp, root) = canonical_tempdir();
        let home = root.join("home");
        let agent_home = home.join(AGENT_DIR_NAME);
        std::fs::create_dir_all(&agent_home).unwrap();
        let sub = home.join("sub");
        std::fs::create_dir_all(&sub).unwrap();

        assert_eq!(
            project_agent_dir_in(&home, Some(&home), Some(&agent_home)),
            None
        );
        assert_eq!(
            project_agent_dir_in(&sub, Some(&home), Some(&agent_home)),
            Some(sub.join(AGENT_DIR_NAME))
        );

        let custom_project = root.join("proj");
        std::fs::create_dir_all(&custom_project).unwrap();
        let custom_home = custom_project.join(AGENT_DIR_NAME);
        assert_eq!(
            project_agent_dir_in(&custom_project, Some(&home), Some(&custom_home)),
            None,
            "a custom agent home at <proj>/.mlx-agent is not a project folder, even before it exists"
        );
        assert_eq!(
            project_agent_dir_in(&home, Some(&home), Some(&custom_home)),
            None,
            "the home folder has no project folder whatever the agent home is"
        );
    }

    #[cfg(unix)]
    #[test]
    fn project_agent_dir_compares_through_symlinks() {
        let (_tmp, root) = canonical_tempdir();
        let home = root.join("home");
        let agent_home = root.join("agent-home");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&agent_home).unwrap();

        let home_link = root.join("home-link");
        std::os::unix::fs::symlink(&home, &home_link).unwrap();
        assert_eq!(
            project_agent_dir_in(&home_link, Some(&home), Some(&agent_home)),
            None
        );

        let proj = root.join("proj");
        std::fs::create_dir_all(&proj).unwrap();
        std::os::unix::fs::symlink(&agent_home, proj.join(AGENT_DIR_NAME)).unwrap();
        assert_eq!(
            project_agent_dir_in(&proj, Some(&home), Some(&agent_home)),
            None
        );
    }

    #[test]
    fn ensure_writes_gitignore_only_for_a_folder_it_creates() {
        let (_tmp, root) = canonical_tempdir();
        let home = root.join("home");
        let agent_home = home.join(AGENT_DIR_NAME);
        std::fs::create_dir_all(&agent_home).unwrap();

        let fresh = root.join("fresh");
        std::fs::create_dir_all(&fresh).unwrap();
        let folder = ensure_project_agent_dir_in(&fresh, Some(&home), Some(&agent_home))
            .unwrap()
            .unwrap();
        assert_eq!(folder, fresh.join(AGENT_DIR_NAME));
        assert_eq!(std::fs::read(folder.join(".gitignore")).unwrap(), b"*\n");

        std::fs::write(folder.join(".gitignore"), "edited\n").unwrap();
        ensure_project_agent_dir_in(&fresh, Some(&home), Some(&agent_home)).unwrap();
        assert_eq!(
            std::fs::read_to_string(folder.join(".gitignore")).unwrap(),
            "edited\n"
        );

        let existing = root.join("existing");
        std::fs::create_dir_all(existing.join(AGENT_DIR_NAME)).unwrap();
        ensure_project_agent_dir_in(&existing, Some(&home), Some(&agent_home)).unwrap();
        assert!(!existing.join(AGENT_DIR_NAME).join(".gitignore").exists());

        assert_eq!(
            ensure_project_agent_dir_in(&home, Some(&home), Some(&agent_home)).unwrap(),
            None
        );
        assert_eq!(std::fs::read_dir(&agent_home).unwrap().count(), 0);
        let other_home = root.join("other-home");
        std::fs::create_dir_all(&other_home).unwrap();
        assert_eq!(
            ensure_project_agent_dir_in(&other_home, Some(&other_home), Some(&agent_home)).unwrap(),
            None
        );
        assert!(!other_home.join(AGENT_DIR_NAME).exists());
    }

    #[cfg(unix)]
    #[test]
    fn ensure_and_adopt_write_nothing_through_a_symlink() {
        let (_tmp, root) = canonical_tempdir();
        let home = root.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let target = root.join("target");
        std::fs::create_dir_all(&target).unwrap();
        let proj = root.join("proj");
        std::fs::create_dir_all(&proj).unwrap();
        let link = proj.join(AGENT_DIR_NAME);
        std::os::unix::fs::symlink(&target, &link).unwrap();

        ensure_project_agent_dir_in(&proj, Some(&home), None).unwrap();
        adopt_created_project_agent_dir(&link).unwrap();
        assert!(!target.join(".gitignore").exists());
    }

    #[cfg(unix)]
    #[test]
    fn rename_no_replace_keeps_an_empty_folder_made_in_the_gap() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let (_tmp, root) = canonical_tempdir();
        let folder = root.join(AGENT_DIR_NAME);
        std::fs::create_dir(&folder).unwrap();
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700)).unwrap();
        let inode = std::fs::symlink_metadata(&folder).unwrap().ino();
        let temp = root.join("temp");
        std::fs::create_dir(&temp).unwrap();
        write_project_agent_gitignore(&temp).unwrap();

        let error = rename_no_replace(&temp, &folder).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        let kept = std::fs::symlink_metadata(&folder).unwrap();
        assert_eq!((kept.mode() & 0o777, kept.ino()), (0o700, inode));
        assert!(!folder.join(".gitignore").exists());
        assert_eq!(std::fs::read(temp.join(".gitignore")).unwrap(), b"*\n");
    }

    #[test]
    fn concurrent_ensure_never_shows_the_folder_without_its_gitignore() {
        let (_tmp, root) = canonical_tempdir();
        let home = root.join("home");
        std::fs::create_dir_all(&home).unwrap();
        for round in 0..100 {
            let proj = root.join(format!("proj-{round}"));
            std::fs::create_dir_all(&proj).unwrap();
            let start = std::sync::Barrier::new(8);
            std::thread::scope(|scope| {
                for _ in 0..8 {
                    scope.spawn(|| {
                        start.wait();
                        let folder = ensure_project_agent_dir_in(&proj, Some(&home), None)
                            .unwrap()
                            .unwrap();
                        assert_eq!(std::fs::read(folder.join(".gitignore")).unwrap(), b"*\n");
                    });
                }
            });
            let names: Vec<_> = std::fs::read_dir(&proj)
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect();
            assert_eq!(names, vec![std::ffi::OsString::from(AGENT_DIR_NAME)]);
        }
    }

    #[cfg(unix)]
    #[test]
    fn ensure_in_a_read_only_parent_fails_and_leaves_nothing() {
        use std::os::unix::fs::PermissionsExt;
        let (_tmp, root) = canonical_tempdir();
        let proj = root.join("locked");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::set_permissions(&proj, std::fs::Permissions::from_mode(0o555)).unwrap();
        let result = ensure_project_agent_dir_in(&proj, Some(&root.join("home")), None);
        std::fs::set_permissions(&proj, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(result.is_err());
        assert_eq!(std::fs::read_dir(&proj).unwrap().count(), 0);
    }

    #[test]
    fn adopt_writes_gitignore_once_and_keeps_an_existing_one() {
        let (_tmp, root) = canonical_tempdir();
        let made = root.join("made").join(AGENT_DIR_NAME);
        std::fs::create_dir_all(&made).unwrap();
        adopt_created_project_agent_dir(&made).unwrap();
        assert_eq!(std::fs::read(made.join(".gitignore")).unwrap(), b"*\n");

        let own = root.join("own").join(AGENT_DIR_NAME);
        std::fs::create_dir_all(&own).unwrap();
        std::fs::write(own.join(".gitignore"), "mine\n").unwrap();
        adopt_created_project_agent_dir(&own).unwrap();
        assert_eq!(
            std::fs::read_to_string(own.join(".gitignore")).unwrap(),
            "mine\n"
        );

        adopt_created_project_agent_dir(&root.join("missing").join(AGENT_DIR_NAME)).unwrap();
        assert!(!root.join("missing").exists());
    }

    #[test]
    fn agent_dir_name_is_mlx_agent_only() {
        assert!(is_agent_dir_name(OsStr::new(".mlx-agent")));
        assert!(!is_agent_dir_name(OsStr::new(".grok")));
    }

    #[test]
    fn display_home_abbreviates_only_the_default() {
        let (_tmp, home) = canonical_tempdir();
        assert_eq!(
            display_grok_home_in(Some(&home.join(".mlx-agent")), Some(&home)),
            "~/.mlx-agent"
        );
        assert_eq!(display_grok_home_in(None, Some(&home)), "~/.mlx-agent");
        let custom = home.join("elsewhere");
        assert_eq!(
            display_grok_home_in(Some(&custom), Some(&home)),
            custom.display().to_string()
        );
    }

    #[test]
    fn rewrite_doc_paths_renames_grok_build_paths_only() {
        let text = "See ~/.grok/config.toml, `~/.grok`, ~/.mlx-agent/config.toml and ~/.grok, then <repo>/.grok/skills, `.grok`, \
                    .grok\\hooks and .grok lists. Keep .grok-plugin/plugin.json, `ai.x.grok`, grok_ws_url and \
                    $GROK_HOME.\nDisk usage for ~/.grok\n%USERPROFILE%\\.grok";
        assert_eq!(
            rewrite_doc_paths(text, "/h/.mlx-agent"),
            "See /h/.mlx-agent/config.toml, `/h/.mlx-agent`, /h/.mlx-agent/config.toml and /h/.mlx-agent, then <repo>/.mlx-agent/skills, \
             `.mlx-agent`, .mlx-agent\\hooks and .mlx-agent lists. Keep .grok-plugin/plugin.json, `ai.x.grok`, \
             grok_ws_url and $GROK_HOME.\nDisk usage for /h/.mlx-agent\n%USERPROFILE%\\.mlx-agent"
        );
    }

    #[test]
    fn rewrite_doc_paths_shell_quotes_paths_with_spaces_only_when_needed() {
        let doc = "\
See `~/.mlx-agent/debug/latest.txt`.

```bash
# Comment about ~/.mlx-agent/debug/
tail -f ~/.mlx-agent/debug/latest.txt
mkdir -p ~/.grok/hooks
echo \"~/.mlx-agent/config.toml\"
tail -f \"${GROK_HOME:-$HOME/.mlx-agent}/debug/latest.txt\"
```
";
        // Default home stays unquoted so the shell expands `~`.
        assert_eq!(
            rewrite_doc_paths(doc, "~/.mlx-agent"),
            "\
See `~/.mlx-agent/debug/latest.txt`.

```bash
# Comment about ~/.mlx-agent/debug/
tail -f ~/.mlx-agent/debug/latest.txt
mkdir -p ~/.mlx-agent/hooks
echo \"~/.mlx-agent/config.toml\"
tail -f \"${GROK_HOME:-$HOME/.mlx-agent}/debug/latest.txt\"
```
"
        );

        // Custom `$GROK_HOME` with spaces gets POSIX single-quoted on unquoted shell commands.
        assert_eq!(
            rewrite_doc_paths(doc, "/Users/me/Agent Data"),
            "\
See `/Users/me/Agent Data/debug/latest.txt`.

```bash
# Comment about /Users/me/Agent Data/debug/
tail -f '/Users/me/Agent Data/debug/latest.txt'
mkdir -p '/Users/me/Agent Data/hooks'
echo \"/Users/me/Agent Data/config.toml\"
tail -f \"${GROK_HOME:-$HOME/.mlx-agent}/debug/latest.txt\"
```
"
        );

        // Single quotes inside `$GROK_HOME` are escaped for POSIX shells.
        assert_eq!(
            rewrite_doc_paths("```sh\nmkdir -p ~/.mlx-agent/hooks\n```\n", "/tmp/O'Neil's Dir"),
            "```sh\nmkdir -p '/tmp/O'\\''Neil'\\''s Dir/hooks'\n```\n"
        );
    }

    #[test]
    fn rewrite_doc_paths_handles_doc_shell_commands_for_default_and_spaced_homes() {
        let doc = "\
```bash
chmod +x ~/.mlx-agent/hooks/check.sh
tail -f ~/.mlx-agent/debug/latest.txt
tail -f ~/.mlx-agent/logs/mcp/filesystem.stderr.log
mkdir -p ~/.mlx-agent/debug && chmod 700 ~/.mlx-agent/debug
GROK_LOG_FILE=~/.mlx-agent/debug/mlx-agent.log RUST_LOG=debug mlx-agent
RUST_LOG=debug mlx-agent -p \"...\" 2> ~/.mlx-agent/debug/headless.log
cat ~/.mlx-agent/mcp.json
```
";
        // Default home stays unquoted so the shell expands `~`.
        assert_eq!(rewrite_doc_paths(doc, "~/.mlx-agent"), doc);

        // Spaced custom home (e.g. MLX_AGENT_HOME="/Users/me/Agent Data" -> child GROK_HOME)
        // rewrites every path and POSIX single-quotes the shell arguments.
        assert_eq!(
            rewrite_doc_paths(doc, "/Users/me/Agent Data"),
            "\
```bash
chmod +x '/Users/me/Agent Data/hooks/check.sh'
tail -f '/Users/me/Agent Data/debug/latest.txt'
tail -f '/Users/me/Agent Data/logs/mcp/filesystem.stderr.log'
mkdir -p '/Users/me/Agent Data/debug' && chmod 700 '/Users/me/Agent Data/debug'
GROK_LOG_FILE='/Users/me/Agent Data/debug/mlx-agent.log' RUST_LOG=debug mlx-agent
RUST_LOG=debug mlx-agent -p \"...\" 2> '/Users/me/Agent Data/debug/headless.log'
cat '/Users/me/Agent Data/mcp.json'
```
"
        );
    }

    #[test]
    fn none_when_nothing_resolves() {
        assert_eq!(
            resolve_grok_home_from(/* grok_home_env */ None, /* os_home */ None),
            None
        );
    }
}
