//! `mlx agent mcp`: manage MCP server configurations from the command line.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use clap::{Subcommand, ValueEnum};
use xai_grok_config::mcp_servers::{
    ConfiguredValueKind, RefPlace, SecretRef, SecretRefKind, ValueClass, WrittenTarget,
    decode_query_value, literal_value, query_pairs_raw, replace_query_values, value_stays_literal,
    variable_set_here,
};
use xai_grok_secrets::Zeroizing;
use xai_grok_shell::mcp_doctor::{TargetFinding, TargetPlace};
use xai_grok_shell::util::config::{
    McpServerConfig, McpServerTransportConfig, McpServerUpsert, McpValueEdit,
};

use crate::util::display_user_grok_path;

#[path = "mcp_secrets_cmd.rs"]
mod secrets;

const ADD_AFTER_HELP: &str = "\
Examples:
  # Add a stdio server (everything after -- is the server command)
  mlx agent mcp add xcode -- xcrun mcpbridge

  # Add a stdio server with a secret; -e KEY with no value asks for it without showing it,
  # and the value goes to the credential store (config.toml gets a secret: ref)
  mlx agent mcp add github -e GITHUB_TOKEN -- npx -y @modelcontextprotocol/server-github

  # The same, with the value read from stdin
  printf %s \"$TOKEN\" | mlx agent mcp add github -e GITHUB_TOKEN --secret-stdin -- npx -y @modelcontextprotocol/server-github

  # A value that is not secret goes into config.toml as it is
  mlx agent mcp add postgres --env-plain PGAPPNAME=mlx-agent -- npx -y @modelcontextprotocol/server-postgres postgres://localhost/mydb

  # Store an argument (counted from 1 after the command) in the credential store; an empty
  # argument asks for it unseen. The server then runs in the folder of its config file.
  mlx agent mcp add postgres --secret-arg 3 -- npx -y @modelcontextprotocol/server-postgres ''

  # Store a URL query value; an empty ?api_key= asks for it unseen
  mlx agent mcp add --transport http search 'https://mcp.example.com/mcp?api_key=' --secret-query api_key

  # Add a remote HTTP server
  mlx agent mcp add --transport http sentry https://mcp.sentry.dev/mcp

  # Add a remote server with an authentication header (stored like -e values; prompted when
  # only the name is given)
  mlx agent mcp add --transport http api https://mcp.example.com/mcp --header Authorization

  # Add to the project config (./.mlx-agent/config.toml, local to this folder) instead of the user config
  mlx agent mcp add --scope project github -- npx -y @modelcontextprotocol/server-github";

#[derive(Debug, clap::Args, Clone)]
pub struct McpArgs {
    #[command(subcommand)]
    pub command: McpCommand,
}

/// Transport used to communicate with an MCP server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum McpTransport {
    /// Launch a local process and communicate over stdin/stdout
    Stdio,
    /// Connect to a remote server over streamable HTTP
    Http,
    /// Connect to a remote server over Server-Sent Events
    Sse,
}

/// Which config file an MCP server definition is written to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum McpScope {
    /// `config.toml` in the agent home, available in all your projects
    User,
    /// `./.mlx-agent/config.toml`, local to this folder
    Project,
}

impl McpScope {
    fn label(self) -> &'static str {
        match self {
            McpScope::User => "user",
            McpScope::Project => "project",
        }
    }
}

#[derive(Debug, Subcommand, Clone)]
pub enum McpCommand {
    /// List configured MCP servers
    List {
        /// Emit machine-readable JSON output. Env and header values are described, not printed.
        #[arg(long)]
        json: bool,
        /// With --json, also print the env and header values config.toml holds as text. Stored
        /// secrets and values taken from environment variables are never printed.
        #[arg(long, requires = "json")]
        show_values: bool,
    },
    /// Add or update an MCP server
    Add(Box<AddArgs>),
    /// Remove an MCP server
    Remove {
        /// Server name to remove
        name: String,

        /// Config to remove from. When omitted, all scopes are searched.
        #[arg(short = 's', long, value_enum)]
        scope: Option<McpScope>,

        /// Remove only the sign-ins a removed server left in the credential store (its config
        /// entry is already gone). Refused while any config of this folder defines the name.
        #[arg(long, conflicts_with = "scope")]
        leftover_sign_ins: bool,
    },
    /// Enable an MCP server
    Enable {
        /// Server name
        name: String,
    },
    /// Disable an MCP server
    Disable {
        /// Server name
        name: String,
    },
    /// Manage the MCP secret values in the credential store
    Secrets {
        #[command(subcommand)]
        command: secrets::SecretsCommand,
    },
    /// Diagnose MCP server configuration and connectivity
    Doctor {
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
        /// Server name to check
        name: Option<String>,
    },
}

// Everything `mcp add` accepts, before validation; `resolve_add` turns it into a transport config
#[derive(Debug, clap::Args, Clone)]
#[command(after_help = ADD_AFTER_HELP)]
pub struct AddArgs {
    /// Server name
    name: String,

    /// Command to launch (stdio) or URL to connect to (http, sse)
    #[arg(value_name = "COMMAND_OR_URL", group = "source")]
    command_or_url: Option<String>,

    /// Arguments passed to the server command.
    /// Place them after `--` so flags such as `-y` are passed to the server instead of mlx-agent.
    #[arg(value_name = "ARGS")]
    args: Vec<String>,

    /// Transport type. Defaults to stdio, or to http when the positional argument is an http(s):// URL.
    #[arg(short = 't', long, value_enum)]
    transport: Option<McpTransport>,

    /// Config to write to: user (~/.mlx-agent/config.toml) or project (./.mlx-agent/config.toml)
    #[arg(short = 's', long, value_enum, default_value = "user")]
    scope: McpScope,

    /// Environment variable for the server process, stored in the credential store (repeatable).
    /// KEY alone asks for the value without showing it.
    #[arg(short = 'e', long = "env", value_name = "KEY[=VALUE]")]
    env: Vec<String>,

    /// Environment variable written into config.toml as it is (repeatable)
    #[arg(long = "env-plain", value_name = "KEY=VALUE")]
    env_plain: Vec<String>,

    /// HTTP header for remote servers, stored in the credential store (repeatable).
    /// NAME alone asks for the value without showing it.
    #[arg(short = 'H', long = "header", value_name = "NAME[: VALUE]")]
    header: Vec<String>,

    /// HTTP header written into config.toml as it is (repeatable)
    #[arg(long = "header-plain", value_name = "NAME: VALUE")]
    header_plain: Vec<String>,

    /// Store argument N (counted from 1 after the command) in the credential store; config.toml
    /// gets a secret: ref in its place (repeatable; stdio). An empty argument ('') asks for the
    /// value without showing it.
    #[arg(long = "secret-arg", value_name = "N")]
    secret_arg: Vec<usize>,

    /// Store the value of the URL query parameter PARAM in the credential store; the URL gets a
    /// secret: ref in its place (repeatable; http, sse). An empty or bare ?PARAM asks for the
    /// value without showing it.
    #[arg(long = "secret-query", value_name = "PARAM")]
    secret_query: Vec<String>,

    /// Read the value of the one -e KEY, -H NAME, --secret-arg or --secret-query given without a
    /// value from stdin
    #[arg(long)]
    secret_stdin: bool,

    /// Legacy alias for the positional command argument
    #[arg(long, hide = true, group = "source")]
    command: Option<String>,
    /// Legacy companion to --command
    #[arg(long = "args", hide = true, num_args = 1.., requires = "command")]
    legacy_args: Vec<String>,
    /// Legacy alias for adding a remote server by URL
    #[arg(long, hide = true, group = "source")]
    url: Option<String>,
    /// Legacy transport type for --url servers
    #[arg(long = "type", hide = true)]
    transport_type: Option<String>,
}

pub async fn run(mcp_args: McpArgs) -> Result<()> {
    let result = match mcp_args.command {
        McpCommand::List { json, show_values } => run_list(json, show_values).await,
        McpCommand::Add(args) => run_add(*args).await,
        McpCommand::Remove {
            name,
            leftover_sign_ins: true,
            ..
        } => run_remove_leftover_sign_ins(&name).await,
        McpCommand::Remove { name, scope, .. } => run_remove(&name, scope).await,
        McpCommand::Enable { name } => run_set_enabled(&name, true).await,
        McpCommand::Disable { name } => run_set_enabled(&name, false).await,
        McpCommand::Secrets { command } => secrets::run(command).await,
        McpCommand::Doctor { json, name } => run_doctor(json, name).await,
    };
    print_store_notices();
    result
}

/// What the credential store this command opened did that the user has not been told yet, on
/// stderr: stdout is the command's own output, which scripts read.
pub fn print_store_notices() {
    for notice in xai_grok_mcp::credentials::take_store_notices() {
        crate::best_effort_stderr::eprint_line(&notice.to_string());
    }
}

async fn run_list(json: bool, show_values: bool) -> Result<()> {
    // Include project-scoped servers (nearest definition wins), matching what a session started in this directory would load from config.toml files
    let cwd = current_dir_or_exit();
    let servers = xai_grok_shell::util::config::load_mcp_server_configs_with_project(&cwd);
    let disabled = xai_grok_shell::util::config::disabled_mcp_server_names(&cwd);
    // `mcp_doctor::policy_subjects` judges this same TOML walk (plus the doctor-only `.mcp.json`
    // and plugin legs), so every server listed here has a verdict; the rule itself is the merge's.
    let blocked = xai_grok_shell::mcp_doctor::policy_blocked_servers(&cwd);

    if json {
        let described = {
            let cwd = cwd.clone();
            tokio::task::spawn_blocking(move || {
                xai_grok_shell::util::config::configured_toml_mcp_server_values(&cwd)
            })
            .await?
        };
        let written = xai_grok_shell::extensions::mcp::written_servers(&described).await;
        let payload: serde_json::Value = servers
            .iter()
            .map(|(name, (config, scope))| {
                let mut entry = list_json_config(
                    config,
                    written
                        .get(name)
                        .map(|server| server.rows.as_slice())
                        .unwrap_or_default(),
                    show_values,
                );
                if let Some(obj) = entry.as_object_mut() {
                    obj.insert("name".into(), serde_json::Value::String(name.clone()));
                    obj.insert("scope".into(), serde_json::Value::String(scope.to_string()));
                    obj.insert(
                        "enabled".into(),
                        serde_json::Value::Bool(!disabled.contains(name)),
                    );
                    if let Some(reason) = blocked.get(name) {
                        obj.insert(
                            "blocked_reason".into(),
                            serde_json::Value::String(reason.to_string()),
                        );
                    }
                }
                entry
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&payload)?);
    } else if servers.is_empty() {
        println!("No MCP servers configured. Run `mlx agent mcp add --help` to get started.");
    } else {
        for (name, (config, scope)) in &servers {
            let transport = xai_grok_shell::mcp_doctor::displayed_target(&config.written_target());
            let mut notes = Vec::new();
            if blocked.contains_key(name) {
                notes.push("blocked by organization policy");
            }
            if disabled.contains(name) {
                notes.push("disabled");
            }
            if *scope == "project" {
                notes.push("project");
            }
            let suffix = if notes.is_empty() {
                String::new()
            } else {
                format!(" ({})", notes.join(", "))
            };
            println!("  {name}: {transport}{suffix}");
        }
        let written = {
            let cwd = cwd.clone();
            tokio::task::spawn_blocking(move || {
                xai_grok_shell::util::config::own_config_plaintext_values(&cwd)
            })
            .await?
        };
        if let Some(warning) = xai_grok_shell::util::config::plaintext_values_warning(written) {
            eprintln!("\n{warning}");
        }
    }
    Ok(())
}

