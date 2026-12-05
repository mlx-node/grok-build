//! `mlx agent secrets`: store model API keys, move written values into the credential store,
//! and repair or reset the store itself.

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use clap::Subcommand;
use xai_grok_config::mcp_servers::{RefPlace, SecretOrigin};
use xai_grok_config::model_keys::ModelKeySlot;
use xai_grok_secrets::{
    CredentialStore, KeyReset, Rekeyed, ResetReport, UnavailableReason, Zeroizing,
};
use xai_grok_shell::mcp_doctor::{TargetFinding, TargetPlace};
use xai_grok_shell::util::config::{
    ApiKeyKind, McpSecretsMigration, McpValueName, ModelKeyRemoved, ModelKeySet, ModelKeysMigration,
};

use crate::mcp_cmd::{McpScope, current_dir_or_exit, print_store_notices};
use crate::secret_input::{Terminal, ValueInput};

#[derive(Debug, clap::Args, Clone)]
pub struct SecretsArgs {
    #[command(subcommand)]
    pub command: SecretsCommand,
}

/// The table whose `api_key` a command changes: exactly one of --provider and --model.
#[derive(Debug, clap::Args, Clone)]
#[group(required = true, multiple = false)]
pub struct ApiKeyTable {
    /// The [model_providers.ID] table of the user config.toml
    #[arg(long, value_name = "ID")]
    provider: Option<String>,
    /// The [model.KEY] table of the user config.toml
    #[arg(long, value_name = "KEY")]
    model: Option<String>,
}

impl ApiKeyTable {
    fn slot(self) -> ModelKeySlot {
        match (self.provider, self.model) {
            (Some(id), _) => ModelKeySlot::provider(id),
            (None, model) => {
                ModelKeySlot::model(model.expect("clap requires one of --provider and --model"))
            }
        }
    }
}

#[derive(Debug, Subcommand, Clone)]
pub enum SecretsCommand {
    /// Store the API key of a model provider or a model in the credential store; config.toml gets
    /// a secret: ref as its api_key. The key is typed unseen at a terminal or read from stdin,
    /// never taken from the command line, and is sent only to the host of the table's base_url.
    SetApiKey {
        #[command(flatten)]
        table: ApiKeyTable,
        /// Read the key from stdin
        #[arg(long)]
        secret_stdin: bool,
    },
    /// Delete the api_key of a model provider or a model from config.toml, and the stored key its
    /// ref names
    RemoveApiKey {
        #[command(flatten)]
        table: ApiKeyTable,
    },
    /// Move env and header values written as text in config.toml into the credential store, the
    /// arguments and URL query values named with --arg and --query, and the api_key of model
    /// providers and models in the user config.toml. Files other tools own (.mcp.json,
    /// ~/.claude.json, Cursor, plugins) are listed, never changed.
    Migrate {
        /// Only the user config or only the project config files; both when omitted
        #[arg(short = 's', long, value_enum)]
        scope: Option<McpScope>,
        /// Also move argument N of SERVER, counted from 1 after the command (repeatable). An
        /// argument moves only when named: a server with a stored value runs in its config's
        /// folder.
        #[arg(long = "arg", value_name = "SERVER:N", value_parser = arg_selection)]
        arg: Vec<McpValueName>,
        /// Also move the value of the URL query parameter PARAM of SERVER (repeatable)
        #[arg(long = "query", value_name = "SERVER:PARAM", value_parser = query_selection)]
        query: Vec<McpValueName>,
    },
    /// Use an encrypted credential store copied or moved from another agent home with this
    /// home's keychain key
    Rekey,
    /// Delete the encrypted credential store, the copies set aside beside it, and its keychain
    /// key. Every MCP sign-in, secret value and model API key in them is lost.
    Reset {
        /// Do not ask for confirmation
        #[arg(short = 'y', long)]
        yes: bool,
    },
}

pub async fn run(args: SecretsArgs) -> Result<()> {
    let result = match args.command {
        SecretsCommand::SetApiKey {
            table,
            secret_stdin,
        } => run_set_api_key(table.slot(), secret_stdin, &mut Terminal).await,
        SecretsCommand::RemoveApiKey { table } => run_remove_api_key(table.slot()).await,
        SecretsCommand::Migrate { scope, arg, query } => {
            run_migrate(scope, &[arg, query].concat()).await
        }
        SecretsCommand::Rekey => run_rekey().await,
        SecretsCommand::Reset { yes } => run_reset(yes, &mut Terminal).await,
    };
    print_store_notices();
    result
}

