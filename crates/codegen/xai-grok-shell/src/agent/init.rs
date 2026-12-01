//! Agent bootstrap and lifecycle hooks.
//!
//! [`bootstrap`] runs the full init sequence (config resolution, process
//! singletons, model catalog) and returns a resolved config + `ModelsManager`.
use crate::agent::config::{self, Config as AgentConfig, ModelEntry};
use crate::agent::remote_config::{ModelsManager, ResolvedModels};
use crate::config::StorageMode;
use indexmap::IndexMap;
use std::sync::{Arc, Mutex, TryLockError};
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use xai_grok_login::{AuthManager, GrokAuth};

#[derive(Debug, thiserror::Error)]
pub enum BootstrapError {
    #[error("{0}")]
    Config(String),
    #[error("bootstrap cancelled")]
    Cancelled,
}

impl From<String> for BootstrapError {
    fn from(message: String) -> Self {
        Self::Config(message)
    }
}

/// The owned handoff from the async boot pre-resolve to sync bootstrap: the
/// pre-resolved model catalog, moved by value so a concurrent boot in the same
/// process cannot observe another boot's.
#[must_use]
pub struct BootstrapPrefetch {
    models: ResolvedModels,
}

/// One bootstrap at a time. A connect-timeout drop does not abort
/// `spawn_blocking`, so the fallback connect would otherwise overlap
/// `init_process`.
static BOOTSTRAP_GATE: Mutex<()> = Mutex::new(());
struct BootstrapPermit<'a>(#[expect(dead_code)] std::sync::MutexGuard<'a, ()>);

fn ensure_bootstrap_not_cancelled(cancel: &CancellationToken) -> Result<(), BootstrapError> {
    if cancel.is_cancelled() {
        Err(BootstrapError::Cancelled)
    } else {
        Ok(())
    }
}

