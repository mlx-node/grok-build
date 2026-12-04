//! Test code starts the agent only through the builders in `agent_command.rs`.
//!
//! Scans every test source under `crates/codegen` (`tests/` and `benches/` trees, the test-support
//! and PTY harness crates, and any file that resolves the agent binary) for two things a bare
//! `std::process` call can do and the builders cannot: start a program from a computed path, and
//! clear the environment without putting [`AGENT_TEST_ENV`](super::AGENT_TEST_ENV) back. Each file
//! allowed to do either is listed below with its exact count, so a new site fails here until it is
//! moved to a builder or listed with its reason.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::env::workspace_root;

/// Files allowed to start a program from a computed path, with the count and the reason.
const RAW_SPAWNS: &[(&str, usize, &str)] = &[
    (
        "xai-grok-test-support/src/agent_command.rs",
        2,
        "the builders themselves",
    ),
    ("xai-grok-test-support/src/env.rs", 3, "cargo builds"),
    ("xai-grok-test-support/src/sandbox.rs", 1, "the sandbox git"),
    ("xai-grok-pager-pty-harness/src/env.rs", 1, "cargo build"),
    (
        "xai-grok-pager-pty-harness/tests/orphan_reap.rs",
        1,
        "the holder fixture; its PTY child starts through PtyController",
    ),
    (
        "xai-crash-handler/tests/integration.rs",
        1,
        "re-runs the test binary itself",
    ),
    (
        "xai-grok-active-sessions/tests/exit_release.rs",
        1,
        "re-runs the test binary itself",
    ),
    (
        "xai-grok-pager-bin/tests/credentials_store_guard.rs",
        1,
        "starts the agent without the test environment on purpose",
    ),
];

/// Files allowed to clear a child environment directly, with the count and the reason.
const ENV_CLEARS: &[(&str, usize, &str)] = &[
    (
        "xai-grok-test-support/src/agent_command.rs",
        3,
        "agent_env_clear itself",
    ),
    (
        "xai-grok-test-support/src/sandbox.rs",
        2,
        "the sandbox baseline it applies carries AGENT_TEST_ENV",
    ),
];

/// This file: its needles and examples are text, not calls.
const SELF: &str = "xai-grok-test-support/src/spawn_policy_tests.rs";
const COMMAND_NEW: &str = "Command::new(";
const BUILDER_NEW: &str = "CommandBuilder::new(";
const ENV_CLEAR: &str = ".env_clear(";
const RESOLVERS: [&str; 3] = ["grok_binary", "pager_binary", "CARGO_BIN_EXE_"];

const ALWAYS_SCANNED_CRATES: [&str; 2] = ["xai-grok-test-support/", "xai-grok-pager-pty-harness/"];

#[derive(Default, Debug, PartialEq, Eq)]
struct Counts {
    raw_spawns: usize,
    env_clears: usize,
}

fn is_ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// Occurrences of `needle` not preceded by an identifier byte (`AvailableCommand::new(` is not
/// `Command::new(`), each with the source that follows it.
fn token_hits<'a>(code: &'a str, needle: &str) -> Vec<&'a str> {
    let bytes = code.as_bytes();
    code.match_indices(needle)
        .filter(|(at, _)| *at == 0 || !bytes.get(at - 1).copied().is_some_and(is_ident_byte))
        .filter_map(|(at, _)| code.get(at + needle.len()..))
        .collect()
}

