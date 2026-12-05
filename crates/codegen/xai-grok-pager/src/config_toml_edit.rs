//! Edit the user `config.toml` as a [`toml_edit::DocumentMut`], under the config lock.
//! A non-blank file that does not parse is left untouched.

use std::path::Path;

use xai_grok_config::config_write::{ConfigLeaf, edit_config_file};

/// Parse `content` for an edit. `None` when it is non-blank and not TOML: such a file is never
/// overwritten, because every section this edit does not touch would be lost.
#[must_use]
fn parse_for_edit(path: &Path, content: &str) -> Option<toml_edit::DocumentMut> {
    if content.trim().is_empty() {
        return Some(toml_edit::DocumentMut::new());
    }
    match xai_grok_config::toml_de::parse_document(content) {
        Ok(doc) => Some(doc),
        Err(e) => {
            tracing::warn!(
                path = %path.display(),
                error = %e,
                "config.toml is not valid TOML; refusing to overwrite"
            );
            None
        }
    }
}

/// Lock the agent home, read `path`, apply `edit`, and write the document back. Returns `Ok(false)`
/// and writes nothing when the file is non-blank and does not parse.
pub(crate) fn edit_user_config_document(
    path: &Path,
    edit: impl FnOnce(&mut toml_edit::DocumentMut) -> Result<(), String>,
) -> Result<bool, String> {
    let agent_home = path
        .parent()
        .ok_or_else(|| format!("{} has no parent folder", path.display()))?;
    edit_config_file(agent_home, path, ConfigLeaf::user(), |content| {
        let Some(mut doc) = parse_for_edit(path, content) else {
            return Ok(None);
        };
        edit(&mut doc).map_err(EditError::Edit)?;
        Ok(Some(doc.to_string()))
    })
    .map_err(|e| match e {
        EditError::Io(e) => format!("Failed to write {}: {e}", path.display()),
        EditError::Edit(e) => e,
    })
}

enum EditError {
    Io(std::io::Error),
    Edit(String),
}

impl From<std::io::Error> for EditError {
    fn from(e: std::io::Error) -> Self {
        EditError::Io(e)
    }
}

/// Set `[hints].<key>` to `value` in `~/.grok/config.toml`, preserving every other key and table. No-ops when the
/// existing file is non-blank but unparseable, so a malformed config is never clobbered.
pub(crate) fn set_hint(key: &str, value: impl Into<toml_edit::Value>) -> Result<(), String> {
    let path =
        xai_grok_tools::util::grok_home::grok_home().join(xai_grok_config::USER_CONFIG_FILENAME);
    set_hint_at(&path, key, value)
}

