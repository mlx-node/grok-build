use super::*;
use crate::app::{Command, PagerArgs};
use crate::mcp_cmd::{McpArgs, McpCommand};
use clap::Parser as _;
use xai_grok_secrets::{SecretsError, UnavailableReason};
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
        SecretsCommand::Migrate { scope: None }
    ));
    assert!(matches!(
        parse(&["grok", "mcp", "secrets", "migrate", "--scope", "project"]),
        SecretsCommand::Migrate {
            scope: Some(McpScope::Project)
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
        name: name.to_owned(),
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
            },
            tracked_by_git: false,
        },
        MigratedFile {
            path: PathBuf::from("/repo/.mlx-agent/config.toml"),
            migration: McpSecretsMigration {
                moved: vec![name("linear", "X-Api-Key"), name("linear", "X-Org")],
                skipped: Vec::new(),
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

fn report(removed: &[&str], key: KeyReset) -> ResetReport {
    ResetReport {
        removed: removed.iter().map(PathBuf::from).collect(),
        key,
        key_account: "credentials-key:v1:0123".to_owned(),
    }
}

#[test]
fn reset_summary_says_what_happened_to_the_files_and_the_key() {
    let deleted = reset_summary(&report(
        &["/h/credentials.enc", "/h/credentials.enc.orphan-1"],
        KeyReset::Deleted,
    ));
    assert!(
        deleted.contains("Deleted /h/credentials.enc\n"),
        "{deleted}"
    );
    assert!(deleted.contains("Deleted /h/credentials.enc.orphan-1\n"));
    assert!(deleted.contains(
        "Deleted the keychain key (service \"mlx-agent\", account \"credentials-key:v1:0123\")"
    ));
    assert!(
        deleted.contains("Sign in to MCP servers again"),
        "{deleted}"
    );

    let unreachable = reset_summary(&report(
        &["/h/credentials.enc"],
        KeyReset::Unavailable(UnavailableReason::NotBuilt),
    ));
    assert!(unreachable.contains("(not-built)"), "{unreachable}");
    assert!(unreachable.contains("account \"credentials-key:v1:0123\""));

    let locked = reset_summary(&report(
        &["/h/credentials.enc"],
        KeyReset::Failed(SecretsError::Locked),
    ));
    assert!(locked.contains("was not deleted"), "{locked}");
    assert!(locked.contains("no longer seals any file"), "{locked}");

    for key in [
        KeyReset::NotFound,
        KeyReset::Unavailable(UnavailableReason::Platform),
    ] {
        assert_eq!(
            "There was no encrypted credential store to delete.\n",
            reset_summary(&report(&[], key))
        );
    }
    let only_the_key = reset_summary(&report(&[], KeyReset::Deleted));
    assert!(
        only_the_key.contains("Deleted the keychain key"),
        "{only_the_key}"
    );
}

#[test]
fn rekey_messages_follow_the_outcome() {
    let home = Path::new("/h");
    assert!(rekey_message(Rekeyed::NoStore, home).contains("nothing to rekey"));
    assert!(rekey_message(Rekeyed::AlreadyCurrent, home).contains("already uses"));
    assert!(rekey_message(Rekeyed::Rekeyed, home).contains("are kept"));
}
