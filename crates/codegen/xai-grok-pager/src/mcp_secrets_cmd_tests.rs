use super::*;
use crate::app::{Command, PagerArgs};
use crate::mcp_cmd::{McpArgs, McpCommand};
use clap::Parser as _;
use xai_grok_secrets::{SecretsError, UnavailableReason};
use xai_grok_shell::mcp_doctor::{TargetFinding, TargetPlace};
use xai_grok_shell::util::config::McpMigrateSkip;

fn parse(argv: &[&str]) -> SecretsCommand {
    let args = PagerArgs::try_parse_from(argv).expect("args should parse");
    match args.command {
        Some(Command::Mcp(McpArgs {
            command: McpCommand::Secrets { command },
        })) => command,
        other => panic!("expected mcp secrets, got {other:?}"),
    }
}

#[test]
fn the_secrets_commands_parse() {
    assert!(matches!(
        parse(&["grok", "mcp", "secrets", "migrate"]),
        SecretsCommand::Migrate { scope: None, ref arg, ref query } if arg.is_empty() && query.is_empty()
    ));
    assert!(matches!(
        parse(&["grok", "mcp", "secrets", "migrate", "--scope", "project"]),
        SecretsCommand::Migrate {
            scope: Some(McpScope::Project),
            ..
        }
    ));
    assert!(matches!(
        parse(&["grok", "mcp", "secrets", "rekey"]),
        SecretsCommand::Rekey
    ));
    assert!(matches!(
        parse(&["grok", "mcp", "secrets", "reset"]),
        SecretsCommand::Reset { yes: false }
    ));
    assert!(matches!(
        parse(&["grok", "mcp", "secrets", "reset", "--yes"]),
        SecretsCommand::Reset { yes: true }
    ));
}

struct FakeConfirm {
    terminal: bool,
    answer: &'static str,
    asked: u32,
}

impl Confirm for FakeConfirm {
    fn is_terminal(&self) -> bool {
        self.terminal
    }

    fn ask(&mut self, _question: &str) -> std::io::Result<String> {
        self.asked += 1;
        Ok(self.answer.to_owned())
    }
}

fn confirm(terminal: bool, answer: &'static str) -> FakeConfirm {
    FakeConfirm {
        terminal,
        answer,
        asked: 0,
    }
}

#[test]
fn reset_without_a_terminal_needs_yes() {
    let home = Path::new("/home/u/.mlx-agent");
    let mut input = confirm(false, "y\n");
    let err = reset_confirmed(false, home, &mut input).unwrap_err();
    assert!(err.to_string().contains("--yes"), "{err}");
    assert_eq!(0, input.asked);

    assert!(reset_confirmed(true, home, &mut input).unwrap());
    assert_eq!(0, input.asked, "--yes asks nothing");
}

#[test]
fn reset_at_a_terminal_goes_ahead_only_on_yes() {
    let home = Path::new("/home/u/.mlx-agent");
    for (answer, confirmed) in [
        ("y\n", true),
        ("YES\r\n", true),
        ("\n", false),
        ("n\n", false),
        ("yep\n", false),
    ] {
        let mut input = confirm(true, answer);
        assert_eq!(
            confirmed,
            reset_confirmed(false, home, &mut input).unwrap(),
            "{answer:?}"
        );
        assert_eq!(1, input.asked);
    }
}

fn name(server: &str, name: &str) -> McpValueName {
    McpValueName {
        server: server.to_owned(),
        place: RefPlace::Value(name.to_owned()),
    }
}

#[test]
fn migrate_summary_names_every_moved_value_and_asks_to_rotate_them() {
    let files = [
        MigratedFile {
            path: PathBuf::from("/home/u/.mlx-agent/config.toml"),
            migration: McpSecretsMigration {
                moved: vec![name("github", "GITHUB_TOKEN")],
                skipped: vec![(name("srv", "KEY"), McpMigrateSkip::NeedsSetup)],
                flagged: Vec::new(),
            },
            tracked_by_git: false,
        },
        MigratedFile {
            path: PathBuf::from("/repo/.mlx-agent/config.toml"),
            migration: McpSecretsMigration {
                moved: vec![name("linear", "X-Api-Key"), name("linear", "X-Org")],
                skipped: Vec::new(),
                flagged: Vec::new(),
            },
            tracked_by_git: true,
        },
    ];
    let foreign = [(
        "cursor-srv".to_owned(),
        ".mcp.json",
        vec!["API_KEY".to_owned()],
    )];

    let summary = migrate_summary(&files, &foreign);

    for line in [
        "/home/u/.mlx-agent/config.toml: moved 1 value into the credential store: github.GITHUB_TOKEN",
        "/repo/.mlx-agent/config.toml: moved 2 values into the credential store: linear.X-Api-Key, linear.X-Org",
        "/home/u/.mlx-agent/config.toml: left srv.KEY as text: the server takes setup values",
        "cursor-srv (.mcp.json): 1 value is written as text there; that file is not changed: API_KEY",
        "rotate them",
        "2 of them are in /repo/.mlx-agent/config.toml, which git tracks",
    ] {
        assert!(summary.contains(line), "{line}\nin:\n{summary}");
    }
    assert!(!summary.contains("No env or header value"), "{summary}");
}

