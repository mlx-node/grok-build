use xai_acp_lib::acp;

use crate::agent::config::ModelEntry;

/// Shared, live handle to the agent's current ACP auth method id. `Arc` so a clone can cross the per-session-thread boundary at spawn.
/// The `ArcSwapOption` interior lets the agent's `authenticate` handler publish a new method without re-spawning sessions. Every running session's per-turn auth gate observes the new method on its next turn.
/// `None` until the first `authenticate`. Auth is process-global (one user, one `AuthManager`), so all sessions sharing one cell is correct.
pub(crate) type SharedAuthMethodId = std::sync::Arc<arc_swap::ArcSwapOption<acp::AuthMethodId>>;

/// Construct a [`SharedAuthMethodId`]. `None` is the pre-`authenticate` state.
pub(crate) fn new_shared_auth_method_id(initial: Option<acp::AuthMethodId>) -> SharedAuthMethodId {
    std::sync::Arc::new(arc_swap::ArcSwapOption::new(
        initial.map(std::sync::Arc::new),
    ))
}

// The first-party env-key primitives live in the low `xai-grok-login` crate
// (auth needs them without pulling in shell's `ModelEntry`); re-exported here so
// `crate::agent::auth_method::{XAI_API_KEY_ENV_VAR, ..}` call sites keep resolving.
pub use xai_grok_login::auth_method::{
    LEGACY_XAI_API_KEY_ENV_VAR, XAI_API_KEY_ENV_VAR, has_xai_api_key_env, read_xai_api_key_env,
};

/// Whether `xai.api_key` should be advertised (and pushed FIRST) when building the `auth_methods` list at `initialize()` time.
/// Regression: `xai.api_key` must stay first when only per-model credentials exist (no global `XAI_API_KEY`).
/// Deferring it made BYOK users hit the login screen because the pager uses `auth_methods.first()` for startup metadata. Both inputs can change between calls, so the result is not cached. When true the method is never advertised, regardless of available credentials, so `XAI_API_KEY` can't bypass a deployment's forced IdP login. Presence-only for the first-party env key (treats it as usable).
pub(crate) fn should_advertise_xai_api_key<'a, I>(disable_api_key_auth: bool, models: I) -> bool
where
    I: IntoIterator<Item = &'a ModelEntry>,
{
    should_advertise_xai_api_key_with_env_ok(disable_api_key_auth, models, true)
}

/// Single advertise policy for `xai.api_key`: the kill switch, BYOK, and the first-party env key.
/// The env key is gated by `first_party_env_ok` (probe result, or `true` for presence-only); BYOK still advertises without a probe.
pub(crate) fn should_advertise_xai_api_key_with_env_ok<'a, I>(
    disable_api_key_auth: bool,
    models: I,
    first_party_env_ok: bool,
) -> bool
where
    I: IntoIterator<Item = &'a ModelEntry>,
{
    if disable_api_key_auth {
        return false;
    }
    let has_byok = models.into_iter().any(ModelEntry::has_own_credentials);
    has_byok || (has_xai_api_key_env() && first_party_env_ok)
}

/// Output of [`api_key_auth_methods`].
pub struct BuiltAuthMethods {
    /// Auth methods in advertised order.
    /// ORDER IS THE CONTRACT: the pager's `startup_auth_metadata()` reads `methods.first()` to decide whether interactive login is needed.
    pub methods: Vec<acp::AuthMethod>,
    /// The default `auth_method_id` to install on the agent; `None` when nothing is advertised.
    pub default_auth_method_id: Option<acp::AuthMethodId>,
}

/// The agent's only method is `xai.api_key`; with no key or BYOK credentials it advertises nothing.
pub fn api_key_auth_methods(has_external_api_key: bool) -> BuiltAuthMethods {
    if !has_external_api_key {
        xai_grok_telemetry::unified_log::warn("auth: no API key credentials available", None, None);
        return BuiltAuthMethods {
            methods: Vec::new(),
            default_auth_method_id: None,
        };
    }
    BuiltAuthMethods {
        methods: vec![xai_api_key_auth_method()],
        default_auth_method_id: Some(acp::AuthMethodId::new(XAI_API_KEY_METHOD_ID)),
    }
}

/// ACP auth method kind, for classifying the methods an agent advertises.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthMethodKind {
    XaiApiKey,
    CachedToken,
    GrokCom,
    Oidc,
    Unknown,
}