async fn open_store() -> Result<CredentialStore> {
    Ok(tokio::task::spawn_blocking(xai_grok_secrets::open_default).await??)
}

// ── set-api-key / remove-api-key ────────────────────────────────────

async fn run_set_api_key(
    slot: ModelKeySlot,
    secret_stdin: bool,
    input: &mut dyn ValueInput,
) -> Result<()> {
    let key = read_api_key(&slot, secret_stdin, input)?;
    let set = xai_grok_shell::util::config::set_model_api_key(slot.clone(), key).await?;
    print!("{}", set_summary(&slot, &set));
    Ok(())
}

/// The key, from stdin with `--secret-stdin`, else from a no-echo prompt at a terminal. Errors
/// name the table, never the key.
fn read_api_key(
    slot: &ModelKeySlot,
    secret_stdin: bool,
    input: &mut dyn ValueInput,
) -> Result<Zeroizing<String>> {
    let table = slot.display();
    let key = if secret_stdin {
        input
            .read_stdin()
            .map_err(|e| anyhow::anyhow!("could not read the API key of {table} from stdin: {e}"))?
    } else if input.is_terminal() {
        input
            .prompt(&format!("the API key of {table}"))
            .map_err(|e| anyhow::anyhow!("no API key read for {table}: {e}"))?
    } else {
        bail!("No value: run in a terminal or pass --secret-stdin");
    };
    if key.trim().is_empty() {
        bail!("No API key given for {table}; nothing was changed");
    }
    Ok(key)
}

fn set_summary(slot: &ModelKeySlot, set: &ModelKeySet) -> String {
    let table = slot.display();
    let mut out = format!(
        "Stored the API key of {table} in the credential store, bound to {}. {} now has api_key = \
         \"{}\".\n",
        set.bound_to,
        set.path.display(),
        set.key_ref
    );
    if set.replaced == Some(ApiKeyKind::Text) {
        out.push_str(
            "The old key was written in config.toml as text, and may still be in backups and \
             copies of it: rotate it (issue a new one and revoke the old one).\n",
        );
    }
    if !set.shadowed.is_empty() {
        out.push_str(&format!(
            "{table} also sets {}; api_key comes first, so {} not used while api_key is set.\n",
            set.shadowed.join(" and "),
            if set.shadowed.len() == 1 {
                "it is"
            } else {
                "they are"
            }
        ));
    }
    if let Some(Err(e)) = &set.old_key_deleted {
        out.push_str(&format!(
            "The key the old ref named stays in the credential store, unused: {e}\n"
        ));
    }
    out
}

async fn run_remove_api_key(slot: ModelKeySlot) -> Result<()> {
    let removed = xai_grok_shell::util::config::remove_model_api_key(slot.clone()).await?;
    print!("{}", remove_summary(&slot, &removed));
    Ok(())
}

fn remove_summary(slot: &ModelKeySlot, removed: &ModelKeyRemoved) -> String {
    let table = slot.display();
    let path = removed.path.display();
    let Some(kind) = removed.removed else {
        return format!("{table} in {path} has no api_key; nothing was changed.\n");
    };
    let mut out = format!(
        "Removed the api_key of {table} ({}) from {path}.\n",
        kind.describe()
    );
    match &removed.stored_key_deleted {
        Some(Ok(true)) => out.push_str("Its key was deleted from the credential store.\n"),
        Some(Ok(false)) => {
            out.push_str("The credential store held no key of this table under that ref.\n");
        }
        Some(Err(e)) => out.push_str(&format!(
            "Its key stays in the credential store, unused: {e}\n"
        )),
        None => {}
    }
    out
}

// ── migrate ──────────────────────────────────────────────────────────

/// `SERVER:N` of `--arg`.
fn arg_selection(text: &str) -> Result<McpValueName, String> {
    let (server, position) = selection_parts(text, "SERVER:N")?;
    let position = position
        .parse::<usize>()
        .ok()
        .filter(|position| *position > 0)
        .ok_or_else(|| format!("'{position}' is not an argument position counted from 1"))?;
    Ok(McpValueName {
        server,
        place: RefPlace::Arg(position),
    })
}

/// `SERVER:PARAM` of `--query`.
fn query_selection(text: &str) -> Result<McpValueName, String> {
    let (server, param) = selection_parts(text, "SERVER:PARAM")?;
    Ok(McpValueName {
        server,
        place: RefPlace::Query(param.to_owned()),
    })
}

/// The server and the place of a selection, split at its last `:`.
fn selection_parts<'a>(text: &'a str, shape: &str) -> Result<(String, &'a str), String> {
    match text.rsplit_once(':') {
        Some((server, place)) if !server.is_empty() && !place.is_empty() => {
            Ok((server.to_owned(), place))
        }
        _ => Err(format!("expected {shape}")),
    }
}

