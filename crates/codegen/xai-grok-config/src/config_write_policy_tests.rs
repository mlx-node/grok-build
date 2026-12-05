//! Production code writes an agent `config.toml` only through [`crate::config_write`].
//!
//! Scans the non-test sources of every crate under `crates/codegen` for two things:
//! - a call of a low-level atomic writer from [`crate::fs_atomic`], or a path to one passed as a
//!   value (`fs_atomic::write_atomically,`). Each file allowed one is listed below with its exact
//!   count and what it writes, so a new caller fails here until it moves to the config lock or is
//!   listed with its reason;
//! - a raw `fs::write(` whose line names a config file.
//!
//! Test code (`tests/`, `benches/`, `*_tests.rs`, `tests.rs`, and everything after a
//! `#[cfg(test)]` module) and the two test-only crates are not scanned.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const ATOMIC_WRITERS: [&str; 6] = [
    "write_atomically_bound",
    "write_user_file_atomically",
    "write_atomically",
    "write_atomically_resolved",
    "write_atomically_verified",
    "write_atomically_if_absent",
];

/// Files allowed to call a low-level atomic writer, with the count and what they write.
const ALLOWED_WRITERS: &[(&str, usize, &str)] = &[
    (
        "xai-grok-config/src/config_write.rs",
        1,
        "the config lock's own publish",
    ),
    (
        "xai-grok-config/src/fs_atomic.rs",
        2,
        "wrappers inside the writer module",
    ),
    (
        "xai-grok-pager-render/src/appearance/config.rs",
        1,
        "pager.toml",
    ),
    (
        "xai-grok-secrets/src/backend/file.rs",
        1,
        "credentials.json",
    ),
    (
        "xai-grok-secrets/src/backend/keychain.rs",
        2,
        "credentials.enc, by a writer passed to the seal: link-following, or link-replacing for \
         rekey",
    ),
    (
        "xai-grok-shell/src/util/config/mcp.rs",
        1,
        "mcp preferences JSON",
    ),
    ("xai-grok-telemetry/src/id.rs", 2, "the telemetry id cache"),
    (
        "xai-grok-workspace/src/permission/state.rs",
        2,
        "permission state JSON",
    ),
];

/// Words on a `fs::write(` line that name a config file.
const CONFIG_WORDS: [&str; 4] = [
    "config.toml",
    "config_path",
    "CONFIG_FILENAME",
    "config_toml",
];

const SKIPPED_CRATES: [&str; 2] = ["xai-grok-test-support", "xai-grok-pager-pty-harness"];

fn codegen_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates/codegen")
        .to_path_buf()
}

fn is_test_file(path: &Path) -> bool {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    name == "tests.rs"
        || name.ends_with("_tests.rs")
        || path
            .components()
            .any(|c| matches!(c.as_os_str().to_str(), Some("tests" | "benches" | "target")))
}

fn production_sources(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if !is_test_file(&path) {
                production_sources(&path, out);
            }
        } else if path.extension().is_some_and(|e| e == "rs") && !is_test_file(&path) {
            out.push(path);
        }
    }
}

/// The text before the first `#[cfg(test)]` that opens an inline module (attributes and doc lines
/// may sit between the two). An out-of-line `mod tests;` lives in its own `*_tests.rs` file.
fn without_test_module(source: &str) -> &str {
    let mut offset = 0;
    let mut lines = source.split_inclusive('\n').peekable();
    while let Some(line) = lines.next() {
        if line.trim() == "#[cfg(test)]" {
            let opens_module = lines
                .clone()
                .map(str::trim)
                .find(|next| !next.is_empty() && !next.starts_with("#[") && !next.starts_with("//"))
                .is_some_and(|next| {
                    (next.starts_with("mod ") || next.starts_with("pub mod "))
                        && next.ends_with('{')
                });
            if opens_module {
                return source.get(..offset).unwrap_or(source);
            }
        }
        offset += line.len();
    }
    source
}

