//! `secret:` refs in MCP server env and header values, where a server definition came from, and
//! where a value is sent. The values themselves live in the agent's credential store; the MCP
//! client resolves a ref only when it starts the server.
//!
//! ```text
//! config value   secret:mcp.<server>.<env|header|oauth>.<NAME>.<8 hex>   (the whole value)
//! store id                  mcp.<server>.<env|header|oauth>.<NAME>.<8 hex>
//! store value    { value, origin: "user" | "project:<root>" | "plugin:<id>", server, dest }
//! ```
//!
//! A ref is a ref only when the configured value, before `${VAR}` expansion, is the whole ref: a
//! `${VAR}` whose value looks like a ref stays a literal.

use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::path::{Path, PathBuf};

use xai_acp_lib::acp;

use crate::mcp_servers::{
    McpServerSource, SessionMcpServer, has_literal_fallback, mcp_server_definitions_equal,
    mcp_server_name,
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
}

impl SecretRefKind {
    pub fn as_str(self) -> &'static str {
        match self {
            SecretRefKind::Env => "env",
            SecretRefKind::Header => "header",
            SecretRefKind::Oauth => "oauth",
        }
    }

    fn parse(segment: &str) -> Option<SecretRefKind> {
        match segment {
            "env" => Some(SecretRefKind::Env),
            "header" => Some(SecretRefKind::Header),
            "oauth" => Some(SecretRefKind::Oauth),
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

    /// The env variable or header name the value is for.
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
/// even where values are stored as secrets by default: an empty value, one that names `${VAR}`
/// (it is expanded from the environment when the server starts) with no `${VAR:-text}` fallback
/// text, or a whole `secret:` ref.
pub fn value_stays_literal(value: &str) -> bool {
    value.is_empty()
        || (value.contains("${") && !has_literal_fallback(value))
        || SecretRef::parse(value).is_some()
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
    /// An installed plugin, by its stable id.
    Plugin {
        id: String,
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
            McpServerSource::Plugin { id, .. } => SecretOrigin::Plugin { id: id.clone() },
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
            SecretOrigin::Plugin { id } => Some(format!("plugin:{id}")),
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

/// Where a server sends its values: `url:<scheme>://<host>:<port>` for HTTP, `cmd:<blake3 of the
/// command and args>` for stdio. `None` when the URL has no host, the command is a relative path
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

/// Whether any env or header value of `server` is a whole `secret:` ref.
pub fn has_secret_refs(server: &acp::McpServer) -> bool {
    match server {
        acp::McpServer::Stdio(stdio) => stdio
            .env
            .iter()
            .any(|variable| SecretRef::parse(&variable.value).is_some()),
        acp::McpServer::Http(acp::McpServerHttp { headers, .. })
        | acp::McpServer::Sse(acp::McpServerSse { headers, .. }) => headers
            .iter()
            .any(|header| SecretRef::parse(&header.value).is_some()),
        // `McpServer` is #[non_exhaustive]; an unknown transport carries no values.
        _ => false,
    }
}

/// What the agent knows about one of its own server definitions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecretBinding {
    pub origin: SecretOrigin,
    /// The env (stdio) or header (HTTP) names whose configured value, before `${VAR}`
    /// expansion, is a whole `secret:` ref.
    pub ref_keys: BTreeSet<String>,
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
