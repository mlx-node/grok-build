use super::*;
use crate::app::{Command, PagerArgs};
use clap::Parser as _;
use xai_grok_config::model_keys::ModelKeyRef;
use xai_grok_secrets::{SecretsError, UnavailableReason};
use xai_grok_shell::mcp_doctor::{TargetFinding, TargetPlace};
use xai_grok_shell::util::config::{McpMigrateSkip, ModelKeySkip};

fn parse(argv: &[&str]) -> SecretsCommand {
    let args = PagerArgs::try_parse_from(argv).expect("args should parse");
    match args.command {
        Some(Command::Secrets(SecretsArgs { command })) => command,
        other => panic!("expected secrets, got {other:?}"),
    }
}

#[test]
fn the_secrets_commands_parse() {
    assert!(matches!(
        parse(&["grok", "secrets", "migrate"]),
        SecretsCommand::Migrate { scope: None, ref arg, ref query } if arg.is_empty() && query.is_empty()
    ));
    assert!(matches!(
        parse(&["grok", "secrets", "migrate", "--scope", "project"]),
        SecretsCommand::Migrate {
            scope: Some(McpScope::Project),
            ..
        }
    ));
    assert!(matches!(
        parse(&["grok", "secrets", "rekey"]),
        SecretsCommand::Rekey
    ));
    assert!(matches!(
        parse(&["grok", "secrets", "reset"]),
        SecretsCommand::Reset { yes: false }
    ));
    assert!(matches!(
        parse(&["grok", "secrets", "reset", "--yes"]),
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

    let summary = migrate_summary(&files, None, &foreign);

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
    assert!(!summary.contains("No secret value"), "{summary}");
}

#[test]
fn migrate_summary_with_nothing_to_move_says_so_and_asks_no_rotation() {
    let files = [MigratedFile {
        path: PathBuf::from("/home/u/.mlx-agent/config.toml"),
        migration: McpSecretsMigration::default(),
        tracked_by_git: false,
    }];
    let summary = migrate_summary(&files, None, &[]);
    assert!(
        summary.contains("No secret value is written as text"),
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
const KEPT: &str = "Kept /h/credentials.json, the file store this process uses: its MCP sign-ins, \
                    secret values and model API keys are unchanged.\n";
const SIGN_IN: &str = "Sign in to MCP servers again and set their secret values again (mlx agent \
                       mcp add), and the model API keys (mlx agent secrets set-api-key).\n";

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
        "grok", "secrets", "migrate", "--arg", "pg:2", "--arg", "a:b:3", "--query", "api:key",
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
        let argv = [&["grok", "secrets", "migrate"][..], bad].concat();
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

    let summary = migrate_summary(&files, None, &[]);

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

const API_KEY: &str = "sk-cli-SENTINEL-77e0";

fn gw() -> ModelKeySlot {
    ModelKeySlot::provider("gw")
}

struct FakeInput {
    terminal: bool,
    typed: &'static str,
    stdin: &'static str,
    prompts: Vec<String>,
}

impl ValueInput for FakeInput {
    fn is_terminal(&self) -> bool {
        self.terminal
    }

    fn prompt(&mut self, name: &str) -> std::io::Result<Zeroizing<String>> {
        self.prompts.push(name.to_owned());
        Ok(Zeroizing::new(self.typed.to_owned()))
    }

    fn read_stdin(&mut self) -> std::io::Result<Zeroizing<String>> {
        Ok(Zeroizing::new(self.stdin.to_owned()))
    }
}

fn input(terminal: bool, typed: &'static str, stdin: &'static str) -> FakeInput {
    FakeInput {
        terminal,
        typed,
        stdin,
        prompts: Vec::new(),
    }
}

#[test]
fn set_api_key_reads_the_key_unseen_at_a_terminal_and_names_only_the_table() {
    let mut typed = input(true, API_KEY, "");
    assert_eq!(
        API_KEY,
        read_api_key(&gw(), false, &mut typed).unwrap().as_str()
    );
    assert_eq!(
        vec!["the API key of [model_providers.gw]".to_owned()],
        typed.prompts
    );

    let mut piped = input(true, "", API_KEY);
    assert_eq!(
        API_KEY,
        read_api_key(&gw(), true, &mut piped).unwrap().as_str()
    );
    assert!(piped.prompts.is_empty(), "--secret-stdin asks nothing");
}

#[test]
fn set_api_key_without_a_terminal_needs_secret_stdin() {
    let err = read_api_key(&gw(), false, &mut input(false, API_KEY, API_KEY)).unwrap_err();
    assert_eq!(
        "No value: run in a terminal or pass --secret-stdin",
        err.to_string()
    );
    for (mut source, secret_stdin) in [(input(true, "  ", ""), false), (input(false, "", ""), true)]
    {
        let err = read_api_key(&gw(), secret_stdin, &mut source).unwrap_err();
        assert_eq!(
            "No API key given for [model_providers.gw]; nothing was changed",
            err.to_string()
        );
    }
}

#[test]
fn the_api_key_commands_take_exactly_one_table_and_never_a_key() {
    let SecretsCommand::SetApiKey {
        table,
        secret_stdin: false,
    } = parse(&["grok", "secrets", "set-api-key", "--provider", "gw"])
    else {
        panic!("expected set-api-key");
    };
    assert_eq!(gw(), table.slot());
    let SecretsCommand::SetApiKey {
        table,
        secret_stdin: true,
    } = parse(&[
        "grok",
        "secrets",
        "set-api-key",
        "--model",
        "gpt-5.1",
        "--secret-stdin",
    ])
    else {
        panic!("expected set-api-key --secret-stdin");
    };
    assert_eq!(ModelKeySlot::model("gpt-5.1"), table.slot());
    let SecretsCommand::RemoveApiKey { table } =
        parse(&["grok", "secrets", "remove-api-key", "--model", "m"])
    else {
        panic!("expected remove-api-key");
    };
    assert_eq!(ModelKeySlot::model("m"), table.slot());
    for bad in [
        &["set-api-key"][..],
        &["set-api-key", "--provider", "gw", "--model", "m"],
        &["set-api-key", "--provider", "gw", "sk-on-the-command-line"],
        &["remove-api-key"],
    ] {
        let argv = [&["grok", "secrets"][..], bad].concat();
        assert!(PagerArgs::try_parse_from(argv).is_err(), "{bad:?}");
    }
}

#[test]
fn set_and_remove_summaries_name_the_table_the_ref_and_the_host() {
    let set = ModelKeySet {
        path: PathBuf::from("/home/u/.mlx-agent/config.toml"),
        key_ref: ModelKeyRef::new(&gw(), 0x1a2b_3c4d),
        bound_to: "https://api.example.com:443".to_owned(),
        replaced: Some(ApiKeyKind::Text),
        shadowed: vec!["env_key", "auth"],
        old_key_deleted: None,
    };
    assert_eq!(
        "Stored the API key of [model_providers.gw] in the credential store, bound to \
         https://api.example.com:443. /home/u/.mlx-agent/config.toml now has api_key = \
         \"secret:model_providers.gw.api_key.1a2b3c4d\".\nThe old key was written in config.toml \
         as text, and may still be in backups and copies of it: rotate it (issue a new one and \
         revoke the old one).\n[model_providers.gw] also sets env_key and auth; api_key comes \
         first, so they are not used while api_key is set.\n",
        set_summary(&gw(), &set)
    );

    let removed = |removed, stored_key_deleted| ModelKeyRemoved {
        path: PathBuf::from("/c.toml"),
        removed,
        stored_key_deleted,
    };
    assert_eq!(
        "Removed the api_key of [model_providers.gw] (a stored key ref) from /c.toml.\nIts key \
         was deleted from the credential store.\n",
        remove_summary(&gw(), &removed(Some(ApiKeyKind::StoredKey), Some(Ok(true))))
    );
    assert_eq!(
        "Removed the api_key of [model_providers.gw] (a stored key ref) from /c.toml.\nThe \
         credential store held no key of this table under that ref.\n",
        remove_summary(
            &gw(),
            &removed(Some(ApiKeyKind::StoredKey), Some(Ok(false)))
        )
    );
    assert_eq!(
        "[model_providers.gw] in /c.toml has no api_key; nothing was changed.\n",
        remove_summary(&gw(), &removed(None, None))
    );
}

#[test]
fn migrate_summary_names_each_moved_api_key_and_asks_to_rotate_it() {
    let keys = ModelKeysMigration {
        path: PathBuf::from("/home/u/.mlx-agent/config.toml"),
        moved: vec![(gw(), "https://api.example.com:443".to_owned())],
        skipped: vec![(ModelKeySlot::model("gpt-5.1"), ModelKeySkip::EnvFallback)],
    };

    let summary = migrate_summary(&[], Some(&keys), &[]);

    for line in [
        "/home/u/.mlx-agent/config.toml: moved the API key of [model_providers.gw] into the \
         credential store, bound to https://api.example.com:443\n",
        "/home/u/.mlx-agent/config.toml: left the api_key of [model.\"gpt-5.1\"] as text: the \
         value has a ${VAR:-text} fallback; move the fallback text out first\n",
        "rotate them",
    ] {
        assert!(summary.contains(line), "{line}\nin:\n{summary}");
    }
    assert!(!summary.contains("No secret value"), "{summary}");

    let nothing = ModelKeysMigration::default();
    assert!(
        migrate_summary(&[], Some(&nothing), &[]).contains("No secret value is written as text"),
    );

    let only_left = ModelKeysMigration {
        moved: Vec::new(),
        ..keys
    };
    let summary = migrate_summary(&[], Some(&only_left), &[]);
    assert!(summary.contains("left the api_key of"), "{summary}");
    assert!(
        !summary.contains("No secret value") && !summary.contains("rotate"),
        "a key left as text is still written as text: {summary}"
    );
}

#[test]
fn a_stored_key_that_could_not_be_deleted_is_reported() {
    let set = ModelKeySet {
        path: PathBuf::from("/c.toml"),
        key_ref: ModelKeyRef::new(&gw(), 0x1a2b_3c4d),
        bound_to: "https://api.example.com:443".to_owned(),
        replaced: Some(ApiKeyKind::StoredKey),
        shadowed: Vec::new(),
        old_key_deleted: Some(Err(SecretsError::Locked)),
    };
    let summary = set_summary(&gw(), &set);
    assert!(
        summary.ends_with(&format!(
            "The key the old ref named stays in the credential store, unused: {}\n",
            SecretsError::Locked
        )),
        "{summary}"
    );

    let removed = ModelKeyRemoved {
        path: PathBuf::from("/c.toml"),
        removed: Some(ApiKeyKind::StoredKey),
        stored_key_deleted: Some(Err(SecretsError::Locked)),
    };
    let summary = remove_summary(&gw(), &removed);
    assert!(
        summary.ends_with(&format!(
            "Its key stays in the credential store, unused: {}\n",
            SecretsError::Locked
        )),
        "{summary}"
    );
}