/// One config file migrate went through.
struct MigratedFile {
    path: PathBuf,
    migration: McpSecretsMigration,
    tracked_by_git: bool,
}

async fn run_migrate(scope: Option<McpScope>, selections: &[McpValueName]) -> Result<()> {
    let cwd = current_dir_or_exit();
    let mut files = Vec::new();
    if scope != Some(McpScope::Project) {
        files.push(xai_grok_shell::util::config::user_config_path());
    }
    if scope != Some(McpScope::User) {
        files.extend(xai_grok_shell::config::find_project_configs(&cwd));
    }
    if !selections.is_empty() {
        let mut defined = std::collections::BTreeSet::new();
        for path in files.iter().filter(|path| path.is_file()) {
            defined.extend(
                xai_grok_shell::util::config::mcp_server_names_at(path)
                    .map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?,
            );
        }
        let unknown: Vec<String> = selections
            .iter()
            .filter(|selection| !defined.contains(&selection.server))
            .map(McpValueName::qualified)
            .collect();
        if !unknown.is_empty() {
            bail!(
                "no config file this command reads defines the server of {}; nothing was changed",
                unknown.join(", ")
            );
        }
    }
    let mut migrated = Vec::new();
    for path in files {
        if !path.is_file() {
            continue;
        }
        let migration = xai_grok_shell::util::config::migrate_mcp_secrets_at(&path, selections)
            .await
            .map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;
        let tracked_by_git =
            !migration.moved.is_empty() && is_tracked_by_git(&path, scope_of(&path));
        migrated.push(MigratedFile {
            path,
            migration,
            tracked_by_git,
        });
    }
    let model_keys = if scope == Some(McpScope::Project) {
        Ok(None)
    } else {
        xai_grok_shell::util::config::migrate_model_keys()
            .await
            .map(Some)
    };
    let foreign = {
        let cwd = cwd.clone();
        tokio::task::spawn_blocking(move || foreign_plaintext(&cwd)).await?
    };
    match model_keys {
        Ok(model_keys) => {
            print!(
                "{}",
                migrate_summary(&migrated, model_keys.as_ref(), &foreign)
            );
            Ok(())
        }
        Err(e) => {
            // The MCP values moved before the failure are still listed: each must be rotated.
            if migrated.iter().any(|file| !file.migration.moved.is_empty()) {
                print!("{}", migrate_summary(&migrated, None, &foreign));
            }
            bail!(
                "{}: {e}",
                xai_grok_shell::util::config::user_config_path().display()
            )
        }
    }
}

fn scope_of(path: &Path) -> McpScope {
    if path == xai_grok_shell::util::config::user_config_path() {
        McpScope::User
    } else {
        McpScope::Project
    }
}

/// Whether git tracks the project file at `path`: its old text is then in the repository history.
fn is_tracked_by_git(path: &Path, scope: McpScope) -> bool {
    if scope == McpScope::User {
        return false;
    }
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return false;
    };
    std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["ls-files", "--error-unmatch", "--"])
        .arg(name)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// Literal values of servers whose definitions come from files other tools own.