/// Uses of the function `name` on code lines: a call `name(`, or a path `…::name` passed as a value.
/// Its definition and an import of it are not uses.
fn calls(source: &str, name: &str) -> usize {
    let is_ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    source
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .map(|line| {
            line.match_indices(name)
                .filter(|(at, _)| {
                    let before = line.get(..*at).unwrap_or("");
                    let after = line.get(*at + name.len()..).unwrap_or("");
                    if before.bytes().last().is_some_and(is_ident)
                        || after.bytes().next().is_some_and(is_ident)
                        || before.trim_end().ends_with("fn")
                    {
                        return false;
                    }
                    let call = after.trim_start().starts_with('(');
                    let passed = before.ends_with("::")
                        && !line.trim_start().starts_with("use ")
                        && !line.trim_start().starts_with("pub use ")
                        && after.trim_start().starts_with([',', ')', ';']);
                    call || passed
                })
                .count()
        })
        .sum()
}

fn relative(path: &Path, root: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

#[test]
fn production_code_writes_config_files_only_under_the_config_lock() {
    let root = codegen_root();
    let mut files = Vec::new();
    for entry in std::fs::read_dir(&root).expect("crates/codegen").flatten() {
        let name = entry.file_name();
        if SKIPPED_CRATES.iter().any(|skip| name == *skip) {
            continue;
        }
        production_sources(&entry.path().join("src"), &mut files);
    }
    assert!(files.len() > 100, "scan found only {} files", files.len());

    let mut writers: BTreeMap<String, usize> = BTreeMap::new();
    let mut raw_config_writes = Vec::new();
    for file in &files {
        let source = std::fs::read_to_string(file).expect("read source");
        let source = without_test_module(&source);
        let count: usize = ATOMIC_WRITERS.iter().map(|n| calls(source, n)).sum();
        if count > 0 {
            writers.insert(relative(file, &root), count);
        }
        for line in source.lines() {
            if line.contains("fs::write(") && CONFIG_WORDS.iter().any(|w| line.contains(w)) {
                raw_config_writes.push(format!("{}: {}", relative(file, &root), line.trim()));
            }
        }
    }

    let allowed: BTreeMap<String, usize> = ALLOWED_WRITERS
        .iter()
        .map(|(file, count, _)| ((*file).to_owned(), *count))
        .collect();
    assert_eq!(
        writers, allowed,
        "a low-level atomic writer is called outside the list; write config.toml through \
         config_write (or list the file with what it writes)"
    );
    assert!(
        raw_config_writes.is_empty(),
        "raw writes of a config file: {raw_config_writes:#?}"
    );
}

#[test]
fn the_scan_sees_a_raw_config_write_and_skips_test_modules() {
    let source = "fn a() { std::fs::write(&config_path, s); }\n\
                  #[cfg(test)]\n\
                  // tests\n\
                  mod tests {\n fn b() { write_atomically(p, s, None); }\n}\n";
    let production = without_test_module(source);
    assert!(production.contains("fs::write(&config_path"));
    assert!(!production.contains("write_atomically("));
    let out_of_line = "#[cfg(test)]\n#[path = \"x_tests.rs\"]\nmod tests;\nfn c() { write_atomically(p, s, None); }\n";
    assert_eq!(without_test_module(out_of_line), out_of_line);
    assert_eq!(
        calls(
            "x::write_atomically(p); fn write_atomically(",
            "write_atomically"
        ),
        1
    );
    assert_eq!(calls("write_atomically_bound(d)", "write_atomically"), 0);
}

#[test]
fn the_scan_sees_a_writer_passed_as_a_value_but_not_an_import() {
    let source = "self.seal(&key, fs_atomic::write_atomically,\n\
                  f(fs_atomic::write_atomically)\n\
                  let w = fs_atomic::write_atomically;\n\
                  use crate::fs_atomic::write_atomically;\n\
                  pub use fs_atomic::{write_atomically, write_atomically_bound};\n";
    assert_eq!(calls(source, "write_atomically"), 3);
}