/// Core of [`set_hint`]; takes the path so tests can point it at a temp dir.
fn set_hint_at(path: &Path, key: &str, value: impl Into<toml_edit::Value>) -> Result<(), String> {
    let value = value.into();
    edit_user_config_document(path, |doc| {
        if let Some(table) = doc
            .entry("hints")
            .or_insert(toml_edit::table())
            .as_table_mut()
        {
            table.insert(key, toml_edit::value(value));
        }
        Ok(())
    })
    .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    fn read_doc(path: &Path) -> Option<toml_edit::DocumentMut> {
        parse_for_edit(path, &fs::read_to_string(path).unwrap_or_default())
    }

    #[test]
    fn an_edit_preserves_sibling_tables() {
        let dir = tempdir().unwrap();
        let path = dir.path().join(xai_grok_config::USER_CONFIG_FILENAME);
        fs::write(
            &path,
            "[ui]\ncompact_mode = false\n\n[mcpServers]\nx = \"y\"\n",
        )
        .unwrap();

        edit_user_config_document(&path, |doc| {
            if let Some(ui) = doc.get_mut("ui").and_then(|i| i.as_table_mut()) {
                ui.insert("show_timestamps", toml_edit::value(false));
            }
            Ok(())
        })
        .unwrap();

        let body = fs::read_to_string(&path).unwrap();
        assert!(
            body.contains("show_timestamps") && body.contains("mcpServers"),
            "expected merged TOML, got:\n{body}"
        );
    }

    #[test]
    fn nonempty_unparseable_is_not_editable_and_leaves_file() {
        let dir = tempdir().unwrap();
        let path = dir.path().join(xai_grok_config::USER_CONFIG_FILENAME);
        let bad = "this is [not valid toml\n";
        fs::write(&path, bad).unwrap();

        assert!(read_doc(&path).is_none());
        let wrote = edit_user_config_document(&path, |_| Ok(())).unwrap();
        assert!(!wrote);
        assert_eq!(fs::read_to_string(&path).unwrap(), bad);
    }

    /// toml_edit's own message prints the line the error is on, which may hold a secret.
    #[test]
    fn an_unparseable_file_is_logged_by_line_and_column_only() {
        #[derive(Clone, Default)]
        struct Logs(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
        impl std::io::Write for Logs {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        const SENTINEL: &str = "sk-edit-sentinel-c41a";
        let logs = Logs::default();
        let writer = logs.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || writer.clone())
            .with_ansi(false)
            .finish();
        let path = Path::new("config.toml");
        let parsed = tracing::subscriber::with_default(subscriber, || {
            parse_for_edit(path, &format!("[ui]\napi_key = \"{SENTINEL}\n"))
        });
        assert!(parsed.is_none());
        let logged = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
        assert!(logged.contains("line 2, column"), "{logged}");
        assert!(!logged.contains(SENTINEL), "{logged}");
    }

    #[test]
    fn missing_file_is_editable_empty_doc() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("absent.toml");
        let doc = read_doc(&path).expect("editable");
        assert!(!doc.contains_key("ui"));
    }

    #[test]
    fn blank_file_is_editable_empty_doc() {
        let dir = tempdir().unwrap();
        let path = dir.path().join(xai_grok_config::USER_CONFIG_FILENAME);
        for blank in ["", "   \n", "\n\t  \n"] {
            fs::write(&path, blank).unwrap();
            let doc = read_doc(&path)
                .unwrap_or_else(|| panic!("blank {blank:?} must be an empty document"));
            assert!(
                !doc.contains_key("ui"),
                "blank {blank:?} must not be treated as unparseable"
            );
        }
    }

    #[test]
    fn set_hint_at_round_trips_and_preserves_siblings() {
        let dir = tempdir().unwrap();
        let path = dir.path().join(xai_grok_config::USER_CONFIG_FILENAME);
        fs::write(&path, "[ui]\ncompact_mode = false\n").unwrap();

        set_hint_at(&path, "memory_modal_fullscreen", true).unwrap();

        let doc = read_doc(&path).expect("reparse");
        assert_eq!(
            doc.get("hints")
                .and_then(|h| h.get("memory_modal_fullscreen"))
                .and_then(|v| v.as_bool()),
            Some(true),
        );
        assert!(
            fs::read_to_string(&path).unwrap().contains("compact_mode"),
            "sibling [ui] should be preserved"
        );
    }

    #[test]
    fn set_hint_at_creates_missing_file() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("nested/config.toml");
        set_hint_at(&path, "memory_modal_fullscreen", true).unwrap();
        assert!(
            path.exists(),
            "missing file and parent dir should be created"
        );
    }

    #[test]
    fn set_hint_at_leaves_unparseable_file_untouched() {
        let dir = tempdir().unwrap();
        let path = dir.path().join(xai_grok_config::USER_CONFIG_FILENAME);
        let bad = "this is [not valid toml\n";
        fs::write(&path, bad).unwrap();

        // No-op (no write, no clobber) when the existing file cannot be parsed.
        set_hint_at(&path, "memory_modal_fullscreen", true).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), bad);
    }

    #[cfg(unix)]
    #[test]
    fn set_hint_at_writes_an_owner_only_file() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempdir().unwrap();
        let path = dir.path().join(xai_grok_config::USER_CONFIG_FILENAME);
        fs::write(&path, "[ui]\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        set_hint_at(&path, "memory_modal_fullscreen", true).unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn concurrent_hint_writers_keep_every_key() {
        let dir = tempdir().unwrap();
        let path = dir.path().join(xai_grok_config::USER_CONFIG_FILENAME);
        std::thread::scope(|scope| {
            for i in 0..8 {
                let path = path.as_path();
                scope.spawn(move || set_hint_at(path, &format!("k{i}"), true).unwrap());
            }
        });
        let doc = read_doc(&path).expect("reparse");
        for i in 0..8 {
            assert_eq!(
                doc.get("hints")
                    .and_then(|h| h.get(format!("k{i}")))
                    .and_then(|v| v.as_bool()),
                Some(true),
                "lost hint k{i}"
            );
        }
    }
}