fn foreign_plaintext(cwd: &Path) -> Vec<(String, &'static str, Vec<String>)> {
    let described = xai_grok_shell::util::config::configured_mcp_server_values(
        cwd,
        &xai_grok_tools::types::compat::CompatConfig::default(),
        Some(&xai_grok_shell::util::config::load_cli_plugin_registry(cwd)),
    );
    let mut foreign: Vec<(String, &'static str, Vec<String>)> = described
        .into_iter()
        .filter_map(|(server, values)| {
            let owner = match values.origin {
                SecretOrigin::UserToml | SecretOrigin::ProjectToml { .. } => return None,
                SecretOrigin::Plugin { .. } => "a plugin",
                SecretOrigin::McpJson => ".mcp.json",
                SecretOrigin::ClaudeJson => "~/.claude.json",
                SecretOrigin::Cursor => "Cursor's mcp.json",
                SecretOrigin::Client => return None,
            };
            let findings = xai_grok_shell::mcp_doctor::target_findings(&values.target);
            let names: Vec<String> = values
                .values
                .into_iter()
                .filter(|value| value.plaintext)
                .map(|value| value.name)
                .chain(findings.iter().map(TargetFinding::label))
                .collect();
            (!names.is_empty()).then_some((server, owner, names))
        })
        .collect();
    foreign.sort();
    foreign
}

fn qualified(names: &[McpValueName]) -> String {
    names
        .iter()
        .map(McpValueName::qualified)
        .collect::<Vec<_>>()
        .join(", ")
}

/// How to move what a finding names out of the file, or why it cannot be stored.
fn migrate_hint(server: &str, finding: &TargetFinding) -> String {
    match &finding.place {
        TargetPlace::Arg(position) => format!("move it with --arg {server}:{position}"),
        TargetPlace::Query(param) => format!("move it with --query {server}:{param}"),
        TargetPlace::Password => {
            "a URL password cannot be stored; send it as an Authorization header".to_owned()
        }
        TargetPlace::Path => "a token in the URL path cannot be stored; send it in a header if \
                              the server takes one"
            .to_owned(),
        TargetPlace::Text => {
            "the URL does not parse; send the token in a header if the server takes one".to_owned()
        }
    }
}

fn model_keys_summary(keys: &ModelKeysMigration) -> String {
    let path = keys.path.display();
    let mut out = String::new();
    for (slot, bound_to) in &keys.moved {
        out.push_str(&format!(
            "{path}: moved the API key of {} into the credential store, bound to {bound_to}\n",
            slot.display()
        ));
    }
    for (slot, skip) in &keys.skipped {
        out.push_str(&format!(
            "{path}: left the api_key of {} as text: {}\n",
            slot.display(),
            skip.describe()
        ));
    }
    out
}

fn plural(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

/// What migrate tells the user: what moved where, what stayed and why, and that every moved value
/// was on disk in plain text and must be rotated.
fn migrate_summary(
    files: &[MigratedFile],
    model_keys: Option<&ModelKeysMigration>,
    foreign: &[(String, &'static str, Vec<String>)],
) -> String {
    let mut out = String::new();
    let mut moved_total = 0;
    for file in files {
        let McpSecretsMigration {
            moved,
            skipped,
            flagged,
        } = &file.migration;
        if !moved.is_empty() {
            moved_total += moved.len();
            out.push_str(&format!(
                "{}: moved {} into the credential store: {}\n",
                file.path.display(),
                plural(moved.len(), "value", "values"),
                qualified(moved)
            ));
        }
        for (value, skip) in skipped {
            out.push_str(&format!(
                "{}: left {} as text: {}\n",
                file.path.display(),
                value.qualified(),
                skip.describe()
            ));
        }
        for (server, finding) in flagged {
            out.push_str(&format!(
                "{}: {server} {} looks like a secret: {}\n",
                file.path.display(),
                finding.label(),
                migrate_hint(server, finding)
            ));
        }
    }
    if let Some(keys) = model_keys {
        moved_total += keys.moved.len();
        out.push_str(&model_keys_summary(keys));
    }
    if moved_total == 0
        && files
            .iter()
            .all(|file| file.migration.skipped.is_empty() && file.migration.flagged.is_empty())
        && model_keys.is_none_or(|keys| keys.skipped.is_empty())
    {
        out.push_str("No secret value is written as text in the agent's config files.\n");
    }
    for (server, owner, names) in foreign {
        out.push_str(&format!(
            "{server} ({owner}): {} written as text there; that file is not changed: {}\n",
            plural(names.len(), "value is", "values are"),
            names.join(", ")
        ));
    }
    if moved_total > 0 {
        out.push_str(
            "\nThese values were stored on disk in plain text, and may still be in backups and \
             copies of those files: rotate them (issue new ones and revoke the old ones).\n",
        );
        for file in files.iter().filter(|file| file.tracked_by_git) {
            out.push_str(&format!(
                "{} of them {} in {}, which git tracks: the old text stays in its history.\n",
                file.migration.moved.len(),
                if file.migration.moved.len() == 1 {
                    "is"
                } else {
                    "are"
                },
                file.path.display()
            ));
        }
    }
    out
}

// ── rekey ────────────────────────────────────────────────────────────

async fn run_rekey() -> Result<()> {
    let store = open_store().await?;
    let home = store.home().to_path_buf();
    let rekeyed = tokio::task::spawn_blocking(move || store.rekey()).await??;
    println!("{}", rekey_message(rekeyed, &home));
    Ok(())
}

fn rekey_message(rekeyed: Rekeyed, home: &Path) -> String {
    match rekeyed {
        Rekeyed::NoStore => format!(
            "{} has no encrypted credential store; nothing to rekey.",
            home.display()
        ),
        Rekeyed::AlreadyCurrent => {
            "The credential store already uses this agent home's keychain key.".to_owned()
        }
        Rekeyed::Rekeyed => "The credential store now uses this agent home's keychain key; its \
             sign-ins and secret values are kept. Restart agents that are running."
            .to_owned(),
    }
}

// ── reset ────────────────────────────────────────────────────────────

/// Where the reset confirmation comes from.
trait Confirm {
    fn is_terminal(&self) -> bool;
    /// Show `question` and read one answer line.
    fn ask(&mut self, question: &str) -> std::io::Result<String>;
}

impl Confirm for Terminal {
    fn is_terminal(&self) -> bool {
        ValueInput::is_terminal(self)
    }

    fn ask(&mut self, question: &str) -> std::io::Result<String> {
        use std::io::Write as _;
        let mut stderr = std::io::stderr();
        write!(stderr, "{question} [y/N] ")?;
        stderr.flush()?;
        let mut answer = String::new();
        std::io::stdin().read_line(&mut answer)?;
        Ok(answer)
    }
}

/// `--yes`, or a "y" typed at a terminal. Without a terminal and without `--yes` nothing is
/// deleted.
fn reset_confirmed(yes: bool, home: &Path, input: &mut dyn Confirm) -> Result<bool> {
    if yes {
        return Ok(true);
    }
    if !input.is_terminal() {
        bail!(
            "`mlx agent secrets reset` deletes every MCP sign-in, secret value and model API key \
             in the encrypted credential store; pass --yes to confirm"
        );
    }
    let answer = input.ask(&format!(
        "Delete the encrypted credential store of {} (credentials.enc, the copies set aside \
         beside it, and its keychain key)? Every MCP sign-in, secret value and model API key in \
         it is lost.",
        home.display()
    ))?;
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

async fn run_reset(yes: bool, input: &mut dyn Confirm) -> Result<()> {
    let store = open_store().await?;
    if !reset_confirmed(yes, store.home(), input)? {
        println!("Nothing was deleted.");
        return Ok(());
    }
    let home = store.home().to_path_buf();
    let report = tokio::task::spawn_blocking(move || store.reset()).await??;
    print!("{}", reset_summary(&report, &home));
    Ok(())
}

/// What reset deleted, what it could not check, and what it kept. Asks for new sign-ins only when
/// `credentials.enc` itself was deleted.
fn reset_summary(report: &ResetReport, home: &Path) -> String {
    let item = format!(
        "service \"{}\", account \"{}\"",
        xai_grok_secrets::os::KEY_SERVICE,
        report.key_account
    );
    let mut out = String::new();
    match (report.removed.is_empty(), &report.key) {
        (true, KeyReset::NotFound) => out.push_str(&format!(
            "Nothing to reset: {} has no encrypted credential store and the system keychain has \
             no key item for it.\n",
            home.display()
        )),
        (true, KeyReset::Unavailable(UnavailableReason::Platform)) => out.push_str(&format!(
            "Nothing to reset: {} has no encrypted credential store.\n",
            home.display()
        )),
        (true, _) => out.push_str(&format!(
            "{} has no encrypted credential store to delete.\n",
            home.display()
        )),
        (false, _) => {
            for path in &report.removed {
                out.push_str(&format!("Deleted {}\n", path.display()));
            }
        }
    }
    match &report.key {
        KeyReset::Deleted => out.push_str(&format!("Deleted the keychain key item ({item}).\n")),
        KeyReset::NotFound if !report.removed.is_empty() => {
            out.push_str(&format!("There was no keychain key item ({item}).\n"));
        }
        KeyReset::NotFound | KeyReset::Unavailable(UnavailableReason::Platform) => {}
        KeyReset::Unavailable(reason) => out.push_str(&format!(
            "The keychain key item ({item}) could not be checked: {}; if it exists, delete it \
             with the system keychain app.\n",
            reason.describe()
        )),
        KeyReset::Failed(e) => out.push_str(&format!(
            "The keychain key item ({item}) could not be checked: {e}.\n"
        )),
    }
    if let Some(kept) = &report.kept {
        out.push_str(&format!(
            "Kept {}, the file store this process uses: its MCP sign-ins, secret values and \
             model API keys are unchanged.\n",
            kept.display()
        ));
    }
    let store_deleted = report.removed.iter().any(|path| {
        path.file_name() == Some(std::ffi::OsStr::new(xai_grok_secrets::ENCRYPTED_FILE))
    });
    if store_deleted {
        out.push_str(
            "Sign in to MCP servers again and set their secret values again (mlx agent mcp add), \
             and the model API keys (mlx agent secrets set-api-key).\n",
        );
    }
    out
}

#[cfg(test)]
#[path = "secrets_cmd_tests.rs"]
mod tests;