/// The source with `//` comment lines dropped, so prose naming a call does not count as one.
fn code_lines(source: &str) -> String {
    source
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn count(source: &str) -> Counts {
    let code = code_lines(source);
    let raw_spawns = token_hits(&code, COMMAND_NEW)
        .into_iter()
        .chain(token_hits(&code, BUILDER_NEW))
        .filter(|rest| !rest.trim_start().starts_with(['"', ')']))
        .count();
    let env_clears = code.matches(ENV_CLEAR).count();
    Counts {
        raw_spawns,
        env_clears,
    }
}

fn is_test_tree(relative: &str) -> bool {
    ALWAYS_SCANNED_CRATES
        .iter()
        .any(|prefix| relative.starts_with(prefix))
        || relative
            .split('/')
            .any(|component| component == "tests" || component == "benches")
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries =
        std::fs::read_dir(dir).unwrap_or_else(|e| panic!("read_dir {}: {e}", dir.display()));
    for entry in entries {
        let entry = entry.unwrap_or_else(|e| panic!("read_dir entry in {}: {e}", dir.display()));
        let path = entry.path();
        let name = entry.file_name();
        let file_type = entry
            .file_type()
            .unwrap_or_else(|e| panic!("file type of {}: {e}", path.display()));
        if file_type.is_dir() {
            if name != "target" && !name.to_string_lossy().starts_with('.') {
                rust_files(&path, out);
            }
        } else if file_type.is_file() && path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

/// Counts for every scanned file with at least one hit, keyed by path relative to `crates/codegen`.
fn scan(codegen: &Path) -> BTreeMap<String, Counts> {
    let mut files = Vec::new();
    rust_files(codegen, &mut files);
    let mut hits = BTreeMap::new();
    for path in files {
        let relative = path
            .strip_prefix(codegen)
            .expect("scanned file is under crates/codegen")
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/");
        if relative == SELF {
            continue;
        }
        let source = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        if !is_test_tree(&relative) && !RESOLVERS.iter().any(|r| source.contains(r)) {
            continue;
        }
        let counts = count(&source);
        if counts != Counts::default() {
            hits.insert(relative, counts);
        }
    }
    hits
}

fn allowed(list: &[(&str, usize, &str)], relative: &str) -> usize {
    list.iter()
        .find(|(path, _, _)| *path == relative)
        .map_or(0, |(_, count, _)| *count)
}

#[test]
fn test_code_starts_the_agent_only_through_the_builders() {
    let codegen = workspace_root().join("crates").join("codegen");
    let hits = scan(&codegen);
    let mut problems = Vec::new();
    for (relative, counts) in &hits {
        let raw = allowed(RAW_SPAWNS, relative);
        if counts.raw_spawns != raw {
            problems.push(format!(
                "{relative}: {} program(s) started from a computed path, {raw} allowed",
                counts.raw_spawns
            ));
        }
        let clears = allowed(ENV_CLEARS, relative);
        if counts.env_clears != clears {
            problems.push(format!(
                "{relative}: {} env_clear call(s), {clears} allowed",
                counts.env_clears
            ));
        }
    }
    for (relative, _, _) in RAW_SPAWNS.iter().chain(ENV_CLEARS) {
        if !hits.contains_key(*relative) {
            problems.push(format!("{relative}: listed but has no hit; drop the entry"));
        }
    }
    assert!(
        problems.is_empty(),
        "start the agent with xai_grok_test_support::agent_command* and clear its environment \
         with AgentEnvClear::agent_env_clear, so it keeps MLX_AGENT_CREDENTIALS_STORE=file; a \
         spawn of some other program goes in the lists in spawn_policy_tests.rs with its \
         reason:\n{}",
        problems.join("\n")
    );
}

#[test]
fn counter_sees_computed_programs_and_clears_only() {
    let source = [
        "let a = Command::new(binary);",
        "let b = tokio::process::Command::new(\"git\");",
        "let c = portable_pty::CommandBuilder::new(&path);",
        "let d = acp::AvailableCommand::new(name, String::new());",
        "let e = Command::new(",
        "    pager_binary().unwrap(),",
        ");",
        "// Command::new(binary) in prose",
        "cmd.env_clear();",
        "cmd.agent_env_clear();",
    ]
    .join("\n");
    assert_eq!(
        count(&source),
        Counts {
            raw_spawns: 3,
            env_clears: 1,
        }
    );
}

#[test]
fn test_trees_are_tests_benches_and_the_harness_crates() {
    assert!(is_test_tree("xai-grok-shell/tests/e2e.rs"));
    assert!(is_test_tree(
        "xai-grok-pager/src/app/dispatch/tests/router.rs"
    ));
    assert!(is_test_tree(
        "xai-grok-pager-pty-harness/benches/pty_bench.rs"
    ));
    assert!(is_test_tree("xai-grok-test-support/src/headless.rs"));
    assert!(!is_test_tree("xai-grok-tools/src/util/shell_env_policy.rs"));
}