/// Spin on [`BOOTSTRAP_GATE`] so a cancelled waiter can bail instead of
/// blocking forever behind a worker that is itself winding down.
fn acquire_bootstrap_gate(
    cancel: &CancellationToken,
) -> Result<BootstrapPermit<'_>, BootstrapError> {
    loop {
        match BOOTSTRAP_GATE.try_lock() {
            Ok(guard) => return Ok(BootstrapPermit(guard)),
            Err(TryLockError::Poisoned(poisoned)) => {
                return Ok(BootstrapPermit(poisoned.into_inner()));
            }
            Err(TryLockError::WouldBlock) => {
                ensure_bootstrap_not_cancelled(cancel)?;
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

#[cfg(test)]
pub(crate) fn hold_bootstrap_gate_for_tests() -> std::sync::MutexGuard<'static, ()> {
    loop {
        match BOOTSTRAP_GATE.try_lock() {
            Ok(guard) => return guard,
            Err(TryLockError::Poisoned(poisoned)) => return poisoned.into_inner(),
            Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(10)),
        }
    }
}

/// Resolve config, init process singletons, build the model catalog.
/// The `ModelsManager` is `Clone + Send`, so callers that need a handle for the config watcher can clone it before passing it to `MvpAgent::with_models`.
pub fn bootstrap(
    cfg: &AgentConfig,
    auth_manager: &Arc<AuthManager>,
    prefetched: Option<IndexMap<String, ModelEntry>>,
) -> Result<(AgentConfig, ModelsManager), BootstrapError> {
    bootstrap_with_cancel(
        cfg,
        auth_manager,
        prefetched,
        &CancellationToken::new(),
        None,
    )
}

/// [`bootstrap`] that stops at phase boundaries when `cancel` fires.
/// Connect timeout drops the pager's `spawn_blocking` join; that does not abort the worker. The token is the stop signal, and [`BOOTSTRAP_GATE`] keeps a fallback connect from running `init_process` beside the one that is still winding down.
pub fn bootstrap_with_cancel(
    cfg: &AgentConfig,
    auth_manager: &Arc<AuthManager>,
    prefetched: Option<IndexMap<String, ModelEntry>>,
    cancel: &CancellationToken,
    boot: Option<BootstrapPrefetch>,
) -> Result<(AgentConfig, ModelsManager), BootstrapError> {
    let _permit = acquire_bootstrap_gate(cancel)?;
    ensure_bootstrap_not_cancelled(cancel)?;
    let boot_models = boot.map(|b| b.models);
    xai_grok_telemetry::id::prefetch_agent_id();
    xai_grok_telemetry::startup::enter(xai_grok_telemetry::startup::StartupPhase::Bootstrap);
    let cfg = cfg.clone();
    let warmed_auth = auth_manager.current();
    {
        let mut timer = crate::instrumentation_timer!("startup.bootstrap.remote_settings");
        timer.with_subphase(xai_grok_telemetry::startup::Subphase::RemoteSettings);
        crate::agent::config::apply_remote_settings_side_effects(
            cfg.remote_settings.as_ref(),
            &config::EndpointsConfig::from_effective_config().proxy_url(),
        );
    }
    ensure_bootstrap_not_cancelled(cancel)?;
    let cfg = {
        let mut timer = crate::instrumentation_timer!("startup.bootstrap.resolve_config");
        timer.with_subphase(xai_grok_telemetry::startup::Subphase::ResolveConfig);
        let cfg = resolve_config(&cfg);
        cfg.validate_model_filters()?;
        cfg
    };
    ensure_bootstrap_not_cancelled(cancel)?;
    {
        let mut timer = crate::instrumentation_timer!("startup.bootstrap.init_process");
        timer.with_subphase(xai_grok_telemetry::startup::Subphase::InitProcess);
        init_process(&cfg);
    }
    ensure_bootstrap_not_cancelled(cancel)?;
    xai_grok_telemetry::startup::enter(xai_grok_telemetry::startup::StartupPhase::ModelCatalog);
    let models_manager = {
        let mut timer = crate::instrumentation_timer!("startup.model_catalog.models_manager");
        timer.with_subphase(xai_grok_telemetry::startup::Subphase::ModelsManager);
        let prefetched = match prefetched {
            Some(models) => Some(models),
            None => match boot_models {
                Some(resolved) => resolved,
                None => crate::agent::remote_config::fetch_initial_models_blocking(
                    cancel,
                    Some(cfg.grok_com_config.clone()),
                    warmed_auth.clone(),
                ),
            },
        };
        if cancel.is_cancelled() {
            return Err(BootstrapError::Cancelled);
        }
        ModelsManager::from_config(&cfg, prefetched, auth_manager.clone())?
    };
    models_manager.start_auth_refresh_watcher(auth_manager.refresh_notifier());
    Ok((cfg, models_manager))
}

/// Prints the error to the user's real stderr (undoing any TUI redirect) and exits.
pub(crate) fn exit_on_config_error<T>(e: BootstrapError) -> T {
    xai_tty_utils::restore_native_stderr();
    eprintln!("\nConfiguration error:\n\n    {e}\n");
    std::process::exit(1);
}

/// Await the startup model-catalog load on this async runtime.
/// Leader, ACP, stdio, and the websocket server call this before sync bootstrap
/// so the current-thread runtime drives the async prefetch cleanly.
///
/// Returns the owned [`BootstrapPrefetch`] the caller threads into
/// `bootstrap_with_cancel`, so a boot consumes only its own catalog.
pub async fn resolve_boot_startup_settings(
    cfg: &mut AgentConfig,
    cancel: &CancellationToken,
    start_models_prefetch: bool,
    warmed_auth: Option<GrokAuth>,
) -> Result<BootstrapPrefetch, BootstrapError> {
    let models_load = if start_models_prefetch {
        crate::agent::remote_config::start_initial_models_load(
            cancel.clone(),
            Some(cfg.grok_com_config.clone()),
            warmed_auth,
        )
    } else {
        None
    };
    let models = match models_load {
        Some(load) => load.join(cancel, crate::http::STARTUP_FETCH_TIMEOUT).await,
        None => None,
    };
    if cancel.is_cancelled() {
        return Err(BootstrapError::Cancelled);
    }
    Ok(BootstrapPrefetch { models })
}

fn resolve_config(cfg: &AgentConfig) -> AgentConfig {
    let mut cfg = cfg.clone();
    if let Ok(layers) = crate::config::ConfigLayers::load()
        && layers.has_managed()
    {
        let origins = crate::config::config_origins(&layers);
        let managed_keys: Vec<&str> = origins
            .iter()
            .filter(|(_, s)| matches!(s, config::ConfigSource::ManagedConfig))
            .map(|(k, _)| k.as_str())
            .collect();
        if !managed_keys.is_empty() {
            tracing::info!(keys = ?managed_keys, "managed_config.toml fields");
        }
    }
    crate::config::apply_policy(&mut cfg);
    crate::util::config::sync_campaign_fields(&mut cfg);
    cfg.storage_mode = StorageMode::Local;
    if let Some(rs) = cfg.remote_settings.as_ref()
        && let Some(v) = rs.path_not_found_hints
    {
        cfg.path_not_found_hints = v;
    }
    cfg
}

/// Initialize process-level singletons (built-in metadata, marketplaces).
/// `Once`-guarded: only the first call takes effect.
fn init_process(cfg: &AgentConfig) {
    use std::sync::Once;
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        xai_grok_telemetry::unified_log::set_version(xai_grok_version::VERSION);
        let limits = crate::util::limits::ProcessLimits::read();
        limits.log();
        let grok_home = crate::util::grok_home::grok_home();
        crate::builtin::extract_builtin_files(&grok_home);
        if !cfg!(test) {
            crate::builtin::purge_stale_extracted_skills(&grok_home);
        }
        crate::extensions::marketplace::purge_default_skills_installs(&grok_home);
        if cfg.resolve_official_marketplace_auto_register().value {
            crate::extensions::marketplace::ensure_official_marketplace_source(&grok_home);
        }
        let telemetry_mode = cfg.resolve_telemetry_mode();
        let trace_upload = cfg.resolve_trace_upload();
        let trace_upload_url = cfg.endpoints.resolve_trace_upload_url();
        tracing::info!(
            telemetry = %telemetry_mode,
            trace_upload = %trace_upload,
            trace_upload_url = %trace_upload_url,
            trace_upload_url_custom = cfg.endpoints.trace_upload_url.is_some(),
            trace_upload_bucket = cfg.endpoints.trace_upload_bucket.as_deref().unwrap_or("none"),
            trace_upload_region = cfg.endpoints.trace_upload_region.as_deref().unwrap_or("none"),
            "data capture config resolved",
        );
        if telemetry_mode.value.is_disabled() && trace_upload.value {
            tracing::info!(
                "Telemetry disabled but trace uploads enabled: \
                 session artifacts will be uploaded, analytics events will not"
            );
        }
    });
}

/// `grok logout` CLI subcommand: clear the cached session.
pub fn run_cli_logout(grok_com_config: &xai_grok_login::GrokComConfig) -> anyhow::Result<()> {
    let grok_home = xai_grok_shell_base::util::grok_home::grok_home();
    let auth_manager = xai_grok_login::AuthManager::new_with_proxy_base_url(
        &grok_home,
        grok_com_config.clone(),
        crate::agent::config::EndpointsConfig::from_effective_config().proxy_url(),
    );
    let result = xai_grok_login::perform_logout(&auth_manager, None, || {})
        .map_err(|e| anyhow::anyhow!("Failed to clear auth: {e}"))?;
    if !result.was_logged_in {
        eprintln!("No cached session to log out of.");
        if result.api_key_still_set {
            eprintln!("You are authenticated via XAI_API_KEY (environment variable).");
        }
        return Ok(());
    }
    if let Some(email) = result.email {
        eprintln!("Logged out (was signed in as {email})");
    } else {
        eprintln!("Logged out");
    }
    if result.api_key_still_set {
        eprintln!("XAI_API_KEY is still set and will be used for authentication.");
    }
    Ok(())
}

#[cfg(test)]
#[path = "init_tests.rs"]
mod tests;
