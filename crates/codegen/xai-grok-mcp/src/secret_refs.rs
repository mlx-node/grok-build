//! Replace the `secret:` refs in a server's env or header values with their stored values, at the
//! start of the spawn and nowhere else, so config, lists and status surfaces only ever hold refs.
//!
//! ```text
//! server ──no ref──────────────────────────────────────────────► unchanged (store never read)
//!   │ refs
//! agent's own definition, equal in every field? ──no──► needs_secret
//!   │ yes: its origin + the keys that hold a ref before ${VAR} expansion
//! origin is user / project / plugin? ──no──► needs_secret
//!   │ yes
//! store read ──error──► credentials_locked / _moved / _reset / _store_changed / _error
//!   │
//! each ref: stored, same server, same origin, same destination? ──no──► needs_secret
//!   │ yes                                                              (credentials_reset when
//!   ▼                                                                   the store was set aside)
//! server with values
//! ```

use std::collections::BTreeMap;

use xai_acp_lib::acp;
use xai_grok_config::mcp_servers::{
    RefPlace, SecretBinding, SecretBindings, SecretRef, SecretRefKind, has_secret_refs,
    mcp_server_name, secret_dest,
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

/// `server` with every ref it may use replaced by its stored value, and those values. A server
/// without refs comes back unchanged and the store is not read. `bindings` are the definitions
/// the agent loaded itself; without one equal to `server`, no ref resolves.
pub(crate) async fn resolve_secret_refs(
    server: acp::McpServer,
    bindings: Option<&SecretBindings>,
) -> Result<(acp::McpServer, Vec<Zeroizing<String>>), McpError> {
    let binding = bindings.and_then(|bindings| bindings.binding_for(&server));
    let Some(plan) = plan(&server, binding)? else {
        return Ok((server, Vec::new()));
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
    /// `(key, ref)` for each env or header the agent's config wrote as a ref.
    refs: Vec<(String, SecretRef)>,
}

/// The stored values a spawn asked for, and whether this process set an unreadable store aside.
struct StoreRead {
    values: BTreeMap<String, StoredValue>,
    reset: bool,
}

/// `None` when nothing in `server` is a ref to resolve: no ref-shaped value at all, or only ones
/// the agent's config did not write as refs (they came from `${VAR}` expansion and stay literal).
fn plan(
    server: &acp::McpServer,
    binding: Option<&SecretBinding>,
) -> Result<Option<Plan>, McpError> {
    if !has_secret_refs(server) {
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
    let refs: Vec<(String, SecretRef)> = values(server)
        .filter(|(key, _)| {
            binding
                .ref_places
                .contains(&RefPlace::Value((*key).to_owned()))
        })
        .filter_map(|(key, value)| Some((key.to_owned(), SecretRef::parse(value)?)))
        .collect();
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
    Ok(Some(Plan { origin, dest, refs }))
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
) -> Result<(acp::McpServer, Vec<Zeroizing<String>>), McpError> {
    let name = mcp_server_name(&server).to_owned();
    let kind = match &server {
        acp::McpServer::Stdio(_) => SecretRefKind::Env,
        _ => SecretRefKind::Header,
    };
    let mut resolved: BTreeMap<&str, &StoredValue> = BTreeMap::new();
    let mut unmatched: Vec<&str> = Vec::new();
    for (key, secret_ref) in &plan.refs {
        let binding = RefBinding {
            kind,
            key,
            server: &name,
            origin: &plan.origin,
            dest: &plan.dest,
        };
        match stored.values.get(&secret_ref.id()) {
            Some(value) if ref_resolves(secret_ref, binding, value) => {
                resolved.insert(key, value);
            }
            _ => unmatched.push(key),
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
    let replace = |key: &str, value: &mut String| {
        if let Some(stored) = resolved.get(key) {
            *value = stored.value.as_str().to_owned();
        }
    };
    match &mut server {
        acp::McpServer::Stdio(stdio) => {
            for variable in &mut stdio.env {
                replace(&variable.name, &mut variable.value);
            }
        }
        acp::McpServer::Http(acp::McpServerHttp { headers, .. })
        | acp::McpServer::Sse(acp::McpServerSse { headers, .. }) => {
            for header in headers {
                replace(&header.name, &mut header.value);
            }
        }
        // `McpServer` is #[non_exhaustive]; `secret_dest` already refused an unknown transport.
        _ => {}
    }
    let values = resolved
        .into_values()
        .map(|stored| stored.value.clone())
        .collect();
    Ok((server, values))
}

/// Where a ref is configured and what its stored value must be bound to.
#[derive(Clone, Copy, Debug)]
struct RefBinding<'a> {
    kind: SecretRefKind,
    /// The env variable or header name the ref is configured under.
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

/// A ref names the env variable (exactly) or header (any case) it was written for.
fn ref_names_key(kind: SecretRefKind, ref_name: &str, key: &str) -> bool {
    match kind {
        SecretRefKind::Header => ref_name.eq_ignore_ascii_case(key),
        SecretRefKind::Env | SecretRefKind::Oauth | SecretRefKind::Arg | SecretRefKind::Query => {
            ref_name == key
        }
    }
}

/// `(name, value)` of every env variable or header.
fn values(server: &acp::McpServer) -> Box<dyn Iterator<Item = (&str, &str)> + '_> {
    match server {
        acp::McpServer::Stdio(stdio) => Box::new(
            stdio
                .env
                .iter()
                .map(|variable| (variable.name.as_str(), variable.value.as_str())),
        ),
        acp::McpServer::Http(acp::McpServerHttp { headers, .. })
        | acp::McpServer::Sse(acp::McpServerSse { headers, .. }) => Box::new(
            headers
                .iter()
                .map(|header| (header.name.as_str(), header.value.as_str())),
        ),
        // `McpServer` is #[non_exhaustive]; an unknown transport carries no values.
        _ => Box::new(std::iter::empty()),
    }
}

fn key_list(refs: &[(String, SecretRef)]) -> String {
    refs.iter()
        .map(|(key, _)| key.as_str())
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
