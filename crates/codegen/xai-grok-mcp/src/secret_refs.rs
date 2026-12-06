//! Replace the `secret:` refs in a server's env or header values, args and URL query values with
//! their stored values, at the start of the spawn and nowhere else, so config, lists and status
//! surfaces only ever hold refs.
//!
//! ```text
//! server ──no ref, none written in the agent's config──────────► unchanged (store never read)
//!   │ refs
//! agent's own definition, equal in every field? ──no──► needs_secret
//!   │ yes: its origin + the places that hold a ref before ${VAR} expansion
//! each of those places still holds a ref? ──no──► needs_secret (a variable put a `#` or `?`
//!   │ yes                                          into the URL)
//! origin is user / project / plugin? ──no──► needs_secret
//!   │ yes: dest computed with the ref text in place; stdio: the origin's folder
//! store read ──error──► credentials_locked / _moved / _reset / _store_changed / _error
//!   │
//! each ref: stored, same server, same origin, same destination? ──no──► needs_secret
//!   │ yes                                                              (credentials_reset when
//!   ▼                                                                   the store was set aside)
//! server with values; a stdio child runs in the origin's folder
//! ```

use std::collections::BTreeMap;
use std::path::PathBuf;

use xai_acp_lib::acp;
use xai_grok_config::mcp_servers::{
    RefPlace, SecretBinding, SecretBindings, SecretRef, SecretRefKind, encode_query_value,
    has_secret_refs, mcp_server_name, place_values, replace_query_values, secret_dest,
};
use xai_grok_secrets::StoredValue;
use zeroize::Zeroizing;

use crate::credentials::{McpCredentialError, open_store};
use crate::servers::{CredentialFailure, McpError};

#[cfg(test)]
#[path = "secret_refs_tests.rs"]
mod tests;

/// The status of a server whose refs cannot be resolved from what is stored.
const NEEDS_SECRET: &str = "needs_secret";

/// A server ready to start: its refs replaced by their values.
pub(crate) struct ResolvedServer {
    pub(crate) server: acp::McpServer,
    /// The stored values that went into `server`.
    pub(crate) values: Vec<Zeroizing<String>>,
    /// The folder a stdio server that got stored values runs in; `None` keeps the agent's cwd.
    pub(crate) working_dir: Option<PathBuf>,
    /// The URL holds a stored query value: the server is authenticated by its config.
    pub(crate) url_carries_secret: bool,
}

/// `server` with every ref it may use replaced by its stored value, and those values. A server
/// without refs comes back unchanged and the store is not read. `bindings` are the definitions
/// the agent loaded itself; without one equal to `server`, no ref resolves.
pub(crate) async fn resolve_secret_refs(
    server: acp::McpServer,
    bindings: Option<&SecretBindings>,
) -> Result<ResolvedServer, McpError> {
    let binding = bindings.and_then(|bindings| bindings.binding_for(&server));
    let Some(plan) = plan(&server, binding)? else {
        return Ok(ResolvedServer {
            server,
            values: Vec::new(),
            working_dir: None,
            url_carries_secret: false,
        });
    };
    let name = mcp_server_name(&server).to_owned();
    let ids = plan
        .refs
        .iter()
        .map(|(_, secret_ref)| secret_ref.id())
        .collect();
    let stored = tokio::task::spawn_blocking(move || read_store(ids))
        .await
        .map_err(|e| McpCredentialError::Task(e.to_string()))
        .and_then(|read| read)
        .map_err(|e| McpError::credentials(name, &e))?;
    apply(server, &plan, &stored)
}

/// What one spawn needs from the store.
#[derive(Debug)]
struct Plan {
    origin: String,
    dest: String,
    /// `(place, ref)` for each place the agent's config wrote as a ref.
    refs: Vec<(RefPlace, SecretRef)>,
    /// Where a stdio server runs: the folder of the origin its values are bound to.
    working_dir: Option<PathBuf>,
}

/// The stored values a spawn asked for, and whether this process set an unreadable store aside.
struct StoreRead {
    values: BTreeMap<String, StoredValue>,
    reset: bool,
}

