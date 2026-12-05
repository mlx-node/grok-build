//! `secret:` refs in MCP server env and header values, args and URL query values, where a server
//! definition came from, and where a value is sent. The values themselves live in the agent's
//! credential store; the MCP client resolves a ref only when it starts the server.
//!
//! ```text
//! config value   secret:mcp.<server>.<kind>.<NAME>.<8 hex>   (the whole value)
//!   kind env | header   NAME = the env variable or header name
//!        arg            NAME = the 1-based position in args
//!        query          NAME = the URL query parameter name as written (the whole raw value)
//!        oauth          NAME = the OAuth client
//! store id              mcp.<server>.<kind>.<NAME>.<8 hex>
//! store value    { value, origin: "user" | "project:<root>" | "plugin:<id>", server, dest }
//! ```
//!
//! A ref is a ref only when the configured value, before `${VAR}` expansion, is the whole ref: a
//! `${VAR}` whose value looks like a ref, `--k=secret:…`, and a percent-encoded ref stay literal.

use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::path::{Path, PathBuf};

use xai_acp_lib::acp;

use crate::mcp_servers::{
    McpServerSource, SessionMcpServer, ValueClass, mcp_server_definitions_equal, mcp_server_name,
    query_pairs_raw,
};

const PREFIX: &str = "secret:";
const NAMESPACE: &str = "mcp";
const NONCE_LEN: usize = 8;

/// Where a ref's value goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SecretRefKind {
    /// A stdio server's environment variable.
    Env,
    /// An HTTP request header.
    Header,
    /// An OAuth client secret.
    Oauth,
    /// A stdio server's argument.
    Arg,
    /// The value of a query parameter of an HTTP server's URL.
    Query,
}

impl SecretRefKind {
    pub fn as_str(self) -> &'static str {
        match self {
            SecretRefKind::Env => "env",
            SecretRefKind::Header => "header",
            SecretRefKind::Oauth => "oauth",
            SecretRefKind::Arg => "arg",
            SecretRefKind::Query => "query",
        }
    }

    fn parse(segment: &str) -> Option<SecretRefKind> {
        match segment {
            "env" => Some(SecretRefKind::Env),
            "header" => Some(SecretRefKind::Header),
            "oauth" => Some(SecretRefKind::Oauth),
            "arg" => Some(SecretRefKind::Arg),
            "query" => Some(SecretRefKind::Query),
            _ => None,
        }
    }
}

/// A parsed `secret:mcp.<server>.<kind>.<NAME>.<8 hex>` ref. The server and NAME segments hold
/// ASCII letters, digits, `-` and `_` only: no `.` (the separator) and no `$` (so `${VAR}`
/// expansion never touches a ref).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecretRef {
    server: String,
    kind: SecretRefKind,
    name: String,
    nonce: String,
}

impl SecretRef {
    /// The ref `value` is, if the whole value is one. No trimming: surrounding text means the value
    /// is a literal.
    pub fn parse(value: &str) -> Option<SecretRef> {
        let mut segments = value.strip_prefix(PREFIX)?.split('.');
        if segments.next()? != NAMESPACE {
            return None;
        }
        let server = segments.next().filter(|s| is_ref_word(s))?;
        let kind = SecretRefKind::parse(segments.next()?)?;
        let name = segments.next().filter(|s| is_ref_word(s))?;
        let nonce = segments.next().filter(|s| is_nonce(s))?;
        if segments.next().is_some() {
            return None;
        }
        Some(SecretRef {
            server: server.to_owned(),
            kind,
            name: name.to_owned(),
            nonce: nonce.to_owned(),
        })
    }

    /// A ref for `server`'s `kind` value `name`, with `nonce` as its 8 hex digits. `None` when
    /// `server` or `name` holds a character other than ASCII letters, digits, `-` and `_`.
    pub fn new(server: &str, kind: SecretRefKind, name: &str, nonce: u32) -> Option<SecretRef> {
        (is_ref_word(server) && is_ref_word(name)).then(|| SecretRef {
            server: server.to_owned(),
            kind,
            name: name.to_owned(),
            nonce: format!("{nonce:08x}"),
        })
    }

    pub fn server(&self) -> &str {
        &self.server
    }

    pub fn kind(&self) -> SecretRefKind {
        self.kind
    }

    /// The env variable or header name, argument position or query parameter the value is for.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The key of the value in the credential store: the ref without `secret:`.
    pub fn id(&self) -> String {
        format!(
            "{NAMESPACE}.{}.{}.{}.{}",
            self.server,
            self.kind.as_str(),
            self.name,
            self.nonce
        )
    }
}

impl fmt::Display for SecretRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{PREFIX}{}", self.id())
    }
}