#[test]
fn migrate_summary_with_nothing_to_move_says_so_and_asks_no_rotation() {
    let files = [MigratedFile {
        path: PathBuf::from("/home/u/.mlx-agent/config.toml"),
        migration: McpSecretsMigration::default(),
        tracked_by_git: false,
    }];
    let summary = migrate_summary(&files, &[]);
    assert!(
        summary.contains("No env or header value is written as text"),
        "{summary}"
    );
    assert!(!summary.contains("rotate"), "{summary}");
}

fn report(removed: &[&str], key: KeyReset, kept: Option<&str>) -> ResetReport {
    ResetReport {
        removed: removed.iter().map(PathBuf::from).collect(),
        key,
        key_account: "credentials-key:v1:0123".to_owned(),
        kept: kept.map(PathBuf::from),
    }
}

const ITEM: &str = "(service \"mlx-agent\", account \"credentials-key:v1:0123\")";
const KEPT: &str = "Kept /h/credentials.json, the file store this process uses: its MCP sign-ins \
                    and secret values are unchanged.\n";
const SIGN_IN: &str =
    "Sign in to MCP servers again and set their secret values again (mlx agent mcp add).\n";

fn summary(removed: &[&str], key: KeyReset, kept: Option<&str>) -> String {
    reset_summary(&report(removed, key, kept), Path::new("/h"))
}

#[test]
fn reset_summary_says_what_happened_to_the_files_and_the_key() {
    assert_eq!(
        summary(
            &["/h/credentials.enc", "/h/credentials.enc.orphan-1"],
            KeyReset::Deleted,
            None
        ),
        format!(
            "Deleted /h/credentials.enc\nDeleted /h/credentials.enc.orphan-1\nDeleted the \
             keychain key item {ITEM}.\n{SIGN_IN}"
        )
    );
    assert_eq!(
        summary(
            &["/h/credentials.enc"],
            KeyReset::Unavailable(UnavailableReason::NotBuilt),
            None
        ),
        format!(
            "Deleted /h/credentials.enc\nThe keychain key item {ITEM} could not be checked: this \
             build has no keychain support; if it exists, delete it with the system keychain \
             app.\n{SIGN_IN}"
        )
    );
    assert_eq!(
        summary(
            &["/h/credentials.enc"],
            KeyReset::Failed(SecretsError::Locked),
            None
        ),
        format!(
            "Deleted /h/credentials.enc\nThe keychain key item {ITEM} could not be checked: {}.\n\
             {SIGN_IN}",
            SecretsError::Locked
        )
    );
    assert_eq!(
        summary(&["/h/credentials.enc.orphan-1"], KeyReset::NotFound, None),
        format!("Deleted /h/credentials.enc.orphan-1\nThere was no keychain key item {ITEM}.\n"),
        "set-aside copies only: the store in use lost nothing"
    );
    assert_eq!(
        summary(&[], KeyReset::Deleted, None),
        format!(
            "/h has no encrypted credential store to delete.\nDeleted the keychain key item \
             {ITEM}.\n"
        )
    );
}

#[test]
fn reset_with_nothing_to_delete_says_so() {
    assert_eq!(
        summary(&[], KeyReset::NotFound, None),
        "Nothing to reset: /h has no encrypted credential store and the system keychain has no \
         key item for it.\n"
    );
    assert_eq!(
        summary(
            &[],
            KeyReset::Unavailable(UnavailableReason::Platform),
            None
        ),
        "Nothing to reset: /h has no encrypted credential store.\n"
    );
}

#[test]
fn reset_on_a_file_store_says_credentials_json_was_kept_and_asks_for_no_sign_in() {
    assert_eq!(
        summary(&[], KeyReset::NotFound, Some("/h/credentials.json")),
        format!(
            "Nothing to reset: /h has no encrypted credential store and the system keychain has \
             no key item for it.\n{KEPT}"
        )
    );
    assert_eq!(
        summary(
            &[],
            KeyReset::Failed(SecretsError::NoSession),
            Some("/h/credentials.json")
        ),
        format!(
            "/h has no encrypted credential store to delete.\nThe keychain key item {ITEM} could \
             not be checked: Windows Credential Manager is not available in this logon session \
             (for example an SSH key logon or a service); run mlx agent from the desktop \
             session.\n{KEPT}"
        )
    );
}