/// `config` for `mcp list --json`: its command, args or URL as config.toml writes them with every
/// secret-looking part replaced, and its env (stdio) or headers (HTTP) as `rows`, which say what
/// each value is. With `show_values`, the command, args and URL are printed as written and a
/// literal row also carries the text config.toml holds; a stored secret or a value from an
/// environment variable is never printed.
fn list_json_config(
    config: &McpServerConfig,
    rows: &[xai_grok_shell::extensions::mcp::McpValueEntry],
    show_values: bool,
) -> serde_json::Value {
    let mut entry = serde_json::to_value(config).unwrap_or_default();
    let Some(obj) = entry.as_object_mut() else {
        return entry;
    };
    obj.remove("env");
    obj.remove("headers");
    let target = config.written_target();
    let shown = if show_values {
        target
    } else {
        xai_grok_shell::mcp_doctor::redacted_target(&target)
    };
    match shown {
        WrittenTarget::Command { command, args } => {
            obj.insert("command".into(), serde_json::Value::String(command));
            obj.insert("args".into(), serde_json::json!(args));
        }
        WrittenTarget::Url(url) => {
            obj.insert("url".into(), serde_json::Value::String(url));
        }
    }
    let (field, values) = match &config.transport {
        McpServerTransportConfig::Stdio { env, .. } => ("env", env),
        McpServerTransportConfig::StreamableHttp { headers, .. } => ("headers", headers),
    };
    if rows.is_empty() {
        return entry;
    }
    let described = rows
        .iter()
        .map(|row| {
            let mut described = serde_json::to_value(row).unwrap_or_default();
            if show_values
                && row.kind == ConfiguredValueKind::Literal.as_str()
                && let Some(value) = values.as_ref().and_then(|values| values.get(&row.name))
                && let Some(described) = described.as_object_mut()
            {
                described.insert("value".into(), serde_json::Value::String(value.clone()));
            }
            described
        })
        .collect();
    obj.insert(field.into(), serde_json::Value::Array(described));
    entry
}

/// One env or header value as `mcp add` got it.
enum CliValue {
    /// Given on the command line; stored in the credential store.
    Secret(Zeroizing<String>),
    /// Written into config.toml as it is.
    Plain(String),
    /// Named without a value: read without echo, or from stdin with `--secret-stdin`.
    Missing,
}

impl std::fmt::Debug for CliValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            CliValue::Secret(_) => "Secret(<redacted>)",
            CliValue::Plain(_) => "Plain(<redacted>)",
            CliValue::Missing => "Missing",
        })
    }
}

#[derive(Debug)]
struct ResolvedAdd {
    /// Transport the request resolved to; drives the summary wording.
    kind: McpTransport,
    /// Without env or headers: those are in `values`.
    transport: McpServerTransportConfig,
    /// Env (stdio) or header (HTTP) values by name.
    values: BTreeMap<String, CliValue>,
    /// Arguments and URL query values to store; `transport` holds them empty.
    targets: Vec<(RefPlace, CliValue)>,
    warnings: Vec<String>,
}

/// Where values named without one come from.
trait ValueInput {
    /// Whether a person is at the terminal to type a value.
    fn is_terminal(&self) -> bool;
    /// Ask for `name`'s value without echoing it.
    fn prompt(&mut self, name: &str) -> std::io::Result<Zeroizing<String>>;
    /// All of stdin, less one trailing newline.
    fn read_stdin(&mut self) -> std::io::Result<Zeroizing<String>>;
}

struct Terminal;

impl ValueInput for Terminal {
    fn is_terminal(&self) -> bool {
        use std::io::IsTerminal as _;
        std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
    }

    fn prompt(&mut self, name: &str) -> std::io::Result<Zeroizing<String>> {
        read_hidden_line(&format!("Value for {name} (not shown)"))
    }

    fn read_stdin(&mut self) -> std::io::Result<Zeroizing<String>> {
        use std::io::Read as _;
        let mut bytes = Zeroizing::new(Vec::with_capacity(4096));
        std::io::stdin().read_to_end(&mut bytes)?;
        let text = std::str::from_utf8(&bytes).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, "stdin is not UTF-8 text")
        })?;
        let text = text
            .strip_suffix("\r\n")
            .or_else(|| text.strip_suffix('\n'))
            .unwrap_or(text);
        Ok(Zeroizing::new(text.to_owned()))
    }
}

/// Read one line from the terminal in raw mode, echoing nothing.
fn read_hidden_line(label: &str) -> std::io::Result<Zeroizing<String>> {
    use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
    use std::io::Write as _;

    struct RawMode;
    impl Drop for RawMode {
        fn drop(&mut self) {
            let _ = crossterm::terminal::disable_raw_mode();
        }
    }

    let cancelled = || std::io::Error::new(std::io::ErrorKind::Interrupted, "cancelled");
    let mut stderr = std::io::stderr();
    write!(stderr, "{label}: ")?;
    stderr.flush()?;
    crossterm::terminal::enable_raw_mode()?;
    let raw = RawMode;
    // Sized up front so typing does not leave grown-and-freed copies of the value behind.
    let mut value = Zeroizing::new(String::with_capacity(4096));
    loop {
        match crossterm::event::read()? {
            Event::Key(key) if key.kind != KeyEventKind::Release => match key.code {
                KeyCode::Enter => break,
                KeyCode::Esc => return Err(cancelled()),
                KeyCode::Char('c' | 'd') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    return Err(cancelled());
                }
                KeyCode::Backspace => {
                    value.pop();
                }
                KeyCode::Char(c) => value.push(c),
                _ => {}
            },
            Event::Paste(text) => value.push_str(&text),
            _ => {}
        }
    }
    drop(raw);
    writeln!(stderr)?;
    Ok(value)
}

