//! A model's `secret:` api_key, read from the credential store right before each request and
//! nowhere else: the value never enters a model entry, a sampler config or chat state.
//!
//! ```text
//! written in a [model_providers.*] / [model.*] table? ──no──► needs_secret
//! a model key ref, made for this table? ──no──► needs_secret
//! base_url has a host? ──no──► needs_secret
//! the user config.toml holds this ref there, as written? ──no──► needs_secret
//! store read ──error──► credentials_locked / _moved / _reset / _store_changed / _error
//! stored? ──no──► needs_secret (credentials_reset when the store was set aside)
//! bound to origin user, this table and this base_url's host? ──no──► needs_secret
//! a valid HTTP header value? ──no──► needs_secret
//! the value, for this one request
//! ```

use std::fmt;
use std::sync::Arc;

use xai_grok_config::mcp_servers::http_secret_dest;
use xai_grok_config::model_keys::{ModelKeyRef, ModelKeySlot, written_api_key};
use xai_grok_sampler::{BearerResolver, BearerUnavailable, PrepareForSend, SharedBearerResolver};
use xai_grok_secrets::{SecretsError, StoredValue, Zeroizing};

#[cfg(test)]
#[path = "model_keys_tests.rs"]
mod tests;

const NEEDS_SECRET: &str = "needs_secret";
const CREDENTIALS_RESET: &str = "credentials_reset";
const CREDENTIALS_ERROR: &str = "credentials_error";
/// The origin of every stored model key: only the user config may name one.
pub(crate) const USER_ORIGIN: &str = "user";

/// A `secret:` api_key of a model entry and the table it was written in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StoredApiKey {
    /// The api_key as the effective config has it.
    pub(crate) text: String,
    /// `None` when no `[model_providers.*]` or `[model.*]` table wrote it (a catalog row): such a
    /// key never resolves.
    pub(crate) slot: Option<ModelKeySlot>,
}

/// Why a stored api_key has no value for the next request. Holds no value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StoredKeyUnavailable {
    pub(crate) status: &'static str,
    pub(crate) detail: String,
}

impl fmt::Display for StoredKeyUnavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.status, self.detail)
    }
}

impl From<SecretsError> for StoredKeyUnavailable {
    fn from(error: SecretsError) -> Self {
        StoredKeyUnavailable {
            status: error.status(),
            detail: error.to_string(),
        }
    }
}

/// The stored value of `key` for a request to `base_url`. Reads the user `config.toml` and the
/// credential store, so it blocks.
pub(crate) fn resolve_blocking(
    key: &StoredApiKey,
    base_url: &str,
) -> Result<Zeroizing<String>, StoredKeyUnavailable> {
    let target = Target::of(key, base_url, &crate::util::config::user_config_path())?;
    let store = xai_grok_secrets::open_default()?;
    let stored = store.load()?.values.remove(&target.key_ref.id());
    target.value(stored, store.set_aside().is_some())
}

/// What a request needs from the store: the ref's id, and the table and destination its value
/// must be bound to.
struct Target<'a> {
    slot: &'a ModelKeySlot,
    key_ref: ModelKeyRef,
    dest: String,
}