#[test]
fn reset_with_no_files_and_an_unreachable_key_store_claims_no_key_and_no_lost_sign_in() {
    for key in [
        KeyReset::Failed(SecretsError::Locked),
        KeyReset::Failed(SecretsError::NoSession),
        KeyReset::Unavailable(UnavailableReason::TempHome),
    ] {
        let summary = summary(&[], key, None);
        assert!(summary.contains("could not be checked"), "{summary}");
        assert!(
            !summary.contains("Sign in to MCP servers again"),
            "{summary}"
        );
        assert!(!summary.contains("no longer seals"), "{summary}");
        assert!(!summary.contains("Nothing to reset"), "{summary}");
    }
}

#[test]
fn rekey_messages_follow_the_outcome() {
    let home = Path::new("/h");
    assert!(rekey_message(Rekeyed::NoStore, home).contains("nothing to rekey"));
    assert!(rekey_message(Rekeyed::AlreadyCurrent, home).contains("already uses"));
    assert!(rekey_message(Rekeyed::Rekeyed, home).contains("are kept"));
}

#[test]
fn migrate_takes_argument_and_query_selections() {
    let SecretsCommand::Migrate { arg, query, .. } = parse(&[
        "grok", "mcp", "secrets", "migrate", "--arg", "pg:2", "--arg", "a:b:3", "--query",
        "api:key",
    ]) else {
        panic!("expected migrate");
    };
    assert_eq!(
        vec![
            McpValueName {
                server: "pg".to_owned(),
                place: RefPlace::Arg(2),
            },
            McpValueName {
                server: "a:b".to_owned(),
                place: RefPlace::Arg(3),
            },
        ],
        arg
    );
    assert_eq!(
        vec![McpValueName {
            server: "api".to_owned(),
            place: RefPlace::Query("key".to_owned()),
        }],
        query
    );
    for bad in [
        &["--arg", "pg:0"][..],
        &["--arg", "pg"][..],
        &["--arg", "pg:x"][..],
        &["--query", "api:"][..],
    ] {
        let argv = [&["grok", "mcp", "secrets", "migrate"][..], bad].concat();
        assert!(PagerArgs::try_parse_from(argv).is_err(), "{bad:?}");
    }
}

#[test]
fn migrate_summary_tells_how_to_move_what_looks_like_a_secret() {
    let finding = |place: TargetPlace, what: &str| TargetFinding {
        place,
        what: what.to_owned(),
    };
    let files = [MigratedFile {
        path: PathBuf::from("/home/u/.mlx-agent/config.toml"),
        migration: McpSecretsMigration {
            moved: vec![McpValueName {
                server: "pg".to_owned(),
                place: RefPlace::Arg(3),
            }],
            skipped: vec![(
                McpValueName {
                    server: "pg".to_owned(),
                    place: RefPlace::Arg(9),
                },
                McpMigrateSkip::NoSuchPlace,
            )],
            flagged: vec![
                (
                    "pg".to_owned(),
                    finding(TargetPlace::Arg(2), "the value of --token"),
                ),
                (
                    "api".to_owned(),
                    finding(
                        TargetPlace::Query("key".to_owned()),
                        "query parameter `key`",
                    ),
                ),
                ("api".to_owned(), finding(TargetPlace::Password, "password")),
                ("api".to_owned(), finding(TargetPlace::Path, "path")),
            ],
        },
        tracked_by_git: false,
    }];

    let summary = migrate_summary(&files, &[]);

    for line in [
        "/home/u/.mlx-agent/config.toml: moved 1 value into the credential store: pg argument 3",
        "/home/u/.mlx-agent/config.toml: left pg argument 9 as text: the server has no such argument",
        "/home/u/.mlx-agent/config.toml: pg argument 2 (the value of --token) looks like a secret: \
         move it with --arg pg:2",
        "/home/u/.mlx-agent/config.toml: api URL query parameter key looks like a secret: move it \
         with --query api:key",
        "/home/u/.mlx-agent/config.toml: api URL password looks like a secret: a URL password \
         cannot be stored; send it as an Authorization header",
        "/home/u/.mlx-agent/config.toml: api URL path looks like a secret: a token in the URL path \
         cannot be stored; send it in a header if the server takes one",
        "rotate them",
    ] {
        assert!(summary.contains(line), "{line}\nin:\n{summary}");
    }
}