fn is_ref_word(segment: &str) -> bool {
    !segment.is_empty()
        && segment
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn is_nonce(segment: &str) -> bool {
    segment.len() == NONCE_LEN
        && segment
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Whether a configured env or header `value` holds no secret of its own and is written as it is
/// even where values are stored as secrets by default: an empty value, a whole `secret:` ref, or
/// only variables after at most one auth scheme ([`ValueClass::EnvRef`]: they are expanded from
/// the environment when the server starts).
pub fn value_stays_literal(value: &str) -> bool {
    matches!(
        ValueClass::of(value),
        ValueClass::Empty | ValueClass::SecretRef(_) | ValueClass::EnvRef { .. }
    )
}

/// Where in a server definition a value is configured.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RefPlace {
    /// An env variable (stdio) or header (HTTP), by name.
    Value(String),
    /// An argument, by its 1-based position.
    Arg(usize),
    /// A query parameter of the URL, by its name as written.
    Query(String),
}

impl RefPlace {
    /// The NAME a ref for this place holds: the env or header name, the position, or the
    /// parameter name.
    pub fn ref_name(&self) -> String {
        match self {
            RefPlace::Value(name) | RefPlace::Query(name) => name.clone(),
            RefPlace::Arg(position) => position.to_string(),
        }
    }

    /// How messages name this place: `KEY`, `argument N` or `URL query parameter P`.
    pub fn label(&self) -> String {
        match self {
            RefPlace::Value(name) => name.clone(),
            RefPlace::Arg(position) => format!("argument {position}"),
            RefPlace::Query(name) => format!("URL query parameter {name}"),
        }
    }
}

/// Every place of `server` that holds a value, with its text: env then args (stdio), headers then
/// URL query values (HTTP, SSE). A bare query name has no value and is left out.
pub fn place_values(server: &acp::McpServer) -> Vec<(RefPlace, &str)> {
    match server {
        acp::McpServer::Stdio(stdio) => stdio
            .env
            .iter()
            .map(|variable| {
                (
                    RefPlace::Value(variable.name.clone()),
                    variable.value.as_str(),
                )
            })
            .chain(
                stdio
                    .args
                    .iter()
                    .enumerate()
                    .map(|(index, arg)| (RefPlace::Arg(index + 1), arg.as_str())),
            )
            .collect(),
        acp::McpServer::Http(acp::McpServerHttp { url, headers, .. })
        | acp::McpServer::Sse(acp::McpServerSse { url, headers, .. }) => headers
            .iter()
            .map(|header| (RefPlace::Value(header.name.clone()), header.value.as_str()))
            .chain(
                query_pairs_raw(url)
                    .into_iter()
                    .filter_map(|pair| Some((RefPlace::Query(pair.name.to_owned()), pair.value?))),
            )
            .collect(),
        // `McpServer` is #[non_exhaustive]; an unknown transport carries no values.
        _ => Vec::new(),
    }
}

/// Where a server definition came from. Only the agent's own config files and installed plugins
/// may use stored values; files other tools write, and servers a client sends, may not.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum SecretOrigin {
    /// The user `config.toml`.
    UserToml,
    /// A project `config.toml`; `root` is the folder that holds the agent folder, canonical.
    ProjectToml {
        root: PathBuf,
    },
    /// An installed plugin, by its stable id; `root` is its folder.
    Plugin {
        id: String,
        root: PathBuf,
    },
    McpJson,
    ClaudeJson,
    Cursor,
    /// Sent by the ACP client and not equal to a definition the agent loaded.
    Client,
}

impl SecretOrigin {
    pub fn from_source(source: &McpServerSource) -> SecretOrigin {
        match source {
            McpServerSource::UserConfig { .. } => SecretOrigin::UserToml,
            McpServerSource::ProjectConfig { path } => SecretOrigin::ProjectToml {
                root: project_root_of_config(path),
            },
            McpServerSource::Plugin { id, path, .. } => SecretOrigin::Plugin {
                id: id.clone(),
                root: path.clone(),
            },
            McpServerSource::ClaudeUser { .. } | McpServerSource::ClaudeProject { .. } => {
                SecretOrigin::ClaudeJson
            }
            McpServerSource::CursorUser { .. } | McpServerSource::CursorProject { .. } => {
                SecretOrigin::Cursor
            }
            McpServerSource::McpJson { .. } => SecretOrigin::McpJson,
            McpServerSource::Client => SecretOrigin::Client,
        }
    }

    /// The origin a stored value records: `user`, `project:<root>` or `plugin:<id>`. `None` for
    /// the origins that may not use stored values.
    pub fn store_key(&self) -> Option<String> {
        match self {
            SecretOrigin::UserToml => Some("user".to_owned()),
            SecretOrigin::ProjectToml { root } => Some(format!("project:{}", root.display())),
            SecretOrigin::Plugin { id, .. } => Some(format!("plugin:{id}")),
            SecretOrigin::McpJson
            | SecretOrigin::ClaudeJson
            | SecretOrigin::Cursor
            | SecretOrigin::Client => None,
        }
    }