/// `None` when nothing in `server` is a ref to resolve: no ref-shaped value at all, or only ones
/// the agent's config did not write as refs (they came from `${VAR}` expansion and stay literal).
/// A place the config wrote as a ref that holds none after expansion refuses the server.
fn plan(
    server: &acp::McpServer,
    binding: Option<&SecretBinding>,
) -> Result<Option<Plan>, McpError> {
    let written = binding.is_some_and(|binding| !binding.ref_places.is_empty());
    if !written && !has_secret_refs(server) {
        return Ok(None);
    }
    let Some(binding) = binding else {
        return Err(needs_secret(
            server,
            "it uses stored secret values, but this definition is not one the agent loaded from \
             its own config or an installed plugin"
                .to_owned(),
        ));
    };
    let refs: Vec<(RefPlace, SecretRef)> = place_values(server)
        .into_iter()
        .filter(|(place, _)| binding.ref_places.contains(place))
        .filter_map(|(place, value)| Some((place, SecretRef::parse(value)?)))
        .collect();
    let lost: Vec<String> = binding
        .ref_places
        .iter()
        .filter(|place| !refs.iter().any(|(at, _)| at == *place))
        .map(RefPlace::label)
        .collect();
    if !lost.is_empty() {
        return Err(needs_secret(
            server,
            format!(
                "{} {} written as a secret ref, but the definition holds no ref there once \
                 ${{VAR}} is expanded (a variable that puts '#' or '?' into the URL moves its \
                 query); it is not started without the value",
                lost.join(", "),
                if lost.len() == 1 { "is" } else { "are" }
            ),
        ));
    }
    if refs.is_empty() {
        return Ok(None);
    }
    let Some(origin) = binding.origin.store_key() else {
        return Err(needs_secret(
            server,
            format!(
                "{} use stored secret values, which only servers from the agent's config or an \
                 installed plugin may use",
                key_list(&refs)
            ),
        ));
    };
    let Some(dest) = secret_dest(server) else {
        return Err(needs_secret(
            server,
            "it uses stored secret values, but it has no fixed destination to bind them to: a \
             URL with no host, or a relative command path"
                .to_owned(),
        ));
    };
    let working_dir = match server {
        acp::McpServer::Stdio(_) => match binding.origin.working_dir() {
            Some(dir) => Some(dir),
            None => {
                return Err(needs_secret(
                    server,
                    "it uses stored secret values from the user config, which run in the home \
                     folder, but there is no home folder to run it in"
                        .to_owned(),
                ));
            }
        },
        _ => None,
    };
    Ok(Some(Plan {
        origin,
        dest,
        refs,
        working_dir,
    }))
}

fn read_store(ids: Vec<String>) -> Result<StoreRead, McpCredentialError> {
    let store = open_store()?;
    let mut document = store.load()?;
    Ok(StoreRead {
        values: ids
            .into_iter()
            .filter_map(|id| {
                let value = document.values.remove(&id)?;
                Some((id, value))
            })
            .collect(),
        reset: store.set_aside().is_some(),
    })
}

fn apply(
    mut server: acp::McpServer,
    plan: &Plan,
    stored: &StoreRead,
) -> Result<ResolvedServer, McpError> {
    let name = mcp_server_name(&server).to_owned();
    let is_stdio = matches!(server, acp::McpServer::Stdio(_));
    let mut resolved: Vec<(&RefPlace, &SecretRef, &StoredValue)> = Vec::new();
    let mut unmatched: Vec<String> = Vec::new();
    for (place, secret_ref) in &plan.refs {
        let binding = RefBinding {
            kind: place_kind(place, is_stdio),
            key: &place.ref_name(),
            server: &name,
            origin: &plan.origin,
            dest: &plan.dest,
        };
        match stored.values.get(&secret_ref.id()) {
            Some(value) if ref_resolves(secret_ref, binding, value) => {
                resolved.push((place, secret_ref, value));
            }
            _ => unmatched.push(place.label()),
        }
    }
    if !unmatched.is_empty() {
        let keys = unmatched.join(", ");
        if stored.reset {
            return Err(McpError::Credentials {
                server: name,
                failure: CredentialFailure::of_status("credentials_reset"),
                detail: format!(
                    "the credential store was reset because the system keychain lost its key; set \
                     {keys} again"
                ),
            });
        }
        return Err(needs_secret(
            &server,
            format!(
                "no stored secret value matches {keys} for this config and destination; set it \
                 again"
            ),
        ));
    }
    // The value for the ref written as `text` at `place`; a place may be written twice (a query
    // parameter), so the ref text picks the entry.
    let value_at = |place: RefPlace, text: &str| {
        let written = SecretRef::parse(text)?;
        resolved
            .iter()
            .find(|(at, secret_ref, _)| **at == place && **secret_ref == written)
            .map(|(_, _, stored)| stored.value.as_str())
    };
    let mut url_carries_secret = false;
    match &mut server {
        acp::McpServer::Stdio(stdio) => {
            for variable in &mut stdio.env {
                if let Some(value) =
                    value_at(RefPlace::Value(variable.name.clone()), &variable.value)
                {
                    value.clone_into(&mut variable.value);
                }
            }
            for (index, arg) in stdio.args.iter_mut().enumerate() {
                if let Some(value) = value_at(RefPlace::Arg(index + 1), arg) {
                    value.clone_into(arg);
                }
            }
        }
        acp::McpServer::Http(acp::McpServerHttp { url, headers, .. })
        | acp::McpServer::Sse(acp::McpServerSse { url, headers, .. }) => {
            for header in headers {
                if let Some(value) = value_at(RefPlace::Value(header.name.clone()), &header.value) {
                    value.clone_into(&mut header.value);
                }
            }
            *url = replace_query_values(url, |name, raw| {
                let value = value_at(RefPlace::Query(name.to_owned()), raw)?;
                url_carries_secret = true;
                Some(encode_query_value(value))
            });
        }
        // `McpServer` is #[non_exhaustive]; `secret_dest` already refused an unknown transport.
        _ => {}
    }
    let values = resolved
        .into_iter()
        .map(|(_, _, stored)| stored.value.clone())
        .collect();
    Ok(ResolvedServer {
        server,
        values,
        working_dir: plan.working_dir.clone(),
        url_carries_secret,
    })
}