impl AuthMethodKind {
    pub fn from_id(id: &acp::AuthMethodId) -> Self {
        match id.0.as_ref() {
            XAI_API_KEY_METHOD_ID => Self::XaiApiKey,
            CACHED_TOKEN_AUTH_METHOD_ID => Self::CachedToken,
            GROK_COM_METHOD_ID => Self::GrokCom,
            OIDC_METHOD_ID => Self::Oidc,
            _ => Self::Unknown,
        }
    }

    /// API key auth: no auth.json, no refresh, no user interaction.
    pub fn is_api_key(self) -> bool {
        matches!(self, Self::XaiApiKey)
    }

    /// Requires user interaction (browser, OIDC redirect, or external auth command).
    pub fn needs_interactive_login(self) -> bool {
        matches!(self, Self::GrokCom | Self::Oidc)
    }
}

/// Per-model BYOK status: whether the selected model carries its own `[model.*]` `api_key`/`env_key`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, strum::AsRefStr, strum::IntoStaticStr)]
#[strum(serialize_all = "snake_case")]
pub(crate) enum ModelByok {
    /// Model has its own per-model key (not refreshable).
    Byok,
    /// Model has no per-model key (session auth governs).
    NotByok,
    /// Config couldn't be loaded/parsed; BYOK status indeterminate.
    Unknown,
}

pub fn auth_error_api_key() -> String {
    format!(
        "Authentication failed. Set XAI_API_KEY or add api_key/env_key to {}/config.toml.",
        xai_dirs::display_grok_home()
    )
}

pub const XAI_API_KEY_METHOD_ID: &str = "xai.api_key";
pub(crate) fn xai_api_key_auth_method() -> acp::AuthMethod {
    acp::AuthMethod::Agent(
        acp::AuthMethodAgent::new(
            acp::AuthMethodId::new(XAI_API_KEY_METHOD_ID),
            "xai.api_key".to_string(),
        )
        .description(Some(format!(
            "{XAI_API_KEY_ENV_VAR} or api_key/env_key in config.toml"
        ))),
    )
}

pub const CACHED_TOKEN_AUTH_METHOD_ID: &str = "cached_token";

pub const GROK_COM_METHOD_ID: &str = "grok.com";