/// Fill every [`CliValue::Missing`] of `values` and `targets`: one from stdin with
/// `--secret-stdin`, else each from a no-echo prompt at a terminal. Errors name keys and places,
/// never values.
fn fill_missing_values(
    values: &mut BTreeMap<String, CliValue>,
    targets: &mut [(RefPlace, CliValue)],
    secret_stdin: bool,
    input: &mut dyn ValueInput,
) -> Result<()> {
    let mut missing: Vec<(String, &mut CliValue)> = values
        .iter_mut()
        .map(|(key, value)| (key.clone(), value))
        .chain(
            targets
                .iter_mut()
                .map(|(place, value)| (place.label(), value)),
        )
        .filter(|(_, value)| matches!(value, CliValue::Missing))
        .collect();
    let names = missing
        .iter()
        .map(|(name, _)| name.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    if secret_stdin {
        let [(key, slot)] = missing.as_mut_slice() else {
            bail!(
                "--secret-stdin reads one value, for the one -e KEY, -H NAME, --secret-arg or \
                 --secret-query given without a value; {} name(s) have none{}",
                missing.len(),
                if missing.is_empty() {
                    String::new()
                } else {
                    format!(": {names}")
                }
            );
        };
        let value = input
            .read_stdin()
            .map_err(|e| anyhow::anyhow!("could not read the value of {key} from stdin: {e}"))?;
        if value.is_empty() {
            bail!("stdin gave no value for {key}");
        }
        **slot = CliValue::Secret(value);
        return Ok(());
    }
    if missing.is_empty() {
        return Ok(());
    }
    if !input.is_terminal() {
        bail!(
            "No value for {names}: pass KEY=VALUE, --secret-stdin, or run in a terminal to type it \
             unseen"
        );
    }
    for (key, slot) in missing {
        let value = input
            .prompt(&key)
            .map_err(|e| anyhow::anyhow!("no value read for {key}: {e}"))?;
        if value.is_empty() {
            bail!("No value entered for {key}");
        }
        *slot = CliValue::Secret(value);
    }
    Ok(())
}

async fn run_add(args: AddArgs) -> Result<()> {
    let mut resolved = resolve_add(&args)?;
    for warning in &resolved.warnings {
        eprintln!("{warning}");
    }
    if resolved
        .values
        .values()
        .chain(resolved.targets.iter().map(|(_, value)| value))
        .any(|value| matches!(value, CliValue::Secret(_)))
    {
        eprintln!(
            "note: a value given on the command line can stay in your shell history; pass -e KEY \
             or -H NAME with no value, or an empty argument or query value, to type it unseen"
        );
    }
    fill_missing_values(
        &mut resolved.values,
        &mut resolved.targets,
        args.secret_stdin,
        &mut Terminal,
    )?;

    let name = &args.name;
    let kind = match resolved.kind {
        McpTransport::Stdio => "stdio",
        McpTransport::Http => "HTTP",
        McpTransport::Sse => "SSE",
    };
    let config = added_server(resolved.transport);

    // Policy check BEFORE persist (the same gate as the TUI Add): a denied
    // server must not be written under a success message.
    let cwd = current_dir_or_exit();
    let write_scope = match args.scope {
        McpScope::User => xai_grok_shell::mcp_doctor::McpWriteScope::User,
        McpScope::Project => xai_grok_shell::mcp_doctor::McpWriteScope::Project,
    };
    if let Some(refusal) =
        xai_grok_shell::mcp_doctor::policy_add_refusal(&cwd, name, &config, write_scope)
    {
        eprintln!("{refusal}");
        std::process::exit(1);
    }

    let path = scope_target(args.scope);
    let (upsert, stored) = into_upsert(config, resolved.values, resolved.targets);
    let written = xai_grok_shell::util::config::upsert_mcp_server_at(&path, name, upsert).await?;
    let target = written.written_target();
    let shown = xai_grok_shell::mcp_doctor::displayed_target(&target);
    let summary = match &target {
        WrittenTarget::Command { .. } => {
            format!("{kind} MCP server '{name}' with command: {shown}")
        }
        WrittenTarget::Url(_) => format!("{kind} MCP server '{name}' with URL: {shown}"),
    };
    println!("Added {summary} to {} config", args.scope.label());
    if !stored.is_empty() {
        println!("Stored in the credential store: {}", stored.join(", "));
    }
    println!("File modified: {}", scope_display(args.scope, &path));
    for finding in xai_grok_shell::mcp_doctor::target_findings(&target) {
        eprintln!("{}", add_hint(&finding));
    }
    Ok(())
}

/// What `mcp add` says about a part of the server it wrote that looks like a secret.
fn add_hint(finding: &TargetFinding) -> String {
    let how = match &finding.place {
        TargetPlace::Arg(position) => {
            format!("add the server again with --secret-arg {position} to store it")
        }
        TargetPlace::Query(param) => {
            format!("add the server again with --secret-query {param} to store it")
        }
        TargetPlace::Password => "a URL password cannot be stored; send it as an Authorization \
                                  header (-H) instead"
            .to_owned(),
        TargetPlace::Path => "a token in the URL path cannot be stored; send it in a header (-H) \
                              if the server takes one"
            .to_owned(),
        TargetPlace::Text => {
            "the URL does not parse; send the token in a header (-H) if the server takes one"
                .to_owned()
        }
    };
    format!(
        "note: {} looks like a secret and is written in config.toml as text: {how}",
        finding.label()
    )
}

/// The definition `mcp add` writes for `transport`.
fn added_server(transport: McpServerTransportConfig) -> McpServerConfig {
    McpServerConfig {
        transport,
        enabled: true,
        oauth: None,
        setup: None,
        startup_timeout_sec: None,
        tool_timeout_sec: None,
        tool_timeouts: None,
        expose_image_base64: None,
    }
}

/// Refuse values to store when the server has no fixed destination to bind them to, before one is
/// asked for or anything is written. Names keys only.
fn check_secret_destination(name: &str, resolved: &ResolvedAdd) -> Result<()> {
    let keys: Vec<String> = resolved
        .values
        .iter()
        .filter(|(_, value)| !matches!(value, CliValue::Plain(_)))
        .map(|(key, _)| key.clone())
        .chain(resolved.targets.iter().map(|(place, _)| place.label()))
        .collect();
    if keys.is_empty()
        || added_server(resolved.transport.clone())
            .secret_dest(name)
            .is_some()
    {
        return Ok(());
    }
    let keys = keys.join(", ");
    match &resolved.transport {
        McpServerTransportConfig::Stdio { command, .. } => bail!(
            "{keys} cannot be stored as a secret: the command '{command}' is a relative path, so \
             it runs whatever file is at that path in the current folder. Give the command as an \
             absolute path, or pass the value with --env-plain to write it as text."
        ),
        McpServerTransportConfig::StreamableHttp { .. } => bail!(
            "{keys} cannot be stored as a secret: the URL names no host to bind it to. Pass the \
             value with --header-plain to write it as text."
        ),
    }
}

/// The upsert for `config` and the filled `values` and `targets`, and the names and places stored
/// as secrets.
fn into_upsert(
    config: McpServerConfig,
    values: BTreeMap<String, CliValue>,
    targets: Vec<(RefPlace, CliValue)>,
) -> (McpServerUpsert, Vec<String>) {
    let mut stored = Vec::new();
    let values = values
        .into_iter()
        .filter_map(|(key, value)| {
            let edit = match value {
                CliValue::Secret(value) => {
                    stored.push(key.clone());
                    McpValueEdit::Set(value)
                }
                CliValue::Plain(value) => McpValueEdit::SetPlain(value),
                CliValue::Missing => return None,
            };
            Some((key, edit))
        })
        .collect();
    let target_secrets = targets
        .into_iter()
        .filter_map(|(place, value)| match value {
            CliValue::Secret(value) => {
                stored.push(place.label());
                Some((place, value))
            }
            CliValue::Plain(_) | CliValue::Missing => None,
        })
        .collect();
    (
        McpServerUpsert {
            config,
            values,
            target_secrets,
        },
        stored,
    )
}

/// Validate an `mcp add` request and build the transport config.
/// An explicit transport flag fully determines how `command_or_url` is interpreted.
/// Without one, a bare positional http(s):// URL is inferred to be an HTTP server; other URL-looking commands stay stdio with a warning.
fn resolve_add(args: &AddArgs) -> Result<ResolvedAdd> {
    let resolved = resolve_add_transport(args)?;
    check_secret_destination(&args.name, &resolved)?;
    Ok(resolved)
}

fn resolve_add_transport(args: &AddArgs) -> Result<ResolvedAdd> {
    validate_server_name(&args.name)?;

    // Extra args or --env mean the user is describing a command, and the legacy --command/--url flags keep their own rules
    // Only a bare positional http(s):// URL therefore triggers inference
    let inferred_http = args.transport.is_none()
        && args.url.is_none()
        && args.args.is_empty()
        && args.env.is_empty()
        && args.env_plain.is_empty()
        && args
            .command_or_url
            .as_deref()
            .is_some_and(|s| s.starts_with("http://") || s.starts_with("https://"));

    let transport = match args.transport {
        Some(t) => t,
        // The legacy --url form defaults to HTTP and honors the legacy --type flag.
        None if args.url.is_some() => match args.transport_type.as_deref() {
            Some(t) if t.eq_ignore_ascii_case("sse") => McpTransport::Sse,
            _ => McpTransport::Http,
        },
        None if inferred_http => McpTransport::Http,
        None => McpTransport::Stdio,
    };
    let explicit_transport = args.transport.is_some();

    // Legacy-flag misroutes: --url always means a remote server, and --type only modifies --url
    if args.url.is_some() && transport == McpTransport::Stdio {
        bail!(
            "--url cannot be combined with --transport stdio. For a remote server, use --transport http or --transport sse."
        );
    }
    if args.transport_type.is_some() && args.url.is_none() {
        bail!("--type is only valid together with --url. Use --transport to choose the transport.");
    }

    let server_args = if args.command.is_some() {
        &args.legacy_args
    } else {
        &args.args
    };
    // Clap's "source" group guarantees at most one of these is set.
    let source = args
        .command_or_url
        .as_deref()
        .or(args.command.as_deref())
        .or(args.url.as_deref());

    match transport {
        McpTransport::Stdio => {
            let Some(command) = source else {
                bail!(
                    "A command is required for stdio servers. Usage: mlx agent mcp add <name> -- <command> [args...]"
                );
            };
            if !args.header.is_empty() || !args.header_plain.is_empty() {
                bail!("--header can only be used with HTTP or SSE servers.");
            }
            if !args.secret_query.is_empty() {
                bail!("--secret-query can only be used with HTTP or SSE servers.");
            }
            // A KEY=value command means an env pair leaked out of -e, which takes one pair per flag (the old --env was greedy)
            if looks_like_env_pair(command) {
                let pairs: Vec<String> = args
                    .env
                    .iter()
                    .map(String::as_str)
                    .chain([command])
                    .map(|pair| match pair.split_once('=') {
                        Some((key, _)) => format!("-e {key}=…"),
                        None => format!("-e {pair}"),
                    })
                    .collect();
                bail!(
                    "Invalid command: it looks like an environment variable. Pass each variable as its own flag: {}",
                    pairs.join(" ")
                );
            }
            let values = parse_values(&args.env, &args.env_plain, ValueSyntax::Env)?;
            let mut server_args = server_args.clone();
            let targets = take_secret_args(&args.secret_arg, &mut server_args)?;

            let mut warnings = Vec::new();
            if !explicit_transport && looks_like_url(command) {
                // Suggest a command that passes URL validation even when the original lacks a scheme (e.g. localhost:3000).
                let suggested_url =
                    if command.starts_with("http://") || command.starts_with("https://") {
                        command.to_string()
                    } else {
                        format!("http://{command}")
                    };
                warnings.push(format!(
                    "Warning: '{command}' looks like a URL, but it is being added as a stdio command because --transport was not specified.\nFor a remote server, use: mlx agent mcp add --transport http {} {suggested_url}",
                    args.name
                ));
            }

            Ok(ResolvedAdd {
                kind: McpTransport::Stdio,
                transport: McpServerTransportConfig::Stdio {
                    command: command.to_string(),
                    args: server_args,
                    env: None,
                    cwd: None,
                },
                values,
                targets,
                warnings,
            })
        }
        McpTransport::Http | McpTransport::Sse => {
            let label = if transport == McpTransport::Sse {
                "sse"
            } else {
                "http"
            };
            let Some(url) = source else {
                bail!(
                    "A URL is required for {label} servers. Usage: mlx agent mcp add --transport {label} <name> <url>"
                );
            };
            if !url.starts_with("http://") && !url.starts_with("https://") {
                bail!("Invalid URL '{url}'. Server URLs must start with http:// or https://.");
            }
            if !server_args.is_empty() {
                bail!(
                    "Unexpected arguments after the URL: '{}'. HTTP and SSE servers take a single URL.",
                    server_args.join(" ")
                );
            }
            if !args.env.is_empty() || !args.env_plain.is_empty() {
                bail!("--env can only be used with stdio servers.");
            }
            if !args.secret_arg.is_empty() {
                bail!("--secret-arg can only be used with stdio servers.");
            }
            let values = parse_values(&args.header, &args.header_plain, ValueSyntax::Header)?;
            let mut url = url.to_owned();
            let targets = take_secret_queries(&args.name, &args.secret_query, &mut url)?;

            let mut warnings = Vec::new();
            if inferred_http {
                warnings.push(format!(
                    "No --transport given; '{url}' starts with http(s)://, adding as an HTTP server. Use --transport sse for an SSE server, or --transport stdio to force a stdio command."
                ));
            }

            Ok(ResolvedAdd {
                kind: transport,
                transport: McpServerTransportConfig::StreamableHttp {
                    url,
                    transport_type: (transport == McpTransport::Sse).then(|| "sse".to_string()),
                    bearer_token_env_var: None,
                    bearer_token_file: None,
                    headers: None,
                    oauth_client_id: None,
                    oauth_client_secret_env_var: None,
                    oauth_scopes: None,
                },
                values,
                targets,
                warnings,
            })
        }
    }
}

/// Take the value of each `--secret-arg` position out of `args`, leaving that argument empty for
/// the ref the upsert writes there. Errors name positions, never values.
fn take_secret_args(positions: &[usize], args: &mut [String]) -> Result<Vec<(RefPlace, CliValue)>> {
    let count = args.len();
    let mut targets: Vec<(RefPlace, CliValue)> = Vec::with_capacity(positions.len());
    for &position in positions {
        let place = RefPlace::Arg(position);
        if targets.iter().any(|(taken, _)| *taken == place) {
            bail!("--secret-arg {position} is given more than once.");
        }
        let Some(arg) = position
            .checked_sub(1)
            .and_then(|index| args.get_mut(index))
        else {
            bail!(
                "--secret-arg {position}: the command has {count} argument(s); count them from 1 \
                 after the command."
            );
        };
        let raw = Zeroizing::new(std::mem::take(arg));
        let value = target_value(&place, &raw)?;
        targets.push((place, value));
    }
    Ok(targets)
}

/// Take the value of each `--secret-query` parameter out of `url`, leaving `PARAM=` for the ref
/// the upsert writes there. Errors name parameters, never values.
fn take_secret_queries(
    server: &str,
    params: &[String],
    url: &mut String,
) -> Result<Vec<(RefPlace, CliValue)>> {
    let mut targets: Vec<(RefPlace, CliValue)> = Vec::with_capacity(params.len());
    for param in params {
        let place = RefPlace::Query(param.clone());
        if targets.iter().any(|(taken, _)| *taken == place) {
            bail!("--secret-query {param} is given more than once.");
        }
        if SecretRef::new(server, SecretRefKind::Query, param, 0).is_none() {
            bail!(
                "--secret-query {param}: a stored query value needs a parameter name of ASCII \
                 letters, digits, '-' and '_'."
            );
        }
        let written: Vec<Option<&str>> = query_pairs_raw(url)
            .into_iter()
            .filter(|pair| pair.name == param)
            .map(|pair| pair.value)
            .collect();
        let raw = match written.as_slice() {
            [value] => Zeroizing::new(value.unwrap_or_default().to_owned()),
            [] => bail!(
                "--secret-query {param}: the URL has no query parameter {param}; write it as \
                 ?{param}= to be asked for its value."
            ),
            _ => bail!(
                "--secret-query {param}: the URL has the query parameter {param} more than once."
            ),
        };
        *url = replace_query_values(url, |name, _| (name == param).then(String::new));
        let value = target_value(&place, &raw)?;
        targets.push((place, value));
    }
    Ok(targets)
}

/// What `mcp add` stores for an argument or query value written as `raw`: asked for when empty,
/// refused when it has no text of its own or a stored value would differ from what the server
/// gets (a query value is stored decoded). Errors name the place, never the value.
fn target_value(place: &RefPlace, raw: &str) -> Result<CliValue> {
    let label = place.label();
    if raw.is_empty() {
        return Ok(CliValue::Missing);
    }
    if value_stays_literal(raw) {
        bail!(
            "{label} has no value to store: it is a ${{VAR}} reference or a secret ref, which \
             config.toml keeps as it is."
        );
    }
    if matches!(ValueClass::of(raw), ValueClass::EnvFallback { .. }) {
        bail!(
            "{label} has a ${{VAR:-text}} fallback, which a stored value would not expand. Drop \
             the fallback, or leave the value as text."
        );
    }
    if let Some(variable) = variable_set_here(raw) {
        bail!(
            "{label} names an environment variable that is set here (${variable}), so the stored \
             value would differ from what the server gets. Write each $ that belongs to the value \
             as $$."
        );
    }
    let value = Zeroizing::new(literal_value(raw));
    match place {
        RefPlace::Query(_) => decode_query_value(&value)
            .map(|decoded| CliValue::Secret(Zeroizing::new(decoded)))
            .ok_or_else(|| anyhow::anyhow!("{label} is not valid percent-encoded UTF-8.")),
        RefPlace::Arg(_) | RefPlace::Value(_) => Ok(CliValue::Secret(value)),
    }
}

fn validate_server_name(name: &str) -> Result<()> {
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        bail!(
            "Invalid name '{name}'. Names can only contain letters, numbers, hyphens, and underscores."
        );
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum ValueSyntax {
    /// `KEY=VALUE` (`-e`, `--env-plain`).
    Env,
    /// `NAME: VALUE` (`-H`, `--header-plain`); both sides are trimmed.
    Header,
}

impl ValueSyntax {
    fn split(self, item: &str) -> Option<(&str, &str)> {
        match self {
            ValueSyntax::Env => item.split_once('='),
            ValueSyntax::Header => item
                .split_once(':')
                .map(|(name, value)| (name.trim(), value.trim())),
        }
    }

    fn name(self, item: &str) -> &str {
        match self {
            ValueSyntax::Env => item,
            ValueSyntax::Header => item.trim(),
        }
    }

    fn flags(self) -> (&'static str, &'static str, &'static str) {
        match self {
            ValueSyntax::Env => ("-e", "--env-plain", "KEY=VALUE"),
            ValueSyntax::Header => ("-H", "--header-plain", "'NAME: VALUE'"),
        }
    }
}

/// Parse secret (`-e` / `-H`) and plain (`--env-plain` / `--header-plain`) values. A secret value
/// that holds nothing secret (see [`value_stays_literal`]) is written as it is. A stored value is
/// not expanded, so a secret value is stored as the server would get it with no variable set
/// ([`literal_value`]: `$$` is one `$`), and refused when that is not what the server gets: a
/// `${VAR:-text}` fallback, or a variable set here. Errors name keys, variables or flags, never a
/// value.
fn parse_values(
    secret: &[String],
    plain: &[String],
    syntax: ValueSyntax,
) -> Result<BTreeMap<String, CliValue>> {
    let (secret_flag, plain_flag, shape) = syntax.flags();
    let mut values = BTreeMap::new();
    let mut add = |key: &str, value: CliValue| -> Result<()> {
        if values.insert(key.to_owned(), value).is_some() {
            bail!("{key} is given more than once.");
        }
        Ok(())
    };
    for item in secret {
        match syntax.split(item) {
            Some(("", _)) => bail!(
                "A {secret_flag} value has no name before its separator. Use {secret_flag} {shape}."
            ),
            Some((key, value)) if value_stays_literal(value) => {
                add(key, CliValue::Plain(value.to_owned()))?;
            }
            Some((key, value))
                if matches!(ValueClass::of(value), ValueClass::EnvFallback { .. }) =>
            {
                bail!(
                    "{key} has a ${{VAR:-text}} fallback, which the config file would hold as \
                     text. Pass it with {plain_flag} to write it so, or drop the fallback."
                )
            }
            Some((key, value)) => {
                if let Some(variable) = variable_set_here(value) {
                    bail!(
                        "{key} names an environment variable that is set here (${variable}), so \
                         the stored value would differ from what the server gets. Write each $ \
                         that belongs to the value as $$, or pass it with {plain_flag} to keep it \
                         expanding."
                    );
                }
                add(key, CliValue::Secret(Zeroizing::new(literal_value(value))))?;
            }
            None if syntax.name(item).is_empty() => {
                bail!("A {secret_flag} value has no name. Use {secret_flag} {shape}.")
            }
            None => add(syntax.name(item), CliValue::Missing)?,
        }
    }
    for item in plain {
        match syntax.split(item) {
            Some((key, value)) if !key.is_empty() => {
                add(key, CliValue::Plain(value.to_owned()))?;
            }
            _ => bail!("{plain_flag} takes {shape}, and one of them has no name or no separator."),
        }
    }
    Ok(values)
}

fn looks_like_url(command: &str) -> bool {
    command.starts_with("http://")
        || command.starts_with("https://")
        || command.starts_with("localhost")
}

/// True for `KEY=value` shapes with a `[A-Za-z_][A-Za-z0-9_]*` key.
fn looks_like_env_pair(s: &str) -> bool {
    let Some((key, _)) = s.split_once('=') else {
        return false;
    };
    let mut chars = key.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Current working directory, exiting loudly when it cannot be determined.
fn current_dir_or_exit() -> PathBuf {
    std::env::current_dir().unwrap_or_else(|e| {
        eprintln!("Cannot determine working directory: {e}");
        std::process::exit(1);
    })
}

/// Resolve the config file path for a scope.
fn scope_target(scope: McpScope) -> PathBuf {
    match scope {
        McpScope::User => xai_grok_shell::util::config::user_config_path(),
        McpScope::Project => project_add_target(&current_dir_or_exit()).unwrap_or_else(|message| {
            eprintln!("{message}");
            std::process::exit(1);
        }),
    }
}

/// The project config `mcp add` writes, creating the project agent folder (and its `.gitignore`) first.
fn project_add_target(cwd: &Path) -> Result<PathBuf, String> {
    match xai_dirs::ensure_project_agent_dir(cwd) {
        Ok(Some(folder)) => Ok(folder.join(xai_grok_config::USER_CONFIG_FILENAME)),
        Ok(None) => Err("No project folder in the home folder; run this in a project.".to_owned()),
        Err(error) => Err(format!("Failed to create the project folder: {error}")),
    }
}

/// Display form of a scope's config file path.
fn scope_display(scope: McpScope, path: &Path) -> String {
    match scope {
        McpScope::User => display_user_grok_path(xai_grok_config::USER_CONFIG_FILENAME),
        McpScope::Project => path.display().to_string(),
    }
}

/// Why `mcp remove` could not resolve a single config file to delete from.
#[derive(Debug, PartialEq)]
enum RemoveError {
    /// The name is not defined in any searched scope.
    NotFound,
    /// The name is defined in both scopes, so the user must pick one.
    Ambiguous { project_path: PathBuf },
}

/// Pick the config file `mcp remove` deletes from, given which scopes define the name.
/// Pure so the scope-by-presence matrix is unit-testable; printing and exit codes stay in `run_remove`.
fn select_remove_site(
    user_defined: bool,
    project_site: Option<PathBuf>,
    scope: Option<McpScope>,
) -> Result<(McpScope, PathBuf), RemoveError> {
    use xai_grok_shell::util::config::user_config_path;

    match scope {
        Some(McpScope::User) => user_defined
            .then(|| (McpScope::User, user_config_path()))
            .ok_or(RemoveError::NotFound),
        Some(McpScope::Project) => project_site
            .map(|path| (McpScope::Project, path))
            .ok_or(RemoveError::NotFound),
        None => match (user_defined, project_site) {
            (true, Some(project_path)) => Err(RemoveError::Ambiguous { project_path }),
            (true, None) => Ok((McpScope::User, user_config_path())),
            (false, Some(path)) => Ok((McpScope::Project, path)),
            (false, None) => Err(RemoveError::NotFound),
        },
    }
}

/// Where a name still resolves after a delete: project sites shadow user scope, so the nearest surviving definition wins.
fn surviving_definition(
    user_defined: bool,
    project_site: Option<PathBuf>,
) -> Option<(McpScope, PathBuf)> {
    project_site
        .map(|path| (McpScope::Project, path))
        .or_else(|| {
            user_defined.then(|| {
                (
                    McpScope::User,
                    xai_grok_shell::util::config::user_config_path(),
                )
            })
        })
}

/// Known names come from TOML, the disabled list, compat JSON, and plugins.
/// Gateway connectors are rejected earlier (colon names).
fn mcp_server_is_known(name: &str, cwd: &Path) -> bool {
    xai_grok_shell::util::config::cli_known_mcp_server_names(cwd).contains(name)
}

fn is_gateway_cli_toggle_name(name: &str) -> bool {
    name.starts_with("managed_gateway:") || name.contains(':')
}

/// Whether the user config's `disabled_mcp_servers` list, the one write a disable always makes,
/// already holds `name`. A user-tier `enabled = false` is not enough: a project layer can shadow it.
fn user_disabled_list_has(user_config: &toml::Value, name: &str) -> bool {
    user_config
        .get("disabled_mcp_servers")
        .and_then(|v| v.as_array())
        .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some(name)))
}

fn available_mcp_server_names(cwd: &Path) -> Vec<String> {
    let mut names: Vec<String> = xai_grok_shell::util::config::cli_known_mcp_server_names(cwd)
        .into_iter()
        .collect();
    names.sort();
    names
}

async fn run_set_enabled(name: &str, enabled: bool) -> Result<()> {
    // Do not use validate_server_name (add-only: [A-Za-z0-9_-])
    // Enable/disable also targets compat/plugin names that may contain dots or other keys
    if name.is_empty() {
        bail!("Server name cannot be empty.");
    }
    if is_gateway_cli_toggle_name(name) {
        eprintln!(
            "Gateway connectors (e.g. managed_gateway:…) cannot be toggled via CLI; use Space in /mcps."
        );
        std::process::exit(1);
    }
    let cwd = current_dir_or_exit();

    if !mcp_server_is_known(name, &cwd) {
        eprintln!("No MCP server named '{name}'.");
        let available = available_mcp_server_names(&cwd);
        if !available.is_empty() {
            eprintln!("Available servers: {}", available.join(", "));
        } else {
            eprintln!("No MCP servers configured. Run `mlx agent mcp add --help` to get started.");
        }
        std::process::exit(1);
    }

    // Policy check BEFORE the config write, or a blocked server is written under a success
    // message and resurrects when the pin lifts; disabling only tightens, so it stays allowed.
    if enabled && let Some(refusal) = xai_grok_shell::mcp_doctor::policy_enable_refusal(&cwd, name)
    {
        eprintln!("{refusal}");
        std::process::exit(1);
    }

    // No-op check after the policy gate (blocked refuses, not "already enabled") and before the
    // save, which rewrites `enabled` keys; disable writes only the user list, so judge that list.
    let already = if enabled {
        !xai_grok_shell::util::config::disabled_mcp_server_names(&cwd).contains(name)
    } else {
        xai_grok_shell::config::load_from_disk()
            .is_ok_and(|user_config| user_disabled_list_has(&user_config, name))
    };
    if already {
        let state = if enabled { "enabled" } else { "disabled" };
        println!("MCP server '{name}' is already {state}.");
        return Ok(());
    }

    let modified =
        xai_grok_shell::util::config::save_mcp_server_enabled_in(name, enabled, &cwd).await?;

    let now_disabled = xai_grok_shell::util::config::disabled_mcp_server_names(&cwd).contains(name);

    if enabled && now_disabled {
        eprintln!(
            "Warning: '{name}' is still disabled after enable (check project-scoped config)."
        );
        std::process::exit(1);
    }
    if !enabled && !now_disabled {
        eprintln!("Warning: '{name}' is still enabled after disable.");
        std::process::exit(1);
    }

    if enabled {
        println!("Enabled MCP server '{name}'.");
    } else {
        println!("Disabled MCP server '{name}'.");
    }

    let user_config = xai_grok_shell::util::config::user_config_path();
    for path in &modified {
        if path == &user_config {
            println!(
                "File modified: {}",
                display_user_grok_path(xai_grok_config::USER_CONFIG_FILENAME)
            );
        } else {
            println!("File modified: {}", path.display());
        }
    }
    Ok(())
}

async fn run_remove(name: &str, requested_scope: Option<McpScope>) -> Result<()> {
    use xai_grok_shell::util::config::{
        McpServerDeletion, delete_mcp_server_config_at, mcp_server_defined_at, user_config_path,
    };

    let cwd = current_dir_or_exit();

    // Project configs from cwd up to the repo root, nearest first.
    let find_project_site = || {
        xai_grok_shell::config::find_project_configs(&cwd)
            .into_iter()
            .rev()
            .find(|path| mcp_server_defined_at(path, name))
    };

    let user_defined = mcp_server_defined_at(&user_config_path(), name);
    let (scope, path) = match select_remove_site(user_defined, find_project_site(), requested_scope)
    {
        Ok(site) => site,
        Err(RemoveError::NotFound) => {
            let searched = requested_scope.map_or("user or project", McpScope::label);
            eprintln!("No MCP server named '{name}' in {searched} config");
            std::process::exit(1);
        }
        Err(RemoveError::Ambiguous { project_path }) => {
            eprintln!("MCP server '{name}' exists in multiple scopes:");
            eprintln!(
                "  user: {}",
                display_user_grok_path(xai_grok_config::USER_CONFIG_FILENAME)
            );
            eprintln!("  project: {}", project_path.display());
            eprintln!(
                "Specify which one to remove, e.g.: mlx agent mcp remove {name} --scope project"
            );
            std::process::exit(1);
        }
    };

    let plugins = {
        let cwd = cwd.clone();
        tokio::task::spawn_blocking(move || {
            xai_grok_shell::util::config::load_cli_plugin_registry(&cwd)
        })
        .await?
    };
    let kept = match delete_mcp_server_config_at(&path, name, &cwd, Some(&plugins)).await? {
        McpServerDeletion::NotFound => {
            // Race guard: the entry vanished between the existence check and the delete.
            eprintln!("No MCP server named '{name}' in {} config", scope.label());
            std::process::exit(1);
        }
        McpServerDeletion::Removed => None,
        McpServerDeletion::SignInsKept(e) => Some(e),
    };

    println!("Removed MCP server '{name}' from {} config", scope.label());
    println!("File modified: {}", scope_display(scope, &path));

    // A scoped delete can leave the name defined in the other scope or an ancestor .mlx-agent/config.toml, where it still resolves for sessions
    let still_user_defined = mcp_server_defined_at(&user_config_path(), name);
    if let Some((survivor_scope, remaining)) =
        surviving_definition(still_user_defined, find_project_site())
    {
        eprintln!(
            "note: '{name}' is still defined in {}",
            scope_display(survivor_scope, &remaining)
        );
    }

    kept.map_or(Ok(()), Err)
}

/// `mcp remove <name> --leftover-sign-ins`: the sign-ins a remove left in the store when its config
/// write landed and its store write failed. Sign-ins are keyed by name and URL for the whole agent
/// home, so they go only while no config this folder reads defines the name (user and project
/// `config.toml`, `.mcp.json` and other tools' files, plugins, the disabled list).
async fn run_remove_leftover_sign_ins(name: &str) -> Result<()> {
    let cwd = current_dir_or_exit();
    let known_name = name.to_string();
    let known = tokio::task::spawn_blocking(move || {
        xai_grok_shell::util::config::cli_known_mcp_server_names(&cwd).contains(&known_name)
    })
    .await?;
    if known {
        eprintln!(
            "MCP server '{name}' is still defined in a config this folder reads; its sign-ins \
             belong to it and were not removed."
        );
        std::process::exit(1);
    }
    let removed = match xai_grok_shell::util::config::remove_leftover_sign_ins(name).await {
        Ok(removed) => removed,
        Err(e) => {
            eprintln!("The sign-ins of '{name}' could not be removed: {e}");
            print_store_notices();
            std::process::exit(1);
        }
    };
    if removed.is_empty() {
        println!("No leftover sign-ins of '{name}'");
        return Ok(());
    }
    let noun = if removed.len() == 1 {
        "sign-in"
    } else {
        "sign-ins"
    };
    println!("Removed {} leftover {noun} of '{name}':", removed.len());
    for url in &removed {
        println!("  {}", xai_grok_shell::mcp_doctor::displayed_url(url));
    }
    Ok(())
}

async fn run_doctor(json: bool, name: Option<String>) -> Result<()> {
    let cwd = current_dir_or_exit();
    let report = xai_grok_shell::mcp_doctor::run_doctor(&cwd, name.as_deref()).await;

    if let Some(ref filter) = name
        && report.servers.is_empty()
    {
        eprintln!("MCP server '{}' not found.", filter);
        if !report.all_server_names.is_empty() {
            eprintln!("Available servers: {}", report.all_server_names.join(", "));
        }
        for notice in &report.credentials.notices {
            eprintln!("{notice}");
        }
        std::process::exit(1);
    }

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).unwrap_or_default()
        );
    } else {
        xai_grok_shell::mcp_doctor::print_report(&report);
    }

    if report.failing_count > 0 {
        std::process::exit(1);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{Command, PagerArgs};
    use clap::Parser as _;

    fn parse_add(argv: &[&str]) -> AddArgs {
        let args = PagerArgs::try_parse_from(argv).expect("args should parse");
        match args.command {
            Some(Command::Mcp(McpArgs {
                command: McpCommand::Add(add),
            })) => *add,
            other => panic!("expected mcp add, got {other:?}"),
        }
    }

    #[test]
    fn add_accepts_trailing_command_after_double_dash() {
        // A stdio server whose command follows `--`, with an explicit transport
        let add = parse_add(&[
            "grok",
            "mcp",
            "add",
            "--transport",
            "stdio",
            "xcode",
            "--",
            "xcrun",
            "mcpbridge",
        ]);
        assert_eq!(add.name, "xcode");
        assert_eq!(add.transport, Some(McpTransport::Stdio));
        assert_eq!(add.scope, McpScope::User);

        let resolved = resolve_add(&add).expect("resolves to stdio");
        match resolved.transport {
            McpServerTransportConfig::Stdio { command, args, .. } => {
                assert_eq!(command, "xcrun");
                assert_eq!(args, vec!["mcpbridge".to_string()]);
            }
            other => panic!("expected stdio transport, got {other:?}"),
        }
    }

    #[test]
    fn add_passes_hyphen_flags_and_repeated_env_to_server() {
        let add = parse_add(&[
            "grok",
            "mcp",
            "add",
            "fs",
            "-e",
            "FOO=bar",
            "-e",
            "BAZ=qux=quux",
            "--",
            "npx",
            "-y",
            "@modelcontextprotocol/server-filesystem",
            "/allowed/dir",
        ]);

        let resolved = resolve_add(&add).expect("resolves to stdio");
        assert_eq!(secret(&resolved, "FOO"), "bar");
        // Values may themselves contain '='.
        assert_eq!(secret(&resolved, "BAZ"), "qux=quux");
        match resolved.transport {
            McpServerTransportConfig::Stdio {
                command, args, env, ..
            } => {
                assert_eq!(command, "npx");
                assert_eq!(args.first().map(String::as_str), Some("-y"));
                assert_eq!(env, None, "values travel beside the transport");
            }
            other => panic!("expected stdio transport, got {other:?}"),
        }
    }

    #[test]
    fn add_hyphen_flag_without_double_dash_is_rejected() {
        let err = PagerArgs::try_parse_from(["grok", "mcp", "add", "fs", "npx", "-y"])
            .expect_err("hyphen args must be escaped with --");
        assert_eq!(err.kind(), clap::error::ErrorKind::UnknownArgument);
    }

    #[test]
    fn add_http_with_headers() {
        let add = parse_add(&[
            "grok",
            "mcp",
            "add",
            "--transport",
            "http",
            "api",
            "https://mcp.example.com/mcp",
            "--header",
            "Authorization: Bearer tok",
        ]);

        let resolved = resolve_add(&add).expect("resolves to http");
        // Explicit --transport http must not fire the inference info line.
        assert!(resolved.warnings.is_empty());
        match resolved.transport {
            McpServerTransportConfig::StreamableHttp {
                ref url,
                ref transport_type,
                ..
            } => {
                assert_eq!(url, "https://mcp.example.com/mcp");
                assert_eq!(*transport_type, None);
            }
            ref other => panic!("expected http transport, got {other:?}"),
        }
        assert_eq!(secret(&resolved, "Authorization"), "Bearer tok");
    }

    #[test]
    fn add_sse_sets_transport_type() {
        let add = parse_add(&[
            "grok",
            "mcp",
            "add",
            "--transport",
            "sse",
            "linear",
            "https://mcp.linear.app/sse",
        ]);
        let resolved = resolve_add(&add).expect("resolves to sse");
        assert_eq!(resolved.kind, McpTransport::Sse);
        match resolved.transport {
            McpServerTransportConfig::StreamableHttp { transport_type, .. } => {
                assert_eq!(transport_type.as_deref(), Some("sse"));
            }
            other => panic!("expected sse transport, got {other:?}"),
        }
    }

    #[test]
    fn add_http_transport_with_non_url_command_is_rejected() {
        // Previously this silently stored `xcrun` as an HTTP URL.
        let add = parse_add(&[
            "grok",
            "mcp",
            "add",
            "--transport",
            "http",
            "xcode",
            "--",
            "xcrun",
            "mcpbridge",
        ]);
        let err = resolve_add(&add).expect_err("non-URL with http transport must fail");
        assert!(err.to_string().contains("Invalid URL"), "got: {err}");
    }

    #[test]
    fn add_explicit_stdio_keeps_url_looking_command_as_stdio() {
        // Previously URL sniffing overrode an explicit stdio transport.
        let add = parse_add(&[
            "grok",
            "mcp",
            "add",
            "--transport",
            "stdio",
            "proxy",
            "--",
            "https://example.com/fetcher",
        ]);
        let resolved = resolve_add(&add).expect("explicit stdio must stay stdio");
        assert!(resolved.warnings.is_empty());
        assert!(matches!(
            resolved.transport,
            McpServerTransportConfig::Stdio { .. }
        ));
    }

    #[test]
    fn add_infers_http_for_bare_positional_url() {
        for url in ["https://mcp.example.com/mcp", "http://mcp.example.com/mcp"] {
            let add = parse_add(&["grok", "mcp", "add", "api", url]);
            let resolved = resolve_add(&add).expect("bare http(s) URL infers http");
            assert_eq!(resolved.kind, McpTransport::Http);
            match resolved.transport {
                McpServerTransportConfig::StreamableHttp {
                    url: stored,
                    transport_type,
                    ..
                } => {
                    assert_eq!(stored, url);
                    assert_eq!(transport_type, None);
                }
                other => panic!("expected http transport, got {other:?}"),
            }
            assert_eq!(resolved.warnings.len(), 1);
            let Some(warning) = resolved.warnings.first() else {
                panic!("expected a warning: {:?}", resolved.warnings);
            };
            assert!(warning.contains("No --transport given"), "got: {warning}");
        }
    }

    #[test]
    fn add_infers_http_with_headers() {
        // Previously this bailed: stdio was assumed and --header is remote-only.
        let add = parse_add(&[
            "grok",
            "mcp",
            "add",
            "api",
            "https://mcp.example.com/mcp",
            "--header",
            "Authorization: Bearer tok",
        ]);
        let resolved = resolve_add(&add).expect("URL with headers infers http");
        assert_eq!(resolved.kind, McpTransport::Http);
        assert!(matches!(
            resolved.transport,
            McpServerTransportConfig::StreamableHttp { .. }
        ));
        assert_eq!(secret(&resolved, "Authorization"), "Bearer tok");
    }

    #[test]
    fn add_default_transport_warns_on_url_looking_command() {
        // Scheme-less URL-looking commands are not inferred; they get http:// prepended so the suggested command passes URL validation
        let add = parse_add(&["grok", "mcp", "add", "local", "localhost:3000"]);
        let resolved = resolve_add(&add).expect("localhost command warns");
        assert!(matches!(
            resolved.transport,
            McpServerTransportConfig::Stdio { .. }
        ));
        assert_eq!(resolved.warnings.len(), 1);
        let Some(warning) = resolved.warnings.first() else {
            panic!("expected a warning: {:?}", resolved.warnings);
        };
        assert!(
            warning.contains("--transport http local http://localhost:3000"),
            "got: {warning}"
        );

        // Extra args or --env mean a command; URLs stay stdio with a warning.
        let add = parse_add(&[
            "grok",
            "mcp",
            "add",
            "api",
            "https://mcp.example.com/mcp",
            "--",
            "extra",
        ]);
        let resolved = resolve_add(&add).expect("URL with args stays stdio");
        assert!(matches!(
            resolved.transport,
            McpServerTransportConfig::Stdio { .. }
        ));
        assert_eq!(resolved.warnings.len(), 1);
        assert!(
            resolved
                .warnings
                .first()
                .is_some_and(|w| w.contains("--transport http"))
        );

        let add = parse_add(&[
            "grok",
            "mcp",
            "add",
            "api",
            "--env-plain",
            "K=v",
            "https://mcp.example.com/mcp",
        ]);
        let resolved = resolve_add(&add).expect("URL with env stays stdio");
        assert!(matches!(
            resolved.transport,
            McpServerTransportConfig::Stdio { .. }
        ));
        assert_eq!(resolved.warnings.len(), 1);
    }

    #[test]
    fn add_scope_project_parses_and_invalid_scope_is_rejected() {
        let add = parse_add(&[
            "grok", "mcp", "add", "-s", "project", "fs", "--", "npx", "pkg",
        ]);
        assert_eq!(add.scope, McpScope::Project);

        let err = PagerArgs::try_parse_from([
            "grok", "mcp", "add", "-s", "local", "fs", "--", "npx", "pkg",
        ])
        .expect_err("local is not a grok scope");
        assert_eq!(err.kind(), clap::error::ErrorKind::InvalidValue);
    }

    #[test]
    fn add_legacy_flag_forms_still_parse() {
        let add = parse_add(&[
            "grok",
            "mcp",
            "add",
            "oldfs",
            "--command",
            "npx",
            "--args",
            "@foo/bar",
            "/path",
        ]);
        let resolved = resolve_add(&add).expect("legacy stdio form resolves");
        match resolved.transport {
            McpServerTransportConfig::Stdio { command, args, .. } => {
                assert_eq!(command, "npx");
                assert_eq!(args, vec!["@foo/bar".to_string(), "/path".to_string()]);
            }
            other => panic!("expected stdio transport, got {other:?}"),
        }

        let add = parse_add(&[
            "grok",
            "mcp",
            "add",
            "remote",
            "--url",
            "https://mcp.example.com/sse",
            "--type",
            "sse",
        ]);
        let resolved = resolve_add(&add).expect("legacy url form resolves");
        // Legacy --url defaults to HTTP on its own path, not via inference.
        assert!(resolved.warnings.is_empty());
        match resolved.transport {
            McpServerTransportConfig::StreamableHttp {
                url,
                transport_type,
                ..
            } => {
                assert_eq!(url, "https://mcp.example.com/sse");
                assert_eq!(transport_type.as_deref(), Some("sse"));
            }
            other => panic!("expected http transport, got {other:?}"),
        }
    }

    #[test]
    fn add_legacy_command_conflicts_with_positional() {
        let err = PagerArgs::try_parse_from([
            "grok",
            "mcp",
            "add",
            "fs",
            "npx",
            "--command",
            "other-npx",
        ])
        .expect_err("--command and a positional command are mutually exclusive");
        assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);
    }

    #[test]
    fn add_legacy_multi_value_env_is_rejected() {
        // The old --env was greedy (`--env A=1 B=2`); with --command the stray pair now lands in the positional and trips the source group
        let err = PagerArgs::try_parse_from([
            "grok",
            "mcp",
            "add",
            "github",
            "--command",
            "npx",
            "--args",
            "@foo/bar",
            "--env",
            "A=1",
            "B=2",
        ])
        .expect_err("greedy --env must no longer parse");
        assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);

        // Without --command the stray pair used to be silently written as the command; resolve_add must reject it with migration guidance
        let add = parse_add(&[
            "grok", "mcp", "add", "pg", "--env", "A=1", "B=2", "--", "npx", "-y", "server",
        ]);
        let err = resolve_add(&add).expect_err("env-shaped command must fail");
        assert!(err.to_string().contains("-e A=… -e B=…"), "got: {err}");
        assert!(
            !err.to_string().contains("=1") && !err.to_string().contains("=2"),
            "the error must not echo a value: {err}"
        );
    }

    #[test]
    fn add_legacy_url_and_type_misuse_is_rejected() {
        // --url with an explicit stdio transport used to silently store the URL as a stdio command
        let add = parse_add(&[
            "grok",
            "mcp",
            "add",
            "foo",
            "--url",
            "https://mcp.example.com/mcp",
            "-t",
            "stdio",
        ]);
        let err = resolve_add(&add).expect_err("--url with stdio transport must fail");
        assert!(err.to_string().contains("--url"), "got: {err}");

        // --type without --url used to be silently ignored.
        let add = parse_add(&[
            "grok",
            "mcp",
            "add",
            "bar",
            "https://x.example/sse",
            "--type",
            "sse",
        ]);
        let err = resolve_add(&add).expect_err("--type without --url must fail");
        assert!(err.to_string().contains("--transport"), "got: {err}");
    }

    #[test]
    fn add_validates_name_env_and_headers() {
        let add = parse_add(&["grok", "mcp", "add", "fs", "-e", "=v4lue", "--", "npx"]);
        let err = resolve_add(&add).expect_err("a value with no name must fail");
        assert!(err.to_string().contains("no name"), "got: {err}");

        let add = parse_add(&[
            "grok",
            "mcp",
            "add",
            "--transport",
            "http",
            "api",
            "https://mcp.example.com",
            "-H",
            ": v4lue",
        ]);
        let err = resolve_add(&add).expect_err("a header with no name must fail");
        assert!(err.to_string().contains("no name"), "got: {err}");

        let add = parse_add(&["grok", "mcp", "add", "bad name!", "--", "npx"]);
        let err = resolve_add(&add).expect_err("invalid name must fail");
        assert!(err.to_string().contains("Invalid name"), "got: {err}");
    }

    const SENTINEL: &str = "sk-sentinel-77e1";

    /// Every refusal of `mcp add` names keys and flags only: no error text carries a value.
    #[test]
    fn add_errors_never_echo_a_value() {
        let with = |extra: &[&str]| {
            let mut argv = vec!["grok", "mcp", "add", "fs"];
            argv.extend_from_slice(extra);
            resolve_add(&parse_add(&argv)).expect_err("must be refused")
        };
        let stdio_pair = format!("TOKEN={SENTINEL}");
        let header = format!("Authorization: Bearer {SENTINEL}");
        let plain_no_sep = SENTINEL.to_owned();
        let empty_name = format!("={SENTINEL}");
        for err in [
            with(&["-e", &stdio_pair, "-e", &stdio_pair, "--", "npx"]),
            with(&["-e", &empty_name, "--", "npx"]),
            with(&["--env-plain", &plain_no_sep, "--", "npx"]),
            with(&["-e", "A=1", "--", &stdio_pair]),
            with(&["-H", &header, "--", "npx"]),
            with(&["--header-plain", &header, "--", "npx"]),
            with(&[
                "--transport",
                "http",
                "https://mcp.example.com",
                "-e",
                &stdio_pair,
            ]),
            with(&[
                "--transport",
                "http",
                "https://mcp.example.com",
                "--header-plain",
                &plain_no_sep,
            ]),
            with(&[
                "--transport",
                "http",
                "https://mcp.example.com",
                "-H",
                &header,
                "-H",
                &header,
            ]),
        ] {
            assert!(!format!("{err:#}").contains(SENTINEL), "echoed: {err:#}");
        }
    }

    #[test]
    fn add_sorts_values_into_secret_plain_and_missing() {
        let add = parse_add(&[
            "grok",
            "mcp",
            "add",
            "fs",
            "-e",
            "TOKEN=t0k",
            "-e",
            "ASK",
            "-e",
            "HOME_DIR=${HOME}",
            "-e",
            "EMPTY=",
            "--env-plain",
            "MODE=fast",
            "--",
            "npx",
        ]);
        let resolved = resolve_add(&add).expect("valid values");
        let shapes: Vec<(&str, String)> = resolved
            .values
            .iter()
            .map(|(key, value)| {
                let shape = match value {
                    CliValue::Secret(v) => format!("secret {}", v.as_str()),
                    CliValue::Plain(v) => format!("plain {v}"),
                    CliValue::Missing => "missing".to_owned(),
                };
                (key.as_str(), shape)
            })
            .collect();
        assert_eq!(
            vec![
                ("ASK", "missing".to_owned()),
                ("EMPTY", "plain ".to_owned()),
                ("HOME_DIR", "plain ${HOME}".to_owned()),
                ("MODE", "plain fast".to_owned()),
                ("TOKEN", "secret t0k".to_owned()),
            ],
            shapes
        );
        assert!(
            !format!("{resolved:?}").contains("t0k"),
            "Debug hides values"
        );

        let add = parse_add(&[
            "grok",
            "mcp",
            "add",
            "fs",
            "-e",
            "TOKEN=a",
            "--env-plain",
            "TOKEN=b",
            "--",
            "npx",
        ]);
        let err = resolve_add(&add).expect_err("one key twice");
        assert!(
            err.to_string().contains("TOKEN is given more than once"),
            "{err}"
        );
    }

    /// A relative command runs whatever file is at that path in the current folder, so values
    /// for it are refused before one is asked for; plain values and absolute commands are not.
    #[test]
    fn a_relative_command_takes_plain_values_only() {
        let add = |extra: &[&str]| {
            let mut argv = vec!["grok", "mcp", "add", "local"];
            argv.extend_from_slice(extra);
            resolve_add(&parse_add(&argv))
        };
        let pair = format!("TOKEN={SENTINEL}");
        for command in ["./server", "bin/server", "../server"] {
            for values in [["-e", pair.as_str()], ["-e", "TOKEN"]] {
                let mut extra = values.to_vec();
                extra.extend(["--", command]);
                let err = add(&extra).expect_err("a value for a relative command");
                let text = format!("{err:#}");
                assert!(!text.contains(SENTINEL), "echoed: {text}");
                for part in ["TOKEN", "relative path", "--env-plain", "absolute path"] {
                    assert!(text.contains(part), "{command}: {text}");
                }
            }
        }
        add(&["--env-plain", &pair, "--", "./server"]).expect("a plain value is written as text");
        add(&["-e", "HOME_DIR=${HOME}", "--", "./server"]).expect("a variable is written as text");
        let absolute = if cfg!(windows) {
            "C:\\tools\\server.exe"
        } else {
            "/usr/local/bin/server"
        };
        add(&["-e", &pair, "--", absolute]).expect("an absolute command");
        add(&["-e", &pair, "--", "npx"]).expect("a command on PATH");
    }

    /// A `${VAR:-text}` fallback is text the config file holds: it is written only when asked for
    /// as plain, and the refusal names the key, never the value.
    #[test]
    fn a_value_with_a_fallback_is_written_only_as_plain() {
        let header = format!("Authorization: Bearer ${{TOKEN:-{SENTINEL}}}");
        let env = format!("TOKEN=${{TOKEN:-{SENTINEL}}}");
        for (argv, plain_flag) in [
            (
                vec!["--transport", "http", "api", "https://h/mcp", "-H", &header],
                "--header-plain",
            ),
            (vec!["api", "-e", &env, "--", "npx"], "--env-plain"),
        ] {
            let mut full = vec!["grok", "mcp", "add"];
            full.extend(argv);
            let err = resolve_add(&parse_add(&full)).expect_err("a fallback value");
            let text = format!("{err:#}");
            assert!(!text.contains(SENTINEL), "echoed: {text}");
            for part in ["has a ${VAR:-text} fallback", plain_flag] {
                assert!(text.contains(part), "{text}");
            }
        }

        let add = parse_add(&[
            "grok",
            "mcp",
            "add",
            "--transport",
            "http",
            "api",
            "https://h/mcp",
            "--header-plain",
            &header,
            "-H",
            "X-Team: ${TEAM:-}",
        ]);
        let resolved = resolve_add(&add).expect("a plain fallback");
        let plain: Vec<(&str, &str)> = resolved
            .values
            .iter()
            .map(|(key, value)| match value {
                CliValue::Plain(value) => (key.as_str(), value.as_str()),
                other => panic!("{key}: {other:?}"),
            })
            .collect();
        let fallback = format!("Bearer ${{TOKEN:-{SENTINEL}}}");
        assert_eq!(
            vec![
                ("Authorization", fallback.as_str()),
                ("X-Team", "${TEAM:-}")
            ],
            plain
        );
    }

    #[derive(Default)]
    struct FakeInput {
        terminal: bool,
        prompts: Vec<String>,
        typed: Vec<&'static str>,
        stdin: Option<&'static str>,
    }

    impl ValueInput for FakeInput {
        fn is_terminal(&self) -> bool {
            self.terminal
        }
        fn prompt(&mut self, name: &str) -> std::io::Result<Zeroizing<String>> {
            self.prompts.push(name.to_owned());
            Ok(Zeroizing::new(self.typed.remove(0).to_owned()))
        }
        fn read_stdin(&mut self) -> std::io::Result<Zeroizing<String>> {
            Ok(Zeroizing::new(
                self.stdin.take().expect("stdin read once").to_owned(),
            ))
        }
    }

    fn missing(keys: &[&str]) -> BTreeMap<String, CliValue> {
        keys.iter()
            .map(|key| ((*key).to_owned(), CliValue::Missing))
            .collect()
    }

    fn filled(values: &BTreeMap<String, CliValue>, key: &str) -> String {
        match values.get(key) {
            Some(CliValue::Secret(value)) => value.as_str().to_owned(),
            other => panic!("{key}: {other:?}"),
        }
    }

    #[test]
    fn a_missing_value_is_typed_unseen_at_a_terminal() {
        let mut values = missing(&["A", "B"]);
        let mut input = FakeInput {
            terminal: true,
            typed: vec!["one", "two"],
            ..FakeInput::default()
        };
        fill_missing_values(&mut values, &mut [], false, &mut input).unwrap();
        assert_eq!(vec!["A", "B"], input.prompts);
        assert_eq!(
            ("one".to_owned(), "two".to_owned()),
            (filled(&values, "A"), filled(&values, "B"))
        );

        let mut values = missing(&["A"]);
        let mut input = FakeInput {
            terminal: true,
            typed: vec![""],
            ..FakeInput::default()
        };
        let err = fill_missing_values(&mut values, &mut [], false, &mut input).unwrap_err();
        assert!(err.to_string().contains("No value entered for A"), "{err}");
    }

    #[test]
    fn a_missing_value_without_a_terminal_fails_naming_the_key() {
        let mut values = missing(&["TOKEN"]);
        let err = fill_missing_values(&mut values, &mut [], false, &mut FakeInput::default())
            .unwrap_err();
        assert!(err.to_string().contains("No value for TOKEN"), "{err}");
        assert!(err.to_string().contains("--secret-stdin"), "{err}");
    }

    #[test]
    fn secret_stdin_fills_exactly_one_missing_value() {
        let mut values = missing(&["TOKEN"]);
        values.insert("MODE".to_owned(), CliValue::Plain("fast".to_owned()));
        let mut input = FakeInput {
            stdin: Some("from-stdin"),
            ..FakeInput::default()
        };
        fill_missing_values(&mut values, &mut [], true, &mut input).unwrap();
        assert_eq!("from-stdin", filled(&values, "TOKEN"));

        for keys in [&[][..], &["A", "B"][..]] {
            let mut values = missing(keys);
            let err = fill_missing_values(
                &mut values,
                &mut [],
                true,
                &mut FakeInput {
                    stdin: Some("x"),
                    ..FakeInput::default()
                },
            )
            .unwrap_err();
            assert!(
                err.to_string().contains("--secret-stdin reads one value"),
                "{err}"
            );
        }

        let mut values = missing(&["TOKEN"]);
        let err = fill_missing_values(
            &mut values,
            &mut [],
            true,
            &mut FakeInput {
                stdin: Some(""),
                ..FakeInput::default()
            },
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("stdin gave no value for TOKEN"),
            "{err}"
        );
    }

    #[test]
    fn filled_values_become_set_and_set_plain_edits() {
        let mut values = BTreeMap::new();
        values.insert(
            "TOKEN".to_owned(),
            CliValue::Secret(Zeroizing::new("t".to_owned())),
        );
        values.insert("MODE".to_owned(), CliValue::Plain("fast".to_owned()));
        let config: McpServerConfig = toml::from_str("command = \"npx\"").unwrap();
        let (upsert, stored) = into_upsert(config, values, Vec::new());
        assert_eq!(vec!["TOKEN".to_owned()], stored);
        assert!(
            matches!(upsert.values.get("TOKEN"), Some(McpValueEdit::Set(v)) if v.as_str() == "t")
        );
        assert!(
            matches!(upsert.values.get("MODE"), Some(McpValueEdit::SetPlain(v)) if v == "fast")
        );
    }

    fn secret(resolved: &ResolvedAdd, key: &str) -> String {
        match resolved.values.get(key) {
            Some(CliValue::Secret(value)) => value.as_str().to_owned(),
            other => panic!("{key}: {other:?}"),
        }
    }

    #[test]
    fn add_rejects_mismatched_options_per_transport() {
        let add = parse_add(&["grok", "mcp", "add", "fs", "-H", "X: y", "--", "npx"]);
        let err = resolve_add(&add).expect_err("--header is remote-only");
        assert!(err.to_string().contains("--header"), "got: {err}");

        let add = parse_add(&[
            "grok",
            "mcp",
            "add",
            "--transport",
            "http",
            "api",
            "https://mcp.example.com",
            "-e",
            "K=v",
        ]);
        let err = resolve_add(&add).expect_err("--env is stdio-only");
        assert!(err.to_string().contains("--env"), "got: {err}");

        let add = parse_add(&[
            "grok",
            "mcp",
            "add",
            "--transport",
            "http",
            "api",
            "--",
            "https://mcp.example.com",
            "extra",
        ]);
        let err = resolve_add(&add).expect_err("extra args after a URL must fail");
        assert!(
            err.to_string().contains("Unexpected arguments"),
            "got: {err}"
        );
    }

    #[test]
    fn add_requires_a_source_for_each_transport() {
        let add = parse_add(&["grok", "mcp", "add", "fs"]);
        let err = resolve_add(&add).expect_err("stdio without a command must fail");
        assert!(
            err.to_string().contains("command is required"),
            "got: {err}"
        );

        let add = parse_add(&["grok", "mcp", "add", "--transport", "http", "api"]);
        let err = resolve_add(&add).expect_err("http without a URL must fail");
        assert!(err.to_string().contains("URL is required"), "got: {err}");
    }

    #[test]
    fn remove_accepts_optional_scope() {
        let args = PagerArgs::try_parse_from(["grok", "mcp", "remove", "fs", "-s", "project"])
            .expect("remove with scope parses");
        match args.command {
            Some(Command::Mcp(McpArgs {
                command:
                    McpCommand::Remove {
                        name,
                        scope,
                        leftover_sign_ins,
                    },
            })) => {
                assert_eq!(name, "fs");
                assert_eq!(scope, Some(McpScope::Project));
                assert!(!leftover_sign_ins);
            }
            other => panic!("expected mcp remove, got {other:?}"),
        }
    }

    #[test]
    fn remove_of_leftover_sign_ins_takes_no_scope() {
        let args =
            PagerArgs::try_parse_from(["grok", "mcp", "remove", "fs", "--leftover-sign-ins"])
                .expect("remove --leftover-sign-ins parses");
        assert!(matches!(
            args.command,
            Some(Command::Mcp(McpArgs {
                command: McpCommand::Remove {
                    scope: None,
                    leftover_sign_ins: true,
                    ..
                },
            }))
        ));
        let err = PagerArgs::try_parse_from([
            "grok",
            "mcp",
            "remove",
            "fs",
            "--leftover-sign-ins",
            "-s",
            "user",
        ])
        .expect_err("a scope does not apply to leftover sign-ins");
        assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);
    }

    #[test]
    fn gateway_cli_toggle_names_are_rejected() {
        assert!(is_gateway_cli_toggle_name("managed_gateway:linear"));
        assert!(is_gateway_cli_toggle_name("other:colon"));
        assert!(!is_gateway_cli_toggle_name("grok_com_slack"));
        assert!(!is_gateway_cli_toggle_name("user-slack"));
    }

    #[test]
    fn grok_com_known_only_with_toml_definition() {
        // Unique name: `grok_home()` is process-wide OnceLock, so GROK_HOME. `grok_com_*` in the real ~/.mlx-agent disabled
        // list would fail an orphan assertion on a well-known name.
        let name = format!("grok_com_orphan_{}", uuid::Uuid::new_v4().as_simple());

        let orphan = tempfile::tempdir().unwrap();
        git2::Repository::init(orphan.path()).unwrap();
        assert!(
            !mcp_server_is_known(&name, orphan.path()),
            "orphan grok_com_* must not be known by prefix"
        );

        let defined = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(defined.path().join(".mlx-agent")).unwrap();
        std::fs::write(
            defined
                .path()
                .join(".mlx-agent")
                .join(xai_grok_config::USER_CONFIG_FILENAME),
            format!(
                r#"
[mcp_servers.{name}]
url = "https://mcp.example.test/sse"
"#
            ),
        )
        .unwrap();
        git2::Repository::init(defined.path()).unwrap();
        assert!(
            mcp_server_is_known(&name, defined.path()),
            "TOML-defined {name} must be known"
        );
    }

    /// A no-op disable is judged by the list the disable writes; a user-tier `enabled = false`
    /// can be shadowed by a project definition, so it must not short-circuit the write.
    #[test]
    fn noop_disable_is_judged_by_the_user_disabled_list_only() {
        let listed: toml::Value = toml::from_str(
            "disabled_mcp_servers = [\"svc\"]\n[mcp_servers.svc]\nurl = \"https://svc.example.test/sse\"\n",
        )
        .unwrap();
        assert!(user_disabled_list_has(&listed, "svc"));
        assert!(!user_disabled_list_has(&listed, "other"));

        let field_off: toml::Value = toml::from_str(
            "[mcp_servers.svc]\nurl = \"https://svc.example.test/sse\"\nenabled = false\n",
        )
        .unwrap();
        assert!(!user_disabled_list_has(&field_off, "svc"));
    }

    #[test]
    fn enable_and_disable_parse_name() {
        let args = PagerArgs::try_parse_from(["grok", "mcp", "enable", "user-grafana"])
            .expect("enable should parse");
        match args.command {
            Some(Command::Mcp(McpArgs {
                command: McpCommand::Enable { name },
            })) => assert_eq!(name, "user-grafana"),
            other => panic!("expected mcp enable, got {other:?}"),
        }

        let args = PagerArgs::try_parse_from(["grok", "mcp", "disable", "user-slack"])
            .expect("disable should parse");
        match args.command {
            Some(Command::Mcp(McpArgs {
                command: McpCommand::Disable { name },
            })) => assert_eq!(name, "user-slack"),
            other => panic!("expected mcp disable, got {other:?}"),
        }
    }

    #[test]
    fn enable_disable_require_name() {
        let err = PagerArgs::try_parse_from(["grok", "mcp", "enable"])
            .expect_err("enable without name must fail");
        assert_eq!(err.kind(), clap::error::ErrorKind::MissingRequiredArgument);

        let err = PagerArgs::try_parse_from(["grok", "mcp", "disable"])
            .expect_err("disable without name must fail");
        assert_eq!(err.kind(), clap::error::ErrorKind::MissingRequiredArgument);
    }

    #[test]
    fn project_add_target_creates_the_agent_folder_and_leaves_git_clean() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = git2::Repository::init(tmp.path()).unwrap();
        let path = project_add_target(tmp.path()).unwrap();
        let folder = tmp.path().join(".mlx-agent");
        assert_eq!(path, folder.join(xai_grok_config::USER_CONFIG_FILENAME));
        std::fs::write(&path, "[mcp_servers.x]\ncommand = \"x\"\n").unwrap();
        assert_eq!(
            std::fs::read_to_string(folder.join(".gitignore")).unwrap(),
            "*\n"
        );
        let mut options = git2::StatusOptions::new();
        options.include_untracked(true).recurse_untracked_dirs(true);
        assert!(
            repo.statuses(Some(&mut options)).unwrap().is_empty(),
            "the writer leaves git status clean"
        );
    }

    #[test]
    fn select_remove_site_covers_scope_presence_matrix() {
        let user = xai_grok_shell::util::config::user_config_path();
        let project = PathBuf::from("/repo/.grok/config.toml");

        // No scope: a single hit resolves, both scopes is ambiguous, neither is NotFound
        assert_eq!(
            select_remove_site(true, None, None),
            Ok((McpScope::User, user.clone()))
        );
        assert_eq!(
            select_remove_site(false, Some(project.clone()), None),
            Ok((McpScope::Project, project.clone()))
        );
        assert_eq!(
            select_remove_site(true, Some(project.clone()), None),
            Err(RemoveError::Ambiguous {
                project_path: project.clone()
            })
        );
        assert_eq!(
            select_remove_site(false, None, None),
            Err(RemoveError::NotFound)
        );

        // Explicit scope: only that scope is consulted.
        assert_eq!(
            select_remove_site(true, Some(project.clone()), Some(McpScope::User)),
            Ok((McpScope::User, user))
        );
        assert_eq!(
            select_remove_site(false, Some(project.clone()), Some(McpScope::Project)),
            Ok((McpScope::Project, project.clone()))
        );
        assert_eq!(
            select_remove_site(false, Some(project), Some(McpScope::User)),
            Err(RemoveError::NotFound)
        );
        assert_eq!(
            select_remove_site(true, None, Some(McpScope::Project)),
            Err(RemoveError::NotFound)
        );
    }

    #[test]
    fn surviving_definition_prefers_project_then_user() {
        let user = xai_grok_shell::util::config::user_config_path();
        let project = PathBuf::from("/repo/.grok/config.toml");

        // The mirror of the remove note: a user-scope delete with a project survivor (and vice versa) must still report the remaining site
        assert_eq!(
            surviving_definition(false, Some(project.clone())),
            Some((McpScope::Project, project.clone()))
        );
        assert_eq!(
            surviving_definition(true, None),
            Some((McpScope::User, user))
        );
        // Project shadows user when both survive; when nothing survives there is nothing to report
        assert_eq!(
            surviving_definition(true, Some(project.clone())),
            Some((McpScope::Project, project))
        );
        assert_eq!(surviving_definition(false, None), None);
    }

    const TARGET_SENTINEL: &str = "pg_target_SENTINEL_77c1";

    fn add_error(argv: &[&str]) -> String {
        let err = resolve_add(&parse_add(argv)).expect_err("refused");
        let text = format!("{err:#}");
        assert!(!text.contains(TARGET_SENTINEL), "{text}");
        text
    }

    fn target<'a>(resolved: &'a ResolvedAdd, place: &RefPlace) -> &'a CliValue {
        resolved
            .targets
            .iter()
            .find(|(at, _)| at == place)
            .map(|(_, value)| value)
            .unwrap_or_else(|| panic!("{place:?}: {:?}", resolved.targets))
    }

    #[test]
    fn secret_arg_out_of_range_bails_without_the_value() {
        for position in ["0", "3"] {
            let err = add_error(&[
                "grok",
                "mcp",
                "add",
                "pg",
                "--secret-arg",
                position,
                "--",
                "npx",
                "server-postgres",
                TARGET_SENTINEL,
            ]);
            assert!(err.contains(&format!("--secret-arg {position}")), "{err}");
        }
        let err = add_error(&[
            "grok",
            "mcp",
            "add",
            "pg",
            "--secret-arg",
            "1",
            "--secret-arg",
            "1",
            "--",
            "npx",
            TARGET_SENTINEL,
        ]);
        assert!(err.contains("more than once"), "{err}");
    }

    #[test]
    fn a_secret_arg_is_moved_out_of_the_args_and_an_empty_one_is_asked_for() {
        let resolved = resolve_add(&parse_add(&[
            "grok",
            "mcp",
            "add",
            "pg",
            "--secret-arg",
            "3",
            "--secret-arg",
            "2",
            "--",
            "npx",
            "--db",
            "",
            TARGET_SENTINEL,
        ]))
        .expect("resolves");

        assert!(
            !format!("{resolved:?}").contains(TARGET_SENTINEL),
            "{resolved:?}"
        );
        match &resolved.transport {
            McpServerTransportConfig::Stdio { args, .. } => {
                assert_eq!(&vec!["--db".to_owned(), String::new(), String::new()], args);
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            target(&resolved, &RefPlace::Arg(2)),
            CliValue::Missing
        ));
        assert!(matches!(
            target(&resolved, &RefPlace::Arg(3)),
            CliValue::Secret(value) if value.as_str() == TARGET_SENTINEL
        ));

        let mut resolved = resolved;
        let mut input = FakeInput {
            terminal: true,
            typed: vec!["typed"],
            ..FakeInput::default()
        };
        fill_missing_values(
            &mut resolved.values,
            &mut resolved.targets,
            false,
            &mut input,
        )
        .unwrap();
        assert_eq!(vec!["argument 2"], input.prompts);
        let (upsert, stored) = into_upsert(
            added_server(resolved.transport),
            resolved.values,
            resolved.targets,
        );
        assert_eq!(vec!["argument 3", "argument 2"], stored);
        assert_eq!(
            vec![RefPlace::Arg(3), RefPlace::Arg(2)],
            upsert
                .target_secrets
                .iter()
                .map(|(place, _)| place.clone())
                .collect::<Vec<_>>()
        );
    }

    #[test]
    #[serial_test::serial]
    fn a_secret_arg_with_no_text_of_its_own_is_refused() {
        let _set = xai_grok_test_support::EnvGuard::set("MLX_AGENT_TEST_SET_WORD", "1");
        for arg in ["${DB_URL}", "secret:mcp.pg.arg.1.0a1b2c3d"] {
            let err = add_error(&[
                "grok",
                "mcp",
                "add",
                "pg",
                "--secret-arg",
                "1",
                "--",
                "npx",
                arg,
            ]);
            assert!(err.contains("argument 1 has no value to store"), "{err}");
        }
        let err = add_error(&[
            "grok",
            "mcp",
            "add",
            "pg",
            "--secret-arg",
            "1",
            "--",
            "npx",
            "${DB_URL:-pg_target_SENTINEL_77c1}",
        ]);
        assert!(err.contains("fallback"), "{err}");
        let err = add_error(&[
            "grok",
            "mcp",
            "add",
            "pg",
            "--secret-arg",
            "1",
            "--",
            "npx",
            "pg_target_SENTINEL_77c1$MLX_AGENT_TEST_SET_WORD",
        ]);
        assert!(err.contains("set here ($MLX_AGENT_TEST_SET_WORD)"), "{err}");
    }

    fn http_add(url: &str, param: &str) -> Vec<String> {
        [
            "grok",
            "mcp",
            "add",
            "--transport",
            "http",
            "api",
            url,
            "--secret-query",
            param,
        ]
        .map(str::to_owned)
        .to_vec()
    }

    fn resolve_http(url: &str, param: &str) -> Result<ResolvedAdd> {
        let argv = http_add(url, param);
        resolve_add(&parse_add(
            &argv.iter().map(String::as_str).collect::<Vec<_>>(),
        ))
    }

    #[test]
    fn secret_query_needs_one_ref_word_param() {
        let refused = |url: &str, param: &str| {
            let err = format!("{:#}", resolve_http(url, param).expect_err("refused"));
            assert!(!err.contains(TARGET_SENTINEL), "{err}");
            err
        };
        assert!(
            refused(&format!("https://h.test/mcp?k={TARGET_SENTINEL}&k=2"), "k")
                .contains("more than once"),
        );
        assert!(
            refused(&format!("https://h.test/mcp?k={TARGET_SENTINEL}"), "key")
                .contains("has no query parameter key"),
        );
        assert!(
            refused(&format!("https://h.test/mcp?a.b={TARGET_SENTINEL}"), "a.b")
                .contains("letters, digits"),
        );
        assert!(refused("https://h.test/mcp?key=%ff", "key").contains("percent-encoded"),);
        let mut twice = http_add(&format!("https://h.test/mcp?k={TARGET_SENTINEL}"), "k");
        twice.extend(["--secret-query".to_owned(), "k".to_owned()]);
        assert!(
            add_error(&twice.iter().map(String::as_str).collect::<Vec<_>>())
                .contains("--secret-query k is given more than once")
        );

        let resolved = resolve_http(
            "https://h.test/mcp?team=a%20b&key=pg_target%5FSENTINEL_77c1&x",
            "key",
        )
        .expect("resolves");
        assert!(matches!(
            target(&resolved, &RefPlace::Query("key".to_owned())),
            CliValue::Secret(value) if value.as_str() == TARGET_SENTINEL
        ));
        match &resolved.transport {
            McpServerTransportConfig::StreamableHttp { url, .. } => {
                assert_eq!("https://h.test/mcp?team=a%20b&key=&x", url);
            }
            other => panic!("{other:?}"),
        }

        let resolved = resolve_http("https://h.test/mcp?key", "key").expect("resolves");
        assert!(matches!(
            target(&resolved, &RefPlace::Query("key".to_owned())),
            CliValue::Missing
        ));
    }

    #[test]
    fn secret_arg_on_http_bails() {
        let err = add_error(&[
            "grok",
            "mcp",
            "add",
            "--transport",
            "http",
            "api",
            "https://h.test/mcp",
            "--secret-arg",
            "1",
        ]);
        assert!(
            err.contains("--secret-arg can only be used with stdio servers"),
            "{err}"
        );
        let err = add_error(&[
            "grok",
            "mcp",
            "add",
            "pg",
            "--secret-query",
            "key",
            "--",
            "npx",
        ]);
        assert!(
            err.contains("--secret-query can only be used with HTTP or SSE servers"),
            "{err}"
        );
    }

    #[test]
    fn check_secret_destination_counts_targets() {
        let err = add_error(&[
            "grok",
            "mcp",
            "add",
            "local",
            "--secret-arg",
            "1",
            "--",
            "./server",
            TARGET_SENTINEL,
        ]);
        assert!(
            err.contains("argument 1 cannot be stored as a secret"),
            "{err}"
        );
    }

    #[test]
    fn list_json_config_prints_the_written_target_redacted_and_raw_only_with_show_values() {
        let stdio: McpServerConfig = toml::from_str(&format!(
            "command = \"npx\"\nargs = [\"--token\", \"{TARGET_SENTINEL}\", \"${{DB_URL}}\"]"
        ))
        .unwrap();
        let http: McpServerConfig = toml::from_str(&format!(
            "url = \"https://h.test/mcp?api_key={TARGET_SENTINEL}&team=grok\""
        ))
        .unwrap();

        let shown = list_json_config(&stdio, &[], false);
        assert_eq!(
            serde_json::json!(["--token", "<redacted>", "${DB_URL}"]),
            shown["args"]
        );
        assert_eq!("npx", shown["command"]);
        let shown = list_json_config(&http, &[], false);
        assert_eq!(
            "https://h.test/mcp?api_key=REDACTED&team=grok",
            shown["url"]
        );

        assert_eq!(
            serde_json::json!(["--token", TARGET_SENTINEL, "${DB_URL}"]),
            list_json_config(&stdio, &[], true)["args"]
        );
        assert_eq!(
            format!("https://h.test/mcp?api_key={TARGET_SENTINEL}&team=grok"),
            list_json_config(&http, &[], true)["url"]
        );
    }
}