impl<'a> Target<'a> {
    fn of(
        key: &'a StoredApiKey,
        base_url: &str,
        config_path: &std::path::Path,
    ) -> Result<Target<'a>, StoredKeyUnavailable> {
        let Some(slot) = &key.slot else {
            return Err(StoredKeyUnavailable {
                status: NEEDS_SECRET,
                detail: format!(
                    "only an api_key written in a [model_providers.<id>] or [model.<key>] table \
                     of {} may name a stored key; run `mlx agent secrets set-api-key --provider \
                     <id>` or `--model <key>`",
                    config_path.display()
                ),
            });
        };
        let table = slot.display();
        let Some(key_ref) = ModelKeyRef::parse(&key.text) else {
            return Err(needs_secret(
                slot,
                format!("{table} api_key starts with `secret:` but is not a model key ref"),
            ));
        };
        if !key_ref.names(slot) {
            return Err(needs_secret(
                slot,
                format!("the ref in {table} api_key was made for another table"),
            ));
        }
        let Some(dest) = http_secret_dest(base_url) else {
            return Err(needs_secret(
                slot,
                format!("{table} base_url has no host to bind the key to"),
            ));
        };
        if written_api_key(config_path, slot).as_deref() != Some(key.text.as_str()) {
            return Err(needs_secret(
                slot,
                format!(
                    "{} does not hold this ref in {table} (it comes from a variable or another \
                     config layer, or the file changed)",
                    config_path.display()
                ),
            ));
        }
        Ok(Target {
            slot,
            key_ref,
            dest,
        })
    }

    /// `stored`, the value the store holds under the ref's id, when it is bound to this target.
    /// `set_aside`: the store lost what it held since the key was set.
    fn value(
        self,
        stored: Option<StoredValue>,
        set_aside: bool,
    ) -> Result<Zeroizing<String>, StoredKeyUnavailable> {
        let table = self.slot.display();
        let Some(stored) = stored else {
            if set_aside {
                return Err(StoredKeyUnavailable {
                    status: CREDENTIALS_RESET,
                    detail: format!(
                        "the credential store was reset because the system keychain lost its key; \
                         set the API key of {table} again with `mlx agent secrets set-api-key {}`",
                        self.slot.cli_flag()
                    ),
                });
            }
            return Err(needs_secret(
                self.slot,
                format!("no stored API key for {table}"),
            ));
        };
        if stored.origin != USER_ORIGIN || stored.server != self.slot.owner() {
            return Err(needs_secret(
                self.slot,
                format!("the stored key this ref names belongs to another table, not {table}"),
            ));
        }
        if stored.dest != self.dest {
            return Err(needs_secret(
                self.slot,
                format!(
                    "the stored key of {table} is bound to {}, not {}",
                    shown_dest(&stored.dest),
                    shown_dest(&self.dest)
                ),
            ));
        }
        // The sampler skips a resolver bearer that is not a header value and sends no credential.
        if reqwest::header::HeaderValue::from_str(&stored.value).is_err() {
            return Err(needs_secret(
                self.slot,
                format!("the stored key of {table} cannot be sent in an HTTP header"),
            ));
        }
        Ok(stored.value)
    }
}

fn needs_secret(slot: &ModelKeySlot, detail: String) -> StoredKeyUnavailable {
    StoredKeyUnavailable {
        status: NEEDS_SECRET,
        detail: format!(
            "{detail}; run `mlx agent secrets set-api-key {}`",
            slot.cli_flag()
        ),
    }
}

/// `scheme://host:port` of a stored destination.
pub(crate) fn shown_dest(dest: &str) -> &str {
    dest.strip_prefix("url:").unwrap_or(dest)
}

/// The bearer of a model whose api_key is a stored ref. Each request resolves it again and is sent
/// only when that resolve succeeds; the value of the last successful resolve is held. Bound to the
/// `base_url` it was made for: a config sent elsewhere needs its own.
pub(crate) struct StoredApiKeyResolver {
    key: StoredApiKey,
    base_url: String,
    value: parking_lot::Mutex<Option<Zeroizing<String>>>,
}

impl fmt::Debug for StoredApiKeyResolver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let value = if self.value.lock().is_some() {
            "<redacted>"
        } else {
            "none"
        };
        f.debug_struct("StoredApiKeyResolver")
            .field("slot", &self.key.slot)
            .field("base_url", &self.base_url)
            .field("value", &value)
            .finish()
    }
}

impl BearerResolver for StoredApiKeyResolver {
    fn current_bearer(&self) -> Option<String> {
        self.value
            .lock()
            .as_ref()
            .map(|value| value.as_str().to_owned())
    }

    fn prepare_for_send(&self) -> PrepareForSend<'_> {
        Box::pin(async move {
            let key = self.key.clone();
            let base_url = self.base_url.clone();
            let resolved = tokio::task::spawn_blocking(move || resolve_blocking(&key, &base_url))
                .await
                .unwrap_or_else(|join| {
                    Err(StoredKeyUnavailable {
                        status: CREDENTIALS_ERROR,
                        detail: format!("reading the credential store stopped: {join}"),
                    })
                });
            match resolved {
                Ok(value) => {
                    *self.value.lock() = Some(value);
                    Ok(())
                }
                // The held value may be another request's, between its resolve and its send.
                Err(unavailable) => Err(BearerUnavailable {
                    message: unavailable.to_string(),
                }),
            }
        })
    }
}

/// A resolver for `key` on requests to `base_url`.
pub(crate) fn shared(key: StoredApiKey, base_url: &str) -> SharedBearerResolver {
    Arc::new(StoredApiKeyResolver {
        key,
        base_url: base_url.to_owned(),
        value: parking_lot::Mutex::new(None),
    })
}