    /// The folder a stdio server that gets stored values runs in: the home folder for the user
    /// config, the project root, or the plugin's folder. `None` for the origins that may not use
    /// stored values, and for the user config when there is no home folder.
    pub fn working_dir(&self) -> Option<PathBuf> {
        match self {
            SecretOrigin::UserToml => xai_dirs::home_dir(),
            SecretOrigin::ProjectToml { root } | SecretOrigin::Plugin { root, .. } => {
                Some(root.clone())
            }
            SecretOrigin::McpJson
            | SecretOrigin::ClaudeJson
            | SecretOrigin::Cursor
            | SecretOrigin::Client => None,
        }
    }
}

/// `<root>/<agent folder>/config.toml` → `<root>`, canonical when it exists.
fn project_root_of_config(config: &Path) -> PathBuf {
    let root = config
        .parent()
        .and_then(Path::parent)
        .unwrap_or(config)
        .to_path_buf();
    dunce::canonicalize(&root).unwrap_or(root)
}

/// Where a server sends its values: `url:<scheme>://<host>:<port>` for HTTP (the query is not
/// part of it), `cmd:<blake3 of the command and args>` for stdio (an arg ref counts as its ref
/// text). `None` when the URL has no host, the command is a relative path
/// (`./x`, `bin/x`: it runs whatever file is there in the agent's cwd), or the transport is
/// unknown.
pub fn secret_dest(server: &acp::McpServer) -> Option<String> {
    match server {
        acp::McpServer::Http(acp::McpServerHttp { url, .. })
        | acp::McpServer::Sse(acp::McpServerSse { url, .. }) => http_secret_dest(url),
        acp::McpServer::Stdio(acp::McpServerStdio { command, args, .. }) => {
            (!(command.is_relative() && command.components().count() > 1))
                .then(|| stdio_secret_dest(command, args))
        }
        // `McpServer` is #[non_exhaustive]; an unknown transport has no destination.
        _ => None,
    }
}

/// The destination of an HTTP server's values: scheme, host and port of `url`.
pub fn http_secret_dest(url: &str) -> Option<String> {
    let url = url::Url::parse(url).ok()?;
    let host = url.host_str()?;
    let port = url.port_or_known_default()?;
    Some(format!("url:{}://{host}:{port}", url.scheme()))
}

/// The destination of a stdio server's values: a hash of the command and each argument.
pub fn stdio_secret_dest(command: &Path, args: &[String]) -> String {
    let mut hasher = blake3::Hasher::new();
    let mut part = |bytes: &[u8]| {
        hasher.update(&(bytes.len() as u64).to_le_bytes());
        hasher.update(bytes);
    };
    part(command.as_os_str().as_encoded_bytes());
    for arg in args {
        part(arg.as_bytes());
    }
    format!("cmd:{}", hasher.finalize().to_hex())
}

/// Whether any place of `server` (see [`place_values`]) holds a whole `secret:` ref.
pub fn has_secret_refs(server: &acp::McpServer) -> bool {
    place_values(server)
        .into_iter()
        .any(|(_, value)| SecretRef::parse(value).is_some())
}

/// What the agent knows about one of its own server definitions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecretBinding {
    pub origin: SecretOrigin,
    /// The places whose configured value, before `${VAR}` expansion, is a whole `secret:` ref.
    pub ref_places: BTreeSet<RefPlace>,
}

/// The server definitions the agent loaded itself, by name, with their [`SecretBinding`].
#[derive(Clone, Debug, Default)]
pub struct SecretBindings {
    by_name: HashMap<String, (acp::McpServer, SecretBinding)>,
}

impl SecretBindings {
    pub fn new(servers: impl IntoIterator<Item = SessionMcpServer>) -> SecretBindings {
        SecretBindings {
            by_name: servers
                .into_iter()
                .map(|entry| {
                    (
                        mcp_server_name(&entry.server).to_owned(),
                        (entry.server, entry.secrets),
                    )
                })
                .collect(),
        }
    }

    /// The binding of the agent's definition of `server`'s name, only when `server` is that
    /// definition: a copy that differs in any field (one arg, one header) has none.
    pub fn binding_for(&self, server: &acp::McpServer) -> Option<&SecretBinding> {
        let (known, binding) = self.by_name.get(mcp_server_name(server))?;
        mcp_server_definitions_equal(known, server).then_some(binding)
    }
}

#[cfg(test)]
#[path = "secret_ref_tests.rs"]
mod tests;