/// The kind a ref configured at `place` must have.
fn place_kind(place: &RefPlace, is_stdio: bool) -> SecretRefKind {
    match place {
        RefPlace::Value(_) if is_stdio => SecretRefKind::Env,
        RefPlace::Value(_) => SecretRefKind::Header,
        RefPlace::Arg(_) => SecretRefKind::Arg,
        RefPlace::Query(_) => SecretRefKind::Query,
    }
}

/// Where a ref is configured and what its stored value must be bound to.
#[derive(Clone, Copy, Debug)]
struct RefBinding<'a> {
    kind: SecretRefKind,
    /// The env variable or header name, argument position or query parameter the ref is
    /// configured at.
    key: &'a str,
    server: &'a str,
    origin: &'a str,
    dest: &'a str,
}

/// Whether `secret_ref`, configured at `binding`, resolves to `stored` (the value stored under its
/// id): the ref names this server, kind and key, and the value is bound to the same server, origin
/// and destination.
fn ref_resolves(secret_ref: &SecretRef, binding: RefBinding<'_>, stored: &StoredValue) -> bool {
    secret_ref.server() == binding.server
        && secret_ref.kind() == binding.kind
        && ref_names_key(binding.kind, secret_ref.name(), binding.key)
        && stored.server == binding.server
        && stored.origin == binding.origin
        && stored.dest == binding.dest
}

/// One configured ref of a server definition and what its stored value must be bound to.
#[derive(Clone, Debug)]
pub struct RefSlot {
    pub server: String,
    /// The env variable or header name the ref is configured under.
    pub key: String,
    /// `env` for a stdio server, `header` for an HTTP one.
    pub kind: SecretRefKind,
    pub secret_ref: SecretRef,
    /// `user`, `project:<root>` or `plugin:<id>`.
    pub origin: String,
    pub dest: String,
}

/// For each slot, in order, whether its ref resolves from what is stored now, by the same rule a
/// spawn uses. Reads the store once, off the async runtime; no slots, no read.
pub async fn stored_secret_refs(slots: Vec<RefSlot>) -> Result<Vec<bool>, McpCredentialError> {
    if slots.is_empty() {
        return Ok(Vec::new());
    }
    tokio::task::spawn_blocking(move || {
        let document = open_store()?.load()?;
        Ok(slots
            .iter()
            .map(|slot| {
                let binding = RefBinding {
                    kind: slot.kind,
                    key: &slot.key,
                    server: &slot.server,
                    origin: &slot.origin,
                    dest: &slot.dest,
                };
                document
                    .values
                    .get(&slot.secret_ref.id())
                    .is_some_and(|value| ref_resolves(&slot.secret_ref, binding, value))
            })
            .collect())
    })
    .await
    .map_err(|e| McpCredentialError::Task(e.to_string()))?
}

/// A ref names the header it was written for in any case, and the env variable, argument
/// position or query parameter exactly.
fn ref_names_key(kind: SecretRefKind, ref_name: &str, key: &str) -> bool {
    match kind {
        SecretRefKind::Header => ref_name.eq_ignore_ascii_case(key),
        SecretRefKind::Env | SecretRefKind::Oauth | SecretRefKind::Arg | SecretRefKind::Query => {
            ref_name == key
        }
    }
}

fn key_list(refs: &[(RefPlace, SecretRef)]) -> String {
    refs.iter()
        .map(|(place, _)| place.label())
        .collect::<Vec<_>>()
        .join(", ")
}

fn needs_secret(server: &acp::McpServer, detail: String) -> McpError {
    McpError::Credentials {
        server: mcp_server_name(server).to_owned(),
        failure: CredentialFailure::of_status(NEEDS_SECRET),
        detail,
    }
}