pub const OIDC_METHOD_ID: &str = "oidc";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::config::{Config, resolve_model_list};
    use serial_test::serial;
    use xai_acp_lib::acp;

    /// Classifier matrix for all auth method variants.
    #[test]
    fn auth_method_kind_classifier_matrix() {
        let kind = |id: &str| AuthMethodKind::from_id(&acp::AuthMethodId::new(id));
        assert_eq!(kind(XAI_API_KEY_METHOD_ID), AuthMethodKind::XaiApiKey);
        assert_eq!(
            kind(CACHED_TOKEN_AUTH_METHOD_ID),
            AuthMethodKind::CachedToken
        );
        assert_eq!(kind(GROK_COM_METHOD_ID), AuthMethodKind::GrokCom);
        assert_eq!(kind(OIDC_METHOD_ID), AuthMethodKind::Oidc);
        assert_eq!(kind("unknown-method"), AuthMethodKind::Unknown);
        assert!(kind(XAI_API_KEY_METHOD_ID).is_api_key());
        assert!(!kind(XAI_API_KEY_METHOD_ID).needs_interactive_login());
        assert!(kind(GROK_COM_METHOD_ID).needs_interactive_login());
        assert!(kind(OIDC_METHOD_ID).needs_interactive_login());
    }

    use xai_grok_test_support::EnvGuard;

    // ── Helpers ─────────────────────────────────────────────────────────

    fn method_ids(built: &BuiltAuthMethods) -> Vec<&str> {
        built.methods.iter().map(|m| m.id().0.as_ref()).collect()
    }

    fn default_id(built: &BuiltAuthMethods) -> Option<&str> {
        built
            .default_auth_method_id
            .as_ref()
            .map(|id| id.0.as_ref())
    }

    fn first_kind(methods: &[acp::AuthMethod]) -> Option<AuthMethodKind> {
        methods.first().map(|m| AuthMethodKind::from_id(m.id()))
    }

    // ── End-to-end: enterprise TOML to resolved models to api_key_auth_methods ─

    /// END-TO-END REGRESSION TEST: parses the literal enterprise-style `~/.grok/config.toml` skeleton from the bug report, walks it through the same predicate (`should_advertise_xai_api_key`) and the same list-builder (`api_key_auth_methods`) that `MvpAgent::initialize()` uses in production, and asserts that `auth_methods.first()` is `xai.api_key` (which causes the pager to skip the login screen).
    /// This is the test that *would have caught* that regression.
    /// If the bug returns (xai.api_key pushed LAST when only per-model credentials exist), `first_kind` stops being `XaiApiKey` and this test fails.
    #[test]
    #[serial]
    fn enterprise_byok_config_does_not_require_login() {
        const TEST_ENV_VAR: &str = "TEST_ENTERPRISE_REGRESSION_AUTH_TOKEN";

        // Make sure no global key is masking the per-model path we're trying to exercise
        // Held until end-of-scope so we restore on panic too
        let _global = EnvGuard::unset(XAI_API_KEY_ENV_VAR);

        let dm = xai_grok_models::default_model();
        let toml: toml::Value = toml::from_str(&format!(
            r#"
            [model."{dm}"]
            model = "{dm}"
            base_url = "https://inference.example.com/v1"
            context_window = 200000
            env_key = "{TEST_ENV_VAR}"
            "#,
        ))
        .unwrap();
        let cfg = Config::new_from_toml_cfg(&toml).expect("config should parse");
        let models = resolve_model_list(&cfg, None);
        let model = models.get(dm).expect("enterprise-style model should exist");
        assert_eq!(
            model.env_key.as_ref().map(|k| k.names()),
            Some(vec![TEST_ENV_VAR])
        );

        // Without the env var present, has_own_credentials() and the predicate return false, and the builder advertises nothing
        // Confirms the predicate isn't trivially true
        {
            let _unset = EnvGuard::unset(TEST_ENV_VAR);
            let has_external_api_key = should_advertise_xai_api_key(false, models.values());
            assert!(!has_external_api_key);
            let built = api_key_auth_methods(has_external_api_key);
            assert_ne!(
                first_kind(&built.methods),
                Some(AuthMethodKind::XaiApiKey),
                "without env_key resolved, xai.api_key must NOT be advertised first",
            );
        }

        // With the env var present (the actual enterprise scenario), the predicate returns true
        // The builder MUST put `xai.api_key` first so the pager's `startup_auth_metadata()` returns `needs_login = false`
        {
            let _set = EnvGuard::set(TEST_ENV_VAR, "enterprise-secret-token");
            let has_external_api_key = should_advertise_xai_api_key(false, models.values());
            assert!(has_external_api_key);
            let built = api_key_auth_methods(has_external_api_key);
            assert_eq!(
                first_kind(&built.methods),
                Some(AuthMethodKind::XaiApiKey),
                "BYOK: xai.api_key must be auth_methods.first(); deferred-to-last \
                 ordering sends enterprise users to the login screen",
            );
            assert!(
                built
                    .methods
                    .first()
                    .is_some_and(|m| !AuthMethodKind::from_id(m.id()).needs_interactive_login()),
                "auth_methods.first() MUST NOT need interactive login -- this \
                 is the exact predicate the pager's startup_auth_metadata() \
                 uses to decide whether to show the login screen",
            );
        }
    }

    /// `XAI_API_KEY` alone (no per-model creds) also triggers advertising `xai.api_key` as the first method.
    /// Historical "external key" path; covered here so the predicate keeps treating env-var-only users the same as per-model users.
    #[test]
    #[serial]
    fn global_external_api_key_advertises_xai_api_key_first() {
        let _set = EnvGuard::set(XAI_API_KEY_ENV_VAR, "xai-external-key");
        let cfg = Config::default();
        let models = resolve_model_list(&cfg, None);
        let has_external_api_key = should_advertise_xai_api_key(false, models.values());
        assert!(has_external_api_key);
        let built = api_key_auth_methods(has_external_api_key);
        assert_eq!(first_kind(&built.methods), Some(AuthMethodKind::XaiApiKey));
    }

    /// Admin kill switch (`disable_api_key_auth`): the predicate must return false even when credentials are available everywhere.
    /// That includes both the global env var and a per-model env_key.
    /// The builder then advertises nothing.
    #[test]
    #[serial]
    fn disable_api_key_auth_suppresses_xai_api_key_method() {
        let _set = EnvGuard::set(XAI_API_KEY_ENV_VAR, "xai-external-key");
        let cfg = Config::default();
        let models = resolve_model_list(&cfg, None);

        // Flag off: today's behavior (advertised first).
        assert!(should_advertise_xai_api_key(false, models.values()));

        // Flag on: never advertised, regardless of credentials.
        let has_external_api_key = should_advertise_xai_api_key(true, models.values());
        assert!(!has_external_api_key);
        let built = api_key_auth_methods(has_external_api_key);
        assert!(
            built.methods.is_empty(),
            "xai.api_key must not be advertised when disable_api_key_auth is set",
        );
        assert!(built.default_auth_method_id.is_none());
    }

    #[test]
    #[serial]
    fn env_key_probe_unusable_suppresses_advertise_without_byok() {
        let _set = EnvGuard::set(XAI_API_KEY_ENV_VAR, "xai-dead-key");
        let _legacy = EnvGuard::unset(LEGACY_XAI_API_KEY_ENV_VAR);
        let cfg = Config::default();
        let models = resolve_model_list(&cfg, None);
        assert!(
            should_advertise_xai_api_key(false, models.values()),
            "presence-only helper still sees the env key"
        );
        assert!(
            !should_advertise_xai_api_key_with_env_ok(false, models.values(), false),
            "probe-unusable env key alone must not advertise"
        );
        assert!(api_key_auth_methods(false).methods.is_empty());
    }

    #[test]
    #[serial]
    fn env_key_probe_ok_still_advertises() {
        let _set = EnvGuard::set(XAI_API_KEY_ENV_VAR, "xai-live-key");
        let cfg = Config::default();
        let models = resolve_model_list(&cfg, None);
        assert!(should_advertise_xai_api_key_with_env_ok(
            false,
            models.values(),
            true
        ));
    }

    #[test]
    #[serial]
    fn byok_advertises_even_when_env_probe_unusable() {
        const TEST_ENV_VAR: &str = "TEST_BYOK_PROBE_INDEPENDENT_TOKEN";
        let _unset = EnvGuard::unset(XAI_API_KEY_ENV_VAR);
        let _legacy = EnvGuard::unset(LEGACY_XAI_API_KEY_ENV_VAR);
        let _byok = EnvGuard::set(TEST_ENV_VAR, "enterprise-secret-token");

        let dm = xai_grok_models::default_model();
        let toml: toml::Value = toml::from_str(&format!(
            r#"
            [model."{dm}"]
            model = "{dm}"
            base_url = "https://inference.example.com/v1"
            context_window = 200000
            env_key = "{TEST_ENV_VAR}"
            "#,
        ))
        .unwrap();
        let cfg = Config::new_from_toml_cfg(&toml).expect("config should parse");
        let models = resolve_model_list(&cfg, None);
        assert!(
            should_advertise_xai_api_key_with_env_ok(false, models.values(), false),
            "BYOK must not depend on the first-party env probe"
        );
    }

    /// Legacy `GROK_CODE_XAI_API_KEY` env var is accepted as a fallback when `XAI_API_KEY` is not set, so existing deployments keep working.
    #[test]
    #[serial]
    fn legacy_env_var_fallback_advertises_xai_api_key() {
        let _unset_new = EnvGuard::unset(XAI_API_KEY_ENV_VAR);
        let _set_legacy = EnvGuard::set(LEGACY_XAI_API_KEY_ENV_VAR, "xai-legacy-key");
        assert!(has_xai_api_key_env());
        assert_eq!(read_xai_api_key_env().unwrap(), "xai-legacy-key");

        let cfg = Config::default();
        let models = resolve_model_list(&cfg, None);
        let has_external_api_key = should_advertise_xai_api_key(false, models.values());
        assert!(has_external_api_key);
    }

    /// When both `XAI_API_KEY` and `GROK_CODE_XAI_API_KEY` are set, the new name takes precedence.
    #[test]
    #[serial]
    fn new_env_var_takes_precedence_over_legacy() {
        let _new = EnvGuard::set(XAI_API_KEY_ENV_VAR, "new-key");
        let _legacy = EnvGuard::set(LEGACY_XAI_API_KEY_ENV_VAR, "old-key");
        assert_eq!(read_xai_api_key_env().unwrap(), "new-key");
    }

    /// The agent has no login command, so the auth error names only the key settings.
    #[test]
    fn auth_error_api_key_names_only_key_settings() {
        assert_eq!(
            auth_error_api_key(),
            format!(
                "Authentication failed. Set XAI_API_KEY or add api_key/env_key to {}/config.toml.",
                xai_dirs::display_grok_home()
            )
        );
    }

    #[test]
    fn api_key_auth_methods_with_a_key_lists_only_xai_api_key() {
        let built = api_key_auth_methods(true);
        assert_eq!(method_ids(&built), vec![XAI_API_KEY_METHOD_ID]);
        assert_eq!(default_id(&built), Some(XAI_API_KEY_METHOD_ID));
    }

    #[test]
    fn api_key_auth_methods_without_a_key_advertises_nothing() {
        let built = api_key_auth_methods(false);
        assert!(built.methods.is_empty());
        assert!(built.default_auth_method_id.is_none());
    }
}
