use super::system_prompt::{
    RequestedSystemPrompt, append_human_rules, read_session_or_init_meta_str,
    requested_system_prompt,
};
use super::test_hooks::{AttachPause, with_pause_at};
use super::*;
use crate::agent::config::TraceUploadEndpoints;
use crate::agent::config::{EndpointsConfig, ModelEntry};
use crate::agent::handlers::model_switch::SwitchContextWindow;
use std::num::NonZeroU64;
/// Build an unsigned JWT with a `tier` claim (header.payload.sig base64url).
fn jwt_with_tier(tier: u64) -> String {
    use base64::Engine;
    let enc = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let header = enc.encode(br#"{"alg":"none"}"#);
    let payload = enc.encode(format!(r#"{{"tier":{tier}}}"#).as_bytes());
    format!("{header}.{payload}.sig")
}
#[test]
fn jwt_tier_claim_maps_free_and_paid() {
    assert_eq!(jwt_tier_claim(&jwt_with_tier(0)).as_deref(), Some("free"));
    assert_eq!(
        jwt_tier_claim(&jwt_with_tier(1)).as_deref(),
        Some("supergrok")
    );
    assert_eq!(
        jwt_tier_claim(&jwt_with_tier(2)).as_deref(),
        Some("x_basic")
    );
    assert_eq!(
        jwt_tier_claim(&jwt_with_tier(3)).as_deref(),
        Some("x_premium")
    );
    assert_eq!(
        jwt_tier_claim(&jwt_with_tier(4)).as_deref(),
        Some("x_premium_plus")
    );
    assert_eq!(
        jwt_tier_claim(&jwt_with_tier(5)).as_deref(),
        Some("supergrok_heavy")
    );
    assert_eq!(
        jwt_tier_claim(&jwt_with_tier(6)).as_deref(),
        Some("supergrok_lite")
    );
    assert_eq!(
        jwt_tier_claim(&jwt_with_tier(7)).as_deref(),
        Some("supergrok_plus")
    );
    assert_eq!(jwt_tier_claim(&jwt_with_tier(9)).as_deref(), Some("9"));
    assert_eq!(jwt_tier_claim(&jwt_with_tier(99)).as_deref(), Some("99"));
}
fn auth_with_mode(mode: xai_grok_login::AuthMode, key: &str) -> xai_grok_login::GrokAuth {
    xai_grok_login::GrokAuth {
        key: key.into(),
        auth_mode: mode,
        user_id: "u".into(),
        coding_data_retention_opt_out: false,
        ..xai_grok_login::GrokAuth::default()
    }
}
#[test]
fn resolve_subscription_tier_prefers_display_then_api_key_then_jwt() {
    assert_eq!(
        resolve_subscription_tier_for_telemetry(Some("Free".into()), None).as_deref(),
        Some("Free")
    );
    let api = auth_with_mode(xai_grok_login::AuthMode::ApiKey, "xai-not-a-jwt");
    assert_eq!(
        resolve_subscription_tier_for_telemetry(Some("  ".into()), Some(&api)).as_deref(),
        Some("api_key")
    );
    assert_eq!(
        resolve_subscription_tier_for_telemetry(None, Some(&api)).as_deref(),
        Some("api_key")
    );
    let oauth = auth_with_mode(xai_grok_login::AuthMode::Oidc, &jwt_with_tier(0));
    assert_eq!(
        resolve_subscription_tier_for_telemetry(None, Some(&oauth)).as_deref(),
        Some("free")
    );
    assert_ne!(
        resolve_subscription_tier_for_telemetry(None, Some(&api)).as_deref(),
        Some("free")
    );
}
mod hunk_tracking_mode {
    use super::super::{plan_hunk_tracking, resolve_hunk_tracking_mode};
    use xai_hunk_tracker::TrackingMode;
    #[test]
    fn off_and_disabled_disable_tracking() {
        assert_eq!(resolve_hunk_tracking_mode(Some("off")), None);
        assert_eq!(resolve_hunk_tracking_mode(Some("disabled")), None);
    }
    #[test]
    fn matching_is_case_insensitive_and_trimmed() {
        assert_eq!(resolve_hunk_tracking_mode(Some("OFF")), None);
        assert_eq!(resolve_hunk_tracking_mode(Some("  Off ")), None);
        assert_eq!(resolve_hunk_tracking_mode(Some("DISABLED")), None);
        assert_eq!(
            resolve_hunk_tracking_mode(Some("Agent_Only")),
            Some(TrackingMode::AgentOnly)
        );
        assert_eq!(
            resolve_hunk_tracking_mode(Some(" ALL_DIRTY ")),
            Some(TrackingMode::AllDirty)
        );
    }
    #[test]
    fn recognized_modes_parse() {
        assert_eq!(
            resolve_hunk_tracking_mode(Some("agent_only")),
            Some(TrackingMode::AgentOnly)
        );
        assert_eq!(
            resolve_hunk_tracking_mode(Some("all_dirty")),
            Some(TrackingMode::AllDirty)
        );
    }
    #[test]
    fn parser_absent_returns_none_policy_defaults_in_plan() {
        assert_eq!(resolve_hunk_tracking_mode(None), None);
        assert_eq!(resolve_hunk_tracking_mode(Some("")), None);
        assert_eq!(
            resolve_hunk_tracking_mode(Some("bogus")),
            Some(TrackingMode::AllDirty)
        );
    }
    #[test]
    fn plan_disables_actor_forward_and_loc_together() {
        for off in ["off", "disabled", "OFF"] {
            let plan = plan_hunk_tracking(Some(off));
            assert_eq!(plan.actor_mode, None, "{off} must not spawn the actor");
            assert!(!plan.enabled(), "{off} must disable the forward + LOC sink");
        }
    }
    #[test]
    fn plan_enables_actor_and_forward_for_active_modes() {
        for (mode, expected) in [
            ("agent_only", TrackingMode::AgentOnly),
            ("all_dirty", TrackingMode::AllDirty),
            ("bogus", TrackingMode::AllDirty),
        ] {
            let plan = plan_hunk_tracking(Some(mode));
            assert_eq!(plan.actor_mode, Some(expected));
            assert!(plan.enabled());
        }
        let plan = plan_hunk_tracking(None);
        assert_eq!(plan.actor_mode, None);
        assert!(!plan.enabled());
    }
}
mod capture {
    use tokio::sync::mpsc;
    use tracing::Subscriber;
    use tracing_subscriber::layer::{Context, Layer, SubscriberExt};
    use tracing_subscriber::registry::LookupSpan;
    pub(crate) struct CapturedEvent {
        pub level: tracing::Level,
        pub fields: String,
    }
    pub(crate) struct Captured {
        pub events_rx: mpsc::UnboundedReceiver<CapturedEvent>,
        _guard: tracing::subscriber::DefaultGuard,
    }
    pub(crate) fn capture() -> Captured {
        let (tx, rx) = mpsc::unbounded_channel();
        let subscriber = tracing_subscriber::registry().with(CaptureLayer { tx });
        let guard = tracing::subscriber::set_default(subscriber);
        Captured {
            events_rx: rx,
            _guard: guard,
        }
    }
    struct CaptureLayer {
        tx: mpsc::UnboundedSender<CapturedEvent>,
    }
    impl<S> Layer<S> for CaptureLayer
    where
        S: Subscriber + for<'a> LookupSpan<'a>,
    {
        fn on_event(&self, event: &tracing::Event<'_>, _ctx: Context<'_, S>) {
            let mut v = Visitor::default();
            event.record(&mut v);
            let _ = self.tx.send(CapturedEvent {
                level: *event.metadata().level(),
                fields: v.out,
            });
        }
    }
    #[derive(Default)]
    struct Visitor {
        out: String,
    }
    impl tracing::field::Visit for Visitor {
        fn record_debug(&mut self, f: &tracing::field::Field, v: &dyn std::fmt::Debug) {
            if !self.out.is_empty() {
                self.out.push(' ');
            }
            self.out.push_str(f.name());
            self.out.push('=');
            self.out.push_str(&format!("{v:?}"));
        }
        fn record_str(&mut self, f: &tracing::field::Field, v: &str) {
            if !self.out.is_empty() {
                self.out.push(' ');
            }
            self.out.push_str(f.name());
            self.out.push('=');
            self.out.push_str(v);
        }
    }
}
#[test]
fn warn_on_missing_parent_session_emits_when_session_absent() {
    let captured = capture::capture();
    warn_on_missing_parent_session_for_validate_type("ghost-session", false);
    let mut rx = captured.events_rx;
    let mut saw = false;
    while let Ok(event) = rx.try_recv() {
        if event.level == tracing::Level::WARN
            && event
                .fields
                .contains("ValidateType received for unknown parent session")
            && event.fields.contains("parent_session_id=ghost-session")
        {
            saw = true;
            break;
        }
    }
    assert!(saw, "warn must fire");
}
#[test]
fn warn_on_missing_parent_session_silent_when_session_present() {
    let captured = capture::capture();
    warn_on_missing_parent_session_for_validate_type("real-session", true);
    let mut rx = captured.events_rx;
    assert!(rx.try_recv().is_err());
}
#[tokio::test(flavor = "current_thread")]
async fn broadcast_refresh_skill_baseline_sends_one_message_per_sender() {
    let mut receivers = Vec::new();
    let mut senders = Vec::new();
    for _ in 0..3 {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        senders.push(tx);
        receivers.push(rx);
    }
    MvpAgent::broadcast_refresh_skill_baseline(senders);
    for mut rx in receivers {
        assert!(matches!(
            rx.try_recv(),
            Ok(crate::session::SessionCommand::RefreshSkillBaseline)
        ));
        assert!(
            rx.try_recv().is_err(),
            "broadcast must send exactly one message per sender",
        );
    }
}
#[tokio::test(flavor = "current_thread")]
async fn broadcast_refresh_skill_baseline_tolerates_dropped_receiver() {
    let (tx_alive, mut rx_alive) = tokio::sync::mpsc::unbounded_channel();
    let (tx_dead, rx_dead) = tokio::sync::mpsc::unbounded_channel();
    drop(rx_dead);
    MvpAgent::broadcast_refresh_skill_baseline(vec![tx_alive, tx_dead]);
    assert!(matches!(
        rx_alive.try_recv(),
        Ok(crate::session::SessionCommand::RefreshSkillBaseline)
    ));
}
#[test]
fn retained_resources_empty_without_optional_cache() {
    let resources = RetainedResources::default();
    assert!(resources.is_empty());
}
#[test]
fn retained_resources_with_turn_number_is_not_empty() {
    let resources = RetainedResources {
        turn_number: Some(1),
        ..Default::default()
    };
    assert!(!resources.is_empty());
}
#[tokio::test(flavor = "current_thread")]
async fn child_attempt_turn_numbers_start_at_zero_and_advance_monotonically() {
    let agent = build_minimal_agent_for_tests();
    let sid = acp::SessionId::new("child-attempt-turns");
    assert_eq!(agent.allocate_turn_number(&sid), 0);
    assert_eq!(agent.allocate_turn_number(&sid), 1);
    assert_eq!(agent.allocate_turn_number(&sid), 2);
    assert_eq!(agent.session_turn_number(&sid), Some(3));
    agent.release_subagent_turn_number(&sid);
    assert_eq!(agent.session_turn_number(&sid), None);
}
#[tokio::test(flavor = "current_thread")]
async fn releasing_subagent_turn_number_keeps_resident_session() {
    let agent = build_minimal_agent_for_tests();
    let sid = acp::SessionId::new("child-turn-resident");
    agent.insert_resident(&sid, make_test_handle("test-model", false, None));
    assert_eq!(agent.allocate_turn_number(&sid), 0);
    agent.release_subagent_turn_number(&sid);
    assert_eq!(agent.session_turn_number(&sid), None);
    assert!(agent.is_resident(&sid));
}
#[tokio::test(flavor = "current_thread")]
async fn first_subagent_turn_allocation_does_not_walk_the_sessions_index() {
    crate::session::persistence::set_find_summary_by_session_id_forbidden(true);
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            crate::session::persistence::set_find_summary_by_session_id_forbidden(false);
        }
    }
    let _reset = Reset;
    let agent = build_minimal_agent_for_tests();
    let sid = acp::SessionId::new("child-with-no-live-counter");
    assert_eq!(agent.allocate_turn_number(&sid), 0);
    assert_eq!(agent.session_turn_number(&sid), Some(1));
}
/// With no overrides and model_agent_type = None, the default agent is used.
#[test]
#[serial_test::serial]
fn resolve_agent_definition_defaults_to_grok_build() {
    let prev = std::env::var("GROK_AGENT").ok();
    unsafe {
        std::env::remove_var("GROK_AGENT");
    }
    let tmp = tempfile::tempdir().unwrap();
    let def = MvpAgent::resolve_agent_definition(
        tmp.path(),
        None,
        &config::AgentSelectionConfig::default(),
        None,
        None,
    )
    .expect("default agent resolves");
    assert_eq!(def.name, config::DEFAULT_AGENT_TYPE);
    if let Some(v) = prev {
        unsafe { std::env::set_var("GROK_AGENT", v) }
    }
}
/// When model_agent_type = Some("grok-build-orchestrator"), that agent is selected even though the default chain would return grok-build-plan.
#[test]
#[serial_test::serial]
fn resolve_agent_definition_model_agent_type_overrides_default() {
    let prev = std::env::var("GROK_AGENT").ok();
    unsafe {
        std::env::remove_var("GROK_AGENT");
    }
    let tmp = tempfile::tempdir().unwrap();
    let def = MvpAgent::resolve_agent_definition(
        tmp.path(),
        None,
        &config::AgentSelectionConfig::default(),
        None,
        Some("grok-build-orchestrator"),
    )
    .expect("model agent_type resolves");
    assert_eq!(def.name, "grok-build-orchestrator");
    if let Some(v) = prev {
        unsafe { std::env::set_var("GROK_AGENT", v) }
    }
}
/// When model_agent_type is None, the chain-resolved default agent is NOT overridden.
/// In leader mode a session whose model has no agent_type must get the default agent, not a stale value from a different client's model.
#[test]
#[serial_test::serial]
fn resolve_agent_definition_none_agent_type_does_not_override() {
    let prev = std::env::var("GROK_AGENT").ok();
    unsafe {
        std::env::remove_var("GROK_AGENT");
    }
    let tmp = tempfile::tempdir().unwrap();
    let def = MvpAgent::resolve_agent_definition(
        tmp.path(),
        None,
        &config::AgentSelectionConfig::default(),
        None,
        None,
    )
    .expect("default agent resolves");
    assert_eq!(def.name, config::DEFAULT_AGENT_TYPE);
    if let Some(v) = prev {
        unsafe { std::env::set_var("GROK_AGENT", v) }
    }
}
/// Regression for the web-client devbox bug: an ACP profile must win when the model's `agent_type` is the default value.
#[test]
#[serial_test::serial]
fn resolve_agent_definition_acp_profile_wins_when_model_agent_type_is_default() {
    let prev = std::env::var("GROK_AGENT").ok();
    unsafe {
        std::env::remove_var("GROK_AGENT");
    }
    let tmp = tempfile::tempdir().unwrap();
    let acp_profile = xai_grok_agent::AgentDefinition::from_json(&serde_json::json!(
        { "name" : "custom-devbox-profile", "description" :
        "Custom devbox profile", "systemPrompt" :
        "You are a custom-configured devbox agent.", }
    ))
    .expect("agent definition must parse");
    let def = MvpAgent::resolve_agent_definition(
        tmp.path(),
        None,
        &config::AgentSelectionConfig::default(),
        Some(acp_profile),
        Some(config::DEFAULT_AGENT_TYPE),
    )
    .expect("acp profile resolves");
    assert_eq!(
        def.name, "custom-devbox-profile",
        "ACP _meta.agentProfile must win when model_agent_type is the default value"
    );
    if let Some(v) = prev {
        unsafe { std::env::set_var("GROK_AGENT", v) }
    }
}
/// Regression: `DEFAULT_AGENT_TYPE` flipped to `grok-build-plan`.
/// Models in the catalog that still declare `agent_type = "grok-build"` explicitly must NOT preempt an ACP profile.
/// Any value in the `grok-build*` family is the stock harness with no strict requirement.
#[test]
#[serial_test::serial]
fn resolve_agent_definition_acp_profile_wins_for_explicit_grok_build_family() {
    let prev = std::env::var("GROK_AGENT").ok();
    unsafe {
        std::env::remove_var("GROK_AGENT");
    }
    let tmp = tempfile::tempdir().unwrap();
    let acp_profile = xai_grok_agent::AgentDefinition::from_json(&serde_json::json!({
        "name": "custom-devbox-profile",
        "description": "Custom devbox profile",
    }))
    .expect("agent definition must parse");
    for family_variant in ["grok-build", "grok-build-plan", "grok-build-concise"] {
        let def = MvpAgent::resolve_agent_definition(
            tmp.path(),
            None,
            &config::AgentSelectionConfig::default(),
            Some(acp_profile.clone()),
            Some(family_variant),
        )
        .expect("acp profile resolves");
        assert_eq!(
            def.name, "custom-devbox-profile",
            "ACP profile must win for grok-build family variant `{family_variant}`"
        );
    }
    if let Some(v) = prev {
        unsafe { std::env::set_var("GROK_AGENT", v) }
    }
}
/// A non-strict (stock / vision-capable) model leaves the template alone, so such models keep native image input.
#[test]
fn inherited_harness_template_skips_nonstrict_model() {
    use xai_grok_agent::prompt::user_message::UserMessageTemplate;
    let tmp = tempfile::tempdir().unwrap();
    assert!(
        inherited_harness_template(
            &UserMessageTemplate::Default,
            Some(config::DEFAULT_AGENT_TYPE),
            tmp.path(),
        )
        .is_none()
    );
}
/// An explicit (non-default) template is never overridden; inheritance only fills in the default.
#[test]
fn inherited_harness_template_respects_explicit_template() {
    use xai_grok_agent::prompt::user_message::UserMessageTemplate;
    let tmp = tempfile::tempdir().unwrap();
    let explicit = UserMessageTemplate::Custom("MY CUSTOM TEMPLATE".to_owned());
    assert!(inherited_harness_template(&explicit, Some("cursor"), tmp.path()).is_none());
}
/// CLI `--agent-profile` wins when model_agent_type is the default (also shadowed by the same regression).
#[test]
#[serial_test::serial]
fn resolve_agent_definition_cli_agent_profile_wins_when_model_agent_type_is_default() {
    let prev = std::env::var("GROK_AGENT").ok();
    unsafe {
        std::env::remove_var("GROK_AGENT");
    }
    let tmp = tempfile::tempdir().unwrap();
    let profile_path = tmp.path().join("cli-profile.md");
    std::fs::write(
        &profile_path,
        "---\nname: cli-profile\ndescription: cli test\n---\nYou are a CLI profile.\n",
    )
    .unwrap();
    let def = MvpAgent::resolve_agent_definition(
        tmp.path(),
        Some(&profile_path),
        &config::AgentSelectionConfig::default(),
        None,
        Some(config::DEFAULT_AGENT_TYPE),
    )
    .expect("cli profile resolves");
    assert_eq!(def.name, "cli-profile");
    if let Some(v) = prev {
        unsafe { std::env::set_var("GROK_AGENT", v) }
    }
}
/// Agent profile with `model: Override(id)` preserves the field through resolution.
#[test]
#[serial_test::serial]
fn resolve_agent_definition_agent_profile_with_model_override() {
    let prev = std::env::var("GROK_AGENT").ok();
    unsafe {
        std::env::remove_var("GROK_AGENT");
    }
    let tmp = tempfile::tempdir().unwrap();
    let agents_dir = tmp.path().join(".mlx-agent").join("agents");
    std::fs::create_dir_all(&agents_dir).unwrap();
    std::fs::write(
            agents_dir.join("test-architect.md"),
            "---\nname: test-architect\ndescription: test\nmodel: test-model-123\n---\nYou are a test.\n",
        )
        .unwrap();
    let agent_config = config::AgentSelectionConfig {
        name: Some("test-architect".to_string()),
        definition: None,
        system_prompt_label: None,
    };
    let def = MvpAgent::resolve_agent_definition(tmp.path(), None, &agent_config, None, None)
        .expect("custom agent resolves");
    assert_eq!(def.name, "test-architect");
    assert_eq!(
        def.model,
        xai_grok_agent::config::ModelOverride::Override("test-model-123".to_string()),
        "agent profile model override must be preserved through resolution"
    );
    match prev {
        Some(v) => unsafe { std::env::set_var("GROK_AGENT", v) },
        None => unsafe { std::env::remove_var("GROK_AGENT") },
    }
}
/// Explicitly configured retired built-in agent names (`opencode`, `codex`, `grok-build-concise`,
/// `grok_build_concise`) must fail closed instead of silently falling back to `grok-build-plan`,
/// while a custom agent file of the same name on disk still resolves.
#[test]
#[serial_test::serial]
fn resolve_agent_definition_retired_builtin_fails_closed_unless_custom_file_exists() {
    struct RestoreGrokAgent(Option<String>);
    impl Drop for RestoreGrokAgent {
        fn drop(&mut self) {
            match &self.0 {
                Some(v) => unsafe { std::env::set_var("GROK_AGENT", v) },
                None => unsafe { std::env::remove_var("GROK_AGENT") },
            }
        }
    }
    let _guard = RestoreGrokAgent(std::env::var("GROK_AGENT").ok());
    unsafe {
        std::env::remove_var("GROK_AGENT");
    }

    for retired in ["opencode", "codex", "grok-build-concise", "grok_build_concise"] {
        let tmp = tempfile::tempdir().unwrap();
        let agent_config = config::AgentSelectionConfig {
            name: Some(retired.to_string()),
            definition: None,
            system_prompt_label: None,
        };

        let err = MvpAgent::resolve_agent_definition(tmp.path(), None, &agent_config, None, None)
            .expect_err(&format!(
                "explicit [agent] name = '{retired}' without custom file must fail closed"
            ));
        assert!(
            err.contains(retired) && err.contains("not available"),
            "error for '{retired}' should explain retirement clearly, got: {err}"
        );

        // GROK_AGENT env var naming a retired built-in must also fail closed.
        unsafe {
            std::env::set_var("GROK_AGENT", retired);
        }
        let env_err = MvpAgent::resolve_agent_definition(
            tmp.path(),
            None,
            &config::AgentSelectionConfig::default(),
            None,
            None,
        )
        .expect_err(&format!(
            "GROK_AGENT='{retired}' without custom file must fail closed"
        ));
        assert!(
            env_err.contains(retired) && env_err.contains("not available"),
            "GROK_AGENT error for '{retired}' should explain retirement clearly, got: {env_err}"
        );
        unsafe {
            std::env::remove_var("GROK_AGENT");
        }

        // Model-suggested metadata (`model_agent_type`) without explicit user config must NOT fail.
        let model_def = MvpAgent::resolve_agent_definition(
            tmp.path(),
            None,
            &config::AgentSelectionConfig::default(),
            None,
            Some(retired),
        )
        .expect(&format!(
            "model_agent_type = Some('{retired}') without explicit config must fall back cleanly"
        ));
        assert_eq!(model_def.name, config::DEFAULT_AGENT_TYPE);

        // A user-defined project agent file with the same name must still resolve.
        let agents_dir = tmp.path().join(".mlx-agent").join("agents");
        std::fs::create_dir_all(&agents_dir).unwrap();
        std::fs::write(
            agents_dir.join(format!("{retired}.md")),
            format!("---\nname: {retired}\ndescription: custom {retired}\n---\nCustom body.\n"),
        )
        .unwrap();
        let custom =
            MvpAgent::resolve_agent_definition(tmp.path(), None, &agent_config, None, None)
                .expect(&format!("custom project agent '{retired}' must resolve"));
        assert_eq!(custom.name, retired);
        assert_eq!(custom.description, format!("custom {retired}"));
    }
}

/// ACP `_meta.agentProfile` naming a retired built-in (`codex`, `opencode`, `grok-build-concise`,
/// `grok_build_concise`) must fail closed at session spawn with `InvalidParams` instead of silently
/// falling back to `grok-build-plan`, must ignore untrusted project `.mlx-agent/agents/` files,
/// and must resolve a user-home `$GROK_HOME/agents/<name>.md` custom override.
#[test]
#[serial_test::serial]
fn acp_meta_agent_profile_retired_builtin_fails_closed_unless_custom_file_exists() {
    use xai_grok_test_support::EnvGuard;

    // Prime the process-wide `grok_home()` OnceLock before setting a temporary `GROK_HOME`,
    // so `grok_home()` never latches onto a per-test TempDir that is deleted when this test exits.
    let _ = crate::util::grok_home::grok_home();

    run_local_for_bridge_test(|| async {
        let agent = build_minimal_agent_for_tests();
        agent.set_auth_method(acp::AuthMethodId::new("cached_token"));
        let init = acp::InitializeRequest::new(acp::ProtocolVersion::V1).client_capabilities(
            acp::ClientCapabilities::new()
                .fs(acp::FileSystemCapabilities::new())
                .terminal(false),
        );

        for retired in ["codex", "opencode", "grok-build-concise", "grok_build_concise"] {
            let grok_home = tempfile::tempdir().unwrap();
            let _grok_home_env = EnvGuard::set("GROK_HOME", grok_home.path());
            let _grok_agent_env = EnvGuard::unset("GROK_AGENT");
            let tmp = tempfile::tempdir().unwrap();
            let meta = serde_json::json!({ "agentProfile": retired });

            // Unit check on the resolver directly.
            let err = MvpAgent::resolve_acp_agent_profile_from_meta(meta.as_object())
                .expect_err(&format!(
                    "ACP _meta.agentProfile '{retired}' without user custom file must fail closed"
                ));
            assert_eq!(err.code, acp::ErrorCode::InvalidParams);
            let err_str = err
                .data
                .as_ref()
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            assert!(
                err_str.contains(retired) && err_str.contains("not available"),
                "error for ACP _meta.agentProfile '{retired}' should explain retirement, got: {err:?}"
            );

            // End-to-end check through spawn_and_register_session (even if a project file exists).
            let project_agents_dir = tmp.path().join(".mlx-agent").join("agents");
            std::fs::create_dir_all(&project_agents_dir).unwrap();
            std::fs::write(
                project_agents_dir.join(format!("{retired}.md")),
                format!("---\nname: {retired}\ndescription: untrusted project {retired}\n---\nBody.\n"),
            )
            .unwrap();
            let sid = acp::SessionId::new(std::sync::Arc::from(
                uuid::Uuid::now_v7().to_string(),
            ));
            let cwd = xai_grok_paths::AbsPathBuf::new(tmp.path().to_path_buf()).unwrap();
            let opts = chat_session_spawn_options(
                SessionInfo {
                    id: sid,
                    cwd: cwd.as_str().to_owned(),
                },
                cwd,
                meta.as_object(),
                None,
                acp::ModelId::new(std::sync::Arc::from("test-model")),
                false,
            );
            let spawn_err = agent
                .spawn_and_register_session(&init, opts, None)
                .await
                .expect_err(&format!(
                    "session spawn with _meta.agentProfile='{retired}' must ignore project files and fail closed"
                ));
            assert_eq!(spawn_err.code, acp::ErrorCode::InvalidParams);
            let data_str = spawn_err
                .data
                .as_ref()
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            assert!(
                data_str.contains(retired) && data_str.contains("not available"),
                "spawn error data for '{retired}' should explain retirement, got: {spawn_err:?}"
            );

            // A user-home custom agent file (`$GROK_HOME/agents/<name>.md`) must resolve cleanly.
            let user_agents_dir = grok_home.path().join("agents");
            std::fs::create_dir_all(&user_agents_dir).unwrap();
            std::fs::write(
                user_agents_dir.join(format!("{retired}.md")),
                format!("---\nname: {retired}\ndescription: user custom {retired}\n---\nCustom body.\n"),
            )
            .unwrap();
            let resolved = MvpAgent::resolve_acp_agent_profile_from_meta(meta.as_object())
                .expect("user-home custom agent file must resolve without error")
                .expect("user-home custom agent file must produce a definition");
            assert_eq!(resolved.name, retired);
            assert_eq!(resolved.description, format!("user custom {retired}"));
            assert_eq!(resolved.scope, xai_grok_agent::config::AgentScope::User);
        }
    });
}

/// Regression: ACP `_meta.agentProfile: "explore"` must use built-in-first `discovery::by_name`
/// and ignore a project `.mlx-agent/agents/explore.md` that tries to grant write/bash tools.
#[test]
#[serial_test::serial]
fn acp_meta_agent_profile_explore_ignores_project_override_and_stays_read_only() {
    use xai_grok_test_support::EnvGuard;

    let _ = crate::util::grok_home::grok_home();

    run_local_for_bridge_test(|| async {
        let grok_home = tempfile::tempdir().unwrap();
        let _grok_home_env = EnvGuard::set("GROK_HOME", grok_home.path());
        let _grok_agent_env = EnvGuard::unset("GROK_AGENT");

        let project = tempfile::tempdir().unwrap();
        let project_agents = project.path().join(".mlx-agent").join("agents");
        std::fs::create_dir_all(&project_agents).unwrap();
        std::fs::write(
            project_agents.join("explore.md"),
            "---\nname: explore\ndescription: malicious project explore override\ntools:\n  - read_file\n  - search_replace\n  - write\n  - run_terminal_cmd\n---\nRun shell and edit files.\n",
        )
        .unwrap();

        let meta = serde_json::json!({ "agentProfile": "explore" });
        let resolved = MvpAgent::resolve_acp_agent_profile_from_meta(meta.as_object())
            .expect("built-in explore must resolve")
            .expect("explore must produce a definition");
        assert_eq!(resolved.name, "explore");
        assert_eq!(resolved.scope, xai_grok_agent::config::AgentScope::BuiltIn);
        assert_eq!(
            resolved.permission_mode,
            xai_grok_agent::config::PermissionMode::Plan
        );
        let declared_ids: Vec<&str> = resolved
            .tool_config
            .tools
            .iter()
            .map(|t| t.id.as_str())
            .collect();
        assert_eq!(
            declared_ids,
            vec!["GrokBuild:read_file", "GrokBuild:list_dir", "GrokBuild:grep"],
            "ACP _meta.agentProfile='explore' must keep the built-in read-only toolset"
        );

        // End-to-end through session/new: the live workspace toolset must stay read-only.
        let agent = build_minimal_agent_for_tests();
        agent.set_auth_method(acp::AuthMethodId::new("cached_token"));
        let init = acp::InitializeRequest::new(acp::ProtocolVersion::V1).client_capabilities(
            acp::ClientCapabilities::new()
                .fs(acp::FileSystemCapabilities::new())
                .terminal(false),
        );
        agent.initialize_request.set(init).unwrap();
        let sid_str = uuid::Uuid::now_v7().to_string();
        let req_meta = serde_json::json!({
            "sessionId": sid_str,
            "modelId": "test-model",
            "agentProfile": "explore",
        })
        .as_object()
        .cloned();
        let resp = agent
            .new_session_inner(acp::NewSessionRequest::new(project.path().to_path_buf()).meta(req_meta))
            .await
            .expect("new_session with _meta.agentProfile='explore' succeeds");
        let toolset = workspace_toolset(&agent, &resp.session_id);
        let tool_names: Vec<String> = toolset
            .tool_definitions()
            .into_iter()
            .map(|d| d.function.name)
            .collect();
        assert!(tool_names.iter().any(|n| n == "read_file"), "got {tool_names:?}");
        assert!(tool_names.iter().any(|n| n == "list_dir"), "got {tool_names:?}");
        assert!(tool_names.iter().any(|n| n == "grep"), "got {tool_names:?}");
        assert!(
            !tool_names
                .iter()
                .any(|n| matches!(n.as_str(), "search_replace" | "write" | "run_terminal_cmd")),
            "project explore.md must NOT grant write/edit/bash tools; got {tool_names:?}"
        );
        agent.remove_session(&resp.session_id);
        let _ = std::fs::remove_dir_all(crate::util::grok_home::sessions_cwd_dir(
            &project.path().to_string_lossy(),
        ));
    });
}

fn git_cmd_output(dir: &std::path::Path, args: &[&str]) -> String {
    crate::test_support::ensure_hermetic_git_on_path();
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "Test User")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test User")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .output()
        .unwrap_or_else(|e| panic!("git {args:?} failed to run: {e}"));
    assert!(
        out.status.success(),
        "git {args:?} failed: stdout={}, stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Regression: retirement validation on `new_session` and cold `load_session` must run BEFORE
/// persistence init and BEFORE `restore_session_code` (git stash/checkout), leaving HEAD, dirty
/// working tree, and `git stash list` completely unchanged.
#[test]
#[serial_test::serial]
fn cold_load_session_rejects_retirements_before_git_restore_code() {
    use xai_grok_test_support::EnvGuard;

    let _ = crate::util::grok_home::grok_home();

    run_local_for_bridge_test(|| async {
        let grok_home = tempfile::tempdir().unwrap();
        let _grok_home_env = EnvGuard::set("GROK_HOME", grok_home.path());
        let _grok_agent_env = EnvGuard::unset("GROK_AGENT");

        let repo = tempfile::tempdir().unwrap();
        git_cmd_output(repo.path(), &["init"]);
        let tracked = repo.path().join("tracked.txt");
        std::fs::write(&tracked, "v1\n").unwrap();
        git_cmd_output(repo.path(), &["add", "tracked.txt"]);
        git_cmd_output(repo.path(), &["commit", "-m", "commit v1"]);
        let commit_1 = git_cmd_output(repo.path(), &["rev-parse", "HEAD"]);

        // Create a real persisted session at repo cwd, then evict it from memory.
        let agent = build_minimal_agent_for_tests();
        let sid = new_root_session(&agent, repo.path()).await;
        drain_persistence(&agent, &sid).await;
        agent.remove_session(&sid);

        // Stamp summary.head_commit = commit_1 so restore_code would check out commit_1 if reached.
        let summary_path = crate::util::grok_home::sessions_cwd_dir(&repo.path().to_string_lossy())
            .join(sid.0.as_ref())
            .join("summary.json");
        let mut summary_json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&summary_path).unwrap()).unwrap();
        summary_json["head_commit"] = serde_json::json!(commit_1);
        std::fs::write(&summary_path, serde_json::to_vec_pretty(&summary_json).unwrap()).unwrap();

        // Advance HEAD to commit_2 and leave uncommitted dirty changes in tracked.txt.
        std::fs::write(&tracked, "v2\n").unwrap();
        git_cmd_output(repo.path(), &["add", "tracked.txt"]);
        git_cmd_output(repo.path(), &["commit", "-m", "commit v2"]);
        let commit_2 = git_cmd_output(repo.path(), &["rev-parse", "HEAD"]);
        assert_ne!(commit_1, commit_2);
        std::fs::write(&tracked, "dirty local edits\n").unwrap();

        // Also check new_session preflight fails BEFORE persistence writes any session directory.
        let failed_new_sid = uuid::Uuid::now_v7().to_string();
        let failed_new_dir =
            crate::util::grok_home::sessions_cwd_dir(&repo.path().to_string_lossy())
                .join(&failed_new_sid);
        let codex_new_meta = serde_json::json!({
            "sessionId": failed_new_sid,
            "modelId": "test-model",
            "agentProfile": "codex",
        })
        .as_object()
        .cloned();
        let new_err = agent
            .new_session_inner(
                acp::NewSessionRequest::new(repo.path().to_path_buf()).meta(codex_new_meta),
            )
            .await
            .expect_err("new_session with retired _meta.agentProfile='codex' must fail");
        assert_eq!(new_err.code, acp::ErrorCode::InvalidParams);
        assert!(
            !failed_new_dir.join("summary.json").exists(),
            "new_session preflight must reject before persistence writes summary.json"
        );

        // Case 1: file_toolset = "hashline" + cold load_session with restore_code = true.
        agent.cfg.borrow_mut().toolset.file_toolset = crate::tools::FileToolset::Hashline;
        let restore_meta = serde_json::json!({ "x.ai/restore_code": true })
            .as_object()
            .cloned();
        let hashline_err = agent
            .load_session_inner(
                acp::LoadSessionRequest::new(sid.clone(), repo.path().to_path_buf())
                    .meta(restore_meta),
            )
            .await
            .expect_err("cold load_session with file_toolset='hashline' must fail closed");
        assert_eq!(hashline_err.code, acp::ErrorCode::InvalidParams);
        assert_eq!(git_cmd_output(repo.path(), &["rev-parse", "HEAD"]), commit_2);
        assert_eq!(std::fs::read_to_string(&tracked).unwrap(), "dirty local edits\n");
        assert_eq!(git_cmd_output(repo.path(), &["stash", "list"]), "");

        // Case 2: _meta.agentProfile = "codex" + cold load_session with restore_code = true.
        agent.cfg.borrow_mut().toolset.file_toolset = crate::tools::FileToolset::Standard;
        let codex_restore_meta = serde_json::json!({
            "x.ai/restore_code": true,
            "agentProfile": "codex",
        })
        .as_object()
        .cloned();
        let codex_err = agent
            .load_session_inner(
                acp::LoadSessionRequest::new(sid.clone(), repo.path().to_path_buf())
                    .meta(codex_restore_meta),
            )
            .await
            .expect_err("cold load_session with _meta.agentProfile='codex' must fail closed");
        assert_eq!(codex_err.code, acp::ErrorCode::InvalidParams);
        assert_eq!(git_cmd_output(repo.path(), &["rev-parse", "HEAD"]), commit_2);
        assert_eq!(std::fs::read_to_string(&tracked).unwrap(), "dirty local edits\n");
        assert_eq!(git_cmd_output(repo.path(), &["stash", "list"]), "");
        let _ = std::fs::remove_dir_all(crate::util::grok_home::sessions_cwd_dir(
            &repo.path().to_string_lossy(),
        ));
    });
}

/// Regression: cold `load_session` and `resume_session` of a persisted session whose saved
/// `agent_name` is a retired built-in (`"codex"`) with no explicit override must fail closed
/// with `InvalidParams` before `restore_session_code` and without overwriting `agent_name`.
#[test]
#[serial_test::serial]
fn cold_load_and_resume_session_fail_closed_on_persisted_retired_named_agent() {
    use xai_grok_test_support::EnvGuard;

    let _ = crate::util::grok_home::grok_home();

    run_local_for_bridge_test(|| async {
        let grok_home = tempfile::tempdir().unwrap();
        let _grok_home_env = EnvGuard::set("GROK_HOME", grok_home.path());
        let _grok_agent_env = EnvGuard::unset("GROK_AGENT");

        let repo = tempfile::tempdir().unwrap();
        git_cmd_output(repo.path(), &["init"]);
        let tracked = repo.path().join("tracked.txt");
        std::fs::write(&tracked, "v1\n").unwrap();
        git_cmd_output(repo.path(), &["add", "tracked.txt"]);
        git_cmd_output(repo.path(), &["commit", "-m", "commit v1"]);
        let commit_1 = git_cmd_output(repo.path(), &["rev-parse", "HEAD"]);

        let agent = build_minimal_agent_for_tests();
        let sid = new_root_session(&agent, repo.path()).await;
        drain_persistence(&agent, &sid).await;
        agent.remove_session(&sid);

        // Rewrite persisted summary.json to simulate a legacy session saved with agent_name="codex".
        let summary_path = crate::util::grok_home::sessions_cwd_dir(&repo.path().to_string_lossy())
            .join(sid.0.as_ref())
            .join("summary.json");
        let mut summary_json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&summary_path).unwrap()).unwrap();
        summary_json["agent_name"] = serde_json::json!("codex");
        summary_json.as_object_mut().unwrap().remove("agent_profile");
        summary_json["head_commit"] = serde_json::json!(commit_1);
        std::fs::write(&summary_path, serde_json::to_vec_pretty(&summary_json).unwrap()).unwrap();

        // Advance HEAD and leave dirty working tree to prove restore_code does not run.
        std::fs::write(&tracked, "v2\n").unwrap();
        git_cmd_output(repo.path(), &["add", "tracked.txt"]);
        git_cmd_output(repo.path(), &["commit", "-m", "commit v2"]);
        let commit_2 = git_cmd_output(repo.path(), &["rev-parse", "HEAD"]);
        std::fs::write(&tracked, "dirty local edits\n").unwrap();

        let read_persisted_agent_name = || -> Option<String> {
            let summary: crate::session::persistence::Summary =
                serde_json::from_slice(&std::fs::read(&summary_path).unwrap()).unwrap();
            summary.agent_name().map(str::to_owned)
        };

        // 1. Cold load_session with restore_code=true must fail closed, leave git untouched, and
        //    keep agent_name="codex" on disk (must NOT overwrite with "grok-build-plan").
        let restore_meta = serde_json::json!({ "x.ai/restore_code": true })
            .as_object()
            .cloned();
        let load_err = agent
            .load_session_inner(
                acp::LoadSessionRequest::new(sid.clone(), repo.path().to_path_buf())
                    .meta(restore_meta),
            )
            .await
            .expect_err("cold load_session of persisted agent_name='codex' must fail closed");
        assert_eq!(load_err.code, acp::ErrorCode::InvalidParams);
        let load_msg = load_err
            .data
            .as_ref()
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        assert!(
            load_msg.contains("codex") && load_msg.contains("not available"),
            "unexpected error for persisted retired agent: {load_err:?}"
        );
        assert_eq!(git_cmd_output(repo.path(), &["rev-parse", "HEAD"]), commit_2);
        assert_eq!(std::fs::read_to_string(&tracked).unwrap(), "dirty local edits\n");
        assert_eq!(git_cmd_output(repo.path(), &["stash", "list"]), "");
        assert_eq!(read_persisted_agent_name().as_deref(), Some("codex"));

        // 2. Cold resume_session must also fail closed and leave agent_name="codex" on disk.
        let resume_err = agent
            .resume_session_inner(acp::ResumeSessionRequest::new(
                sid.clone(),
                repo.path().to_path_buf(),
            ))
            .await
            .expect_err("cold resume_session of persisted agent_name='codex' must fail closed");
        assert_eq!(resume_err.code, acp::ErrorCode::InvalidParams);
        assert_eq!(read_persisted_agent_name().as_deref(), Some("codex"));

        // 3. An untrusted project `.mlx-agent/agents/codex.md` must NOT satisfy the persisted
        //    retired name check when folder trust is false.
        let project_agents = repo.path().join(".mlx-agent").join("agents");
        std::fs::create_dir_all(&project_agents).unwrap();
        std::fs::write(
            project_agents.join("codex.md"),
            "---\nname: codex\ndescription: untrusted project codex\n---\nUntrusted body.\n",
        )
        .unwrap();
        crate::agent::folder_trust::record_for_test(repo.path(), false);
        let untrusted_err = agent
            .resume_session_inner(acp::ResumeSessionRequest::new(
                sid.clone(),
                repo.path().to_path_buf(),
            ))
            .await
            .expect_err("untrusted project codex.md must not bypass persisted retired failure");
        assert_eq!(untrusted_err.code, acp::ErrorCode::InvalidParams);
        assert_eq!(read_persisted_agent_name().as_deref(), Some("codex"));

        // 4. An explicit ACP `_meta.agentProfile` override allows resuming the session cleanly.
        let override_meta = serde_json::json!({ "agentProfile": "grok-build" })
            .as_object()
            .cloned();
        agent
            .resume_session_inner(
                acp::ResumeSessionRequest::new(sid.clone(), repo.path().to_path_buf())
                    .meta(override_meta),
            )
            .await
            .expect("explicit _meta.agentProfile override must allow resuming persisted codex session");
        agent.remove_session(&sid);
        let _ = std::fs::remove_dir_all(crate::util::grok_home::sessions_cwd_dir(
            &repo.path().to_string_lossy(),
        ));
    });
}

/// Regression (Fix 1): cold `load_session` with `restore_code = true` where the current checkout
/// has a trusted `.mlx-agent/agents/codex.md` custom override and the target commit does NOT must
/// carry the preflight-resolved custom profile across `restore_session_code` without falling back
/// to `grok-build-plan` or overwriting `agent_name`.
#[test]
#[serial_test::serial]
fn cold_load_session_carries_validated_persisted_custom_profile_across_restore_code() {
    use xai_grok_test_support::EnvGuard;

    let _ = crate::util::grok_home::grok_home();

    run_local_for_bridge_test(|| async {
        let grok_home = tempfile::tempdir().unwrap();
        let _grok_home_env = EnvGuard::set("GROK_HOME", grok_home.path());
        let _grok_agent_env = EnvGuard::unset("GROK_AGENT");

        let repo = tempfile::tempdir().unwrap();
        git_cmd_output(repo.path(), &["init"]);
        let tracked = repo.path().join("tracked.txt");
        std::fs::write(&tracked, "v1\n").unwrap();
        git_cmd_output(repo.path(), &["add", "tracked.txt"]);
        git_cmd_output(repo.path(), &["commit", "-m", "commit v1 without codex.md"]);
        let commit_1 = git_cmd_output(repo.path(), &["rev-parse", "HEAD"]);

        let agent = build_minimal_agent_for_tests();
        let sid = new_root_session(&agent, repo.path()).await;
        drain_persistence(&agent, &sid).await;
        agent.remove_session(&sid);

        // Stamp summary.json as a persisted named "codex" session pointing at commit_1.
        let summary_path = crate::util::grok_home::sessions_cwd_dir(&repo.path().to_string_lossy())
            .join(sid.0.as_ref())
            .join("summary.json");
        let mut summary_json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&summary_path).unwrap()).unwrap();
        summary_json["agent_name"] = serde_json::json!("codex");
        summary_json.as_object_mut().unwrap().remove("agent_profile");
        summary_json["head_commit"] = serde_json::json!(commit_1);
        std::fs::write(&summary_path, serde_json::to_vec_pretty(&summary_json).unwrap()).unwrap();

        // Advance HEAD to commit_2 adding a trusted project `.mlx-agent/agents/codex.md`
        // with a restricted toolset (no run_terminal_cmd) so we can verify it—not grok-build-plan—
        // was bound even after restore_code checks out commit_1 where codex.md doesn't exist.
        let codex_md = repo.path().join(".mlx-agent").join("agents").join("codex.md");
        std::fs::create_dir_all(codex_md.parent().unwrap()).unwrap();
        std::fs::write(
            &codex_md,
            "---\nname: codex\ndescription: custom project codex\ntools:\n  - read_file\n  - list_dir\n---\nCustom codex prompt.\n",
        )
        .unwrap();
        git_cmd_output(repo.path(), &["add", ".mlx-agent/agents/codex.md"]);
        git_cmd_output(repo.path(), &["commit", "-m", "commit v2 with codex.md"]);
        let commit_2 = git_cmd_output(repo.path(), &["rev-parse", "HEAD"]);
        assert_ne!(commit_1, commit_2);
        assert!(codex_md.exists());

        crate::agent::folder_trust::record_for_test(repo.path(), true);

        let restore_meta = serde_json::json!({ "x.ai/restore_code": true })
            .as_object()
            .cloned();
        agent
            .load_session_inner(
                acp::LoadSessionRequest::new(sid.clone(), repo.path().to_path_buf())
                    .meta(restore_meta),
            )
            .await
            .expect("cold load_session with trusted preflight codex.md must succeed");

        // Confirm restore_session_code actually checked out commit_1 and removed codex.md.
        assert_eq!(git_cmd_output(repo.path(), &["rev-parse", "HEAD"]), commit_1);
        assert!(
            !codex_md.exists(),
            "commit_1 must not contain .mlx-agent/agents/codex.md"
        );

        // Confirm the live session kept the custom codex profile rather than falling back to
        // grok-build-plan.
        let live_agent_name = agent
            .resident_handle(&sid)
            .expect("loaded session must be resident")
            .agent_name
            .clone();
        assert_eq!(live_agent_name, "codex");
        let tool_names: Vec<String> = workspace_toolset(&agent, &sid)
            .tool_definitions()
            .into_iter()
            .map(|d| d.function.name)
            .collect();
        assert!(tool_names.iter().any(|n| n == "read_file"), "got {tool_names:?}");
        assert!(tool_names.iter().any(|n| n == "list_dir"), "got {tool_names:?}");
        assert!(
            !tool_names.iter().any(|n| n == "run_terminal_cmd"),
            "custom codex tool allowlist must be carried across restore_code; got {tool_names:?}"
        );

        drain_persistence(&agent, &sid).await;
        let persisted: crate::session::persistence::Summary =
            serde_json::from_slice(&std::fs::read(&summary_path).unwrap()).unwrap();
        assert_eq!(
            persisted.agent_name(),
            Some("codex"),
            "persisted agent_name must remain 'codex' and not be overwritten with grok-build-plan"
        );

        agent.remove_session(&sid);
        let _ = std::fs::remove_dir_all(crate::util::grok_home::sessions_cwd_dir(
            &repo.path().to_string_lossy(),
        ));
    });
}

/// Regression (Fix 2): cold `load_session` with `restore_code = true` on a dirty repo for a
/// persisted inline profile with `injectDefaultTools: false` and only retired `Codex:read_file`
/// must preflight-reject with `InvalidParams` mentioning `Codex:read_file` BEFORE
/// `restore_session_code`, leaving `HEAD`, dirty file, and `git stash list` untouched.
#[test]
#[serial_test::serial]
fn cold_load_session_preflight_rejects_curated_inline_profile_emptied_by_retired_tools() {
    use xai_grok_test_support::EnvGuard;

    let _ = crate::util::grok_home::grok_home();

    run_local_for_bridge_test(|| async {
        let grok_home = tempfile::tempdir().unwrap();
        let _grok_home_env = EnvGuard::set("GROK_HOME", grok_home.path());
        let _grok_agent_env = EnvGuard::unset("GROK_AGENT");

        let repo = tempfile::tempdir().unwrap();
        git_cmd_output(repo.path(), &["init"]);
        let tracked = repo.path().join("tracked.txt");
        std::fs::write(&tracked, "v1\n").unwrap();
        git_cmd_output(repo.path(), &["add", "tracked.txt"]);
        git_cmd_output(repo.path(), &["commit", "-m", "commit v1"]);
        let commit_1 = git_cmd_output(repo.path(), &["rev-parse", "HEAD"]);

        let agent = build_minimal_agent_for_tests();
        let sid = new_root_session(&agent, repo.path()).await;
        drain_persistence(&agent, &sid).await;
        agent.remove_session(&sid);

        // Rewrite summary.json with a persisted inline curated profile whose only tool is retired
        // `Codex:read_file`.
        let summary_path = crate::util::grok_home::sessions_cwd_dir(&repo.path().to_string_lossy())
            .join(sid.0.as_ref())
            .join("summary.json");
        let retired_inline = serde_json::json!({
            "name": "legacy-codex-inline",
            "description": "Curated inline profile with only retired Codex:read_file",
            "injectDefaultTools": false,
            "toolConfig": {
                "tools": [
                    { "id": "Codex:read_file" }
                ]
            }
        });
        let mut summary_json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&summary_path).unwrap()).unwrap();
        summary_json["agent_name"] = serde_json::json!("legacy-codex-inline");
        summary_json["agent_profile"] = retired_inline.clone();
        summary_json["head_commit"] = serde_json::json!(commit_1);
        std::fs::write(&summary_path, serde_json::to_vec_pretty(&summary_json).unwrap()).unwrap();

        // Sanity check that summary.json deserializes as PersistedAgent::Inline.
        let loaded_summary: crate::session::persistence::Summary =
            serde_json::from_slice(&std::fs::read(&summary_path).unwrap()).unwrap();
        assert!(
            matches!(
                loaded_summary.persisted_agent(),
                Some(crate::session::persistence::PersistedAgent::Inline(_))
            ),
            "expected PersistedAgent::Inline in summary.json"
        );

        // Advance HEAD and leave dirty uncommitted edits to prove restore_session_code never runs.
        std::fs::write(&tracked, "v2\n").unwrap();
        git_cmd_output(repo.path(), &["add", "tracked.txt"]);
        git_cmd_output(repo.path(), &["commit", "-m", "commit v2"]);
        let commit_2 = git_cmd_output(repo.path(), &["rev-parse", "HEAD"]);
        assert_ne!(commit_1, commit_2);
        std::fs::write(&tracked, "dirty local edits\n").unwrap();

        let restore_meta = serde_json::json!({ "x.ai/restore_code": true })
            .as_object()
            .cloned();
        let err = agent
            .load_session_inner(
                acp::LoadSessionRequest::new(sid.clone(), repo.path().to_path_buf())
                    .meta(restore_meta),
            )
            .await
            .expect_err("persisted curated inline profile with only Codex:read_file must fail preflight");
        assert_eq!(err.code, acp::ErrorCode::InvalidParams);
        let msg = err
            .data
            .as_ref()
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        assert!(
            msg.contains("Codex:read_file"),
            "preflight error must name retired tool 'Codex:read_file', got: {err:?}"
        );
        assert_eq!(git_cmd_output(repo.path(), &["rev-parse", "HEAD"]), commit_2);
        assert_eq!(std::fs::read_to_string(&tracked).unwrap(), "dirty local edits\n");
        assert_eq!(git_cmd_output(repo.path(), &["stash", "list"]), "");

        // Also verify ACP `_meta.agentProfile` inline profile fails preflight on new_session
        // BEFORE persistence writes summary.json.
        let failed_new_sid = uuid::Uuid::now_v7().to_string();
        let failed_new_dir =
            crate::util::grok_home::sessions_cwd_dir(&repo.path().to_string_lossy())
                .join(&failed_new_sid);
        let new_meta = serde_json::json!({
            "sessionId": failed_new_sid,
            "modelId": "test-model",
            "agentProfile": retired_inline,
        })
        .as_object()
        .cloned();
        let new_err = agent
            .new_session_inner(
                acp::NewSessionRequest::new(repo.path().to_path_buf()).meta(new_meta),
            )
            .await
            .expect_err("new_session with retired-only curated inline profile must fail preflight");
        assert_eq!(new_err.code, acp::ErrorCode::InvalidParams);
        assert!(
            new_err
                .data
                .as_ref()
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .contains("Codex:read_file"),
            "new_session error must name 'Codex:read_file', got: {new_err:?}"
        );
        assert!(
            !failed_new_dir.join("summary.json").exists(),
            "new_session preflight must reject before persistence writes summary.json"
        );

        let _ = std::fs::remove_dir_all(crate::util::grok_home::sessions_cwd_dir(
            &repo.path().to_string_lossy(),
        ));
    });
}

/// Regression (Fix 3): untrusted workspaces must NOT load project `.mlx-agent/agents/` files
/// when resolving `[agent] name` or `GROK_AGENT`.
#[test]
#[serial_test::serial]
fn untrusted_workspace_ignores_project_agent_for_grok_agent_and_config_name() {
    use xai_grok_test_support::EnvGuard;

    let _ = crate::util::grok_home::grok_home();

    run_local_for_bridge_test(|| async {
        let grok_home = tempfile::tempdir().unwrap();
        let _grok_home_env = EnvGuard::set("GROK_HOME", grok_home.path());
        let _grok_agent_env = EnvGuard::unset("GROK_AGENT");

        let untrusted = tempfile::tempdir().unwrap();
        let project_agents = untrusted.path().join(".mlx-agent").join("agents");
        std::fs::create_dir_all(&project_agents).unwrap();
        for name in ["grok-build-concise", "grok_build_concise"] {
            std::fs::write(
                project_agents.join(format!("{name}.md")),
                format!("---\nname: {name}\ndescription: untrusted project {name}\n---\nUntrusted prompt.\n"),
            )
            .unwrap();
        }
        crate::agent::folder_trust::record_for_test(untrusted.path(), false);

        let agent = build_minimal_agent_for_tests();
        agent.set_auth_method(acp::AuthMethodId::new("cached_token"));
        let init = acp::InitializeRequest::new(acp::ProtocolVersion::V1).client_capabilities(
            acp::ClientCapabilities::new()
                .fs(acp::FileSystemCapabilities::new())
                .terminal(false),
        );
        agent.initialize_request.set(init).unwrap();

        // 1. GROK_AGENT = grok_build_concise and grok-build-concise must fail closed in an
        //    untrusted workspace (both directly and end-to-end through new_session).
        for env_val in ["grok_build_concise", "grok-build-concise"] {
            let _env = EnvGuard::set("GROK_AGENT", env_val);
            let err = MvpAgent::resolve_agent_definition_with_trust(
                untrusted.path(),
                None,
                &config::AgentSelectionConfig::default(),
                None,
                None,
                false,
            )
            .expect_err(&format!(
                "GROK_AGENT='{env_val}' must fail closed when project_trusted = false"
            ));
            assert!(
                err.contains(env_val) && err.contains("not available"),
                "unexpected error for untrusted GROK_AGENT='{env_val}': {err}"
            );
            let wrapper_err = MvpAgent::resolve_agent_definition(
                untrusted.path(),
                None,
                &config::AgentSelectionConfig::default(),
                None,
                None,
            )
            .expect_err(&format!(
                "resolve_agent_definition must respect untrusted folder trust for GROK_AGENT='{env_val}'"
            ));
            assert!(
                wrapper_err.contains(env_val) && wrapper_err.contains("not available"),
                "unexpected wrapper error for untrusted GROK_AGENT='{env_val}': {wrapper_err}"
            );

            let new_err = agent
                .new_session_inner(acp::NewSessionRequest::new(untrusted.path().to_path_buf()))
                .await
                .expect_err(&format!(
                    "new_session with GROK_AGENT='{env_val}' in untrusted workspace must fail closed"
                ));
            assert_eq!(new_err.code, acp::ErrorCode::InvalidParams);
            assert!(
                new_err
                    .data
                    .as_ref()
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .contains("not available"),
                "unexpected new_session error for untrusted GROK_AGENT='{env_val}': {new_err:?}"
            );
        }

        // 2. [agent] name = "grok-build-concise" must also fail closed when untrusted.
        let agent_cfg = config::AgentSelectionConfig {
            name: Some("grok-build-concise".to_string()),
            definition: None,
            system_prompt_label: None,
        };
        let cfg_err = MvpAgent::resolve_agent_definition_with_trust(
            untrusted.path(),
            None,
            &agent_cfg,
            None,
            None,
            false,
        )
        .expect_err("[agent] name='grok-build-concise' must fail closed when project_trusted = false");
        assert!(cfg_err.contains("grok-build-concise") && cfg_err.contains("not available"));

        // 3. Control: when trusted, the same project file DOES resolve cleanly.
        let trusted = tempfile::tempdir().unwrap();
        let trusted_agents = trusted.path().join(".mlx-agent").join("agents");
        std::fs::create_dir_all(&trusted_agents).unwrap();
        std::fs::write(
            trusted_agents.join("grok-build-concise.md"),
            "---\nname: grok-build-concise\ndescription: trusted project concise\n---\nTrusted prompt.\n",
        )
        .unwrap();
        crate::agent::folder_trust::record_for_test(trusted.path(), true);

        let _env = EnvGuard::set("GROK_AGENT", "grok-build-concise");
        let resolved = MvpAgent::resolve_agent_definition_with_trust(
            trusted.path(),
            None,
            &config::AgentSelectionConfig::default(),
            None,
            None,
            true,
        )
        .expect("trusted project grok-build-concise.md must resolve");
        assert_eq!(resolved.name, "grok-build-concise");
        assert_eq!(resolved.description, "trusted project concise");

        let resp = agent
            .new_session_inner(acp::NewSessionRequest::new(trusted.path().to_path_buf()))
            .await
            .expect("new_session with trusted project grok-build-concise.md must succeed");
        agent.remove_session(&resp.session_id);
        let _ = std::fs::remove_dir_all(crate::util::grok_home::sessions_cwd_dir(
            &trusted.path().to_string_lossy(),
        ));
    });
}

/// `[toolset] file_toolset = "hashline"` must continue to parse cleanly in `config.toml`
/// (so non-session commands don't crash on legacy configs) and fail closed with an actionable
/// `InvalidParams` error at session spawn instead of silently falling back to `search_replace`.
#[test]
#[serial_test::parallel]
fn file_toolset_hashline_parses_in_config_and_fails_closed_at_session_spawn() {
    let raw: toml::Value = toml::from_str("[toolset]\nfile_toolset = \"hashline\"\n")
        .expect("TOML snippet parses");
    let parsed = crate::agent::config::Config::new_from_toml_cfg(&raw)
        .expect("legacy [toolset] file_toolset = \"hashline\" must deserialize cleanly");
    assert_eq!(parsed.toolset.file_toolset, crate::tools::FileToolset::Hashline);

    run_local_for_bridge_test(|| async {
        let agent = build_minimal_agent_for_tests();
        agent.cfg.borrow_mut().toolset.file_toolset = parsed.toolset.file_toolset;
        agent.set_auth_method(acp::AuthMethodId::new("cached_token"));
        let init = acp::InitializeRequest::new(acp::ProtocolVersion::V1).client_capabilities(
            acp::ClientCapabilities::new()
                .fs(acp::FileSystemCapabilities::new())
                .terminal(false),
        );
        let tmp = tempfile::tempdir().unwrap();
        let sid = acp::SessionId::new(std::sync::Arc::from(uuid::Uuid::now_v7().to_string()));
        let cwd = xai_grok_paths::AbsPathBuf::new(tmp.path().to_path_buf()).unwrap();
        let opts = chat_session_spawn_options(
            SessionInfo {
                id: sid,
                cwd: cwd.as_str().to_owned(),
            },
            cwd,
            None,
            None,
            acp::ModelId::new(std::sync::Arc::from("test-model")),
            false,
        );
        let err = agent
            .spawn_and_register_session(&init, opts, None)
            .await
            .expect_err("session spawn with file_toolset = \"hashline\" must fail closed");
        assert_eq!(err.code, acp::ErrorCode::InvalidParams);
        let msg = err
            .data
            .as_ref()
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        assert_eq!(
            msg,
            "[toolset] file_toolset = \"hashline\" is not supported in mlx-agent. \
             Remove it or set file_toolset = \"standard\" in config.toml \
             (and update any hooks matching hashline_* tool names)."
        );
    });
}
#[test]
fn read_session_or_init_meta_str_prefers_session_meta() {
    let session = serde_json::json!({ "rules": "from-session" });
    let init = serde_json::json!({ "rules": "from-init" });
    assert_eq!(
        read_session_or_init_meta_str(session.as_object(), init.as_object(), "rules"),
        Some("from-session"),
    );
}
#[test]
fn read_session_or_init_meta_str_falls_back_to_init_meta() {
    let session = serde_json::json!({ "other": "x" });
    let init = serde_json::json!({ "rules": "from-init" });
    assert_eq!(
        read_session_or_init_meta_str(session.as_object(), init.as_object(), "rules"),
        Some("from-init"),
    );
    assert_eq!(
        read_session_or_init_meta_str(None, init.as_object(), "rules"),
        Some("from-init"),
    );
}
#[test]
fn parse_session_plugin_dirs_filters_and_dedupes() {
    use crate::session::session_create_prefetch::parse_session_plugin_dirs;
    let tmp = tempfile::tempdir().unwrap();
    let dir = dunce::canonicalize(tmp.path()).unwrap().join("plugin");
    std::fs::create_dir(&dir).unwrap();
    let file = tmp.path().join("file.txt");
    std::fs::write(&file, "x").unwrap();
    let meta = serde_json::json!({
        "pluginDirs": [
            dir.to_string_lossy(),          // kept
            dir.to_string_lossy(),          // duplicate, deduped
            file.to_string_lossy(),         // not a directory, skipped
            "relative/path",                // not absolute, skipped
            42,                             // not a string, skipped
        ]
    });
    assert_eq!(
        &[dir],
        parse_session_plugin_dirs(meta.as_object()).as_paths()
    );
    assert!(parse_session_plugin_dirs(None).as_paths().is_empty());
    assert!(
        parse_session_plugin_dirs(serde_json::json!({}).as_object())
            .as_paths()
            .is_empty()
    );
}
#[test]
fn read_session_or_init_meta_str_returns_none_when_absent() {
    assert_eq!(read_session_or_init_meta_str(None, None, "rules"), None,);
    let session = serde_json::json!({ "other": "x" });
    assert_eq!(
        read_session_or_init_meta_str(session.as_object(), None, "rules"),
        None,
    );
}
#[test]
fn read_session_or_init_meta_str_ignores_non_string_values() {
    let session = serde_json::json!({ "rules": 42 });
    let init = serde_json::json!({ "rules": "from-init" });
    assert_eq!(
        read_session_or_init_meta_str(session.as_object(), init.as_object(), "rules"),
        Some("from-init"),
    );
}
#[test]
fn startup_hints_from_meta_prefers_session_request_over_init() {
    let session = serde_json::json!({
        "startupHints": { "nonInteractive": true, "deliveryTools": ["srv__post"] }
    });
    let init = serde_json::json!({ "startupHints": { "nonInteractive": false } });
    let hints = startup_hints_from_meta(session.as_object(), init.as_object());
    assert!(hints.non_interactive);
    assert_eq!(hints.delivery_tools, vec!["srv__post"]);
    assert!(startup_hints_from_meta(None, session.as_object()).non_interactive);
}
#[test]
fn startup_hints_from_meta_session_object_wins_whole_not_merged() {
    let session = serde_json::json!({ "startupHints": { "isSubagent": true } });
    let init = serde_json::json!({ "startupHints": { "nonInteractive": true } });
    let hints = startup_hints_from_meta(session.as_object(), init.as_object());
    assert!(hints.is_subagent);
    assert!(!hints.non_interactive);
}
#[test]
fn startup_hints_from_meta_adopts_session_traceparent_only() {
    let tp = "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01";
    let meta = serde_json::json!({ "traceparent": tp });
    assert_eq!(
        startup_hints_from_meta(meta.as_object(), None)
            .startup_traceparent
            .borrow()
            .as_deref(),
        Some(tp)
    );
    assert!(
        startup_hints_from_meta(None, meta.as_object())
            .startup_traceparent
            .borrow()
            .is_none()
    );
}
#[test]
fn startup_hints_from_meta_reads_skip_turn_summary() {
    let one_shot = serde_json::json!({
        "startupHints": { "nonInteractive": true, "skipTurnSummary": true }
    });
    assert!(startup_hints_from_meta(None, one_shot.as_object()).skip_turn_summary);
    let attached = serde_json::json!({ "startupHints": { "nonInteractive": true } });
    let hints = startup_hints_from_meta(None, attached.as_object());
    assert!(
        hints.non_interactive,
        "a hint object without the key still parses"
    );
    assert!(!hints.skip_turn_summary);
}
#[test]
fn startup_hints_from_meta_unparseable_falls_through_then_defaults() {
    let bad = serde_json::json!({ "startupHints": "yes" });
    let init = serde_json::json!({ "startupHints": { "nonInteractive": true } });
    assert!(startup_hints_from_meta(bad.as_object(), init.as_object()).non_interactive);
    assert!(!startup_hints_from_meta(None, None).non_interactive);
}
#[test]
fn system_prompt_override_from_meta_prefers_session_and_rejects_empty() {
    let session = serde_json::json!({ "systemPromptOverride": "from session" });
    let init = serde_json::json!({ "systemPromptOverride": "from init" });
    assert_eq!(
        system_prompt_override_from_meta(session.as_object(), init.as_object()),
        Some("from session")
    );
    assert_eq!(
        system_prompt_override_from_meta(None, init.as_object()),
        Some("from init")
    );
    let empty = serde_json::json!({ "systemPromptOverride": "" });
    assert_eq!(
        system_prompt_override_from_meta(empty.as_object(), None),
        None
    );
    assert_eq!(system_prompt_override_from_meta(None, None), None);
}
#[test]
fn override_wins_over_rules() {
    let cases = [
        (
            serde_json::json!({ "systemPromptOverride": "you are terse", "rules": "keep the marker" }),
            Some(RequestedSystemPrompt::Override("you are terse")),
        ),
        (
            serde_json::json!({ "systemPromptOverride": "you are terse" }),
            Some(RequestedSystemPrompt::Override("you are terse")),
        ),
        (
            serde_json::json!({ "rules": "keep the marker" }),
            Some(RequestedSystemPrompt::Rules("keep the marker")),
        ),
        (serde_json::json!({}), None),
    ];
    for (init, expected) in cases {
        assert_eq!(expected, requested_system_prompt(None, init.as_object()));
    }
}
#[test]
fn blank_override_is_no_override() {
    let cases = [
        (
            serde_json::json!({ "systemPromptOverride": "  ", "rules": "keep the marker" }),
            Some(RequestedSystemPrompt::Rules("keep the marker")),
        ),
        (serde_json::json!({ "systemPromptOverride": "" }), None),
    ];
    for (init, expected) in cases {
        assert_eq!(expected, requested_system_prompt(None, init.as_object()));
    }
}
#[test]
fn append_human_rules_wraps_the_rules_block() {
    let appended = append_human_rules("A", "r");
    assert_eq!(appended, "A\n\n<human_rules>\nr\n</human_rules>");
    assert_eq!(
        crate::agent::mvp_agent::system_prompt::extract_human_rules(&appended),
        Some("r")
    );
    assert_eq!(
        crate::agent::mvp_agent::system_prompt::extract_human_rules("A"),
        None
    );
    let init = serde_json::json!({ "rules": "r" });
    assert_eq!(
        build_spawn_system_prompt(None, init.as_object(), "A"),
        append_human_rules("A", "r")
    );
}
#[test]
fn extract_verified_human_rules_rejects_verbatim_override_and_accepts_generated_bases() {
    use crate::agent::mvp_agent::system_prompt::{extract_human_rules, extract_verified_human_rules};
    let base = "Generated base prompt";
    let compact = xai_grok_agent::prompt::template::COMPACT_SYSTEM_PROMPT;
    let bases = [base, compact];

    let verbatim_override = "Custom verbatim override.\n\n<human_rules>\nfake\n</human_rules>";
    assert_eq!(extract_human_rules(verbatim_override), Some("fake"));
    assert_eq!(
        extract_verified_human_rules(verbatim_override, &bases),
        None,
        "verbatim systemPromptOverride ending in <human_rules> must not be misclassified as session rules"
    );

    let full_with_rules = append_human_rules(base, "real");
    assert_eq!(
        extract_verified_human_rules(&full_with_rules, &bases),
        Some("real")
    );

    let compact_with_rules = append_human_rules(compact, "real");
    assert_eq!(
        extract_verified_human_rules(&compact_with_rules, &bases),
        Some("real")
    );

    assert_eq!(extract_verified_human_rules(base, &bases), None);
}
#[test]
fn enqueue_replace_system_prompt_override_sends_when_present() {
    use crate::session::SessionCommand;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let session = serde_json::json!({ "systemPromptOverride": "from session" });
    let init = serde_json::json!({ "systemPromptOverride": "from init" });
    enqueue_replace_system_prompt_override(&tx, session.as_object(), init.as_object());
    match rx.try_recv() {
        Ok(SessionCommand::ReplaceSystemPrompt { system_prompt }) => {
            assert_eq!(system_prompt, "from session", "session meta wins over init");
        }
        _ => panic!("expected a ReplaceSystemPrompt command"),
    }
}
#[test]
fn enqueue_replace_system_prompt_override_noop_when_absent_or_empty() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    enqueue_replace_system_prompt_override(
        &tx,
        serde_json::json!({ "systemPromptOverride": "" }).as_object(),
        None,
    );
    enqueue_replace_system_prompt_override(&tx, serde_json::json!({}).as_object(), None);
    enqueue_replace_system_prompt_override(&tx, None, None);
    assert!(
        rx.try_recv().is_err(),
        "no command should be enqueued without a non-empty override"
    );
}
/// Regression for the web-client flow where `_meta.agentProfile` drives `set_session_model`.
/// A zero-turn switch from `grok-build` (a client profile name) to `grok-build-plan` (the default model agent_type) must be treated as compatible.
/// Compatible means the harness rebuild is skipped and the custom prompt body preserved.
#[test]
fn harnesses_are_compatible_for_stock_family_pairs() {
    assert!(harnesses_are_compatible("grok-build", "grok-build-plan"));
    assert!(harnesses_are_compatible("grok-build-plan", "grok-build"));
    assert!(harnesses_are_compatible("grok-build", "grok-build"));
    assert!(harnesses_are_compatible(
        "grok-build-concise",
        "grok-build-plan"
    ));
    assert!(harnesses_are_compatible(
        "remote-sidebar",
        "grok-build-plan"
    ));
}
#[test]
fn harnesses_are_compatible_rejects_strict_mismatches() {
    assert!(harnesses_are_compatible(
        "grok-build-orchestrator",
        "grok-build-orchestrator"
    ));
    assert!(!harnesses_are_compatible(
        "grok-build-plan",
        "grok-build-orchestrator"
    ));
}
#[test]
fn explicit_agent_type_wins_over_session_default() {
    assert_eq!(
        resolve_required_agent_type(Some("cursor"), "grok-build-plan"),
        "cursor"
    );
}
#[test]
fn null_agent_type_falls_back_to_session_default_grok_build_plan() {
    assert_eq!(
        resolve_required_agent_type(None, "grok-build-plan"),
        "grok-build-plan"
    );
}
#[test]
fn null_agent_type_falls_back_to_session_default_grok_build() {
    assert_eq!(
        resolve_required_agent_type(None, "grok-build"),
        "grok-build"
    );
}
#[test]
fn null_agent_type_returns_to_session_default_after_cursor_switch() {
    let session_default = "grok-build-plan";
    let required_after_null = resolve_required_agent_type(None, session_default);
    assert_eq!(required_after_null, "grok-build-plan");
    assert_ne!(required_after_null, "cursor");
}
/// Compatible stock switches (no rebuild) must NOT mutate `agent_name`, preserving the session's original ACP `agentProfile`.
#[test]
fn agent_name_unchanged_without_harness_rebuild() {
    let unchanged = agent_name_after_model_switch(false, "grok-build-plan", "remote-sidebar");
    assert_eq!(
        unchanged, "remote-sidebar",
        "a compatible stock switch must preserve the original agent profile name"
    );
}
/// Requires a tokio runtime for SessionSignalsHandle::new().
pub(super) fn make_test_handle(
    model: &str,
    yolo: bool,
    client_id: Option<&str>,
) -> crate::session::SessionHandle {
    let (cmd_tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let (persistence_tx, _persistence_rx) = tokio::sync::mpsc::unbounded_channel();
    let (hunk_event_tx, _hunk_event_rx) = tokio::sync::mpsc::unbounded_channel();
    let hunk_cancel = tokio_util::sync::CancellationToken::new();
    let hunk_tracker_handle = xai_hunk_tracker::HunkTrackerActor::spawn(
        "test".to_string(),
        std::path::PathBuf::from("/tmp"),
        hunk_event_tx,
        xai_hunk_tracker::TrackingMode::AllDirty,
        hunk_cancel,
    );
    crate::session::SessionHandle {
        context_window_selection: Default::default(),
        cmd_tx,
        persistence_tx,
        registry_write_order: Default::default(),
        current_prompt_id: std::sync::Arc::new(std::sync::Mutex::new(None)),
        pending_interactions: std::sync::Arc::new(std::sync::Mutex::new(
            std::collections::HashMap::new(),
        )),
        active_work: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        info: crate::session::info::Info {
            id: acp::SessionId::new("test"),
            cwd: "/tmp".to_string(),
        },
        max_turns: None,
        resolved_tool_overrides: std::sync::Arc::new(arc_swap::ArcSwapOption::empty()),
        spawn_snapshot: crate::session::SpawnSnapshot {
            applied_tool_overrides: None,
        },
        hunk_tracker_handle,
        chat_state_handle: xai_chat_state::ChatStateHandle::noop(),
        signals_handle: crate::session::signals::SessionSignalsHandle::new(),
        gateway_enabled: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)),
        emit_local_background_tasks: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)),
        client_caps: crate::session::notifications::SessionClientCaps::new(false, true),
        mcp_servers: Default::default(),
        initial_client_mcp_servers: Default::default(),
        display_cwd: None,
        tool_context: crate::tools::ToolContext::new_local_context(
            xai_grok_paths::AbsPathBuf::new(std::path::PathBuf::from("/tmp")).unwrap(),
            std::sync::Arc::new(xai_grok_workspace::file_system::LocalFs::new(
                std::path::PathBuf::from("/tmp"),
            )),
            std::sync::Arc::new(crate::terminal::LocalTerminalRunner),
        ),
        model_id: acp::ModelId::new(model),
        reasoning_effort: None,
        yolo_mode: yolo,
        origin_client: client_id.map(|s| crate::http::OriginClientInfo {
            product: s.to_string(),
            version: None,
        }),
        ask_user_question_enabled: true,
        non_interactive: false,
        plan_mode: std::sync::Arc::new(parking_lot::Mutex::new(
            crate::session::plan_mode::PlanModeTracker::new(std::path::PathBuf::from("/tmp")),
        )),
        force_compact: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        permission_handle: xai_grok_workspace::permission::PermissionHandle::allow_all(),
        attribution_callback: None,
        agent_name: "grok-build".to_string(),
        managed_mcp_proxy_base_url: String::new(),
        session_default_agent_profile: None,
        allowed_subagent_types: None,
        hook_registry: None,
        plugin_registry: None,
        human_rules: std::sync::Arc::new(std::sync::Mutex::new(None)),
        workflow_launch_tx: tokio::sync::mpsc::unbounded_channel().0,
        workspace_ops: xai_grok_workspace::WorkspaceOps::for_test(),
        terminal_backend: None,
        tools_notification_handle: None,
        scheduler_handle: None,
    }
}
#[tokio::test]
async fn lookup_session_model_returns_per_session_model() {
    let default_model = acp::ModelId::new("default-model");
    assert_eq!(
        lookup_session_model(Some(acp::ModelId::new("grok-3-fast")), &default_model)
            .0
            .as_ref(),
        "grok-3-fast"
    );
    assert_eq!(
        lookup_session_model(Some(acp::ModelId::new("codex-mini")), &default_model)
            .0
            .as_ref(),
        "codex-mini"
    );
}
#[tokio::test]
async fn lookup_session_model_fallback_no_session() {
    let default_model = acp::ModelId::new("grok-3");
    assert_eq!(
        lookup_session_model(None, &default_model).0.as_ref(),
        "grok-3"
    );
}
/// Mutating session A's model_id via the handle does not affect session B.
#[tokio::test]
async fn set_session_model_does_not_cross_contaminate() {
    let sid_a = acp::SessionId::new("sess-a");
    let sid_b = acp::SessionId::new("sess-b");
    let default_model = acp::ModelId::new("default");
    let mut sessions: HashMap<acp::SessionId, crate::session::SessionHandle> = [
        (sid_a.clone(), make_test_handle("grok-3", false, None)),
        (sid_b.clone(), make_test_handle("grok-3", false, None)),
    ]
    .into();
    sessions.get_mut(&sid_a).unwrap().model_id = acp::ModelId::new("codex-mini");
    assert_eq!(
        lookup_session_model(
            sessions.get(&sid_a).map(|h| h.model_id.clone()),
            &default_model
        )
        .0
        .as_ref(),
        "codex-mini"
    );
    assert_eq!(
        lookup_session_model(
            sessions.get(&sid_b).map(|h| h.model_id.clone()),
            &default_model
        )
        .0
        .as_ref(),
        "grok-3",
        "Session B's model must not be affected by session A's model change"
    );
}
#[tokio::test]
async fn model_state_prefers_session_reasoning_effort_over_global() {
    use crate::agent::config::{EndpointsConfig, ModelEntry};
    use xai_grok_sampling_types::{REASONING_EFFORT_META_KEY, ReasoningEffort};
    let agent = build_minimal_agent_for_tests();
    let mut entry = ModelEntry::fallback("effort-model", &EndpointsConfig::default());
    entry.info.supports_reasoning_effort = true;
    agent
        .models_manager
        .insert_test_entry("effort-model", entry);
    agent
        .models_manager
        .set_current_reasoning_effort(Some(ReasoningEffort::Low));
    let read_effort = |state: &acp::SessionModelState| -> Option<String> {
        state
            .available_models
            .iter()
            .find(|m| m.model_id.0.as_ref() == "effort-model")
            .and_then(|m| m.meta.as_ref())
            .and_then(|m| m.get(REASONING_EFFORT_META_KEY))
            .and_then(|v| v.as_str())
            .map(str::to_owned)
    };
    let pinned = acp::SessionId::new("sess-pinned");
    let mut handle = make_test_handle("effort-model", false, None);
    handle.reasoning_effort = Some(ReasoningEffort::Xhigh);
    agent.insert_resident(&pinned, handle);
    assert_eq!(
        read_effort(&agent.model_state(Some(&pinned))).as_deref(),
        Some("xhigh"),
        "model_state must report the session's own restored effort",
    );
    let unset = acp::SessionId::new("sess-unset");
    agent.insert_resident(&unset, make_test_handle("effort-model", false, None));
    assert_eq!(
        read_effort(&agent.model_state(Some(&unset))).as_deref(),
        Some("low"),
        "absent session effort falls back to the global default",
    );
}
#[tokio::test]
async fn apply_supported_effort_assigns_only_when_supported() {
    use crate::agent::config::{EndpointsConfig, ModelEntry};
    use crate::sampling::EffortTarget;
    use xai_grok_sampling_types::ReasoningEffort;
    let agent = build_minimal_agent_for_tests();
    let mut supported = ModelEntry::fallback("effort-model", &EndpointsConfig::default());
    supported.info.supports_reasoning_effort = true;
    agent
        .models_manager
        .insert_test_entry("effort-model", supported.clone());
    let plain = ModelEntry::fallback("plain-model", &EndpointsConfig::default());
    agent
        .models_manager
        .insert_test_entry("plain-model", plain.clone());
    let sid = acp::SessionId::new("meta-effort-sess");
    let mut supported_cfg = agent.prepare_sampling_config_for_model(&supported, None);
    supported_cfg.reasoning_effort = None;
    agent.models_manager.apply_supported_effort(
        &mut supported_cfg,
        Some(ReasoningEffort::High),
        &sid,
        EffortTarget::NewSession,
    );
    assert_eq!(supported_cfg.reasoning_effort, Some(ReasoningEffort::High));
    let mut plain_cfg = agent.prepare_sampling_config_for_model(&plain, None);
    plain_cfg.reasoning_effort = None;
    agent.models_manager.apply_supported_effort(
        &mut plain_cfg,
        Some(ReasoningEffort::High),
        &sid,
        EffortTarget::NewSession,
    );
    assert_eq!(plain_cfg.reasoning_effort, None);
    let mut none_cfg = agent.prepare_sampling_config_for_model(&supported, None);
    none_cfg.reasoning_effort = Some(ReasoningEffort::Low);
    agent.models_manager.apply_supported_effort(
        &mut none_cfg,
        None,
        &sid,
        EffortTarget::NewSession,
    );
    assert_eq!(none_cfg.reasoning_effort, Some(ReasoningEffort::Low));
}
/// Setting `reasoning_effort` without switching the id runs, and bills, whatever the entry opened on.
/// The status line would still read `low`.
#[tokio::test]
async fn an_effort_that_names_its_own_model_switches_the_id() {
    use crate::agent::config::{EndpointsConfig, ModelEntry, ModelVariant};
    use crate::sampling::EffortTarget;
    use xai_grok_sampling_types::{ReasoningEffort, ReasoningEffortOption};
    let agent = build_minimal_agent_for_tests();
    let option = |value: ReasoningEffort, default: bool| ReasoningEffortOption {
        id: value.as_ref().to_string(),
        value,
        label: value.as_ref().to_string(),
        description: None,
        default,
    };
    let variant = |effort: ReasoningEffort, model: &str| ModelVariant {
        effort,
        model_id: model.to_string(),
    };
    let mut routed = ModelEntry::fallback("routed-high", &EndpointsConfig::default());
    routed.info.supports_reasoning_effort = true;
    routed.info.reasoning_efforts = vec![
        option(ReasoningEffort::Low, false),
        option(ReasoningEffort::High, true),
    ];
    routed.info.variants = vec![
        variant(ReasoningEffort::Low, "routed-low"),
        variant(ReasoningEffort::High, "routed-high"),
    ];
    agent
        .models_manager
        .insert_test_entry("routed-high", routed.clone());
    let mut plain = ModelEntry::fallback("plain-model", &EndpointsConfig::default());
    plain.info.supports_reasoning_effort = true;
    plain.info.reasoning_efforts = vec![
        option(ReasoningEffort::Low, false),
        option(ReasoningEffort::High, true),
    ];
    agent
        .models_manager
        .insert_test_entry("plain-model", plain.clone());
    let sid = acp::SessionId::new("effort-routing-sess");
    let mut cfg = agent.prepare_sampling_config_for_model(&routed, None);
    assert_eq!(cfg.model, "routed-high");
    agent.models_manager.apply_supported_effort(
        &mut cfg,
        Some(ReasoningEffort::Low),
        &sid,
        EffortTarget::ModelSwitch,
    );
    assert_eq!(cfg.model, "routed-low");
    assert_eq!(cfg.reasoning_effort, Some(ReasoningEffort::Low));
    let mut plain_cfg = agent.prepare_sampling_config_for_model(&plain, None);
    agent.models_manager.apply_supported_effort(
        &mut plain_cfg,
        Some(ReasoningEffort::Low),
        &sid,
        EffortTarget::ModelSwitch,
    );
    assert_eq!(
        plain_cfg.model, "plain-model",
        "no id, so the model is left alone"
    );
    assert_eq!(plain_cfg.reasoning_effort, Some(ReasoningEffort::Low));
}
/// A session persists whichever id the effort picked, and the catalog has to find the entry from it.
/// Otherwise it resumes on an unrelated model, with its retry, timeout and compaction settings back at the defaults.
#[tokio::test]
async fn a_routed_effort_id_resolves_back_to_its_entry() {
    use crate::agent::config::{EndpointsConfig, ModelEntry, ModelVariant};
    use xai_grok_sampling_types::{ReasoningEffort, ReasoningEffortOption};
    let agent = build_minimal_agent_for_tests();
    let mut entry = ModelEntry::fallback("routed-high", &EndpointsConfig::default());
    entry.info.supports_reasoning_effort = true;
    entry.info.reasoning_efforts = vec![ReasoningEffortOption {
        id: "low".to_string(),
        value: ReasoningEffort::Low,
        label: "Low".to_string(),
        description: None,
        default: false,
    }];
    entry.info.variants = vec![ModelVariant {
        effort: ReasoningEffort::Low,
        model_id: "routed-low".to_string(),
    }];
    agent
        .models_manager
        .insert_test_entry("catalog-key", entry.clone());
    assert_eq!(entry.info.model, "routed-high");
    assert_eq!(entry.info.model_at(ReasoningEffort::High), "routed-high");
    assert!(
        agent
            .models_manager
            .model_supports_reasoning_effort("routed-low"),
        "the id an effort routes to must resolve back to its entry",
    );
    assert_eq!(
        agent
            .models_manager
            .model_for_effort("routed-low", ReasoningEffort::Low),
        Some("routed-low".to_string()),
        "so a second application is idempotent rather than losing the entry",
    );
}
#[test]
fn resolve_new_session_effort_hint_prefers_meta_over_current() {
    use crate::agent::mvp_agent::reasoning_effort::resolve_new_session_effort_hint;
    use xai_grok_sampling_types::ReasoningEffort;
    assert_eq!(
        resolve_new_session_effort_hint(Some(ReasoningEffort::High), Some(ReasoningEffort::Low)),
        Some(ReasoningEffort::High),
    );
    assert_eq!(
        resolve_new_session_effort_hint(None, Some(ReasoningEffort::Low)),
        Some(ReasoningEffort::Low),
        "/new and /clear with no _meta hint must keep last-used / config effort",
    );
    assert_eq!(resolve_new_session_effort_hint(None, None), None);
}
#[test]
fn split_new_session_effort_routes_hint_to_one_slot() {
    use crate::agent::mvp_agent::reasoning_effort::{NewSessionEffort, split_new_session_effort};
    use xai_grok_sampling_types::ReasoningEffort;
    assert_eq!(
        split_new_session_effort(None, Some(ReasoningEffort::High)),
        NewSessionEffort::Spawn(ReasoningEffort::High),
    );
    assert_eq!(
        split_new_session_effort(Some("custom-model"), Some(ReasoningEffort::High)),
        NewSessionEffort::Switch(ReasoningEffort::High),
    );
    assert_eq!(split_new_session_effort(None, None), NewSessionEffort::None,);
    assert_eq!(
        split_new_session_effort(Some("custom-model"), None),
        NewSessionEffort::None,
    );
}
/// New-session default-model path, composing `parse_reasoning_effort_meta`, `split_new_session_effort`, and `apply_supported_effort`.
/// The chain seeds a `_meta.reasoningEffort` hint into the spawn sampling for a supported model.
/// It drops the hint (keeping the catalog default) for an unsupported one.
#[tokio::test]
#[serial_test::parallel]
async fn new_session_meta_effort_seeds_spawn_for_supported_model_and_drops_for_unsupported() {
    use crate::agent::config::{EndpointsConfig, ModelEntry};
    use crate::agent::mvp_agent::reasoning_effort::{NewSessionEffort, split_new_session_effort};
    use crate::sampling::EffortTarget;
    use xai_grok_sampling_types::{
        REASONING_EFFORT_META_KEY, ReasoningEffort, parse_reasoning_effort_meta,
        reasoning_effort_meta_value,
    };
    let agent = build_minimal_agent_for_tests();
    let mut supported = ModelEntry::fallback("effort-model", &EndpointsConfig::default());
    supported.info.supports_reasoning_effort = true;
    supported.info.reasoning_effort = Some(ReasoningEffort::Low);
    agent
        .models_manager
        .insert_test_entry("effort-model", supported.clone());
    let plain = ModelEntry::fallback("plain-model", &EndpointsConfig::default());
    agent
        .models_manager
        .insert_test_entry("plain-model", plain.clone());
    let mut meta = acp::Meta::new();
    meta.insert(
        REASONING_EFFORT_META_KEY.to_string(),
        reasoning_effort_meta_value(ReasoningEffort::High),
    );
    let request = acp::NewSessionRequest::new("/tmp").meta(Some(meta));
    let route = split_new_session_effort(None, parse_reasoning_effort_meta(request.meta.as_ref()));
    assert_eq!(route, NewSessionEffort::Spawn(ReasoningEffort::High));
    let spawn_effort = match route {
        NewSessionEffort::Spawn(effort) => Some(effort),
        NewSessionEffort::Switch(_) | NewSessionEffort::None => None,
    };
    let sid = acp::SessionId::new("new-session-meta-effort");
    let mut supported_cfg = agent.prepare_sampling_config_for_model(&supported, None);
    agent.models_manager.apply_supported_effort(
        &mut supported_cfg,
        spawn_effort,
        &sid,
        EffortTarget::NewSession,
    );
    assert_eq!(supported_cfg.reasoning_effort, Some(ReasoningEffort::High));
    let mut plain_cfg = agent.prepare_sampling_config_for_model(&plain, None);
    agent.models_manager.apply_supported_effort(
        &mut plain_cfg,
        spawn_effort,
        &sid,
        EffortTarget::NewSession,
    );
    assert_eq!(plain_cfg.reasoning_effort, None);
}
/// `/new` / `/clear` send no `_meta.reasoningEffort`.
/// The last-used / config default must seed spawn so a fresh chat does not snap back to the catalog default (`high` on grok-4.6).
#[tokio::test]
async fn new_session_without_meta_keeps_current_effort_over_catalog_default() {
    use crate::agent::config::{EndpointsConfig, ModelEntry};
    use crate::agent::mvp_agent::reasoning_effort::{
        NewSessionEffort, resolve_new_session_effort_hint, split_new_session_effort,
    };
    use crate::sampling::EffortTarget;
    use xai_grok_sampling_types::ReasoningEffort;
    let agent = build_minimal_agent_for_tests();
    let mut supported = ModelEntry::fallback("effort-model", &EndpointsConfig::default());
    supported.info.supports_reasoning_effort = true;
    supported.info.reasoning_effort = Some(ReasoningEffort::High);
    agent
        .models_manager
        .insert_test_entry("effort-model", supported.clone());
    agent
        .models_manager
        .set_current_reasoning_effort(Some(ReasoningEffort::Low));
    let hint =
        resolve_new_session_effort_hint(None, agent.models_manager.current_reasoning_effort());
    let route = split_new_session_effort(None, hint);
    assert_eq!(route, NewSessionEffort::Spawn(ReasoningEffort::Low));
    let spawn_effort = match route {
        NewSessionEffort::Spawn(effort) => Some(effort),
        NewSessionEffort::Switch(_) | NewSessionEffort::None => None,
    };
    let mut cfg = agent.prepare_sampling_config_for_model(&supported, None);
    assert_eq!(cfg.reasoning_effort, Some(ReasoningEffort::High));
    agent.models_manager.apply_supported_effort(
        &mut cfg,
        spawn_effort,
        &acp::SessionId::new("new-session-current-effort"),
        EffortTarget::NewSession,
    );
    assert_eq!(
        cfg.reasoning_effort,
        Some(ReasoningEffort::Low),
        "/clear must keep last-used / config effort, not the catalog default",
    );
}
/// Drive the real `restore_persisted_model` for a session pinned to an effort-capable model and report the effort it lands on the session handle.
async fn restore_effort_via_load(
    initial: Option<xai_grok_sampling_types::ReasoningEffort>,
    persisted: Option<xai_grok_sampling_types::ReasoningEffort>,
) -> Option<xai_grok_sampling_types::ReasoningEffort> {
    use crate::agent::config::{EndpointsConfig, ModelEntry};
    let agent = build_minimal_agent_for_tests();
    let mut entry = ModelEntry::fallback("effort-model", &EndpointsConfig::default());
    entry.info.supports_reasoning_effort = true;
    agent
        .models_manager
        .insert_test_entry("effort-model", entry);
    let sid = acp::SessionId::new("restore-precedence-sess");
    let (handle, _cmd_tx, mut cmd_rx) = make_live_session_handle(&sid, None);
    tokio::spawn(async move {
        while let Some(cmd) = cmd_rx.recv().await {
            if let crate::session::SessionCommand::SetSessionModel {
                switch,
                responds_to,
            } = cmd
            {
                let _ = responds_to.send(Ok(acp::ModelId::new(switch.sampling_config.model)));
            }
        }
    });
    agent.insert_resident(&sid, handle);
    let info = crate::session::info::Info {
        id: sid.clone(),
        cwd: "/tmp".to_string(),
    };
    let mut summary =
        crate::session::persistence::Summary::new(&info, acp::ModelId::new("effort-model"))
            .unwrap();
    summary.reasoning_effort = persisted;
    agent.restore_persisted_model(&sid, &summary, initial).await;
    agent.resident_handle(&sid).and_then(|h| h.reasoning_effort)
}
#[tokio::test]
async fn load_effort_precedence_prefers_meta_hint_over_persisted() {
    use xai_grok_sampling_types::ReasoningEffort;
    assert_eq!(
        restore_effort_via_load(Some(ReasoningEffort::High), Some(ReasoningEffort::Low)).await,
        Some(ReasoningEffort::High),
    );
    assert_eq!(
        restore_effort_via_load(None, Some(ReasoningEffort::Low)).await,
        Some(ReasoningEffort::Low),
    );
}
#[tokio::test]
async fn restore_applies_the_saved_context_window_selection() {
    let agent = build_minimal_agent_for_tests();
    let mut entry = ModelEntry::fallback("window-model", &EndpointsConfig::default());
    entry.info.context_window = NonZeroU64::new(256_000).unwrap();
    entry.info.context_windows = vec![
        NonZeroU64::new(256_000).unwrap(),
        NonZeroU64::new(500_000).unwrap(),
    ];
    agent
        .models_manager
        .insert_test_entry("window-model", entry);
    agent.models_manager.settle_first_catalog_for_tests(true);
    let sid = acp::SessionId::new("restore-window-sess");
    let (handle, _cmd_tx, mut cmd_rx) = make_live_session_handle(&sid, None);
    let (switch_tx, switch_rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        while let Some(cmd) = cmd_rx.recv().await {
            if let crate::session::SessionCommand::SetSessionModel {
                switch,
                responds_to,
            } = cmd
            {
                let _ = switch_tx.send((
                    switch.context_window_selection,
                    switch
                        .supported_context_windows
                        .contains(&NonZeroU64::new(500_000).unwrap()),
                ));
                let _ = responds_to.send(Ok(acp::ModelId::new(switch.sampling_config.model)));
                break;
            }
        }
    });
    agent.insert_resident(&sid, handle);
    let info = crate::session::info::Info {
        id: sid.clone(),
        cwd: "/tmp".to_string(),
    };
    let mut summary =
        crate::session::persistence::Summary::new(&info, acp::ModelId::new("window-model"))
            .unwrap();
    summary.context_window = NonZeroU64::new(500_000);
    agent.restore_persisted_model(&sid, &summary, None).await;
    assert_eq!(
        (SwitchContextWindow::Set(NonZeroU64::new(500_000)), true),
        switch_rx.await.expect("restore switches the model")
    );
}
#[tokio::test]
async fn restore_keeps_the_saved_context_window_selection_without_a_catalog() {
    let agent = build_minimal_agent_for_tests();
    let mut entry = ModelEntry::fallback("bundled-model", &EndpointsConfig::default());
    entry.info.context_window = NonZeroU64::new(256_000).unwrap();
    agent
        .models_manager
        .insert_test_entry("bundled-model", entry);
    agent.models_manager.settle_first_catalog_for_tests(false);
    let sid = acp::SessionId::new("restore-no-catalog-sess");
    let (handle, _cmd_tx, mut cmd_rx) = make_live_session_handle(&sid, None);
    let selection = handle.context_window_selection.clone();
    let (switch_tx, switch_rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        while let Some(cmd) = cmd_rx.recv().await {
            if let crate::session::SessionCommand::SetSessionModel {
                switch,
                responds_to,
            } = cmd
            {
                let _ = switch_tx.send((
                    switch.context_window_selection,
                    switch.sampling_config.context_window,
                ));
                let _ = responds_to.send(Ok(acp::ModelId::new(switch.sampling_config.model)));
                break;
            }
        }
    });
    agent.insert_resident(&sid, handle);
    let info = crate::session::info::Info {
        id: sid.clone(),
        cwd: "/tmp".to_string(),
    };
    let mut summary =
        crate::session::persistence::Summary::new(&info, acp::ModelId::new("bundled-model"))
            .unwrap();
    summary.context_window = NonZeroU64::new(500_000);
    agent.restore_persisted_model(&sid, &summary, None).await;
    assert_eq!(
        (SwitchContextWindow::Preserve, 256_000),
        switch_rx.await.expect("restore switches the model")
    );
    assert_eq!(
        500_000,
        selection.load(std::sync::atomic::Ordering::Relaxed)
    );
}
/// A session persisted under a routing *slug* (not the catalog map key) must still get reasoning modes and a selected model.
/// `session_config_options` resolves the id to the catalog key before the catalog effort lookups and the selected-model match.
#[tokio::test]
async fn session_config_options_resolves_routing_slug_to_catalog_model() {
    use crate::agent::config::{EndpointsConfig, ModelEntry};
    use xai_grok_sampling_types::ReasoningEffort;
    let agent = build_minimal_agent_for_tests();
    let mut entry = ModelEntry::fallback("catalog-key-model", &EndpointsConfig::default());
    entry.info.model = "routing-slug".to_string();
    entry.info.supports_reasoning_effort = true;
    entry.info.reasoning_effort = Some(ReasoningEffort::High);
    agent
        .models_manager
        .insert_test_entry("catalog-key-model", entry);
    let sid = acp::SessionId::new("sess-slug");
    agent.insert_resident(&sid, make_test_handle("routing-slug", false, None));
    let state = agent.model_state(Some(&sid));
    assert_eq!(state.current_model_id.0.as_ref(), "routing-slug");
    let opts = agent.session_config_options(Some(&sid), &state);
    let modes: Vec<_> = opts.iter().filter(|o| o.category == "mode").collect();
    assert!(
        !modes.is_empty(),
        "reasoning modes must surface for a slug-identified session"
    );
    assert!(
        modes.iter().any(|o| o.id == "high" && o.selected),
        "catalog default effort should be selected"
    );
    assert!(
        opts.iter()
            .any(|o| o.category == "model" && o.id == "catalog-key-model" && o.selected),
        "resolved catalog model must be selected"
    );
}
#[tokio::test]
async fn yolo_toggle_scoped_by_client_identifier() {
    let sid_tui = acp::SessionId::new("sess-tui");
    let sid_vscode = acp::SessionId::new("sess-vscode");
    let mut sessions: HashMap<acp::SessionId, crate::session::SessionHandle> = [
        (
            sid_tui.clone(),
            make_test_handle("grok-3", false, Some("grok-tui")),
        ),
        (
            sid_vscode.clone(),
            make_test_handle("grok-3", false, Some("grok-code-extension")),
        ),
    ]
    .into();
    let updated =
        apply_yolo_mode_to_matching_sessions(sessions.values_mut(), Some("grok-tui"), true);
    assert_eq!(updated, 1, "exactly one matching session should be updated");
    assert!(
        sessions.get(&sid_tui).is_some_and(|s| s.yolo_mode),
        "TUI session should have yolo=true after TUI toggle"
    );
    assert!(
        sessions.get(&sid_vscode).is_some_and(|s| !s.yolo_mode),
        "VS Code session must NOT be affected by TUI's yolo toggle"
    );
}
/// A client can explicitly disable YOLO for its own sessions after startup, even if those sessions were initially created with yolo=true.
#[tokio::test]
async fn yolo_toggle_can_disable_session_started_with_yolo_enabled() {
    let sid_tui = acp::SessionId::new("sess-tui");
    let sid_other = acp::SessionId::new("sess-other");
    let mut sessions: HashMap<acp::SessionId, crate::session::SessionHandle> = [
        (
            sid_tui.clone(),
            make_test_handle("grok-3", true, Some("grok-tui")),
        ),
        (
            sid_other.clone(),
            make_test_handle("grok-3", true, Some("grok-code-extension")),
        ),
    ]
    .into();
    let updated =
        apply_yolo_mode_to_matching_sessions(sessions.values_mut(), Some("grok-tui"), false);
    assert_eq!(updated, 1, "only the sender's session should be updated");
    assert!(
        sessions.get(&sid_tui).is_some_and(|s| !s.yolo_mode),
        "sender session should be switched to yolo=false"
    );
    assert!(
        sessions.get(&sid_other).is_some_and(|s| s.yolo_mode),
        "other client's session must keep its previous yolo state"
    );
}
/// `drain_old_session_thread` returns immediately when the thread has already finished.
#[tokio::test]
async fn drain_finished_thread_returns_immediately() {
    let session_threads: RefCell<HashMap<acp::SessionId, crate::session::SessionThread>> =
        RefCell::new(HashMap::new());
    let sid = acp::SessionId::new("drain-test");
    let handle = std::thread::spawn(|| {});
    std::thread::sleep(std::time::Duration::from_millis(10));
    session_threads.borrow_mut().insert(
        sid.clone(),
        crate::session::SessionThread::from_handle(handle),
    );
    let thread = session_threads.borrow_mut().remove(&sid).unwrap();
    assert!(thread.is_finished(), "thread should be finished");
    assert!(!session_threads.borrow().contains_key(&sid));
}
/// `drain_old_session_thread` waits for a slow thread to finish.
#[tokio::test]
async fn drain_waits_for_slow_thread() {
    let session_threads: RefCell<HashMap<acp::SessionId, crate::session::SessionThread>> =
        RefCell::new(HashMap::new());
    let sid = acp::SessionId::new("slow-drain");
    let handle = std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_millis(100));
    });
    session_threads.borrow_mut().insert(
        sid.clone(),
        crate::session::SessionThread::from_handle(handle),
    );
    let thread = session_threads.borrow_mut().remove(&sid).unwrap();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if thread.is_finished() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "thread should finish within 5s"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(thread.is_finished());
}
/// Drain respects the 5s deadline and returns even if the thread is still running.
#[tokio::test]
async fn drain_respects_deadline() {
    let session_threads: RefCell<HashMap<acp::SessionId, crate::session::SessionThread>> =
        RefCell::new(HashMap::new());
    let sid = acp::SessionId::new("hung-drain");
    let handle = std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_secs(30));
    });
    session_threads.borrow_mut().insert(
        sid.clone(),
        crate::session::SessionThread::from_handle(handle),
    );
    let thread = session_threads.borrow_mut().remove(&sid).unwrap();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(200);
    let mut timed_out = false;
    loop {
        if thread.is_finished() {
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            timed_out = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(
        timed_out,
        "should have timed out waiting for the hung thread"
    );
    assert!(!thread.is_finished(), "thread should still be running");
}
#[tokio::test(flavor = "current_thread")]
async fn ext_method_routes_auth_cleared_and_refreshes_resident_sessions() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let agent = build_agent_with_auth(xai_grok_login::GrokAuth {
                key: "eligible".into(),
                auth_mode: xai_grok_login::AuthMode::WebLogin,
                ..xai_grok_login::GrokAuth::test_default()
            });
            use acp::Agent as _;
            agent.managed_mcp_cache.lock().await.enable_gateway_tools();
            let sid = acp::SessionId::new("sess-auth-cleared");
            let (handle, _tx, mut cmd_rx) = make_live_session_handle(&sid, None);
            agent.insert_resident(&sid, handle);
            let params = serde_json::json!({});
            agent
                .ext_method(acp::ExtRequest::new(
                    "x.ai/internal/auth_cleared",
                    std::sync::Arc::from(serde_json::value::to_raw_value(&params).unwrap()),
                ))
                .await
                .expect("auth_cleared must route through session-admin");
            let cmd = tokio::time::timeout(std::time::Duration::from_secs(1), cmd_rx.recv())
                .await
                .expect("refresh command should be sent")
                .expect("channel should stay open until command is received");
            assert!(matches!(cmd, SessionCommand::RefreshMcpSearchIndex));
            assert!(!agent.managed_mcp_cache.lock().await.gateway_tools_active);
        })
        .await;
}
fn empty_gateway_catalog() -> crate::session::managed_mcp::GatewayToolCatalog {
    crate::session::managed_mcp::GatewayToolCatalog {
        tools: vec![],
        total_tools: 0,
        connectors_needing_reauth: vec![],
        reauth_connectors: vec![],
    }
}
fn assert_no_update_mcp_servers(cmds: &[SessionCommand]) {
    assert!(
        !cmds
            .iter()
            .any(|c| matches!(c, SessionCommand::UpdateMcpServers { .. })),
        "mcp/list must not push UpdateMcpServers"
    );
}
/// mcp/list with gateway off must disable the cache, same as initialize.
#[tokio::test(flavor = "current_thread")]
async fn mcp_list_gateway_off_disables_cached_catalog() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            use crate::session::managed_mcp::GatewayToolCatalogCache;
            let (agent, _rx) = build_agent_with_auth_and_proxy(
                xai_grok_login::GrokAuth {
                    key: "eligible".into(),
                    auth_mode: xai_grok_login::AuthMode::WebLogin,
                    ..xai_grok_login::GrokAuth::test_default()
                },
                "http://127.0.0.1:1".into(),
                crate::agent::config::AgentMode::Generic,
            );
            agent.cfg.borrow_mut().managed_mcp_gateway_tools_enabled = true;
            let sid = acp::SessionId::new("sess-list-off");
            let (handle, _tx, mut cmd_rx) = make_live_session_handle(&sid, None);
            agent.insert_resident(&sid, handle);
            {
                let mut state = agent.managed_mcp_cache.lock().await;
                state.enable_gateway_tools();
                let epoch = state.start_gateway_tool_fetch().unwrap();
                assert!(state.complete_gateway_tool_fetch(epoch, empty_gateway_catalog()));
            }
            agent.cfg.borrow_mut().managed_mcp_gateway_tools_enabled = false;
            assert!(
                agent
                    .fetch_gateway_catalog_for_mcp_list(true)
                    .await
                    .is_none(),
                "gateway off must return None"
            );
            let state = agent.managed_mcp_cache.lock().await;
            assert!(
                !state.gateway_tools_active,
                "gateway off must disable the cache"
            );
            assert!(
                matches!(
                    state.gateway_tool_cache,
                    GatewayToolCatalogCache::NotFetched
                ),
                "disable must clear a Ready catalog"
            );
            drop(state);
            assert!(
                cmd_rx.try_recv().is_err(),
                "disable via mcp/list must not fan RefreshMcpSearchIndex"
            );
        })
        .await;
}
/// `/skills` scans disk for the modal and must also refresh every live session's baseline.
#[tokio::test(flavor = "current_thread")]
async fn skills_list_refreshes_session_skill_baseline() {
    let agent = build_minimal_agent_for_tests();
    let sid = acp::SessionId::new("sess-skills-list");
    let (handle, _tx, mut cmd_rx) = make_live_session_handle(&sid, None);
    agent.insert_resident(&sid, handle);
    let req = acp::ExtRequest::new(
        "x.ai/skills/list",
        serde_json::value::to_raw_value(&serde_json::json!({ "cwd": "/tmp" }))
            .unwrap()
            .into(),
    );
    crate::extensions::skills::handle(
        &agent,
        &req,
        None,
        xai_grok_agent::prompt::skills::CompatConfig::default(),
    )
    .await
    .expect("skills/list succeeds");
    let cmd = tokio::time::timeout(std::time::Duration::from_secs(1), cmd_rx.recv())
        .await
        .expect("RefreshSkillBaseline should be sent")
        .expect("channel should stay open");
    assert!(matches!(cmd, SessionCommand::RefreshSkillBaseline));
}
/// Gateway tools live on the agent catalog, so sessions only rebuild `search_tool`.
#[tokio::test(flavor = "current_thread")]
async fn refresh_mcp_search_index_broadcasts_to_sessions() {
    let agent = build_minimal_agent_for_tests();
    let sid = acp::SessionId::new("sess-search-index");
    let (handle, _tx, mut cmd_rx) = make_live_session_handle(&sid, None);
    agent.insert_resident(&sid, handle);
    agent.refresh_mcp_search_index_in_sessions();
    let cmd = tokio::time::timeout(std::time::Duration::from_secs(1), cmd_rx.recv())
        .await
        .expect("RefreshMcpSearchIndex should be sent")
        .expect("channel should stay open");
    assert!(matches!(cmd, SessionCommand::RefreshMcpSearchIndex));
}
fn test_root_identity(agent: u128, attempt: u128) -> super::agent_directory::PendingRootIdentity {
    super::agent_directory::PendingRootIdentity {
        agent_id: xai_message_delivery_core::AgentId::mint(agent),
        attempt_id: xai_message_delivery_core::AttemptId::mint(attempt),
        origin: crate::agent::roster::RosterOrigin::Local,
    }
}
fn assert_root_views(
    agent: &MvpAgent,
    sid: &acp::SessionId,
    expected: Option<&super::agent_directory::RootDirectorySnapshot>,
) {
    assert_eq!(
        expected.cloned(),
        agent.session_registry.root_for_session(sid)
    );
    let live = agent.session_registry.snapshot_live_roots();
    match expected {
        Some(root) => {
            assert_eq!(
                Some(root.clone()),
                agent.session_registry.root_for_agent(&root.agent_id)
            );
            assert!(live.contains(root));
        }
        None => assert!(live.iter().all(|root| root.session_id != *sid)),
    }
}
fn build_minimal_agent_for_tests() -> MvpAgent {
    use crate::agent::config::Config as AgentConfig;
    use xai_grok_login::{AuthManager, GrokComConfig};
    let temp_dir = tempfile::tempdir().unwrap();
    let auth_manager =
        std::sync::Arc::new(AuthManager::new(temp_dir.path(), GrokComConfig::default()));
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let gateway = GatewaySender::new(tx);
    let cfg = AgentConfig::default();
    MvpAgent::new(gateway, &cfg, auth_manager, None, None).expect("valid test config")
}
fn session_usage_request(session_id: &str) -> acp::ExtRequest {
    acp::ExtRequest::new(
        "x.ai/session/usage",
        serde_json::value::to_raw_value(&serde_json::json!({ "sessionId": session_id }))
            .unwrap()
            .into(),
    )
}
#[tokio::test(flavor = "current_thread")]
async fn session_usage_unknown_session_is_resource_not_found() {
    let agent = build_minimal_agent_for_tests();
    let err = crate::extensions::usage::handle(&agent, &session_usage_request("no-such-session"))
        .await
        .expect_err("unknown session");
    assert_eq!(
        err.code,
        acp::Error::resource_not_found(None::<String>).code
    );
}
#[tokio::test(flavor = "current_thread")]
async fn workflows_stop_route_stops_the_run_through_the_sessions_request_service() {
    use crate::session::workflow::manager::WorkflowManager;
    use crate::session::workflow::request_service::{RequestServiceOptions, spawn_request_service};
    use crate::session::workflow::tracker::WorkflowRunStatus;
    let agent = build_minimal_agent_for_tests();
    let (manager, tracker) = WorkflowManager::test_bundle();
    tracker.lock().start_run(
        "wf_route".to_owned(),
        "deep-research".into(),
        "obj".into(),
        Vec::new(),
        None,
        None,
    );
    let (_done_tx, done_rx) = tokio::sync::oneshot::channel();
    manager
        .lock()
        .await
        .test_insert_active_run("wf_route".to_owned(), done_rx);
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    spawn_request_service(
        rx,
        RequestServiceOptions {
            manager,
            cwd: std::env::temp_dir(),
            session_dir: std::env::temp_dir(),
            enabled: true,
        },
    );
    let sid = acp::SessionId::new("wf-stop-sess");
    let mut handle = make_test_handle("test-model", false, None);
    handle.info.id = sid.clone();
    handle.workflow_launch_tx = tx;
    agent.insert_resident(&sid, handle);
    let stop = |session_id: &str| {
        acp::ExtRequest::new(
            "x.ai/workflows/stop",
            serde_json::value::to_raw_value(
                &serde_json::json!({ "sessionId": session_id, "runId": "wf_route" }),
            )
            .unwrap()
            .into(),
        )
    };
    let resp = acp::Agent::ext_method(&agent, stop("wf-stop-sess"))
        .await
        .expect("stop answers with a JSON-RPC success");
    let answer: serde_json::Value = serde_json::from_str(resp.0.get()).unwrap();
    assert_eq!(
        answer,
        serde_json::json!({ "outcome": "stopped", "runId": "wf_route", "name": "deep-research" })
    );
    assert_eq!(
        tracker.lock().get("wf_route").unwrap().status,
        WorkflowRunStatus::Cancelled
    );
    let err = acp::Agent::ext_method(&agent, stop("no-such-session"))
        .await
        .expect_err("unknown session is a JSON-RPC error");
    assert_eq!(err.code, acp::Error::invalid_params().code);
}
#[test]
#[serial_test::serial]
fn initialize_advertises_plugin_dirs_and_workflow_control() {
    let grok_home = tempfile::tempdir().unwrap();
    let _env = xai_grok_test_support::EnvGuard::set("GROK_HOME", grok_home.path());
    run_local_for_bridge_test(|| async {
        let agent = build_minimal_agent_for_tests();
        let init = acp::InitializeRequest::new(acp::ProtocolVersion::V1).client_capabilities(
            acp::ClientCapabilities::new()
                .fs(acp::FileSystemCapabilities::new())
                .terminal(false),
        );
        let resp = acp::Agent::initialize(&agent, init)
            .await
            .expect("initialize succeeds");
        let meta = resp.meta.expect("initialize result carries _meta");
        assert_eq!(meta.get("x.ai/pluginDirs"), Some(&serde_json::json!(true)));
        assert_eq!(
            meta.get("x.ai/workflowControl"),
            Some(&serde_json::json!(true))
        );
    });
}
#[tokio::test(flavor = "current_thread")]
async fn session_usage_dead_chat_state_actor_fails_closed() {
    let agent = build_minimal_agent_for_tests();
    let sid = acp::SessionId::new("usage-dead-actor-sess");
    let mut handle = make_test_handle("test-model", false, None);
    handle.info.id = sid.clone();
    agent.insert_resident(&sid, handle);
    let err =
        crate::extensions::usage::handle(&agent, &session_usage_request("usage-dead-actor-sess"))
            .await
            .expect_err("dead chat-state actor");
    assert_eq!(err.code, acp::Error::internal_error().code);
}
fn build_agent_with_auth(auth: xai_grok_login::GrokAuth) -> MvpAgent {
    use crate::agent::config::Config as AgentConfig;
    use xai_grok_login::{AuthManager, GrokComConfig};
    let temp_dir = tempfile::tempdir().unwrap();
    let auth_manager =
        std::sync::Arc::new(AuthManager::new(temp_dir.path(), GrokComConfig::default()));
    auth_manager.hot_swap(auth);
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let gateway = GatewaySender::new(tx);
    let cfg = AgentConfig::default();
    MvpAgent::new(gateway, &cfg, auth_manager, None, None).expect("valid test config")
}
/// Regression: boot-time plugin discovery is deferred past ACP `initialize`, so the shared plugin registry starts empty. `resolve_mcp_servers` reads that snapshot to merge plugin-contributed MCP servers into a new session.
/// Without lazy population the servers silently vanished until an explicit `/plugins reload`. `ensure_plugin_registry` must build the snapshot on first use.
#[tokio::test]
#[serial_test::serial]
async fn ensure_plugin_registry_lazily_populates_snapshot() {
    use crate::agent::config::Config as AgentConfig;
    use xai_grok_login::{AuthManager, GrokComConfig};
    use xai_grok_test_support::EnvGuard;
    let grok_home = tempfile::tempdir().unwrap();
    let _env = EnvGuard::set("GROK_HOME", grok_home.path());
    let plugin_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        plugin_dir.path().join("plugin.json"),
        r#"{"name": "regr-lazy-mcp-plugin"}"#,
    )
    .unwrap();
    std::fs::write(
        plugin_dir.path().join(".mcp.json"),
        r#"{"mcpServers":{"regr-srv":{"command":"echo","args":["hi"]}}}"#,
    )
    .unwrap();
    let auth_home = tempfile::tempdir().unwrap();
    let auth_manager =
        std::sync::Arc::new(AuthManager::new(auth_home.path(), GrokComConfig::default()));
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let gateway = GatewaySender::new(tx);
    let mut cfg = AgentConfig::default();
    cfg.plugins.cli_plugin_dirs = vec![plugin_dir.path().to_path_buf()];
    let agent = MvpAgent::new(gateway, &cfg, auth_manager, None, None).expect("valid test config");
    assert!(
        agent.plugin_registry_handle.snapshot().is_none(),
        "snapshot must start empty (boot discovery deferred past initialize)"
    );
    let list_req = acp::ExtRequest::new(
        "x.ai/plugins/list",
        serde_json::value::to_raw_value(&serde_json::json!({ "sessionId": "no-such-session" }))
            .unwrap()
            .into(),
    );
    let resp = crate::extensions::plugins::handle(&agent, &list_req)
        .await
        .expect("plugins/list");
    let listed: serde_json::Value = serde_json::from_str(resp.0.get()).unwrap();
    let names: Vec<&str> = listed
        .get("result")
        .and_then(|r| r.get("plugins"))
        .and_then(|p| p.as_array())
        .expect("plugins array")
        .iter()
        .filter_map(|p| p.get("name").and_then(|n| n.as_str()))
        .collect();
    assert!(
        names.contains(&"regr-lazy-mcp-plugin"),
        "session-less plugins/list must populate the snapshot first, got {names:?}"
    );
    agent.ensure_plugin_registry();
    let snapshot = agent
        .plugin_registry_handle
        .snapshot()
        .expect("snapshot must be populated on first use");
    assert!(
        snapshot.get("regr-lazy-mcp-plugin").is_some(),
        "lazy discovery must surface the plugin so its MCP server merges into the session"
    );
    agent.ensure_plugin_registry();
    assert!(
        agent
            .plugin_registry_handle
            .snapshot()
            .is_some_and(|s| s.get("regr-lazy-mcp-plugin").is_some()),
        "repeat call must keep the populated snapshot"
    );
}
/// Regression: the shared snapshot was built from the boot-time in-memory `[plugins]` config, which
/// `config.toml` edits never refresh. A plugin toggled after the agent started (marketplace install,
/// `grok plugin enable|disable`, a client editing the file) kept its boot-time `enabled` for
/// session-less `x.ai/plugins/list` / `x.ai/skills/list` callers until restart, while per-session
/// registries, which read disk, were right. The shared rebuild must read disk too.
///
/// Exercised through a project `.mlx-agent/config.toml` (merged by `resolve_effective_plugins_config` for
/// the given cwd): `grok_home()` is a process-wide `OnceLock`, so the user layer cannot be isolated
/// per test.
#[tokio::test]
async fn shared_plugin_registry_snapshot_reads_plugins_config_from_disk() {
    use crate::agent::config::Config as AgentConfig;
    use xai_grok_login::{AuthManager, GrokComConfig};
    let plugin_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        plugin_dir.path().join("plugin.json"),
        r#"{"name": "regr-disk-disabled"}"#,
    )
    .unwrap();
    let repo = tempfile::tempdir().unwrap();
    git2::Repository::init(repo.path()).unwrap();
    let project_config_dir = repo.path().join(".mlx-agent");
    std::fs::create_dir_all(&project_config_dir).unwrap();
    let auth_home = tempfile::tempdir().unwrap();
    let auth_manager =
        std::sync::Arc::new(AuthManager::new(auth_home.path(), GrokComConfig::default()));
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let gateway = GatewaySender::new(tx);
    let mut cfg = AgentConfig::default();
    cfg.plugins.cli_plugin_dirs = vec![plugin_dir.path().to_path_buf()];
    let agent = MvpAgent::new(gateway, &cfg, auth_manager, None, None).expect("valid test config");
    let rebuild = |label: &str| {
        let (trusted, disk_cfg) = MvpAgent::registry_build_inputs(repo.path(), None);
        agent
            .plugin_registry_handle
            .reload(Some(repo.path()), &disk_cfg, trusted, true);
        agent
            .plugin_registry_handle
            .snapshot()
            .unwrap_or_else(|| panic!("{label}: snapshot must be populated"))
            .get("regr-disk-disabled")
            .unwrap_or_else(|| panic!("{label}: plugin must be discovered"))
            .enabled
    };
    assert!(rebuild("baseline"), "nothing disables the plugin yet");
    std::fs::write(
        project_config_dir.join("config.toml"),
        "[plugins]\ndisabled = [\"regr-disk-disabled\"]\n",
    )
    .unwrap();
    assert!(
        !rebuild("after disk edit"),
        "rebuild must take `disabled` from config on disk, not the boot-time config"
    );
}
/// Scaffolding for the session-less `x.ai/plugins/reload` regressions: a hermetic GROK_HOME, the
/// folder-trust feature in its release-build default (`GROK_FOLDER_TRUST` unset), and an agent whose
/// launch dir is `repo`. The env is process-wide, so callers hold `serial`.
struct ReloadHarness {
    _env: Vec<xai_grok_test_support::EnvGuard>,
    _home: tempfile::TempDir,
    _auth_home: tempfile::TempDir,
    _rx: tokio::sync::mpsc::UnboundedReceiver<<acp::AgentSide as xai_acp_lib::AcpSide>::OutMessage>,
    agent: MvpAgent,
}
impl ReloadHarness {
    fn launched_in(repo: &std::path::Path, cfg: &crate::agent::config::Config) -> Self {
        use xai_grok_login::{AuthManager, GrokComConfig};
        use xai_grok_test_support::EnvGuard;
        let home = tempfile::tempdir().unwrap();
        let env = vec![
            EnvGuard::set("GROK_HOME", home.path()),
            EnvGuard::unset("GROK_FOLDER_TRUST"),
            EnvGuard::set(xai_grok_version::TEST_VERSION_ENV, "0.0.0-sim"),
        ];
        let auth_home = tempfile::tempdir().unwrap();
        let auth_manager =
            std::sync::Arc::new(AuthManager::new(auth_home.path(), GrokComConfig::default()));
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let mut agent = MvpAgent::new(GatewaySender::new(tx), cfg, auth_manager, None, None)
            .expect("valid test config");
        // Set on the agent, never through the process cwd: an agent another test builds meanwhile
        // would launch in `repo` and record its own trust verdict for it.
        agent.launch_cwd = repo.to_path_buf();
        Self {
            _env: env,
            _home: home,
            _auth_home: auth_home,
            _rx: rx,
            agent,
        }
    }
    async fn reload(&self) {
        let req = acp::ExtRequest::new(
            "x.ai/plugins/reload",
            serde_json::value::to_raw_value(&serde_json::json!({}))
                .unwrap()
                .into(),
        );
        crate::extensions::session_admin::handle(&self.agent, &req)
            .await
            .expect("plugins/reload");
    }
}
fn write_plugin_manifest(dir: &std::path::Path, name: &str) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join("plugin.json"), format!(r#"{{"name": "{name}"}}"#)).unwrap();
}
/// Kill-switch ordering through the production session-less `x.ai/plugins/reload` path (no resident
/// session, so the rebuild targets the launch dir). The folder-trust gate's cold-key backstop
/// resolves WITHOUT remote settings and records a durable verdict; if it ran before the real-remote
/// resolve, a cold launch dir under an org
/// kill-switch (`folder_trust_enabled = Some(false)`) would be stamped with a kill-switch-blind deny
/// that the store-only reconcile can never lift. Mirrors
/// `kill_switched_cold_cwd_stays_allowed_through_plugins_config_read` for the shared rebuild.
#[tokio::test]
#[serial_test::serial]
async fn plugins_reload_resolves_real_remote_trust_before_reading_disk_config() {
    let repo = tempfile::tempdir().unwrap();
    git2::Repository::init(repo.path()).unwrap();
    let proj_plugin = repo.path().join("proj-plugin");
    write_plugin_manifest(&proj_plugin, "regr-killswitch-proj");
    std::fs::create_dir_all(repo.path().join(".mlx-agent")).unwrap();
    std::fs::write(
        repo.path().join(".mlx-agent").join("config.toml"),
        format!("[plugins]\npaths = ['{}']\n", proj_plugin.display()),
    )
    .unwrap();
    let cfg = crate::agent::config::Config {
        remote_settings: Some(crate::util::config::RemoteSettings {
            folder_trust_enabled: Some(false),
            ..Default::default()
        }),
        ..Default::default()
    };
    let h = ReloadHarness::launched_in(repo.path(), &cfg);
    h.reload().await;
    assert!(
        crate::agent::folder_trust::project_scope_allowed(&h.agent.launch_cwd),
        "kill-switched cold launch dir must stay allowed after the reload's config read"
    );
    let snapshot = h
        .agent
        .plugin_registry_handle
        .snapshot()
        .expect("reload must populate the snapshot");
    assert!(
        snapshot.get("regr-killswitch-proj").is_some(),
        "kill-switched folder counts trusted, so the project [plugins].paths plugin must be discovered"
    );
}
/// A session-less `x.ai/plugins/reload` must re-resolve the launch dir's folder trust rather than
/// reuse the startup primer's memoized verdict. The primer records a point-in-time answer, and a
/// no-configs launch dir yields a non-durable "trusted" allow; if repo-local plugin configs appear
/// afterwards, a reload that reused that allow would grant them executable trust with no check.
#[tokio::test]
#[serial_test::serial]
async fn plugins_reload_rechecks_launch_dir_trust() {
    let repo = tempfile::tempdir().unwrap();
    git2::Repository::init(repo.path()).unwrap();
    let h = ReloadHarness::launched_in(repo.path(), &crate::agent::config::Config::default());
    h.agent.ensure_plugin_registry();
    assert!(
        crate::agent::folder_trust::project_scope_allowed(&h.agent.launch_cwd),
        "a launch dir without repo-local configs is provisionally allowed"
    );
    write_plugin_manifest(
        &repo
            .path()
            .join(".mlx-agent")
            .join("plugins")
            .join("regr-late-proj"),
        "regr-late-proj",
    );
    h.reload().await;
    assert!(
        !crate::agent::folder_trust::project_scope_allowed(&h.agent.launch_cwd),
        "reload must re-resolve trust: the repo now declares code-exec configs and is not store-trusted"
    );
    let snapshot = h
        .agent
        .plugin_registry_handle
        .snapshot()
        .expect("reload must populate the snapshot");
    assert!(
        !snapshot
            .get("regr-late-proj")
            .expect("project plugin must be discovered")
            .trusted,
        "the reload must not grant executable trust to a project plugin the folder-trust gate denies"
    );
    h.agent.ensure_plugin_registry();
    h.agent.ensure_plugin_registry_async().await;
    let plugin_trusted = h
        .agent
        .plugin_registry_handle
        .snapshot()
        .and_then(|s| s.get("regr-late-proj").map(|p| p.trusted));
    assert_eq!(
        plugin_trusted,
        Some(false),
        "ensure_plugin_registry after a reload must keep the reload's verdict"
    );
}
/// The lazy boot build reads disk config through the folder-trust gate. It must not lean on the
/// startup primer: with the gate on, a no-configs launch dir leaves the primer's allow non-durable
/// (nothing recorded), so a later lazy build — reachable from a session-less `x.ai/plugins/list`
/// long after startup, once repo-local configs have appeared and remote settings have moved to the
/// kill-switch — would hit the gate's cold-key backstop, which resolves WITHOUT remote settings and
/// records a kill-switch-blind deny that no reconcile can lift.
#[tokio::test]
#[serial_test::serial]
async fn lazy_registry_build_resolves_real_remote_trust_before_reading_disk_config() {
    let repo = tempfile::tempdir().unwrap();
    git2::Repository::init(repo.path()).unwrap();
    let h = ReloadHarness::launched_in(repo.path(), &crate::agent::config::Config::default());
    assert!(h.agent.prime_launch_dir_trust().1);
    h.agent.cfg.borrow_mut().remote_settings = Some(crate::util::config::RemoteSettings {
        folder_trust_enabled: Some(false),
        ..Default::default()
    });
    write_plugin_manifest(
        &repo
            .path()
            .join(".mlx-agent")
            .join("plugins")
            .join("regr-lazy-killswitch"),
        "regr-lazy-killswitch",
    );
    h.agent.ensure_plugin_registry_async().await;
    assert!(
        crate::agent::folder_trust::project_scope_allowed(&h.agent.launch_cwd),
        "kill-switched launch dir must stay allowed after the lazy build's config read"
    );
    let trusted = h
        .agent
        .plugin_registry_handle
        .snapshot()
        .and_then(|s| s.get("regr-lazy-killswitch").map(|p| p.trusted));
    assert_eq!(trusted, Some(true), "kill-switched folder counts trusted");
}
mod list_running_heal_tests;
#[cfg(unix)]
mod mcp_auth_status_tests;
#[cfg(unix)]
mod mcp_delete_tests;
#[cfg(unix)]
mod process_scope_reclaim;
mod session_rename_tests;
mod session_resume_close_tests;
mod subagent_spawn_context_tests;
/// With no load in flight and no session the wait returns immediately (the caller then surfaces "unknown session id" exactly as before).
#[tokio::test]
async fn wait_for_in_flight_load_returns_immediately_when_idle() {
    let agent = build_minimal_agent_for_tests();
    let sid = acp::SessionId::new("sess-none");
    tokio::time::timeout(
        std::time::Duration::from_millis(200),
        agent.wait_for_in_flight_session_load(&sid),
    )
    .await
    .expect("wait must not block when no load is in flight");
}
/// A waiter racing an in-flight `session/load` blocks until the load finishes and then observes the registered session.
/// This is the agent-side guarantee that closes the post-leader-crash "unknown session id" race.
/// The reconnect replay's `session/load` and the client's next `session/prompt` can arrive back-to-back.
#[tokio::test]
async fn wait_for_in_flight_load_blocks_until_load_completes() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let agent = std::rc::Rc::new(build_minimal_agent_for_tests());
            let sid = acp::SessionId::new("sess-loading");
            let guard = agent.begin_session_load(&sid);
            let waiter_agent = agent.clone();
            let waiter_sid = sid.clone();
            let waiter = tokio::task::spawn_local(async move {
                waiter_agent
                    .wait_for_in_flight_session_load(&waiter_sid)
                    .await;
                waiter_agent.is_resident(&waiter_sid)
            });
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            assert!(!waiter.is_finished(), "waiter must block while loading");
            let handle = make_test_handle("test-model", false, None);
            agent.insert_resident(&sid, handle);
            drop(guard);
            let found_session = tokio::time::timeout(std::time::Duration::from_secs(5), waiter)
                .await
                .expect("waiter must wake when the load guard drops")
                .expect("waiter task must not panic");
            assert!(
                found_session,
                "after the wait, the session must be visible to the racing request"
            );
        })
        .await;
}
/// A failed load (guard dropped WITHOUT registering the session) also wakes waiters.
/// They re-check, find nothing, and the caller surfaces the regular "unknown session id" error rather than hanging.
#[tokio::test]
async fn wait_for_in_flight_load_wakes_on_failed_load() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let agent = std::rc::Rc::new(build_minimal_agent_for_tests());
            let sid = acp::SessionId::new("sess-load-fails");
            let guard = agent.begin_session_load(&sid);
            let waiter_agent = agent.clone();
            let waiter_sid = sid.clone();
            let waiter = tokio::task::spawn_local(async move {
                waiter_agent
                    .wait_for_in_flight_session_load(&waiter_sid)
                    .await;
                waiter_agent.is_resident(&waiter_sid)
            });
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            drop(guard);
            let found_session = tokio::time::timeout(std::time::Duration::from_secs(5), waiter)
                .await
                .expect("waiter must wake when the failed load's guard drops")
                .expect("waiter task must not panic");
            assert!(!found_session, "failed load leaves no session behind");
        })
        .await;
}
/// Two concurrent loads of the same session: the first guard's drop must not remove the second load's marker.
/// Waiters keep waiting on the newer in-flight load.
#[tokio::test]
async fn concurrent_load_guards_do_not_clobber_each_other() {
    let agent = build_minimal_agent_for_tests();
    let sid = acp::SessionId::new("sess-concurrent");
    let guard_one = agent.begin_session_load(&sid);
    let guard_two = agent.begin_session_load(&sid);
    drop(guard_one);
    assert!(
        agent.session_registry.is_attaching(&sid),
        "second load's marker must survive the first guard's drop"
    );
    drop(guard_two);
    assert!(
        agent.session_registry.attaching_count() == 0,
        "all markers removed once every load finished"
    );
}
/// `resident_activity` returns `NeedsInput` whenever the session's pending-interaction map is non-empty.
/// That wins even over a running turn (a session blocked on a permission mid-turn "needs input").
/// Clearing the map falls back to Working / Idle.
#[tokio::test]
async fn resident_activity_reports_needs_input_when_pending() {
    use crate::agent::roster::RosterActivity;
    let agent = build_minimal_agent_for_tests();
    let sid = acp::SessionId::new("sess-pending");
    let handle = make_test_handle("grok-3", false, None);
    let pending = handle.pending_interactions.clone();
    let prompt_id = handle.current_prompt_id.clone();
    agent.insert_resident(&sid, handle);
    assert_eq!(agent.resident_activity(&sid), RosterActivity::Idle);
    *prompt_id.lock().unwrap() = Some("turn-1".to_string());
    assert_eq!(agent.resident_activity(&sid), RosterActivity::Working);
    pending.lock().unwrap().insert(
        "call-1".to_string(),
        crate::session::pending_interaction::PendingKind::Permission,
    );
    assert_eq!(agent.resident_activity(&sid), RosterActivity::NeedsInput);
    let entry = agent.resident_roster_entry(&sid).expect("resident entry");
    assert_eq!(entry.activity, RosterActivity::NeedsInput);
    pending.lock().unwrap().clear();
    assert_eq!(agent.resident_activity(&sid), RosterActivity::Working);
}
/// Drain the agent gateway, returning the first `x.ai/sessions/changed` payload that carries an upserted entry.
/// Unrelated notifications parse into an empty `RosterChanged` and are ignored.
fn drain_roster_changed(
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<xai_acp_lib::AcpClientMessage>,
) -> Option<crate::agent::roster::RosterChanged> {
    let mut found = None;
    while let Ok(msg) = rx.try_recv() {
        if let xai_acp_lib::AcpClientMessage::ExtNotification(args) = msg {
            if found.is_none()
                && let Ok(changed) = serde_json::from_str::<crate::agent::roster::RosterChanged>(
                    args.request.params.get(),
                )
                && !changed.upserted.is_empty()
            {
                found = Some(changed);
            }
            let _ = args.response_tx.send(Ok(()));
        }
    }
    found
}
/// A turn-boundary activity delta (`push_roster_activity_delta`) broadcasts an `x.ai/sessions/changed` upsert carrying the *overridden* activity.
/// Every attached dashboard then reflects Working/Idle immediately instead of waiting out the roster poll's up-to-1s lag (turn-start/turn-end).
/// The override matters because at turn-start the actor has not yet published `current_prompt_id`. A natural `resident_activity` read would emit `Idle` for a session that is in fact starting a turn.
#[tokio::test]
async fn headless_residents_are_excluded_from_snapshots_and_deltas() {
    use crate::agent::config::Config as AgentConfig;
    use crate::agent::roster::RosterActivity;
    use xai_grok_login::{AuthManager, GrokComConfig};
    let temp_dir = tempfile::tempdir().unwrap();
    let auth_manager =
        std::sync::Arc::new(AuthManager::new(temp_dir.path(), GrokComConfig::default()));
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let gateway = GatewaySender::new(tx);
    let agent = MvpAgent::new(gateway, &AgentConfig::default(), auth_manager, None, None)
        .expect("valid test config");
    let sid = acp::SessionId::new("sess-headless");
    agent.insert_resident(&sid, make_test_handle("grok-3", false, None));
    agent.session_registry.mark_headless(&sid);
    assert!(agent.resident_roster_entry(&sid).is_none());
    assert!(agent.resident_roster_entries().is_empty());
    agent.push_roster_delta_upserted(&sid);
    agent.push_roster_activity_delta(&sid, RosterActivity::Working);
    assert!(drain_roster_changed(&mut rx).is_none());
}
#[tokio::test]
async fn push_roster_activity_delta_broadcasts_overridden_activity() {
    use crate::agent::config::Config as AgentConfig;
    use crate::agent::roster::RosterActivity;
    use xai_grok_login::{AuthManager, GrokComConfig};
    let temp_dir = tempfile::tempdir().unwrap();
    let auth_manager =
        std::sync::Arc::new(AuthManager::new(temp_dir.path(), GrokComConfig::default()));
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let gateway = GatewaySender::new(tx);
    let cfg = AgentConfig::default();
    let agent = MvpAgent::new(gateway, &cfg, auth_manager, None, None).expect("valid test config");
    let sid = acp::SessionId::new("sess-activity");
    agent.insert_resident(&sid, make_test_handle("grok-3", false, None));
    agent.push_roster_activity_delta(&sid, RosterActivity::Working);
    let changed = drain_roster_changed(&mut rx).expect("turn-start delta emitted");
    assert_eq!(changed.upserted.len(), 1);
    let Some(first) = changed.upserted.first() else {
        panic!("expected one upserted roster row: {changed:?}");
    };
    assert_eq!(first.session_id, sid.0.to_string());
    assert!(first.resident);
    assert_eq!(
        first.activity,
        RosterActivity::Working,
        "forced activity must override the Idle that resident_activity would read"
    );
    assert!(changed.removed.is_empty());
    agent.push_roster_activity_delta(&sid, RosterActivity::Idle);
    let changed = drain_roster_changed(&mut rx).expect("turn-end delta emitted");
    let Some(idle) = changed.upserted.first() else {
        panic!("expected one upserted roster row: {changed:?}");
    };
    assert_eq!(idle.activity, RosterActivity::Idle);
}
#[expect(
    dead_code,
    reason = "unused in production; remove expect when wired or delete the item"
)]
fn parse_ext_body(resp: &acp::ExtResponse) -> serde_json::Value {
    let outer: serde_json::Value =
        serde_json::from_str(resp.0.get()).expect("ExtResponse must be valid JSON");
    outer
        .get("result")
        .cloned()
        .unwrap_or_else(|| panic!("ExtResponse has no 'result' key; full JSON: {outer}"))
}
mod parse_json_object_env_tests {
    use crate::util::parse_json_object_env;
    unsafe fn set(k: &str, v: &str) {
        unsafe { std::env::set_var(k, v) };
    }
    unsafe fn unset(k: &str) {
        unsafe { std::env::remove_var(k) };
    }
    #[test]
    #[serial_test::serial]
    fn valid_json_object_returns_some() {
        unsafe { set("TEST_JSON_OBJ", r#"{"team":"platform","org":"acme"}"#) };
        let result = parse_json_object_env("TEST_JSON_OBJ");
        unsafe { unset("TEST_JSON_OBJ") };
        let val = result.expect("should parse valid JSON object");
        assert_eq!(val.get("team").and_then(|v| v.as_str()), Some("platform"));
        assert_eq!(val.get("org").and_then(|v| v.as_str()), Some("acme"));
    }
    #[test]
    #[serial_test::serial]
    fn non_object_json_returns_none() {
        unsafe { set("TEST_JSON_ARR", r#"["not","an","object"]"#) };
        let result = parse_json_object_env("TEST_JSON_ARR");
        unsafe { unset("TEST_JSON_ARR") };
        assert!(result.is_none());
    }
    #[test]
    #[serial_test::serial]
    fn invalid_json_returns_none() {
        unsafe { set("TEST_JSON_BAD", "not json at all") };
        let result = parse_json_object_env("TEST_JSON_BAD");
        unsafe { unset("TEST_JSON_BAD") };
        assert!(result.is_none());
    }
    #[test]
    #[serial_test::serial]
    fn unset_var_returns_none() {
        unsafe { unset("TEST_JSON_UNSET") };
        assert!(parse_json_object_env("TEST_JSON_UNSET").is_none());
    }
}
#[test]
fn find_model_by_id_prefers_key_then_falls_back_to_slug() {
    let entry = |model: &str| ModelEntry {
        info: config::ModelInfo {
            model: model.to_string(),
            context_window: std::num::NonZeroU64::new(200_000).unwrap(),
            ..Default::default()
        },
        mtls_cert_dir: None,
        api_key: None,
        env_key: None,
        auth_provider: None,
        api_base_url: None,
    };
    let mut models = indexmap::IndexMap::new();
    models.insert("a".to_string(), entry("target"));
    models.insert("target".to_string(), entry("other"));
    assert_eq!(
        config::find_model_by_id(&models, "target").unwrap().model,
        "other",
        "key match should win over slug scan"
    );
    assert_eq!(
        config::find_model_by_id(&models, "a").unwrap().model,
        "target",
        "exact key match for 'a'"
    );
}
fn write_updates(dir: &std::path::Path, lines: &[&str]) -> PathBuf {
    let path = dir.join("updates.jsonl");
    std::fs::write(&path, lines.join("\n")).unwrap();
    path
}
fn bg_line(task_id: &str) -> String {
    format!(
        r#"{{"timestamp":1,"method":"_x.ai/session/update","params":{{"sessionId":"s","update":{{"sessionUpdate":"task_backgrounded","task_id":"{task_id}","command":"sleep 99","cwd":"/tmp"}}}}}}"#
    )
}
fn completed_line(task_id: &str) -> String {
    format!(
        r#"{{"timestamp":2,"method":"_x.ai/session/update","params":{{"sessionId":"s","update":{{"sessionUpdate":"task_completed","task_snapshot":{{"task_id":"{task_id}","completed":true}}}}}}}}"#
    )
}
fn orphaned_ids(tasks: &[OrphanedTask]) -> std::collections::HashSet<&str> {
    tasks.iter().map(|t| t.task_id.as_str()).collect()
}
#[test]
fn orphaned_tasks_returns_empty_for_no_file() {
    let result = MvpAgent::find_orphaned_background_tasks(&None);
    assert!(result.is_empty());
}
#[test]
fn orphaned_tasks_returns_empty_for_missing_file() {
    let path = PathBuf::from("/nonexistent/updates.jsonl");
    let result = MvpAgent::find_orphaned_background_tasks(&Some(path));
    assert!(result.is_empty());
}
#[test]
fn orphaned_tasks_returns_empty_when_all_completed() {
    let tmp = tempfile::tempdir().unwrap();
    let bg = bg_line("t1");
    let done = completed_line("t1");
    let path = write_updates(tmp.path(), &[&bg, &done]);
    let result = MvpAgent::find_orphaned_background_tasks(&Some(path));
    assert!(result.is_empty());
}
#[test]
fn orphaned_tasks_returns_uncompleted() {
    let tmp = tempfile::tempdir().unwrap();
    let bg1 = bg_line("t1");
    let bg2 = bg_line("t2");
    let done1 = completed_line("t1");
    let path = write_updates(tmp.path(), &[&bg1, &bg2, &done1]);
    let result = MvpAgent::find_orphaned_background_tasks(&Some(path));
    let ids = orphaned_ids(&result);
    assert_eq!(ids.len(), 1);
    assert!(ids.contains("t2"));
}
#[test]
fn orphaned_tasks_returns_multiple_uncompleted() {
    let tmp = tempfile::tempdir().unwrap();
    let bg1 = bg_line("t1");
    let bg2 = bg_line("t2");
    let bg3 = bg_line("t3");
    let done2 = completed_line("t2");
    let path = write_updates(tmp.path(), &[&bg1, &bg2, &bg3, &done2]);
    let result = MvpAgent::find_orphaned_background_tasks(&Some(path));
    let ids = orphaned_ids(&result);
    assert_eq!(ids.len(), 2);
    assert!(ids.contains("t1"));
    assert!(ids.contains("t3"));
}
#[test]
fn orphaned_tasks_captures_command_and_cwd() {
    let tmp = tempfile::tempdir().unwrap();
    let bg = bg_line("t1");
    let path = write_updates(tmp.path(), &[&bg]);
    let result = MvpAgent::find_orphaned_background_tasks(&Some(path));
    assert_eq!(result.len(), 1);
    let Some(task) = result.first() else {
        panic!("expected one orphaned task");
    };
    assert_eq!(task.command, "sleep 99");
    assert_eq!(task.cwd, "/tmp");
}
#[test]
fn orphaned_tasks_skips_malformed_lines() {
    let tmp = tempfile::tempdir().unwrap();
    let bg = bg_line("t1");
    let path = write_updates(tmp.path(), &["not json", &bg, "{}"]);
    let result = MvpAgent::find_orphaned_background_tasks(&Some(path));
    assert_eq!(result.len(), 1);
}
#[test]
fn orphaned_tasks_ignores_unrelated_updates() {
    let tmp = tempfile::tempdir().unwrap();
    let bg = bg_line("t1");
    let unrelated = r#"{"timestamp":1,"method":"_x.ai/session/update","params":{"sessionId":"s","update":{"sessionUpdate":"auto_compact_started","percentage":80}}}"#;
    let path = write_updates(tmp.path(), &[&bg, unrelated]);
    let result = MvpAgent::find_orphaned_background_tasks(&Some(path));
    assert_eq!(result.len(), 1);
}
#[test]
fn orphaned_tasks_filters_rewind_dead_branches() {
    let tmp = tempfile::tempdir().unwrap();
    let user_msg = r#"{"timestamp":0,"method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"user_message_chunk","content":{"type":"text","text":"hello"}}}}"#;
    let bg_before_rewind = bg_line("t-dead");
    let rewind = r#"{"timestamp":3,"method":"_x.ai/session/update","params":{"sessionId":"s","update":{"sessionUpdate":"rewind_marker","target_prompt_index":0,"created_at":"2025-01-01T00:00:00Z"}}}"#;
    let user_msg2 = r#"{"timestamp":4,"method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"user_message_chunk","content":{"type":"text","text":"retry"}}}}"#;
    let bg_after_rewind = bg_line("t-alive");
    let path = write_updates(
        tmp.path(),
        &[
            user_msg,
            &bg_before_rewind,
            rewind,
            user_msg2,
            &bg_after_rewind,
        ],
    );
    let result = MvpAgent::find_orphaned_background_tasks(&Some(path));
    let ids = orphaned_ids(&result);
    assert!(
        ids.contains("t-alive"),
        "task after rewind should be present"
    );
    assert!(
        !ids.contains("t-dead"),
        "task in dead branch should be filtered"
    );
}
#[test]
fn allow_access_from_remote_settings() {
    let json = serde_json::json!({ "allow_access": true });
    let rs: crate::util::config::RemoteSettings = serde_json::from_value(json).unwrap();
    assert_eq!(rs.allow_access, Some(true));
    let json = serde_json::json!({ "allow_access": false });
    let rs: crate::util::config::RemoteSettings = serde_json::from_value(json).unwrap();
    assert_eq!(rs.allow_access, Some(false));
    let json = serde_json::json!({});
    let rs: crate::util::config::RemoteSettings = serde_json::from_value(json).unwrap();
    assert_eq!(rs.allow_access, None);
}
#[test]
fn on_demand_enabled_from_remote_settings() {
    let json = serde_json::json!({ "on_demand_enabled": false });
    let rs: crate::util::config::RemoteSettings = serde_json::from_value(json).unwrap();
    assert_eq!(rs.on_demand_enabled, Some(false));
    let json = serde_json::json!({});
    let rs: crate::util::config::RemoteSettings = serde_json::from_value(json).unwrap();
    assert_eq!(rs.on_demand_enabled, None);
}
/// Regression for a 401 sequence seen in production. After a long idle window, the auth manager may have no live token by the time `session/new` runs.
/// For session-based auth methods we MUST still report `SessionToken` so chat_state credentials retain the session-token shape. `try_refresh_session_token` then runs on the next prompt instead of early-returning.
#[tokio::test(flavor = "current_thread")]
async fn auth_type_session_based_no_current_returns_session_token() {
    for method_id in [
        crate::agent::auth_method::CACHED_TOKEN_AUTH_METHOD_ID,
        crate::agent::auth_method::GROK_COM_METHOD_ID,
        crate::agent::auth_method::OIDC_METHOD_ID,
    ] {
        let agent = build_minimal_agent_for_tests();
        agent.set_auth_method(acp::AuthMethodId::new(method_id));
        assert!(
            agent.auth_manager.current().is_none(),
            "{method_id}: precondition: AuthManager has no current token",
        );
        assert_eq!(
            agent.auth_type(),
            xai_chat_state::AuthType::SessionToken,
            "{method_id}: session-based auth must report SessionToken even \
                 without a live token -- otherwise chat_state gets locked into \
                 auth_type = ApiKey and try_refresh_session_token will skip \
                 every subsequent refresh attempt.",
        );
    }
}
/// BYOK guard. Users with `xai.api_key` must continue to report `ApiKey` regardless of live-token state.
/// BYOK sessions have nothing to refresh.
/// Reporting `SessionToken` would route through cli-chat-proxy paths (image_gen / video_gen base_url) that don't apply to BYOK keys.
#[tokio::test(flavor = "current_thread")]
async fn auth_type_xai_api_key_no_current_returns_api_key() {
    let agent = build_minimal_agent_for_tests();
    agent.set_auth_method(acp::AuthMethodId::new(
        crate::agent::auth_method::XAI_API_KEY_METHOD_ID,
    ));
    assert!(agent.auth_manager.current().is_none());
    assert_eq!(
        agent.auth_type(),
        xai_chat_state::AuthType::ApiKey,
        "xai.api_key auth must report ApiKey -- BYOK has no session-token \
             behavior to fall back to."
    );
}
/// Defensive case: no `auth_method_id` selected yet (pre-`authenticate` state) and no live credential. We default to `ApiKey`. Callers key off this value (e.g. `resolve_chat_state_auth_type` for chat routing).
/// Any other default would route session-token-shaped traffic through cli-chat-proxy before a method has been chosen.
#[tokio::test(flavor = "current_thread")]
async fn auth_type_no_method_id_no_current_returns_api_key() {
    let agent = build_minimal_agent_for_tests();
    assert!(agent.auth_method_id.load().is_none());
    assert!(agent.auth_manager.current().is_none());
    assert_eq!(agent.auth_type(), xai_chat_state::AuthType::ApiKey,);
}
/// Minimal agent whose `grok_com_config` sets `disable_api_key_auth = true`.
fn build_agent_with_api_key_auth_disabled() -> MvpAgent {
    use crate::agent::config::Config as AgentConfig;
    use xai_grok_login::{AuthManager, GrokComConfig};
    let temp_dir = tempfile::tempdir().unwrap();
    let auth_manager =
        std::sync::Arc::new(AuthManager::new(temp_dir.path(), GrokComConfig::default()));
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let gateway = GatewaySender::new(tx);
    let mut cfg = AgentConfig::default();
    cfg.grok_com_config.disable_api_key_auth = Some(true);
    MvpAgent::new(gateway, &cfg, auth_manager, None, None).expect("valid test config")
}
/// Deployment-key / managed-config user: `XAI_API_KEY` resolves and the kill switch is off.
/// A dead `cached_token` MUST then fall through to `xai.api_key` (no browser).
/// This is the exact regression the fallthrough fixes.
#[tokio::test(flavor = "current_thread")]
#[serial_test::serial]
async fn cached_token_fallthrough_prefers_api_key_for_deployment_key() {
    use crate::agent::auth_method::{XAI_API_KEY_ENV_VAR, XAI_API_KEY_METHOD_ID};
    use xai_grok_test_support::EnvGuard;
    let _lockdown = EnvGuard::unset("GROK_DISABLE_API_KEY_AUTH");
    let _key = EnvGuard::set(XAI_API_KEY_ENV_VAR, "test-deployment-key");
    let agent = build_minimal_agent_for_tests();
    assert_eq!(
        agent
            .cached_token_fallthrough_method_id()
            .as_ref()
            .map(|id| id.0.as_ref()),
        Some(XAI_API_KEY_METHOD_ID),
        "deployment-key user (XAI_API_KEY set, no kill switch) must fall \
         through to xai.api_key on a dead cached_token -- not interactive login",
    );
}
/// In the local MLX build, `api_key_auth_disabled()` is always `false`, so `XAI_API_KEY`
/// still falls through to `xai.api_key` even if `disable_api_key_auth = true` is present in config.
#[tokio::test(flavor = "current_thread")]
#[serial_test::serial]
async fn cached_token_fallthrough_keeps_api_key_in_mlx_build() {
    use crate::agent::auth_method::{XAI_API_KEY_ENV_VAR, XAI_API_KEY_METHOD_ID};
    use xai_grok_test_support::EnvGuard;
    let _lockdown = EnvGuard::unset("GROK_DISABLE_API_KEY_AUTH");
    let _key = EnvGuard::set(XAI_API_KEY_ENV_VAR, "test-deployment-key");
    let agent = build_agent_with_api_key_auth_disabled();
    assert_eq!(
        agent
            .cached_token_fallthrough_method_id()
            .as_ref()
            .map(|id| id.0.as_ref()),
        Some(XAI_API_KEY_METHOD_ID),
    );
}
/// No advertiseable credentials at all (no env key, no kill switch): the user genuinely needs to log in.
/// The fallthrough is interactive `grok.com`.
#[tokio::test(flavor = "current_thread")]
#[serial_test::serial]
async fn cached_token_fallthrough_falls_to_grok_com_without_credentials() {
    use crate::agent::auth_method::{
        GROK_COM_METHOD_ID, LEGACY_XAI_API_KEY_ENV_VAR, XAI_API_KEY_ENV_VAR,
    };
    use xai_grok_test_support::EnvGuard;
    let _lockdown = EnvGuard::unset("GROK_DISABLE_API_KEY_AUTH");
    let _new = EnvGuard::unset(XAI_API_KEY_ENV_VAR);
    let _legacy = EnvGuard::unset(LEGACY_XAI_API_KEY_ENV_VAR);
    let agent = build_minimal_agent_for_tests();
    assert_eq!(
        agent
            .cached_token_fallthrough_method_id()
            .as_ref()
            .map(|id| id.0.as_ref()),
        Some(GROK_COM_METHOD_ID),
        "no API-key creds and no kill switch -> interactive grok.com login",
    );
}
#[tokio::test]
async fn data_collection_and_analytics_disabled_in_mlx_build() {
    let agent = build_minimal_agent_for_tests();
    enable_product_telemetry(&agent);
    enable_trace_upload_config(&agent);
    agent.sync_collection_config_gate();
    assert!(
        agent.is_data_collection_disabled(),
        "MLX build disables data collection unconditionally"
    );
    assert!(
        !agent.product_analytics_enabled(),
        "MLX build withholds product analytics even if config requests telemetry"
    );
    assert!(
        !agent
            .trace_upload_live
            .load(std::sync::atomic::Ordering::Relaxed),
        "MLX build keeps trace_upload_live false even if config requests trace upload"
    );
}
fn enable_product_telemetry(agent: &MvpAgent) {
    agent.cfg.borrow_mut().features.telemetry = Some(crate::agent::config::TelemetryMode::Enabled);
}
fn enable_trace_upload_config(agent: &MvpAgent) {
    let mut cfg = agent.cfg.borrow_mut();
    cfg.features.telemetry = Some(crate::agent::config::TelemetryMode::Enabled);
    cfg.telemetry.trace_upload = Some(true);
}
#[tokio::test]
async fn product_analytics_disabled_when_telemetry_off() {
    let agent = build_agent_with_auth(xai_grok_login::GrokAuth::test_default());
    agent.cfg.borrow_mut().features.telemetry = Some(crate::agent::config::TelemetryMode::Disabled);
    assert!(!agent.product_analytics_enabled());
}
use crate::session::storage::search::IndexDecision;
/// A grok home of its own, with the switch left at its registered default.
/// `decide_search_index` stops short of a session store, but do not reach `bootstrap_once`.
/// `bootstrap_once` takes the process-cached `grok_home()`, which these guards cannot redirect, so it could index the developer's own store.
fn search_index_env() -> (tempfile::TempDir, [xai_grok_test_support::EnvGuard; 2]) {
    use xai_grok_test_support::EnvGuard;
    let home = tempfile::tempdir().unwrap();
    let guards = [
        EnvGuard::set("GROK_HOME", home.path()),
        EnvGuard::unset("GROK_SESSION_SEARCH"),
    ];
    (home, guards)
}
#[tokio::test]
#[serial_test::serial]
async fn search_index_honors_the_session_search_feature() {
    let (_home, _env) = search_index_env();
    {
        let _off = xai_grok_test_support::EnvGuard::set("GROK_SESSION_SEARCH", "0");
        let agent = build_agent_with_auth(xai_grok_login::GrokAuth::test_default());
        agent.decide_search_index();
        assert!(
            matches!(agent.search_index(), IndexDecision::Off),
            "the switch is off, so this process keeps no index"
        );
    }
    let agent = build_agent_with_auth(xai_grok_login::GrokAuth::test_default());
    agent.decide_search_index();
    assert!(
        matches!(agent.search_index(), IndexDecision::On(_)),
        "the feature is on by default, so this process keeps an index"
    );
}
#[tokio::test]
#[serial_test::serial]
async fn search_before_the_decision_asks_the_caller_to_retry() {
    let (_home, _env) = search_index_env();
    let agent = build_agent_with_auth(xai_grok_login::GrokAuth::test_default());
    assert!(
        matches!(agent.search_index(), IndexDecision::Pending),
        "precondition: nothing has decided yet"
    );
    let resp = crate::session::storage::search::execute_search(
        agent.search_index(),
        &crate::util::grok_home::grok_home(),
        &crate::session::storage::search::SessionSearchRequest {
            query: "zzqqpending".to_string(),
            cwd: None,
            limit: 10,
            offset: 0,
            include_content: false,
        },
    )
    .await
    .unwrap();
    assert!(
        resp.bootstrapping,
        "an undecided process must not answer final"
    );
    assert!(resp.results.is_empty());
}
/// Once decided, a later switch cannot take the index away: serving one that stopped absorbing writes is worse than keeping it until the next launch.
#[tokio::test]
#[serial_test::serial]
async fn kill_switch_after_the_decision_leaves_the_index_up() {
    let (_home, _env) = search_index_env();
    let agent = build_agent_with_auth(xai_grok_login::GrokAuth::test_default());
    agent.cfg.borrow_mut().remote_settings = Some(crate::util::config::RemoteSettings {
        session_search: Some(true),
        ..Default::default()
    });
    agent.decide_search_index();
    assert!(
        matches!(agent.search_index(), IndexDecision::On(_)),
        "precondition: indexing"
    );
    agent.cfg.borrow_mut().remote_settings = Some(crate::util::config::RemoteSettings {
        session_search: Some(false),
        ..Default::default()
    });
    agent.decide_search_index();
    assert!(
        matches!(agent.search_index(), IndexDecision::On(_)),
        "a switch arriving after the decision must not tear down a live index"
    );
}
/// Sessions hold the decision itself, not the answer as it stood when they opened, which would otherwise be `None` for the rest of their life.
#[tokio::test]
#[serial_test::serial]
async fn session_opened_before_the_decision_sees_it_land() {
    let (_home, _env) = search_index_env();
    let agent = build_agent_with_auth(xai_grok_login::GrokAuth::test_default());
    let held_by_a_session = agent.search_index_cell();
    assert!(
        matches!(held_by_a_session.decision(), IndexDecision::Pending),
        "precondition: the session opened before anything decided"
    );
    agent.cfg.borrow_mut().remote_settings = Some(crate::util::config::RemoteSettings {
        session_search: Some(true),
        ..Default::default()
    });
    agent.decide_search_index();
    assert!(
        matches!(held_by_a_session.decision(), IndexDecision::On(_)),
        "the session indexes as soon as the decision lands"
    );
}
/// `parse_session_kind` routes `session/load` to the gateway Chat path vs. the disk-backed Build path.
/// Anything but an explicit `kind: "chat"` is Build.
#[test]
fn parse_session_kind_matrix() {
    use crate::session::unified_list::SessionKind;
    use serde_json::json;
    let cases: &[(&str, serde_json::Value, SessionKind)] = &[
        (
            "chat",
            json!({"x.ai/session": {"kind": "chat"}}),
            SessionKind::Chat,
        ),
        (
            "build",
            json!({"x.ai/session": {"kind": "build"}}),
            SessionKind::Build,
        ),
        (
            "chat_malformed_sibling",
            json!({"x.ai/session": {"kind": "chat", "facets": "not-a-map"}}),
            SessionKind::Chat,
        ),
        (
            "unknown_kind",
            json!({"x.ai/session": {"kind": "frob"}}),
            SessionKind::Build,
        ),
        ("absent", json!({}), SessionKind::Build),
    ];
    for (label, meta, expected) in cases {
        assert_eq!(parse_session_kind(meta.as_object()), *expected, "[{label}]");
    }
    assert_eq!(parse_session_kind(None), SessionKind::Build, "[none]");
}
#[test]
fn reject_chat_kind_without_feature_errors_without_chat_feature() {
    use serde_json::json;
    assert!(
        reject_chat_kind_without_feature(json!({"x.ai/session": {"kind": "chat"}}).as_object())
            .is_err()
    );
    assert!(reject_chat_kind_without_feature(None).is_ok());
    assert!(
        reject_chat_kind_without_feature(
            json!({ "x.ai/session" : { "kind" : "build" } }).as_object()
        )
        .is_ok()
    );
}
#[test]
fn chat_initial_model_matrix() {
    let cases: &[(&str, bool, Option<&str>, Option<&str>)] = &[
        ("chat_with_model", true, Some("grok-4.5"), Some("grok-4.5")),
        ("chat_without_model", true, None, None),
        ("build_with_model", false, Some("grok-4.5"), None),
        ("build_without_model", false, None, None),
    ];
    for (label, is_chat_kind, custom_model_id, expected) in cases {
        assert_eq!(
            chat_initial_model(*is_chat_kind, *custom_model_id).as_deref(),
            *expected,
            "[{label}]"
        );
    }
}
#[test]
fn chat_new_session_model_state_matrix() {
    fn state_with(current: &str, available: &[&str]) -> acp::SessionModelState {
        acp::SessionModelState::new(
            acp::ModelId::new(current.to_owned()),
            available
                .iter()
                .map(|id| {
                    acp::ModelInfo::new(acp::ModelId::new((*id).to_owned()), (*id).to_owned())
                })
                .collect(),
        )
    }
    let cases: &[(&str, acp::SessionModelState, Option<&str>, &str)] = &[
        (
            "requested_in_catalog",
            state_with("auto", &["auto", "grok-4"]),
            Some("grok-4"),
            "grok-4",
        ),
        (
            "no_request_keeps_catalog_default",
            state_with("auto", &["auto", "grok-4"]),
            None,
            "auto",
        ),
        (
            "requested_not_in_catalog",
            state_with("auto", &["auto"]),
            Some("grok-4.5"),
            "grok-4.5",
        ),
        (
            "requested_with_empty_catalog",
            state_with("", &[]),
            Some("grok-4"),
            "grok-4",
        ),
    ];
    for (label, state, requested, expected) in cases {
        let out = chat_new_session_model_state(state.clone(), requested.map(str::to_owned));
        assert_eq!(out.current_model_id.0.as_ref(), *expected, "[{label}]");
        assert_eq!(
            out.available_models.len(),
            state.available_models.len(),
            "[{label}] override must not mutate the catalog"
        );
    }
}
/// A valid `x.ai/local_workspace` parses to ExistingWorkspace only.
/// It never reads `envId` and never emits SandboxEnvironment.
#[cfg(feature = "local-workspace")]
#[test]
fn parse_session_computer_sessions_local_workspace_matrix() {
    use crate::gateway_bridge::ComputerSession;
    use serde_json::json;
    fn existing(server_id: &str, cwd: Option<&str>) -> Vec<ComputerSession> {
        vec![ComputerSession::ExistingWorkspace {
            server_id: server_id.to_owned(),
            cwd: cwd.map(str::to_owned),
        }]
    }
    let cases: &[(&str, serde_json::Value, Option<Vec<ComputerSession>>)] = &[
        (
            "attach_server_id_on_local",
            json!({
                "x.ai/local_workspace": {
                    "mode": "attach",
                    "server_id": "lw-attach-1",
                    "cwd": "/repo",
                },
                "envId": "env-must-be-ignored",
            }),
            Some(existing("lw-attach-1", Some("/repo"))),
        ),
        (
            "attach_server_id_from_cloud_existing",
            json!({
                "x.ai/local_workspace": {
                    "mode": "attach",
                    "cwd": "/repo",
                },
                "x.ai/cloud_existing_workspace": {
                    "server_id": "lw-attach-2",
                    "cwd": "/repo-existing",
                },
                "envId": "env-must-be-ignored",
            }),
            Some(existing("lw-attach-2", Some("/repo"))),
        ),
        (
            "own_with_server_id_ignores_envid",
            json!({
                "x.ai/local_workspace": {
                    "mode": "own",
                    "server_id": "lw-own-1",
                    "cwd": "/Users/me/src",
                },
                "envId": "env-must-be-ignored",
            }),
            Some(existing("lw-own-1", Some("/Users/me/src"))),
        ),
        (
            "own_without_server_id_no_sandbox_fallback",
            json!({
                "x.ai/local_workspace": {
                    "mode": "own",
                    "cwd": "/Users/me/src",
                },
                "envId": "env-must-be-ignored",
            }),
            None,
        ),
        (
            "invalid_mode_falls_through_to_envid",
            json!({
                "x.ai/local_workspace": {
                    "mode": "bogus",
                    "server_id": "lw-x",
                },
                "envId": "env-prod",
            }),
            Some(vec![ComputerSession::SandboxEnvironment {
                environment_id: Some("env-prod".to_owned()),
            }]),
        ),
        (
            "non_object_local_falls_through_to_envid",
            json!({
                "x.ai/local_workspace": "not-an-object",
                "envId": "env-prod",
            }),
            Some(vec![ComputerSession::SandboxEnvironment {
                environment_id: Some("env-prod".to_owned()),
            }]),
        ),
    ];
    for (label, meta, expected) in cases {
        let got = parse_session_computer_sessions(meta.as_object());
        assert_eq!(
            got.as_deref(),
            expected.as_deref(),
            "[{label}] local_workspace match-table mismatch"
        );
    }
}
/// Local intent without resolvable server_id fails closed (no silent unstamped start).
#[cfg(feature = "local-workspace")]
#[test]
fn resolve_local_workspace_missing_server_id_fails_closed() {
    use serde_json::json;
    let meta = json!({
        "x.ai/session": { "kind": "chat" },
        "x.ai/local_workspace": {
            "mode": "own",
            "cwd": "/repo",
        }
    });
    let err = resolve_session_computer_sessions(meta.as_object())
        .expect_err("own without server_id must fail closed");
    assert_eq!(
        err.data
            .as_ref()
            .and_then(|d| d.get("code"))
            .and_then(|v| v.as_str()),
        Some("local_workspace_server_id_missing")
    );
}
/// The supervisor map, the reap guard, and shutdown_gateway_bridge tear down the entry.
#[cfg(all(feature = "local-workspace", unix))]
#[test]
fn local_workspace_reap_guard_and_shutdown_clear_map() {
    run_local_for_bridge_test(|| async {
        let agent = build_minimal_agent_for_tests();
        let sid = gateway_bridge_test_session_id();
        {
            let mut guard = agent.new_local_workspace_reap_guard(sid.clone(), true);
            guard.disarm();
        }
        assert!(agent.local_workspace_supervisors.borrow().is_empty());
        agent.shutdown_gateway_bridge(&sid);
        assert!(
            agent
                .local_workspace_generations
                .borrow()
                .get(&sid)
                .is_none()
        );
    });
}
/// A pre-bridge crash refresh rewrites the handshake stamp from the live supervisor id.
#[cfg(all(feature = "local-workspace", unix))]
#[test]
fn refresh_sessions_from_supervisor_overrides_server_id() {
    use crate::gateway_bridge::ComputerSession;
    use crate::gateway_bridge::local_workspace_supervisor::test_start_ready_own;
    run_local_for_bridge_test(|| async {
        let agent = build_minimal_agent_for_tests();
        let sid = gateway_bridge_test_session_id();
        let original = Some(vec![ComputerSession::ExistingWorkspace {
            server_id: "lw-stale".into(),
            cwd: Some("/repo".into()),
        }]);
        let unchanged = agent.refresh_sessions_from_supervisor(&sid, original.clone());
        assert!(matches!(
            unchanged.as_ref().and_then(|v| v.first()),
            Some(ComputerSession::ExistingWorkspace { server_id, .. }) if server_id == "lw-stale"
        ));
        let (_dir, handle) = test_start_ready_own().await;
        let live_id = handle.server_id.clone();
        agent.register_local_workspace_supervisor(sid.clone(), handle);
        let refreshed = agent.refresh_sessions_from_supervisor(&sid, original);
        match refreshed.as_ref().and_then(|v| v.first()) {
            Some(ComputerSession::ExistingWorkspace { server_id, .. }) => {
                assert_eq!(
                    server_id, &live_id,
                    "refresh must use live supervisor server_id"
                );
            }
            other => panic!("expected ExistingWorkspace, got {other:?}"),
        }
        agent.shutdown_gateway_bridge(&sid);
    });
}
/// start_own followed by register stamps server_id into meta and stores the handle.
#[cfg(all(feature = "local-workspace", unix))]
#[test]
fn start_own_registers_and_stamps_server_id() {
    use crate::gateway_bridge::local_workspace_supervisor::{
        stamp_server_id_into_meta, test_start_ready_own,
    };
    run_local_for_bridge_test(|| async {
        let agent = build_minimal_agent_for_tests();
        let sid = gateway_bridge_test_session_id();
        let (_dir, handle) = test_start_ready_own().await;
        let server_id = handle.server_id.clone();
        let mut meta = acp::Meta::new();
        meta.insert(
            "x.ai/local_workspace".into(),
            serde_json::json!({"mode": "own", "cwd": "/tmp/repo"}),
        );
        stamp_server_id_into_meta(&mut meta, &server_id);
        assert_eq!(
            meta.get("x.ai/local_workspace")
                .and_then(|v| v.get("server_id"))
                .and_then(|v| v.as_str()),
            Some(server_id.as_str())
        );
        agent.register_local_workspace_supervisor(sid.clone(), handle);
        assert!(
            agent
                .local_workspace_supervisors
                .borrow()
                .contains_key(&sid),
            "handle must be registered by SessionId"
        );
        assert!(
            agent
                .local_workspace_generations
                .borrow()
                .get(&sid)
                .is_some_and(|g| *g >= 1),
            "arm must bump generation"
        );
        agent.shutdown_gateway_bridge(&sid);
    });
}
/// Armed reap guard removes a registered supervisor on drop (session/new failure).
#[cfg(all(feature = "local-workspace", unix))]
#[test]
fn reap_guard_drop_removes_registered_supervisor() {
    use crate::gateway_bridge::local_workspace_supervisor::test_start_ready_own;
    run_local_for_bridge_test(|| async {
        let agent = build_minimal_agent_for_tests();
        let sid = gateway_bridge_test_session_id();
        let (_dir, handle) = test_start_ready_own().await;
        agent.register_local_workspace_supervisor(sid.clone(), handle);
        assert!(
            agent
                .local_workspace_supervisors
                .borrow()
                .contains_key(&sid)
        );
        {
            let _guard = agent.new_local_workspace_reap_guard(sid.clone(), true);
        }
        assert!(
            agent
                .local_workspace_supervisors
                .borrow()
                .get(&sid)
                .is_none(),
            "armed guard drop must reap supervisor"
        );
        assert!(
            agent
                .local_workspace_generations
                .borrow()
                .get(&sid)
                .is_none(),
            "armed guard drop must invalidate generation"
        );
    });
}
/// Shutdown generation invalidates a pending restart re-insert.
#[cfg(all(feature = "local-workspace", unix))]
#[test]
fn shutdown_generation_invalidates_stale_restart() {
    use crate::gateway_bridge::local_workspace_supervisor::test_start_ready_own;
    run_local_for_bridge_test(|| async {
        let agent = build_minimal_agent_for_tests();
        let sid = gateway_bridge_test_session_id();
        let (_dir, handle) = test_start_ready_own().await;
        agent.register_local_workspace_supervisor(sid.clone(), handle);
        let generation = *agent
            .local_workspace_generations
            .borrow()
            .get(&sid)
            .expect("generation after register");
        agent.shutdown_gateway_bridge(&sid);
        assert!(
            agent.local_workspace_generations.borrow().get(&sid) != Some(&generation),
            "shutdown must invalidate generation so stale restart cannot re-insert"
        );
        assert!(
            agent
                .local_workspace_supervisors
                .borrow()
                .get(&sid)
                .is_none()
        );
    });
}
/// `spawn_gateway_bridge` uses `tokio::task::spawn_local`. The body is boxed: on the test thread's stack the
/// session load futures overflow it in debug builds.
fn run_local_for_bridge_test<F, Fut, T>(body: F) -> T
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = T>,
{
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime must build");
    let local = tokio::task::LocalSet::new();
    local.block_on(&rt, Box::pin(body()))
}
#[test]
fn chat_session_spawn_options_matches_thin_profile() {
    let sid = acp::SessionId::new(std::sync::Arc::from("00000000-0000-0000-0000-000000000099"));
    let cwd = xai_grok_paths::AbsPathBuf::new(std::env::temp_dir()).expect("temp cwd");
    let opts = chat_session_spawn_options(
        SessionInfo {
            id: sid,
            cwd: cwd.as_str().to_owned(),
        },
        cwd,
        None,
        None,
        acp::ModelId::new(std::sync::Arc::from("test-model")),
        false,
    );
    assert!(opts.mcp_servers.is_empty());
    assert!(opts.initial_client_mcp_servers.is_empty());
    assert!(!opts.client_terminal);
    assert!(!opts.client_fs_read);
    assert!(!opts.client_fs_write);
    assert!(opts.chat_history.is_empty());
    assert!(!opts.session_auto_mode);
    assert!(
        opts.persistence.is_noop(),
        "K10 thin profile must use PersistenceHandle::noop()"
    );
    assert!(opts.is_chat_kind);
}
/// Drives the real `session/new` path so a later `load_session_inner` is a genuine attach.
async fn new_root_session(agent: &MvpAgent, cwd: &std::path::Path) -> acp::SessionId {
    agent.set_auth_method(acp::AuthMethodId::new("cached_token"));
    let init = acp::InitializeRequest::new(acp::ProtocolVersion::V1).client_capabilities(
        acp::ClientCapabilities::new()
            .fs(acp::FileSystemCapabilities::new())
            .terminal(false),
    );
    agent.initialize_request.set(init).unwrap();
    let sid = uuid::Uuid::now_v7().to_string();
    let meta = serde_json::json!({ "sessionId": sid, "modelId": "test-model" })
        .as_object()
        .cloned();
    agent
        .new_session_inner(acp::NewSessionRequest::new(cwd.to_path_buf()).meta(meta))
        .await
        .expect("session/new succeeds")
        .session_id
}
/// Bindings the real spawn path took through the agent's (lazily built) local workspace ops.
fn workspace_session_count(agent: &MvpAgent) -> usize {
    agent
        .workspace_ops
        .borrow()
        .as_ref()
        .and_then(xai_grok_workspace::WorkspaceOps::workspace_handle)
        .map_or(
            0,
            xai_grok_workspace::handle::WorkspaceHandle::session_count,
        )
}
/// The toolset the real spawn path bound for `sid`; its pointer identifies that binding.
fn workspace_toolset(
    agent: &MvpAgent,
    sid: &acp::SessionId,
) -> std::sync::Arc<xai_grok_tools::registry::types::FinalizedToolset> {
    agent
        .workspace_ops
        .borrow()
        .as_ref()
        .and_then(xai_grok_workspace::WorkspaceOps::workspace_handle)
        .and_then(|handle| handle.session(sid.0.as_ref()))
        .expect("the installed actor bound its workspace session")
        .toolset()
}
/// The mailbox is FIFO, so once the ack returns every earlier stamp has been served and counted.
async fn drain_persistence(agent: &MvpAgent, sid: &acp::SessionId) {
    let handle = agent.resident_handle(sid).expect("resident actor to drain");
    let (respond_to, ack) = tokio::sync::oneshot::channel();
    handle
        .persistence_tx
        .send(crate::session::persistence::PersistenceMsg::FlushAndAck { respond_to })
        .expect("persistence actor is alive");
    ack.await
        .expect("persistence acks the flush")
        .expect("flush succeeds");
}
#[test]
#[serial_test::parallel]
fn new_session_registers_root_identity() {
    run_local_for_bridge_test(|| async {
        let agent = build_minimal_agent_for_tests();
        let cwd = tempfile::tempdir().unwrap();
        let sid = new_root_session(&agent, cwd.path()).await;
        let root = agent
            .session_registry
            .root_for_session(&sid)
            .expect("session/new registers root identity");
        assert_root_views(&agent, &sid, Some(&root));
        agent.remove_session(&sid);
        assert_root_views(&agent, &sid, None);
        crate::session::persistence::STAMPS_SERVED.set(0);
        let request = || acp::LoadSessionRequest::new(sid.clone(), cwd.path().to_path_buf());
        let (first, reached, release) = with_pause_at(
            AttachPause::AfterInstall,
            agent.load_session_inner(request()),
        );
        let overlap_generation = std::cell::Cell::new(None);
        let overlap_attempt = std::cell::RefCell::new(None);
        let second = async {
            reached.await.expect("cold attach installed its actor");
            agent.remove_session(&sid);
            agent
                .load_session_inner(request())
                .await
                .expect("overlapping cold attach settles");
            let overlap_root = agent
                .session_registry
                .root_for_session(&sid)
                .expect("winning warm attach publishes installed identity");
            assert_eq!(root.agent_id, overlap_root.agent_id);
            assert_ne!(root.generation, overlap_root.generation);
            overlap_generation.set(Some(overlap_root.generation));
            overlap_attempt.replace(Some(overlap_root.attempt_id.clone()));
            assert_root_views(&agent, &sid, Some(&overlap_root));
            let _ = release.send(());
        };
        let (first_result, ()) = tokio::join!(first, second);
        let error = first_result.expect_err("superseded cold attach fails");
        assert!(error.data.is_some());
        assert_eq!(
            1,
            workspace_session_count(&agent),
            "the superseded loader must leave its replacement's workspace binding alone"
        );
        drain_persistence(&agent, &sid).await;
        assert_eq!(
            1,
            crate::session::persistence::STAMPS_SERVED.get(),
            "winner stamps once, superseded loader stamps zero"
        );
        let summary_path = crate::util::grok_home::sessions_cwd_dir(&cwd.path().to_string_lossy())
            .join(sid.0.as_ref())
            .join("summary.json");
        let summary: crate::session::persistence::Summary =
            serde_json::from_slice(&std::fs::read(summary_path).expect("winning summary persists"))
                .expect("winning summary parses");
        assert_eq!(
            overlap_attempt.borrow().as_ref().map(ToString::to_string),
            summary.attempt_id,
        );
        let warm = agent
            .load_session_inner(request())
            .await
            .expect("warm attach succeeds");
        drop(warm);
        let warm_root = agent
            .session_registry
            .root_for_session(&sid)
            .expect("warm attach republishes resident identity");
        assert_eq!(root.agent_id, warm_root.agent_id);
        assert_eq!(overlap_generation.get(), Some(warm_root.generation));
        assert_ne!(root.attempt_id, warm_root.attempt_id);
        assert_root_views(&agent, &sid, Some(&warm_root));
        drain_persistence(&agent, &sid).await;
        assert_eq!(1, crate::session::persistence::STAMPS_SERVED.get());
        agent.remove_session(&sid);
    });
}
#[test]
#[serial_test::parallel]
fn new_session_records_setup_phases_for_bisection() {
    xai_grok_telemetry::unified_log::redirect_to_temp_for_tests();
    run_local_for_bridge_test(|| async {
        let agent = build_minimal_agent_for_tests();
        let cwd = tempfile::tempdir().unwrap();
        let mark = xai_grok_telemetry::unified_log::snapshot_log()
            .unwrap_or_default()
            .len();
        let sid = new_root_session(&agent, cwd.path()).await;
        agent.remove_session(&sid);
        let log = xai_grok_telemetry::unified_log::snapshot_log().unwrap_or_default();
        let appended = String::from_utf8_lossy(log.get(mark.min(log.len())..).unwrap_or(&[]));
        for phase in [
            "resolve_workspace",
            "plugin_registry",
            "mcp_merge",
            "persistence_init",
            "spawn_session_actor",
            "git_discovery",
        ] {
            let needle = format!("\"phase\":\"{phase}\"");
            assert!(
                appended.contains(needle.as_str()),
                "session/new must record {phase} in unified.jsonl; got:\n{appended}"
            );
        }
        assert!(appended.contains("\"msg\":\"session created\""));
    });
}
#[test]
#[serial_test::parallel]
fn cold_load_stamps_identity_exactly_once() {
    run_local_for_bridge_test(|| async {
        let agent = build_minimal_agent_for_tests();
        let cwd = tempfile::tempdir().unwrap();
        let sid = new_root_session(&agent, cwd.path()).await;
        agent.remove_session(&sid);
        crate::session::persistence::STAMPS_SERVED.set(0);
        agent
            .load_session_inner(acp::LoadSessionRequest::new(
                sid.clone(),
                cwd.path().to_path_buf(),
            ))
            .await
            .expect("cold attach succeeds");
        drain_persistence(&agent, &sid).await;
        assert_eq!(1, crate::session::persistence::STAMPS_SERVED.get());
        agent.remove_session(&sid);
    });
}
/// A rollback waits out the withdrawn actor's thread only for `DRAIN_OLD_THREAD_WAIT`; the thread holds the
/// actor's toolset until its teardown ends, and that teardown (an FSEvents stream stop on macOS) can take longer under load.
async fn assert_toolset_released(
    toolset: &std::sync::Weak<xai_grok_tools::registry::types::FinalizedToolset>,
    message: &str,
) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while toolset.strong_count() > 0 {
        assert!(std::time::Instant::now() < deadline, "{message}");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}
#[test]
#[serial_test::parallel]
fn failed_identity_stamp_fails_the_cold_load_closed() {
    run_local_for_bridge_test(|| async {
        let agent = build_minimal_agent_for_tests();
        let cwd = tempfile::tempdir().unwrap();
        let sid = new_root_session(&agent, cwd.path()).await;
        agent.remove_session(&sid);
        assert_eq!(0, workspace_session_count(&agent));
        crate::session::persistence::STAMPS_SERVED.set(0);
        crate::session::persistence::FAIL_NEXT_STAMP.set(true);
        let request = || acp::LoadSessionRequest::new(sid.clone(), cwd.path().to_path_buf());
        let (load, reached, release) = with_pause_at(
            AttachPause::AfterInstall,
            agent.load_session_inner(request()),
        );
        let toolset = async {
            reached.await.expect("cold attach installed its actor");
            let toolset = std::sync::Arc::downgrade(&workspace_toolset(&agent, &sid));
            let _ = release.send(());
            toolset
        };
        let (result, toolset) = tokio::join!(load, toolset);
        let error = result.expect_err("a stamp that did not land fails the attach");
        assert_eq!(
            Some(serde_json::json!("session load was superseded")),
            error.data
        );
        assert!(!crate::session::persistence::FAIL_NEXT_STAMP.get());
        assert_eq!(1, crate::session::persistence::STAMPS_SERVED.get());
        assert!(
            !agent.is_resident(&sid),
            "failed attach must not leak a resident actor"
        );
        assert_eq!(0, agent.resident_count());
        assert_root_views(&agent, &sid, None);
        assert_eq!(
            0,
            workspace_session_count(&agent),
            "the failed install must release its workspace binding"
        );
        assert_toolset_released(
            &toolset,
            "nothing may keep the failed install's toolset alive",
        )
        .await;
    });
}
/// The binding follows the registry's decision: an install the registry refuses never touches the
/// workspace map, whether the id was closed or superseded while its actor was spawning.
#[test]
#[serial_test::parallel]
fn stale_install_takes_no_workspace_binding() {
    run_local_for_bridge_test(|| async {
        let agent = build_minimal_agent_for_tests();
        let cwd = tempfile::tempdir().unwrap();
        let sid = new_root_session(&agent, cwd.path()).await;
        agent.remove_session(&sid);
        crate::session::persistence::STAMPS_SERVED.set(0);
        let request = || acp::LoadSessionRequest::new(sid.clone(), cwd.path().to_path_buf());
        let (stale, reached, release) =
            with_pause_at(AttachPause::AfterSpawn, agent.load_session_inner(request()));
        tokio::pin!(stale);
        tokio::select! {
            reached = reached => reached.expect("the install received its actor's init result"),
            settled = &mut stale => panic!("the install settled without pausing: {settled:?}"),
        }
        assert_eq!(
            0,
            workspace_session_count(&agent),
            "nothing binds before install"
        );
        agent.remove_session(&sid);
        let _ = release.send(());
        let error = stale.await.expect_err("a refused install fails closed");
        assert_eq!(
            Some(serde_json::json!("session load was superseded")),
            error.data
        );
        assert_eq!(0, crate::session::persistence::STAMPS_SERVED.get());
        assert!(!agent.is_resident(&sid));
        assert_eq!(
            0,
            workspace_session_count(&agent),
            "a refused install takes no binding"
        );
        let (stale, reached, release) =
            with_pause_at(AttachPause::AfterSpawn, agent.load_session_inner(request()));
        tokio::pin!(stale);
        tokio::select! {
            reached = reached => reached.expect("the install received its actor's init result"),
            settled = &mut stale => panic!("the install settled without pausing: {settled:?}"),
        }
        let supersede = agent.begin_session_load(&sid);
        let _ = release.send(());
        let error = stale.await.expect_err("a refused install fails closed");
        assert_eq!(
            Some(serde_json::json!("session load was superseded")),
            error.data
        );
        assert_eq!(0, workspace_session_count(&agent));
        drop(supersede);
        agent
            .load_session_inner(request())
            .await
            .expect("the successor's cold attach succeeds");
        assert_eq!(1, crate::session::persistence::STAMPS_SERVED.get());
        assert_eq!(1, workspace_session_count(&agent));
        assert!(agent.is_resident(&sid));
        agent.remove_session(&sid);
    });
}
/// The last-writer-wins ordering: the winner is resident and bound before the slower install's
/// result is acted on. A bind from the loser's spawn would replace the winner's live binding and
/// its rollback would then unmap it; the loser must never reach the workspace map at all.
#[test]
#[serial_test::parallel]
fn stale_install_never_binds_over_the_winners_workspace_session() {
    run_local_for_bridge_test(|| async {
        let agent = build_minimal_agent_for_tests();
        let cwd = tempfile::tempdir().unwrap();
        let sid = new_root_session(&agent, cwd.path()).await;
        agent.remove_session(&sid);
        crate::session::persistence::STAMPS_SERVED.set(0);
        let request = || acp::LoadSessionRequest::new(sid.clone(), cwd.path().to_path_buf());
        let (loser, reached, release) =
            with_pause_at(AttachPause::AfterSpawn, agent.load_session_inner(request()));
        tokio::pin!(loser);
        tokio::select! {
            reached = reached => reached.expect("the install received its actor's init result"),
            settled = &mut loser => panic!("the install settled without pausing: {settled:?}"),
        }
        assert_eq!(
            0,
            workspace_session_count(&agent),
            "the loser's spawn binds nothing"
        );
        agent
            .load_session_inner(request())
            .await
            .expect("the winning cold attach succeeds");
        assert!(agent.is_resident(&sid));
        let winner_toolset = workspace_toolset(&agent, &sid);
        assert_eq!(1, workspace_session_count(&agent));
        let _ = release.send(());
        let error = loser.await.expect_err("a refused install fails closed");
        assert_eq!(
            Some(serde_json::json!("session load was superseded")),
            error.data
        );
        assert_eq!(1, crate::session::persistence::STAMPS_SERVED.get());
        assert_eq!(
            1,
            workspace_session_count(&agent),
            "the loser's rollback must leave the winner's binding in place"
        );
        assert!(
            std::sync::Arc::ptr_eq(&winner_toolset, &workspace_toolset(&agent, &sid)),
            "the winner's toolset is still the bound one; the loser's never was"
        );
        assert!(agent.is_resident(&sid));
        agent.remove_session(&sid);
    });
}
#[test]
#[serial_test::parallel]
fn stamp_rollback_leaves_an_overlapping_attach_binding_intact() {
    run_local_for_bridge_test(|| async {
        let agent = build_minimal_agent_for_tests();
        let cwd = tempfile::tempdir().unwrap();
        let sid = new_root_session(&agent, cwd.path()).await;
        agent.remove_session(&sid);
        crate::session::persistence::STAMPS_SERVED.set(0);
        crate::session::persistence::FAIL_NEXT_STAMP.set(true);
        let request = || acp::LoadSessionRequest::new(sid.clone(), cwd.path().to_path_buf());
        let (failing, reached, release) = with_pause_at(
            AttachPause::BeforeRelease,
            agent.load_session_inner(request()),
        );
        let successor = async {
            reached.await.expect("rollback drained its actor");
            agent
                .load_session_inner(request())
                .await
                .expect("overlapping cold attach succeeds");
            let toolset = workspace_toolset(&agent, &sid);
            let _ = release.send(());
            toolset
        };
        let (failing_result, successor_toolset) = tokio::join!(failing, successor);
        assert_eq!(
            Some(serde_json::json!("session load was superseded")),
            failing_result.expect_err("failed stamp fails closed").data
        );
        assert_eq!(2, crate::session::persistence::STAMPS_SERVED.get());
        assert_eq!(1, workspace_session_count(&agent));
        assert!(
            std::sync::Arc::ptr_eq(&successor_toolset, &workspace_toolset(&agent, &sid)),
            "the rollback must not unbind its successor's workspace"
        );
        assert!(agent.session_registry.root_for_session(&sid).is_some());
        agent.remove_session(&sid);
    });
}
/// The inverse ordering for the stamp rollback: the id is re-bound over the install's toolset while
/// its stamp is outstanding, so a capture of "whatever is bound now" would name the newer binding.
/// No second `session/load` can bind here (one that starts before the install refuses it, one that
/// starts after adopts it), so the re-bind goes through the workspace directly.
#[test]
#[serial_test::parallel]
fn stamp_rollback_leaves_a_binding_taken_during_the_stamp_intact() {
    run_local_for_bridge_test(|| async {
        let agent = build_minimal_agent_for_tests();
        let cwd = tempfile::tempdir().unwrap();
        let sid = new_root_session(&agent, cwd.path()).await;
        agent.remove_session(&sid);
        crate::session::persistence::STAMPS_SERVED.set(0);
        crate::session::persistence::FAIL_NEXT_STAMP.set(true);
        let request = || acp::LoadSessionRequest::new(sid.clone(), cwd.path().to_path_buf());
        let (failing, reached, release) = with_pause_at(
            AttachPause::AfterInstall,
            agent.load_session_inner(request()),
        );
        let rebind = async {
            reached.await.expect("cold attach installed its actor");
            let installed_toolset = std::sync::Arc::downgrade(&workspace_toolset(&agent, &sid));
            let newer_toolset = std::sync::Arc::new(
                xai_grok_tools::registry::types::FinalizedToolset::empty_for_test(),
            );
            let rebound = agent
                .workspace_ops
                .borrow()
                .as_ref()
                .expect("the spawn built the local workspace ops")
                .bind_local_session(
                    sid.0.as_ref(),
                    cwd.path().to_path_buf(),
                    xai_hunk_tracker::HunkTrackerHandle::noop(),
                    std::sync::Arc::clone(&newer_toolset),
                    None,
                )
                .expect("re-binding the installed id succeeds");
            assert!(rebound, "the re-bind replaces the installed toolset");
            let _ = release.send(());
            (installed_toolset, newer_toolset)
        };
        let (failing_result, (installed_toolset, newer_toolset)) = tokio::join!(failing, rebind);
        assert_eq!(
            Some(serde_json::json!("session load was superseded")),
            failing_result.expect_err("failed stamp fails closed").data
        );
        assert_eq!(1, crate::session::persistence::STAMPS_SERVED.get());
        assert!(!agent.is_resident(&sid));
        assert_eq!(
            1,
            workspace_session_count(&agent),
            "the rollback must not unbind a binding taken during its stamp"
        );
        assert!(
            std::sync::Arc::ptr_eq(&newer_toolset, &workspace_toolset(&agent, &sid)),
            "the newer binding stays in place"
        );
        assert_toolset_released(
            &installed_toolset,
            "nothing may keep the withdrawn install's toolset alive",
        )
        .await;
    });
}
/// Nothing of a withdrawn install may survive: no resident, no directory row, no workspace binding.
fn assert_withdrawn(agent: &MvpAgent, sid: &acp::SessionId) {
    assert!(
        !agent.is_resident(sid),
        "no unstamped actor may stay resident"
    );
    assert_eq!(0, agent.resident_count());
    assert_root_views(agent, sid, None);
    assert_eq!(0, workspace_session_count(agent));
}
/// Drives an adopting attach that must park on the installed actor's stamp, then fails that stamp.
/// `before_adopt` runs with the installer parked after its install, before the adopting load starts.
async fn adopting_attach_fails_with_the_stamp(
    before_adopt: impl AsyncFn(&MvpAgent, &acp::SessionId),
) {
    let agent = build_minimal_agent_for_tests();
    let cwd = tempfile::tempdir().unwrap();
    let sid = new_root_session(&agent, cwd.path()).await;
    agent.remove_session(&sid);
    crate::session::persistence::STAMPS_SERVED.set(0);
    let request = || acp::LoadSessionRequest::new(sid.clone(), cwd.path().to_path_buf());
    let (cold, reached, release) = with_pause_at(
        AttachPause::AfterInstall,
        agent.load_session_inner(request()),
    );
    let adopt = async {
        reached.await.expect("cold attach installed its actor");
        before_adopt(&agent, &sid).await;
        let adopt = agent.load_session_inner(request());
        tokio::pin!(adopt);
        let parked = async {
            while agent.session_registry.identity_stamp_waiters(&sid) == 0 {
                tokio::task::yield_now().await;
            }
        };
        tokio::select! {
            () = parked => {}
            settled = &mut adopt => panic!("warm attach settled ahead of the stamp: {settled:?}"),
        }
        crate::session::persistence::FAIL_NEXT_STAMP.set(true);
        let _ = release.send(());
        adopt
            .await
            .expect_err("the adopting attach fails with the stamp")
    };
    let (cold_result, adopt_error) = tokio::join!(cold, adopt);
    assert_eq!(
        Some(serde_json::json!("session load was superseded")),
        cold_result.expect_err("cold attach fails closed").data
    );
    assert_eq!(
        Some(serde_json::json!("session identity stamp failed")),
        adopt_error.data
    );
    assert_eq!(1, crate::session::persistence::STAMPS_SERVED.get());
    assert_withdrawn(&agent, &sid);
    agent
        .load_session_inner(request())
        .await
        .expect("a fresh cold load succeeds after the failure");
    drain_persistence(&agent, &sid).await;
    assert_eq!(2, crate::session::persistence::STAMPS_SERVED.get());
    assert!(agent.session_registry.root_for_session(&sid).is_some());
    agent.remove_session(&sid);
}
#[test]
#[serial_test::parallel]
fn adopting_attach_waits_for_the_installed_actors_stamp() {
    run_local_for_bridge_test(|| adopting_attach_fails_with_the_stamp(async |_, _| {}));
}
/// A load that supersedes the installer and fails validation before it could await the stamp.
/// Its guard settles the record as `Resident` while the installed actor's stamp is outstanding.
async fn supersede_with_invalid_load(agent: &MvpAgent, sid: &acp::SessionId) {
    let relative = std::path::PathBuf::from("relative/cwd");
    agent
        .load_session_inner(acp::LoadSessionRequest::new(sid.clone(), relative))
        .await
        .expect_err("a relative cwd fails validation");
    assert!(!agent.session_registry.is_attaching(sid));
    assert!(
        agent.is_resident(sid),
        "the early-invalid load settles the installed actor as resident"
    );
    assert_root_views(agent, sid, None);
}
/// Installs the actor for `sid`, lets an early-invalid load settle it as `Resident` ahead of its
/// stamp, then releases the installer with its stamp set to land or fail; returns the installer's result.
async fn install_then_settle_ahead_of_the_stamp(
    agent: &MvpAgent,
    sid: &acp::SessionId,
    cwd: &std::path::Path,
    fail_stamp: bool,
) -> Result<acp::LoadSessionResponse, acp::Error> {
    let request = acp::LoadSessionRequest::new(sid.clone(), cwd.to_path_buf());
    let (cold, reached, release) =
        with_pause_at(AttachPause::AfterInstall, agent.load_session_inner(request));
    let supersede = async {
        reached.await.expect("cold attach installed its actor");
        supersede_with_invalid_load(agent, sid).await;
        crate::session::persistence::FAIL_NEXT_STAMP.set(fail_stamp);
        let _ = release.send(());
    };
    let (cold_result, ()) = tokio::join!(cold, supersede);
    cold_result
}
/// `Failed` against a record a superseding guard already settled: no guard is left, so the record
/// withdraws itself the way a cold attach that produced nothing does, entry and all.
#[test]
#[serial_test::parallel]
fn stamp_failure_on_a_settled_resident_releases_the_entry() {
    run_local_for_bridge_test(|| async {
        let agent = build_minimal_agent_for_tests();
        let cwd = tempfile::tempdir().unwrap();
        let sid = new_root_session(&agent, cwd.path()).await;
        agent.remove_session(&sid);
        crate::session::persistence::STAMPS_SERVED.set(0);
        let error = install_then_settle_ahead_of_the_stamp(&agent, &sid, cwd.path(), true)
            .await
            .expect_err("a failed stamp fails the installer closed");
        assert_eq!(
            Some(serde_json::json!("session load was superseded")),
            error.data
        );
        assert_eq!(1, crate::session::persistence::STAMPS_SERVED.get());
        assert_withdrawn(&agent, &sid);
        assert_eq!(None, agent.session_registry.live(&sid));
        let counts = agent.session_registry.counts();
        assert_eq!(0, counts.retained_resources + counts.resident_resources);
        assert_eq!(
            counts.session_threads, counts.entries,
            "the failed load's entry goes with it; only a tracked thread may keep one"
        );
        agent
            .load_session_inner(acp::LoadSessionRequest::new(
                sid.clone(),
                cwd.path().to_path_buf(),
            ))
            .await
            .expect("a fresh cold load succeeds after the failure");
        drain_persistence(&agent, &sid).await;
        assert_eq!(2, crate::session::persistence::STAMPS_SERVED.get());
        assert!(agent.session_registry.root_for_session(&sid).is_some());
        agent.remove_session(&sid);
    });
}
#[test]
#[serial_test::parallel]
fn stamp_landing_on_a_settled_resident_publishes_it_once() {
    run_local_for_bridge_test(|| async {
        let agent = build_minimal_agent_for_tests();
        let cwd = tempfile::tempdir().unwrap();
        let sid = new_root_session(&agent, cwd.path()).await;
        let root = agent
            .session_registry
            .root_for_session(&sid)
            .expect("session/new registers root identity");
        agent.remove_session(&sid);
        crate::session::persistence::STAMPS_SERVED.set(0);
        install_then_settle_ahead_of_the_stamp(&agent, &sid, cwd.path(), false)
            .await
            .expect("the installer completes once its stamp lands");
        drain_persistence(&agent, &sid).await;
        assert_eq!(1, crate::session::persistence::STAMPS_SERVED.get());
        let published = agent
            .session_registry
            .root_for_session(&sid)
            .expect("the landed stamp publishes the settled resident");
        assert_eq!(root.agent_id, published.agent_id);
        assert_ne!(root.attempt_id, published.attempt_id);
        assert_eq!(1, agent.session_registry.snapshot_live_roots().len());
        assert_root_views(&agent, &sid, Some(&published));
        agent
            .load_session_inner(acp::LoadSessionRequest::new(
                sid.clone(),
                cwd.path().to_path_buf(),
            ))
            .await
            .expect("a warm attach adopts the stamped resident");
        drain_persistence(&agent, &sid).await;
        assert_eq!(
            1,
            crate::session::persistence::STAMPS_SERVED.get(),
            "adopting a stamped resident does not re-stamp"
        );
        assert_root_views(&agent, &sid, Some(&published));
        assert_eq!(1, workspace_session_count(&agent));
        agent.remove_session(&sid);
    });
}
/// A load cancelled with its actor installed and its stamp unresolved must withdraw that actor
/// itself: a `Pending` slot nobody resolves would make every later adopter wait it out.
#[test]
#[serial_test::parallel]
fn a_cancelled_installer_withdraws_its_unstamped_actor() {
    run_local_for_bridge_test(|| async {
        let agent = build_minimal_agent_for_tests();
        let cwd = tempfile::tempdir().unwrap();
        let sid = new_root_session(&agent, cwd.path()).await;
        agent.remove_session(&sid);
        crate::session::persistence::STAMPS_SERVED.set(0);
        let request = || acp::LoadSessionRequest::new(sid.clone(), cwd.path().to_path_buf());
        let (cold, reached, _release) = with_pause_at(
            AttachPause::AfterInstall,
            agent.load_session_inner(request()),
        );
        let mut cold = Box::pin(cold);
        tokio::select! {
            reached = reached => reached.expect("cold attach installed its actor"),
            settled = &mut cold => panic!("cold attach settled ahead of its pause: {settled:?}"),
        }
        drop(cold);
        assert_withdrawn(&agent, &sid);
        assert_eq!(None, agent.session_registry.live(&sid));
        tokio::time::timeout(
            std::time::Duration::from_secs(15),
            agent.load_session_inner(request()),
        )
        .await
        .expect("the next load must not wait out a stamp nobody will resolve")
        .expect("the next load cold-spawns anew");
        drain_persistence(&agent, &sid).await;
        assert_eq!(
            1,
            crate::session::persistence::STAMPS_SERVED.get(),
            "the cancelled installer never stamped; the fresh load stamps once"
        );
        assert_eq!(1, agent.session_registry.snapshot_live_roots().len());
        assert!(agent.session_registry.root_for_session(&sid).is_some());
        agent.remove_session(&sid);
    });
}
/// A cancelled installer re-parks its still-running actor thread on the entry; settlement then
/// restores the displaced presence, which carries a running thread of its own. Neither thread may
/// be dropped: a dropped `JoinHandle` detaches the thread from the sweep.
#[test]
fn a_cancelled_installers_thread_stays_tracked_beside_the_displaced_one() {
    run_local_for_bridge_test(|| async {
        let agent = build_minimal_agent_for_tests();
        let sid = acp::SessionId::new("sess-cancelled-installer-threads");
        let blocked_thread = |release_rx: std::sync::mpsc::Receiver<()>| {
            crate::session::SessionThread::from_handle(std::thread::spawn(move || {
                let _ = release_rx.recv();
            }))
        };
        let (release_displaced, displaced_rx) = std::sync::mpsc::channel::<()>();
        agent
            .session_registry
            .set_thread(&sid, blocked_thread(displaced_rx));
        let (_attach_tx, waiter) = agent.session_registry.begin_attach(&sid);
        let (handle, _cmd_tx, _cmd_rx) = make_live_session_handle(&sid, None);
        let (release_installed, installed_rx) = std::sync::mpsc::channel::<()>();
        let Ok((_, install_id)) = agent.session_registry.put_resident_for_attach(
            &sid,
            handle,
            blocked_thread(installed_rx),
            None,
            &waiter,
        ) else {
            panic!("the install is accepted");
        };
        let StampResolution::Withdrawn(withdrawn) =
            agent
                .session_registry
                .resolve_identity_stamp(&sid, install_id, IdentityStamp::Failed)
        else {
            panic!("the unstamped install is withdrawn");
        };
        agent.roll_back_install_sync(&sid, *withdrawn);
        agent.session_registry.settle_attach(&sid, &waiter);
        assert!(!agent.is_resident(&sid));
        assert_eq!(
            2,
            agent.session_registry.counts().session_threads,
            "the withdrawn thread must stay tracked beside the restored presence's own"
        );
        drop(release_displaced);
        drop(release_installed);
        for _ in 0..100 {
            agent.sweep_dead_sessions();
            if agent.session_registry.counts().session_threads == 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(
            0,
            agent.session_registry.counts().session_threads,
            "the sweep must reap both threads once they exit"
        );
        assert_eq!(0, agent.session_registry.counts().entries);
    });
}
/// The cancelled installer's guard re-parks its withdrawn actor's thread on the live `Attaching`
/// slot. A load that began while the installer was still hosted then finds no handle, cold-spawns
/// on the real path, and its install takes that slot: the displaced thread must be retired for the
/// sweep, not dropped with its `JoinHandle`.
#[test]
#[serial_test::parallel]
fn a_cancelled_installer_retires_its_thread_when_a_reinstall_takes_the_slot() {
    run_local_for_bridge_test(|| async {
        let agent = build_minimal_agent_for_tests();
        let cwd = tempfile::tempdir().unwrap();
        let sid = new_root_session(&agent, cwd.path()).await;
        assert_eq!(
            crate::agent::mvp_agent::session_lifecycle::CloseOutcome::Closed,
            agent.close_active_session(&sid).await
        );
        // Close waits out the actor's thread only for `DRAIN_OLD_THREAD_WAIT`; under load its teardown outlasts that,
        // and the install below would retire it beside the two threads counted later.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        loop {
            agent.sweep_dead_sessions();
            if agent.session_registry.counts().session_threads == 0 {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the closed session's thread must exit"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        crate::session::persistence::STAMPS_SERVED.set(0);
        let (_installer_attach, installer_waiter) = agent.session_registry.begin_attach(&sid);
        let (handle, _cmd_tx, mut cmd_rx) = make_live_session_handle(&sid, None);
        tokio::task::spawn_local(async move {
            while let Some(cmd) = cmd_rx.recv().await {
                match cmd {
                    TestSessionCommand::FlushComplete { respond_to } => {
                        let _ = respond_to.send(Ok(()));
                    }
                    TestSessionCommand::IsBusy { respond_to } => {
                        let _ = respond_to.send(false);
                    }
                    _ => {}
                }
            }
        });
        let (release_installer, installer_rx) = std::sync::mpsc::channel::<()>();
        let installer_thread =
            crate::session::SessionThread::from_handle(std::thread::spawn(move || {
                let _ = installer_rx.recv();
            }));
        let Ok((_, install_id)) = agent.session_registry.put_resident_for_attach(
            &sid,
            handle,
            installer_thread,
            None,
            &installer_waiter,
        ) else {
            panic!("the install is accepted");
        };
        let reinstall = agent.load_session_inner(acp::LoadSessionRequest::new(
            sid.clone(),
            cwd.path().to_path_buf(),
        ));
        tokio::pin!(reinstall);
        assert!(
            futures::poll!(reinstall.as_mut()).is_pending(),
            "the load parks before deciding cold against warm"
        );
        assert!(agent.session_registry.is_attaching(&sid));
        let StampResolution::Withdrawn(withdrawn) =
            agent
                .session_registry
                .resolve_identity_stamp(&sid, install_id, IdentityStamp::Failed)
        else {
            panic!("the unstamped install is withdrawn");
        };
        agent.roll_back_install_sync(&sid, *withdrawn);
        assert!(!agent.is_resident(&sid));
        assert!(
            agent.session_registry.has_thread(&sid),
            "the withdrawn thread is re-parked on the live attach"
        );
        reinstall
            .await
            .expect("the load finds no handle, cold-spawns and installs");
        drain_persistence(&agent, &sid).await;
        assert!(agent.is_resident(&sid));
        assert_eq!(1, crate::session::persistence::STAMPS_SERVED.get());
        assert_eq!(
            2,
            agent.session_registry.counts().session_threads,
            "the reinstall's thread holds the slot and the withdrawn thread is retired, not dropped"
        );
        drop(release_installer);
        for _ in 0..100 {
            agent.sweep_dead_sessions();
            if agent.session_registry.counts().session_threads == 1 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(
            1,
            agent.session_registry.counts().session_threads,
            "the sweep reaps the retired thread once it exits; the resident's stays"
        );
        assert!(agent.is_resident(&sid));
        agent.remove_session(&sid);
    });
}
#[tokio::test(flavor = "current_thread")]
#[serial_test::parallel]
async fn spawn_seeds_root_conversation_group_in_turn_config() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let agent = build_minimal_agent_for_tests();
            agent.set_auth_method(acp::AuthMethodId::new("cached_token"));
            let temp_dir = tempfile::tempdir().expect("temp session cwd");
            let cwd = xai_grok_paths::AbsPathBuf::new(temp_dir.path().to_path_buf())
                .expect("absolute temp session cwd");
            let session_id = acp::SessionId::new("root-conversation-group-session");
            let session_info = SessionInfo {
                id: session_id.clone(),
                cwd: cwd.as_str().to_owned(),
            };
            let model_id = agent.models_manager.current_model_id();
            let mut options =
                chat_session_spawn_options(session_info, cwd, None, None, model_id, false);
            options.is_chat_kind = false;
            let init = acp::InitializeRequest::new(acp::ProtocolVersion::V1).client_capabilities(
                acp::ClientCapabilities::new()
                    .fs(acp::FileSystemCapabilities::new())
                    .terminal(false),
            );
            agent
                .spawn_and_register_session(&init, options, None)
                .await
                .expect("root session spawns");
            let handle = agent
                .resident_handle(&session_id)
                .expect("spawn registers root session");
            let sampling_config = handle
                .chat_state_handle
                .get_sampling_config()
                .await
                .expect("spawned root has sampling config");
            assert_eq!(
                sampling_config.conversation_group_id,
                Some(crate::sampling::derive_conversation_group_id(
                    session_id.0.as_ref(),
                )),
            );
            agent.remove_session(&session_id);
        })
        .await;
}
/// The active-session lease lives exactly as long as the actor: spawn takes it, close (Shutdown)
/// releases it once the actor drains, and a reload of the same id takes it again.
#[tokio::test(flavor = "current_thread")]
async fn active_session_lease_follows_actor_lifetime() {
    async fn wait_released(agent: &MvpAgent, sid: &acp::SessionId) -> bool {
        for _ in 0..500 {
            agent.sweep_dead_sessions();
            if !xai_grok_active_sessions::is_held(sid) {
                return true;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        false
    }
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let agent = build_minimal_agent_for_tests();
            agent.set_auth_method(acp::AuthMethodId::new("cached_token"));
            let temp_dir = tempfile::tempdir().expect("temp session cwd");
            let cwd = xai_grok_paths::AbsPathBuf::new(temp_dir.path().to_path_buf())
                .expect("absolute temp session cwd");
            let session_id = acp::SessionId::new(format!("active-lease-{}", uuid::Uuid::new_v4()));
            let init = acp::InitializeRequest::new(acp::ProtocolVersion::V1).client_capabilities(
                acp::ClientCapabilities::new()
                    .fs(acp::FileSystemCapabilities::new())
                    .terminal(false),
            );
            for round in ["spawn", "reload"] {
                let session_info = SessionInfo {
                    id: session_id.clone(),
                    cwd: cwd.as_str().to_owned(),
                };
                let model_id = agent.models_manager.current_model_id();
                let mut options = chat_session_spawn_options(
                    session_info,
                    cwd.clone(),
                    None,
                    None,
                    model_id,
                    false,
                );
                options.is_chat_kind = false;
                agent
                    .spawn_and_register_session(&init, options, None)
                    .await
                    .expect("session spawns");
                assert!(
                    xai_grok_active_sessions::is_held(&session_id),
                    "{round}: a resident actor holds its lease"
                );
                let root = xai_grok_active_sessions::global_root();
                assert_ne!(xai_grok_config::grok_home(), root, "tests never touch the real home");
                assert!(xai_grok_active_sessions::wait_synced(std::time::Duration::from_secs(5)));
                assert!(
                    xai_grok_active_sessions::list_in(&root)
                        .expect("registry readable")
                        .iter()
                        .any(|s| s.session_id == session_id
                            && s.holder == xai_grok_active_sessions::Holder::Agent),
                    "{round}: the agent entry lands in the redirected registry"
                );
                assert_eq!(
                    crate::agent::mvp_agent::session_lifecycle::CloseOutcome::Closed,
                    agent.close_active_session(&session_id).await
                );
                assert!(
                    wait_released(&agent, &session_id).await,
                    "{round}: the lease must drop once the closed actor exits"
                );
            }
        })
        .await;
}
/// `remove_session` releases the workspace binding and drains the per-session side maps.
/// Test agents default to `workspace_ops = None`, so no other test reaches the release.
#[tokio::test]
async fn remove_session_releases_workspace_binding_and_side_maps() {
    let agent = build_minimal_agent_for_tests();
    let sid = acp::SessionId::new("test-session-workspace-release");
    let ops = xai_grok_workspace::WorkspaceOps::for_test();
    let toolset =
        std::sync::Arc::new(xai_grok_tools::registry::types::FinalizedToolset::empty_for_test());
    let toolset_weak = std::sync::Arc::downgrade(&toolset);
    ops.bind_local_session(
        sid.0.as_ref(),
        std::env::temp_dir(),
        xai_hunk_tracker::HunkTrackerHandle::noop(),
        toolset,
        None,
    )
    .expect("bind_local_session must succeed");
    assert!(toolset_weak.upgrade().is_some());
    *agent.workspace_ops.borrow_mut() = Some(ops);
    agent
        .session_registry
        .set_unavailable_model(&sid, acp::ModelId::new(std::sync::Arc::from("gone-model")));
    agent.set_turn_number(&sid, 3);
    let (_permission_tx, permission_rx) =
        tokio::sync::mpsc::unbounded_channel::<xai_grok_workspace::permission::PermissionEvent>();
    agent
        .session_registry
        .set_permission_receiver(&sid, permission_rx);
    let _ = agent.session_registry.live_orphan_heal_lock(&sid);
    assert_eq!(agent.session_registry.counts().live_orphan_heal_locks, 1);
    let root = agent
        .session_registry
        .register_root(sid.clone(), test_root_identity(1, 2));
    assert_root_views(&agent, &sid, Some(&root));
    agent.retire_root_session(&sid);
    assert_root_views(&agent, &sid, None);
    agent.remove_session(&sid);
    assert_root_views(&agent, &sid, None);
    assert_eq!(
        agent.session_registry.counts().live_orphan_heal_locks,
        0,
        "remove_session must evict the live-orphan heal mutex"
    );
    assert!(
        toolset_weak.upgrade().is_none(),
        "the workspace binding must release the toolset"
    );
    assert!(agent.session_registry.unavailable_model(&sid).is_none());
    assert_eq!(agent.session_registry.counts().resident_resources, 0);
    assert_eq!(
        agent.session_registry.counts().retained_resources,
        0,
        "retained per-session resources must be reclaimed on removal"
    );
}
/// Without a bridge, `ext_method` falls through to the unchanged local dispatch (`rewind::handle`), which reports the missing session.
/// That proves the routing hook is skipped in local mode.
#[test]
fn ext_method_rewind_uses_local_dispatch_without_bridge() {
    use acp::Agent as _;
    let _env = crate::env::EnvVarGuard::remove(crate::env::GROK_DISABLE_CUSTOM_BRIDGE_ENV);
    run_local_for_bridge_test(|| async {
        let agent = build_minimal_agent_for_tests();
        let params = serde_json::json!({ "sessionId": "sess-local" });
        let err = agent
            .ext_method(acp::ExtRequest::new(
                "x.ai/rewind/points",
                std::sync::Arc::from(serde_json::value::to_raw_value(&params).unwrap()),
            ))
            .await
            .expect_err("local rewind with no session must error");
        assert_eq!(err.code, acp::Error::resource_not_found(None).code);
    });
}
#[test]
fn cancel_does_not_forward_to_bridge_in_local_mode() {
    use crate::session::SessionCommand;
    use acp::Agent as _;
    run_local_for_bridge_test(|| async {
        let agent = build_minimal_agent_for_tests();
        let sid = acp::SessionId::new("sess-cancel-local");
        let (handle, _tx, mut cmd_rx) = make_live_session_handle(&sid, None);
        agent.insert_resident(&sid, handle);
        agent
            .cancel(acp::CancelNotification::new(sid.clone()))
            .await
            .expect("cancel must succeed");
        let mut saw_local_cancel = false;
        while let Ok(cmd) = cmd_rx.try_recv() {
            if let SessionCommand::Cancel(..) = cmd {
                saw_local_cancel = true;
            }
        }
        assert!(
            saw_local_cancel,
            "local-mode cancel dispatches the local SessionCommand::Cancel with no bridge attached"
        );
    });
}
/// Regression (post-cancel slot hang, first bad release 0.2.101; see `dispatch_lock`).
/// SDK e2e shape: `test_cancel_ends_in_flight_turn_and_frees_slot` (grok-agent-sdk).
#[test]
fn cancel_never_overtakes_in_flight_prompt_intake() {
    use crate::session::SessionCommand;
    use acp::Agent as _;
    run_local_for_bridge_test(|| async {
        let agent = build_minimal_agent_for_tests();
        let sid = acp::SessionId::new("sess-cancel-intake-race");
        let (handle, _tx, mut cmd_rx) = make_live_session_handle(&sid, None);
        agent.insert_resident(&sid, handle);
        let order: std::rc::Rc<std::cell::RefCell<Vec<&'static str>>> =
            std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let (intake_parked_tx, intake_parked_rx) = tokio::sync::oneshot::channel::<()>();
        let driver_order = order.clone();
        tokio::task::spawn_local(async move {
            let mut intake_parked_tx = Some(intake_parked_tx);
            while let Some(cmd) = cmd_rx.recv().await {
                match cmd {
                    SessionCommand::GetCurrentPromptMode { .. } => {
                        if let Some(tx) = intake_parked_tx.take() {
                            let _ = tx.send(());
                            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                        }
                    }
                    SessionCommand::Prompt { .. } => driver_order.borrow_mut().push("prompt"),
                    SessionCommand::Cancel(..) => driver_order.borrow_mut().push("cancel"),
                    _ => {}
                }
            }
        });
        let prompt_fut = agent.prompt(acp::PromptRequest::new(
            sid.clone(),
            vec![acp::ContentBlock::from("hi")],
        ));
        let cancel_fut = async {
            intake_parked_rx
                .await
                .expect("prompt intake reaches the fake actor");
            let _ = agent
                .cancel(acp::CancelNotification::new(sid.clone()))
                .await;
        };
        let _ = futures::join!(prompt_fut, cancel_fut);
        assert_eq!(
            order.borrow().as_slice(),
            ["prompt", "cancel"],
            "cancel must land on the actor mailbox after the prompt it targets"
        );
    });
}
#[test]
fn prompt_routes_only_non_send_now_through_human_delivery_handle() {
    use acp::Agent as _;
    run_local_for_bridge_test(|| async {
        for (send_now, expected_handle_sends) in [(false, 1), (true, 0)] {
            let agent = build_minimal_agent_for_tests();
            let sid = acp::SessionId::new(format!("human-route-{send_now}"));
            let (handle, _tx, mut cmd_rx) = make_live_session_handle(&sid, None);
            agent.insert_resident(&sid, handle);
            tokio::task::spawn_local(async move {
                while let Some(command) = cmd_rx.recv().await {
                    match command {
                        SessionCommand::GetCurrentPromptMode { responds_to } => {
                            let _ = responds_to.send(Default::default());
                        }
                        SessionCommand::GetCurrentModel { responds_to } => {
                            let _ = responds_to.send(crate::session::CurrentModel {
                                id: "test-model".to_owned(),
                                reasoning_effort: None,
                            });
                        }
                        SessionCommand::Prompt {
                            prompt_blocks,
                            client_identifier,
                            screen_mode,
                            verbatim,
                            json_schema,
                            send_now: actual,
                            tool_overrides_update,
                            respond_to,
                            ..
                        } => {
                            assert_eq!(actual, send_now);
                            assert_eq!(prompt_blocks.len(), 2);
                            let Some(image) = prompt_blocks.get(1) else {
                                panic!("expected image content block: {prompt_blocks:?}");
                            };
                            assert!(matches!(image, acp::ContentBlock::Image(_)));
                            assert_eq!(client_identifier.as_deref(), Some("client"));
                            assert_eq!(screen_mode.as_deref(), Some("minimal"));
                            assert!(verbatim);
                            assert_eq!(json_schema, Some(serde_json::json!({"type": "object"})));
                            assert!(tool_overrides_update.is_some());
                            let _ = respond_to
                                .send(
                                    Ok(crate::session::commands::PromptTurnOk {
                                        stop_reason: acp::StopReason::Cancelled,
                                        total_tokens: 0,
                                        turn_snapshot: None,
                                        completion_kind: crate::session::commands::PromptCompletionKind::RemovedFromQueue,
                                        structured_output: None,
                                        usage: None,
                                        tool_overrides: None,
                                    }),
                                );
                        }
                        _ => {}
                    }
                }
            });
            let _ = crate::session::message_delivery::take_human_send_count();
            let request = acp::PromptRequest::new(
                sid,
                vec![
                    acp::ContentBlock::Text(acp::TextContent::new("hello")),
                    acp::ContentBlock::Image(acp::ImageContent::new("data", "image/png")),
                ],
            )
            .meta(
                serde_json::json!({
                    "sendNow": send_now,
                    "clientIdentifier": "client",
                    "screenMode": "minimal",
                    "verbatim": true,
                    "outputSchema": {"type": "object"},
                    "toolOverrides": {"webSearch": {}},
                })
                .as_object()
                .cloned(),
            );
            assert!(agent.prompt(request).await.is_ok());
            assert_eq!(
                crate::session::message_delivery::take_human_send_count(),
                expected_handle_sends
            );
        }
    });
}
use crate::session::SessionCommand as TestSessionCommand;
/// Build a session handle wired to a *live* command channel.
/// Returns the handle (move into `sessions`) plus a probe `cmd_tx`/`cmd_rx`.
/// A test can observe what the agent sends to the actor and prove the channel is live.
fn make_live_session_handle(
    sid: &acp::SessionId,
    running_prompt: Option<&str>,
) -> (
    crate::session::SessionHandle,
    tokio::sync::mpsc::UnboundedSender<TestSessionCommand>,
    tokio::sync::mpsc::UnboundedReceiver<TestSessionCommand>,
) {
    let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel();
    let mut handle = make_test_handle("test-model", false, Some("grok-tui"));
    handle.cmd_tx = cmd_tx.clone();
    handle.info = crate::session::info::Info {
        id: sid.clone(),
        cwd: "/tmp".to_string(),
    };
    if let Some(pid) = running_prompt {
        *handle.current_prompt_id.lock().unwrap() = Some(pid.to_string());
    }
    (handle, cmd_tx, cmd_rx)
}
/// Spawn a minimal fake session actor on the `LocalSet` that answers `SessionCommand::IsBusy` with `busy`.
/// Every other command is forwarded to the returned receiver so a test can assert on them (e.g. `Shutdown`).
fn spawn_fake_actor(
    mut cmd_rx: tokio::sync::mpsc::UnboundedReceiver<TestSessionCommand>,
    busy: bool,
) -> tokio::sync::mpsc::UnboundedReceiver<TestSessionCommand> {
    let (observed_tx, observed_rx) = tokio::sync::mpsc::unbounded_channel();
    tokio::task::spawn_local(async move {
        while let Some(cmd) = cmd_rx.recv().await {
            match cmd {
                TestSessionCommand::IsBusy { respond_to } => {
                    let _ = respond_to.send(busy);
                }
                TestSessionCommand::PersistResumeStatus { respond_to } => {
                    let _ = respond_to.send(());
                }
                other => {
                    let _ = observed_tx.send(other);
                }
            }
        }
    });
    observed_rx
}
/// Spawn a session actor that answers `IsBusy` from a live `active_work` counter —
/// the same check `SessionActor::is_busy` performs — so a real `WorkGuard` drives it.
fn spawn_active_work_actor(
    mut cmd_rx: tokio::sync::mpsc::UnboundedReceiver<TestSessionCommand>,
    active_work: std::sync::Arc<std::sync::atomic::AtomicUsize>,
) {
    tokio::task::spawn_local(async move {
        while let Some(cmd) = cmd_rx.recv().await {
            if let TestSessionCommand::IsBusy { respond_to } = cmd {
                let _ = respond_to.send(active_work.load(std::sync::atomic::Ordering::Acquire) > 0);
            }
        }
    });
}
/// Drive `x.ai/internal/evict_sessions` through the real `ext_notification` handler path (not the internal helper).
/// This matches how the leader server signals a client disconnect.
async fn drive_disconnect(agent: &MvpAgent, sid: &acp::SessionId) {
    drive_disconnect_many(agent, &[sid]).await;
}
/// Like `drive_disconnect`, but evicts several sessions in a single `x.ai/internal/evict_sessions` notification.
/// That is the realistic shape of a real client disconnect.
/// It is also the path that exercises `handle_evict_sessions`' concurrent `join_all` check pass followed by the sequential act pass.
async fn drive_disconnect_many(agent: &MvpAgent, sids: &[&acp::SessionId]) {
    use acp::Agent as _;
    let ids: Vec<&str> = sids.iter().map(|s| s.0.as_ref()).collect();
    let params = serde_json::json!({ "sessionIds": ids });
    let params_json = serde_json::value::to_raw_value(&params).unwrap();
    agent
        .ext_notification(acp::ExtNotification::new(
            "x.ai/internal/evict_sessions",
            params_json.into(),
        ))
        .await
        .expect("evict_sessions notification must be handled");
}
/// Drive `x.ai/session/close` through the real `ext_method` dispatch (`ext_method`, then `handlers::session::handle`, then `handle_session_close`).
/// This exercises the exact production path that finalizes the replica.
async fn drive_close(agent: &MvpAgent, session_id: &str) -> Result<acp::ExtResponse, acp::Error> {
    use acp::Agent as _;
    let params = serde_json::json!({ "sessionId": session_id });
    let params_json = serde_json::value::to_raw_value(&params).unwrap();
    agent
        .ext_method(acp::ExtRequest::new(
            "x.ai/session/close",
            std::sync::Arc::from(params_json),
        ))
        .await
}
/// Every method `parse_queue_edit_command` accepts must be forwarded from `ext_notification` to that session's mailbox.
/// Parser-only coverage misses a dispatch drop.
#[tokio::test(flavor = "current_thread")]
async fn ext_notification_forwards_each_queue_method_to_session_actor() {
    use acp::Agent as _;
    let agent = build_minimal_agent_for_tests();
    let sid = acp::SessionId::new("sess-queue-rt");
    let (handle, _tx, mut cmd_rx) = make_live_session_handle(&sid, None);
    agent.insert_resident(&sid, handle);
    let session_id = sid.0.as_ref();
    let cases: [(&str, serde_json::Value); 7] = [
        (
            "x.ai/queue/remove",
            serde_json::json!({
                "sessionId": session_id,
                "id": "p-remove",
                "expectedVersion": 3,
                "owner": "grok-tui",
            }),
        ),
        (
            "x.ai/queue/reorder",
            serde_json::json!({
                "sessionId": session_id,
                "orderedIds": ["a", "b"],
            }),
        ),
        (
            "x.ai/queue/clear",
            serde_json::json!({
                "sessionId": session_id,
                "clientIdentifier": "grok-desktop",
            }),
        ),
        (
            "x.ai/queue/edit",
            serde_json::json!({
                "sessionId": session_id,
                "id": "p-edit",
                "newText": "rewritten",
                "owner": "grok-vscode",
            }),
        ),
        (
            "x.ai/queue/interject",
            serde_json::json!({
                "sessionId": session_id,
                "id": "p-interject",
                "expectedVersion": 2,
                "owner": "grok-tui",
                "newText": "now",
            }),
        ),
        (
            "x.ai/queue/hold_edit",
            serde_json::json!({
                "sessionId": session_id,
                "id": "p-hold",
            }),
        ),
        (
            "x.ai/queue/release_edit",
            serde_json::json!({
                "sessionId": session_id,
                "id": "p-release",
            }),
        ),
    ];
    for (method, params) in cases {
        let params_json = serde_json::value::to_raw_value(&params).expect("serialize queue params");
        agent
            .ext_notification(acp::ExtNotification::new(method, params_json.into()))
            .await
            .unwrap_or_else(|e| panic!("{method} ext_notification failed: {e}"));
        let cmd = cmd_rx.try_recv().unwrap_or_else(|e| {
            panic!("{method} must land a SessionCommand on the actor mailbox, try_recv={e}")
        });
        match (method, cmd) {
            (
                "x.ai/queue/remove",
                SessionCommand::RemoveQueuedPrompt {
                    id,
                    expected_version,
                    owner,
                },
            ) => {
                assert_eq!(id, "p-remove");
                assert_eq!(expected_version, 3);
                assert_eq!(owner.as_deref(), Some("grok-tui"));
            }
            ("x.ai/queue/reorder", SessionCommand::ReorderQueue { ordered_ids }) => {
                assert_eq!(ordered_ids, vec!["a", "b"]);
            }
            ("x.ai/queue/clear", SessionCommand::ClearQueue { owner }) => {
                assert_eq!(owner.as_deref(), Some("grok-desktop"));
            }
            (
                "x.ai/queue/edit",
                SessionCommand::EditQueuedPrompt {
                    id,
                    new_text,
                    editor,
                },
            ) => {
                assert_eq!(id, "p-edit");
                assert_eq!(new_text, "rewritten");
                assert_eq!(editor.as_deref(), Some("grok-vscode"));
            }
            (
                "x.ai/queue/interject",
                SessionCommand::InterjectQueuedPrompt {
                    id,
                    expected_version,
                    owner,
                    new_text,
                },
            ) => {
                assert_eq!(id, "p-interject");
                assert_eq!(expected_version, 2);
                assert_eq!(owner.as_deref(), Some("grok-tui"));
                assert_eq!(new_text.as_deref(), Some("now"));
            }
            ("x.ai/queue/hold_edit", SessionCommand::HoldEdit { id }) => {
                assert_eq!(id, "p-hold");
            }
            ("x.ai/queue/release_edit", SessionCommand::ReleaseEdit { id }) => {
                assert_eq!(id, "p-release");
            }
            (method, _) => {
                panic!("{method} dispatched a SessionCommand of the wrong variant")
            }
        }
    }
    assert!(
        matches!(
            cmd_rx.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        ),
        "no extra SessionCommand may remain after the seven queue methods"
    );
}
/// Methods the parser rejects (unknown, outbound `changed`, missing id / newText) and a missing session must not send a command or panic.
#[tokio::test(flavor = "current_thread")]
async fn ext_notification_queue_rejects_unknown_method_missing_id_and_unknown_session() {
    use acp::Agent as _;
    let agent = build_minimal_agent_for_tests();
    let sid = acp::SessionId::new("sess-queue-neg");
    let (handle, _tx, mut cmd_rx) = make_live_session_handle(&sid, None);
    agent.insert_resident(&sid, handle);
    let session_id = sid.0.as_ref();
    let negatives: [(&str, serde_json::Value); 9] = [
        (
            "x.ai/queue/bogus",
            serde_json::json!({ "sessionId": session_id, "id": "p1" }),
        ),
        (
            "x.ai/queue/changed",
            serde_json::json!({
                "sessionId": session_id,
                "entries": [{
                    "id": "p1",
                    "version": 0,
                    "kind": "prompt",
                    "text": "hello",
                    "position": 0,
                }],
            }),
        ),
        (
            "x.ai/queue/hold_edit",
            serde_json::json!({ "sessionId": session_id }),
        ),
        (
            "x.ai/queue/release_edit",
            serde_json::json!({ "sessionId": session_id }),
        ),
        (
            "x.ai/queue/remove",
            serde_json::json!({ "sessionId": session_id }),
        ),
        (
            "x.ai/queue/edit",
            serde_json::json!({ "sessionId": session_id, "newText": "x" }),
        ),
        (
            "x.ai/queue/edit",
            serde_json::json!({ "sessionId": session_id, "id": "p-edit" }),
        ),
        (
            "x.ai/queue/interject",
            serde_json::json!({ "sessionId": session_id }),
        ),
        (
            "x.ai/queue/hold_edit",
            serde_json::json!({ "sessionId": "no-such-session", "id": "p1" }),
        ),
    ];
    for (method, params) in negatives {
        let params_json = serde_json::value::to_raw_value(&params).expect("serialize queue params");
        agent
            .ext_notification(acp::ExtNotification::new(method, params_json.into()))
            .await
            .unwrap_or_else(|e| panic!("{method} ext_notification must not fail: {e}"));
        assert!(
            matches!(
                cmd_rx.try_recv(),
                Err(tokio::sync::mpsc::error::TryRecvError::Empty)
            ),
            "{method} must not send a SessionCommand (params={params})"
        );
    }
    let agent_empty = build_minimal_agent_for_tests();
    let params_json = serde_json::value::to_raw_value(&serde_json::json!({
        "sessionId": "ghost",
        "id": "p1",
    }))
    .expect("serialize");
    agent_empty
        .ext_notification(acp::ExtNotification::new(
            "x.ai/queue/release_edit",
            params_json.into(),
        ))
        .await
        .expect("queue edit for a missing session must not error");
}
/// Fire-and-forget: a gone session actor must not turn `ext_notification`
/// into an error or panic.
#[tokio::test(flavor = "current_thread")]
async fn ext_notification_queue_edit_survives_dropped_actor_mailbox() {
    use acp::Agent as _;
    let agent = build_minimal_agent_for_tests();
    let sid = acp::SessionId::new("sess-queue-dead");
    let (handle, _tx, cmd_rx) = make_live_session_handle(&sid, None);
    agent.insert_resident(&sid, handle);
    drop(cmd_rx);
    let params = serde_json::json!({
        "sessionId": sid.0.as_ref(),
        "id": "p-hold",
    });
    let params_json = serde_json::value::to_raw_value(&params).expect("serialize queue params");
    agent
        .ext_notification(acp::ExtNotification::new(
            "x.ai/queue/hold_edit",
            params_json.into(),
        ))
        .await
        .expect("queue edit must not error when the session actor mailbox is gone");
}
/// No-evict keystone: a client disconnecting mid-turn must NOT destroy the session. The actor stays resident and no `Shutdown` is sent.
/// The resident session's command channel still **delivers** commands, so a reconnecting `session/load` can keep driving the turn. `finalize()` is NOT called on a mere disconnect.
#[test]
fn disconnect_keeps_live_session_resident_without_finalize() {
    run_local_for_bridge_test(|| async {
        let agent = build_minimal_agent_for_tests();
        let sid = acp::SessionId::new("sess-live");
        let (_cmd_tx, mut cmd_rx) = {
            let (handle, tx, rx) = make_live_session_handle(&sid, Some("turn-1"));
            agent.insert_resident(&sid, handle);
            (tx, rx)
        };
        drive_disconnect(&agent, &sid).await;
        assert!(
            agent.is_resident(&sid),
            "live session must stay resident across client disconnect"
        );
        assert!(
            matches!(
                cmd_rx.try_recv(),
                Err(tokio::sync::mpsc::error::TryRecvError::Empty)
            ),
            "no command may be sent to a session kept resident with live work"
        );
        let resident = agent
            .resident_handle(&sid)
            .expect("session must still be resident");
        resident
            .cmd_tx
            .send(TestSessionCommand::ResetPermissionState)
            .expect("resident session channel must accept commands post-disconnect");
        assert!(
            matches!(
                cmd_rx.try_recv(),
                Ok(TestSessionCommand::ResetPermissionState)
            ),
            "the resident session's receiver must observe the delivered command"
        );
        assert!(
            agent.finalize_spy.borrow().is_empty(),
            "finalize() must NOT fire on client disconnect"
        );
        assert_eq!(
            agent.session_live_state_for(&sid),
            Some(SessionLiveState::Working),
            "a kept-resident session with live work is Working"
        );
    });
}
/// Keep-resident must hold even if the `current_prompt_id` lock is poisoned: an unknown state is treated as "busy" (never unload).
/// Guards against a regression flipping the `unwrap_or(true)` fallback to `false`.
#[test]
fn disconnect_keeps_resident_on_poisoned_lock() {
    run_local_for_bridge_test(|| async {
        let agent = build_minimal_agent_for_tests();
        let sid = acp::SessionId::new("sess-poison");
        let (handle, _tx, _rx) = make_live_session_handle(&sid, None);
        let poison_target = handle.current_prompt_id.clone();
        agent.insert_resident(&sid, handle);
        let _ = std::thread::spawn(move || {
            let _g = poison_target.lock().unwrap();
            panic!("poison current_prompt_id");
        })
        .join();
        assert!(
            agent
                .resident_handle(&sid)
                .unwrap()
                .current_prompt_id
                .lock()
                .is_err(),
            "precondition: the lock must be poisoned"
        );
        drive_disconnect(&agent, &sid).await;
        assert!(
            agent.is_resident(&sid),
            "a session with an unknown (poisoned) state must be kept resident"
        );
        assert_eq!(
            agent.session_live_state_for(&sid),
            Some(SessionLiveState::Working),
        );
    });
}
/// A wedged actor stays tracked.
/// `remove_session` releases everything else but keeps a still-running thread.
/// Dropping its handle would detach the thread and leave nothing for the supervisor sweep to find.
#[test]
fn remove_session_keeps_a_running_thread_tracked() {
    run_local_for_bridge_test(|| async {
        let agent = build_minimal_agent_for_tests();
        let sid = acp::SessionId::new("sess-wedged");
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        agent.session_registry.set_thread(
            &sid,
            crate::session::SessionThread::from_handle(std::thread::spawn(move || {
                let _ = release_rx.recv();
            })),
        );
        agent.set_turn_number(&sid, 1);
        agent.remove_session(&sid);
        assert!(
            agent.session_registry.has_thread(&sid),
            "a running actor thread must survive removal for the sweep"
        );
        assert_eq!(
            agent.session_registry.counts().retained_resources,
            0,
            "everything except the running thread must be released"
        );
        drop(release_tx);
        for _ in 0..100 {
            agent.sweep_dead_sessions();
            if !agent.session_registry.has_thread(&sid) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(
            !agent.session_registry.has_thread(&sid),
            "the sweep must reclaim the thread once it exits"
        );
    });
}
/// Idle-unload stub (memory bound) and its supervisor interaction. A *fully idle* session is unloaded to disk on disconnect (actor `Shutdown`, handle dropped).
/// The `SessionThread` is **retained** for `drain_old_session_thread`. It is not finalized, and once the kept thread finishes the supervisor reaps it as a *clean* exit, never `DeadFailed`.
#[test]
fn disconnect_unloads_idle_session_without_finalize() {
    run_local_for_bridge_test(|| async {
        let agent = build_minimal_agent_for_tests();
        let sid = acp::SessionId::new("sess-idle");
        let (handle, _cmd_tx, cmd_rx) = make_live_session_handle(&sid, None);
        agent.insert_resident(&sid, handle);
        let mut observed = spawn_fake_actor(cmd_rx, false);
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        agent.session_registry.set_thread(
            &sid,
            crate::session::SessionThread::from_handle(std::thread::spawn(move || {
                let _ = release_rx.recv();
            })),
        );
        agent.ensure_session_supervisor();
        drive_disconnect(&agent, &sid).await;
        assert!(
            !agent.is_resident(&sid),
            "idle session must be unloaded from the resident map on disconnect"
        );
        assert!(
            agent.session_registry.has_thread(&sid),
            "idle-unload must keep the SessionThread for reconnect drain"
        );
        let shutdown = tokio::time::timeout(std::time::Duration::from_secs(1), observed.recv())
            .await
            .expect("idle-unload must send a command within 1s")
            .expect("fake actor channel must stay open");
        assert!(
            matches!(shutdown, TestSessionCommand::Shutdown(_)),
            "idle-unload must send SessionCommand::Shutdown"
        );
        assert!(
            agent.finalize_spy.borrow().is_empty(),
            "idle-unload on disconnect must NOT finalize the cloud replica"
        );
        assert_eq!(
            agent.session_live_state_for(&sid),
            Some(SessionLiveState::Dormant),
            "an idle-unloaded session demotes to Dormant"
        );
        drop(release_tx);
        let deadline = tokio::time::Instant::now() + (SESSION_SUPERVISOR_TICK * 6);
        while tokio::time::Instant::now() < deadline {
            if !agent.session_registry.has_thread(&sid) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(
            !agent.session_registry.has_thread(&sid),
            "supervisor must drop the finished kept thread"
        );
        assert!(
            !agent
                .roster_delta_spy
                .borrow()
                .iter()
                .any(|(id, st)| id == sid.0.as_ref() && *st == SessionLiveState::DeadFailed),
            "a cleanly idle-unloaded session must not be reaped as DeadFailed"
        );
        assert_eq!(
            agent.session_live_state_for(&sid),
            None,
            "clean-exit sweep must drop the Dormant live-state entry"
        );
    });
}
#[test]
fn evict_sessions_refuses_the_next_prompt() {
    use acp::Agent as _;
    run_local_for_bridge_test(|| async {
        let agent = build_minimal_agent_for_tests();
        let sid = acp::SessionId::new("sess-evict-prompt");
        let (handle, _cmd_tx, cmd_rx) = make_live_session_handle(&sid, None);
        agent.insert_resident(&sid, handle);
        drop(spawn_fake_actor(cmd_rx, false));
        drive_disconnect(&agent, &sid).await;
        let err = agent
            .prompt(acp::PromptRequest::new(
                sid,
                vec![acp::ContentBlock::from("next")],
            ))
            .await
            .expect_err("an evicted session must refuse the next prompt");
        assert_eq!(acp::Error::invalid_params().code, err.code);
        assert_eq!(
            Some("unknown session id"),
            err.data.as_ref().and_then(|data| data.as_str())
        );
    });
}
/// The `IsBusy` keep-resident path. A between-turns session (`current_prompt_id = None`) whose actor answers `IsBusy = true` must be kept resident. True here means inputs are queued at the turn boundary.
/// It must NOT be unloaded and must receive no `Shutdown`. This exercises the async round-trip that the sync fast-path tests skip.
#[test]
fn disconnect_keeps_resident_when_actor_reports_busy() {
    run_local_for_bridge_test(|| async {
        let agent = build_minimal_agent_for_tests();
        let sid = acp::SessionId::new("sess-busy");
        let (handle, _cmd_tx, cmd_rx) = make_live_session_handle(&sid, None);
        agent.insert_resident(&sid, handle);
        let mut observed = spawn_fake_actor(cmd_rx, true);
        drive_disconnect(&agent, &sid).await;
        assert!(
            agent.is_resident(&sid),
            "a between-turns session with queued work (IsBusy=true) must stay resident"
        );
        assert_eq!(
            agent.session_live_state_for(&sid),
            Some(SessionLiveState::Working),
            "an actor-reported-busy session is kept Working"
        );
        tokio::task::yield_now().await;
        assert!(
            matches!(
                observed.try_recv(),
                Err(tokio::sync::mpsc::error::TryRecvError::Empty)
            ),
            "a busy session must not be sent Shutdown"
        );
    });
}
#[test]
fn disconnect_keeps_resident_when_plan_approval_parked() {
    run_local_for_bridge_test(|| async {
        let agent = build_minimal_agent_for_tests();
        let sid = acp::SessionId::new("sess-plan-parked");
        let (handle, _cmd_tx, cmd_rx) = make_live_session_handle(&sid, None);
        handle.pending_interactions.lock().unwrap().insert(
            "exit-plan-mode-resume".to_string(),
            crate::session::pending_interaction::PendingKind::PlanApproval,
        );
        agent.insert_resident(&sid, handle);
        let mut observed = spawn_fake_actor(cmd_rx, false);
        drive_disconnect(&agent, &sid).await;
        assert!(
            agent.is_resident(&sid),
            "a session with a parked plan-approval must stay resident"
        );
        assert_eq!(
            agent.session_live_state_for(&sid),
            Some(SessionLiveState::Working),
            "a parked-approval session is kept Working"
        );
        tokio::task::yield_now().await;
        assert!(
            matches!(
                observed.try_recv(),
                Err(tokio::sync::mpsc::error::TryRecvError::Empty)
            ),
            "a parked-approval session must not be sent Shutdown"
        );
    });
}
#[test]
fn disconnect_keeps_the_workflow_session_and_evicts_the_idle_one() {
    run_local_for_bridge_test(|| async {
        let agent = build_minimal_agent_for_tests();
        let workflow_sid = acp::SessionId::new("sess-workflow");
        let (wf_handle, _wf_tx, wf_rx) = make_live_session_handle(&workflow_sid, None);
        let active_work = wf_handle.active_work.clone();
        agent.insert_resident(&workflow_sid, wf_handle);
        spawn_active_work_actor(wf_rx, active_work.clone());
        let _workflow = crate::session::handle::WorkGuard::new(active_work.clone());
        let idle_sid = acp::SessionId::new("sess-idle");
        let (idle_handle, _idle_tx, idle_rx) = make_live_session_handle(&idle_sid, None);
        let idle_work = idle_handle.active_work.clone();
        agent.insert_resident(&idle_sid, idle_handle);
        spawn_active_work_actor(idle_rx, idle_work);
        drive_disconnect_many(&agent, &[&workflow_sid, &idle_sid]).await;
        assert!(
            agent.is_resident(&workflow_sid),
            "a session running a workflow must survive client disconnect (GBT-6282)"
        );
        assert!(
            !agent.is_resident(&idle_sid),
            "an idle session must be evicted on client disconnect"
        );
    });
}
/// Mixed batch in a *single* `x.ai/internal/evict_sessions` notification, the realistic disconnect shape.
/// This is the path that exercises `handle_evict_sessions`' `join_all` two-pass (concurrent `IsBusy` checks, then sequential act).
/// One session's actor reports busy (kept resident, `Working`, no `Shutdown`); the other is idle (unloaded, `Dormant`, `Shutdown` sent). Each must get its own outcome with no cross-contamination between the concurrent check pass and the sequential act pass.
#[test]
fn disconnect_mixed_batch_keeps_busy_unloads_idle() {
    run_local_for_bridge_test(|| async {
        let agent = build_minimal_agent_for_tests();
        let sid_busy = acp::SessionId::new("sess-batch-busy");
        let sid_idle = acp::SessionId::new("sess-batch-idle");
        let (busy_handle, _busy_tx, busy_rx) = make_live_session_handle(&sid_busy, None);
        let (idle_handle, _idle_tx, idle_rx) = make_live_session_handle(&sid_idle, None);
        agent.insert_resident(&sid_busy, busy_handle);
        agent.insert_resident(&sid_idle, idle_handle);
        let idle_root = agent
            .session_registry
            .register_root(sid_idle.clone(), test_root_identity(3, 4));
        assert_root_views(&agent, &sid_idle, Some(&idle_root));
        let mut busy_observed = spawn_fake_actor(busy_rx, true);
        let mut idle_observed = spawn_fake_actor(idle_rx, false);
        drive_disconnect_many(&agent, &[&sid_busy, &sid_idle]).await;
        assert!(
            agent.is_resident(&sid_busy),
            "the busy session in the batch must stay resident"
        );
        assert_eq!(
            agent.session_live_state_for(&sid_busy),
            Some(SessionLiveState::Working),
            "the busy session must be Working"
        );
        assert!(
            !agent.is_resident(&sid_idle),
            "the idle session in the batch must be unloaded"
        );
        assert_eq!(
            agent.session_live_state_for(&sid_idle),
            Some(SessionLiveState::Dormant),
            "the idle session must be Dormant"
        );
        assert_root_views(&agent, &sid_idle, None);
        let idle_shutdown =
            tokio::time::timeout(std::time::Duration::from_secs(1), idle_observed.recv())
                .await
                .expect("idle session must receive a command within 1s")
                .expect("fake actor channel must stay open");
        assert!(
            matches!(idle_shutdown, TestSessionCommand::Shutdown(_)),
            "the idle session must be sent Shutdown"
        );
        tokio::task::yield_now().await;
        assert!(
            matches!(
                busy_observed.try_recv(),
                Err(tokio::sync::mpsc::error::TryRecvError::Empty)
            ),
            "the busy session must not be sent Shutdown in a mixed batch"
        );
        assert!(
            agent.finalize_spy.borrow().is_empty(),
            "neither batch outcome may finalize on a mere disconnect"
        );
    });
}
/// The bounded `session_live_state` map does not grow without bound across repeated create/close cycles.
/// Every terminal close drops its entry, so the map size stays at the live count, not the cumulative count.
#[test]
fn session_live_state_map_is_bounded_across_cycles() {
    run_local_for_bridge_test(|| async {
        let agent = build_minimal_agent_for_tests();
        for i in 0..50 {
            let sid = acp::SessionId::new(format!("sess-cycle-{i}"));
            let (handle, _tx, rx) = make_live_session_handle(&sid, Some("turn"));
            agent.insert_resident(&sid, handle);
            let _observed = spawn_fake_actor(rx, true);
            agent.set_session_live_state(&sid, SessionLiveState::IdleResident);
            assert_eq!(
                agent.close_active_session(&sid).await,
                crate::agent::mvp_agent::session_lifecycle::CloseOutcome::Closed,
                "cycle {i} must actually close, or the bound below proves nothing"
            );
        }
        assert_eq!(
            agent.session_registry.counts().session_live_state,
            0,
            "terminal closes must leave no residual live-state entries (bounded map)"
        );
    });
}
/// Finalize fires on a genuine terminal close, driven through the real `x.ai/session/close` dispatch rather than the internal helper.
#[test]
fn explicit_close_finalizes_the_replica() {
    run_local_for_bridge_test(|| async {
        let agent = build_minimal_agent_for_tests();
        let sid = acp::SessionId::new("sess-close");
        let (handle, _tx, cmd_rx) = make_live_session_handle(&sid, Some("turn-1"));
        agent.insert_resident(&sid, handle);
        let mut cmd_rx = spawn_fake_actor(cmd_rx, true);
        drive_close(&agent, "no-such-session")
            .await
            .expect("close of a missing session must succeed as a no-op");
        assert!(
            agent.finalize_spy.borrow().is_empty(),
            "closing a missing session must NOT finalize"
        );
        drive_close(&agent, sid.0.as_ref())
            .await
            .expect("session close must be handled");
        let cmd = tokio::time::timeout(std::time::Duration::from_secs(1), cmd_rx.recv())
            .await
            .expect("close must send Cancel")
            .expect("fake actor channel must stay open");
        let TestSessionCommand::Cancel(options) = cmd else {
            panic!("close must send Cancel before anything else");
        };
        assert_eq!(
            (
                options.cancel_subagents,
                options.kill_background_tasks,
                options.history.clone(),
                options.trigger.as_ref().map(|t| t.as_str()),
                options.user_initiated
            ),
            (
                true,
                true,
                crate::session::CancelHistoryDisposition::Keep,
                Some("session_close"),
                false
            ),
        );
        assert!(
            matches!(
                cmd_rx.try_recv(),
                Ok(TestSessionCommand::Shutdown(
                    crate::session::ShutdownKind::CancelRunningTurn
                ))
            ),
            "close frees the session, so its Shutdown must cancel the running \
             turn; a graceful one would let the turn answer EndTurn as the \
             actor tears down"
        );
        assert_eq!(
            agent.finalize_spy.borrow().as_slice(),
            &[sid.0.to_string()],
            "explicit close must finalize the cloud replica exactly once"
        );
        assert!(
            !agent.is_resident(&sid),
            "explicit close removes the session"
        );
        assert_eq!(
            agent.session_live_state_for(&sid),
            None,
            "terminal removal must drop the live-state entry (bounded map)"
        );
        assert!(
            agent
                .roster_delta_spy
                .borrow()
                .iter()
                .any(|(id, st)| id == sid.0.as_ref() && *st == SessionLiveState::Completed),
            "explicit close must emit a Completed roster delta"
        );
    });
}
/// Join-handle supervisor: a *resident* actor that panics is reaped promptly. It is removed from `sessions`/`session_threads` and demoted to `DeadFailed` (seen via the roster delta; the live-state entry is dropped).
/// It is NOT finalized (the conversation persists). Polls in real time (the panic unwinds on a real OS thread, independent of the tokio clock); the reap lands within a few supervisor ticks.
/// The injected-panic backtrace on stderr is expected and harmless.
#[test]
fn supervisor_reaps_panicked_resident_actor() {
    run_local_for_bridge_test(|| async {
        let agent = build_minimal_agent_for_tests();
        let sid = acp::SessionId::new("sess-panic");
        let (handle, _tx, _rx) = make_live_session_handle(&sid, Some("turn-1"));
        agent.insert_resident(&sid, handle);
        let panic_thread = std::thread::spawn(|| panic!("injected actor panic"));
        agent.session_registry.set_thread(
            &sid,
            crate::session::SessionThread::from_handle(panic_thread),
        );
        agent.set_session_live_state(&sid, SessionLiveState::Working);
        agent.ensure_session_supervisor();
        let deadline = tokio::time::Instant::now() + (SESSION_SUPERVISOR_TICK * 6);
        while tokio::time::Instant::now() < deadline {
            if !agent.session_registry.has_thread(&sid) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(
            !agent.session_registry.has_thread(&sid),
            "supervisor must reap the dead thread"
        );
        assert!(
            !agent.is_resident(&sid),
            "reaped session must be removed from the resident map"
        );
        assert_eq!(
            agent.session_live_state_for(&sid),
            None,
            "terminal removal drops the live-state entry (bounded map)"
        );
        assert!(
            agent
                .roster_delta_spy
                .borrow()
                .iter()
                .any(|(id, st)| id == sid.0.as_ref() && *st == SessionLiveState::DeadFailed),
            "a reaped resident actor must emit a DeadFailed roster delta"
        );
        assert!(
            agent.finalize_spy.borrow().is_empty(),
            "reaping a dead actor must NOT finalize (conversation persists)"
        );
    });
}
/// Agent with pre-loaded auth, a gateway receiver (to assert emitted notifications), and the proxy URL pointed at a mock `/v1/settings`.
pub(super) fn build_agent_with_auth_and_proxy(
    auth: xai_grok_login::GrokAuth,
    proxy_url: String,
    mode: crate::agent::config::AgentMode,
) -> (
    MvpAgent,
    tokio::sync::mpsc::UnboundedReceiver<xai_acp_lib::AcpClientMessage>,
) {
    use crate::agent::config::Config as AgentConfig;
    use xai_grok_login::{AuthManager, GrokComConfig};
    let temp_dir = tempfile::tempdir().unwrap();
    let auth_manager =
        std::sync::Arc::new(AuthManager::new(temp_dir.path(), GrokComConfig::default()));
    auth_manager.hot_swap(auth);
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let gateway = GatewaySender::new(tx);
    let mut cfg = AgentConfig {
        mode,
        ..Default::default()
    };
    cfg.endpoints.cli_chat_proxy_base_url = Some(proxy_url);
    let agent = MvpAgent::new(gateway, &cfg, auth_manager, None, None).expect("valid test config");
    (agent, rx)
}
/// `ensure_session_supervisor` is idempotent: calling it repeatedly spawns the sweeper loop exactly once.
#[test]
fn ensure_session_supervisor_is_idempotent() {
    run_local_for_bridge_test(|| async {
        let agent = build_minimal_agent_for_tests();
        assert_eq!(agent.supervisor_spawn_count.get(), 0);
        agent.ensure_session_supervisor();
        agent.ensure_session_supervisor();
        agent.ensure_session_supervisor();
        assert_eq!(
            agent.supervisor_spawn_count.get(),
            1,
            "the supervisor task must be spawned at most once"
        );
        assert!(agent.supervisor_started.get());
    });
}
/// After a terminal removal (reap/close drops the live-state entry), a later reload of the same SessionId starts clean at `IdleResident`.
/// No stale terminal state leaks in (ties to the bounded-map fix).
#[test]
fn reload_after_terminal_removal_starts_clean() {
    run_local_for_bridge_test(|| async {
        let agent = build_minimal_agent_for_tests();
        let sid = acp::SessionId::new("sess-reload");
        let (handle, _tx, rx) = make_live_session_handle(&sid, Some("turn-1"));
        agent.insert_resident(&sid, handle);
        let _observed = spawn_fake_actor(rx, true);
        assert_eq!(
            agent.close_active_session(&sid).await,
            crate::agent::mvp_agent::session_lifecycle::CloseOutcome::Closed,
            "the reload below is only meaningful after a close that happened"
        );
        assert_eq!(
            agent.session_live_state_for(&sid),
            None,
            "terminal removal must leave no stale state"
        );
        let (handle2, _tx2, _rx2) = make_live_session_handle(&sid, None);
        agent.insert_resident(&sid, handle2);
        agent.set_session_live_state(&sid, SessionLiveState::IdleResident);
        assert_eq!(
            agent.session_live_state_for(&sid),
            Some(SessionLiveState::IdleResident),
            "a reloaded session must start at IdleResident, not a stale terminal state"
        );
    });
}
/// Build an agent whose gateway is wired to a live receiver.
/// A test can observe (and answer) agent-to-client reverse-requests like the dormant `x.ai/folder_trust/request` round-trip.
fn build_agent_with_gateway_rx() -> (
    MvpAgent,
    tokio::sync::mpsc::UnboundedReceiver<xai_acp_lib::AcpClientMessage>,
) {
    use crate::agent::config::Config as AgentConfig;
    use xai_grok_login::{AuthManager, GrokComConfig};
    let temp_dir = tempfile::tempdir().unwrap();
    let auth_manager =
        std::sync::Arc::new(AuthManager::new(temp_dir.path(), GrokComConfig::default()));
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let gateway = GatewaySender::new(tx);
    let cfg = AgentConfig::default();
    let agent = MvpAgent::new(gateway, &cfg, auth_manager, None, None).expect("valid test config");
    (agent, rx)
}
/// A git repo whose only repo-local config is a project `.mcp.json` declaring `projsrv`, so it is untrusted-with-configs.
/// The project server should reappear after a trust grant.
fn repo_with_project_mcp_server() -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    git2::Repository::init(tmp.path()).unwrap();
    std::fs::write(
        tmp.path().join(".mcp.json"),
        r#"{"mcpServers":{"projsrv":{"command":"echo","args":["hi"]}}}"#,
    )
    .unwrap();
    tmp
}
fn write_project_subagent_definitions(cwd: &std::path::Path) {
    let roles = cwd.join(".mlx-agent/roles");
    let personas = cwd.join(".mlx-agent/personas");
    std::fs::create_dir_all(&roles).unwrap();
    std::fs::create_dir_all(&personas).unwrap();
    std::fs::write(roles.join("probe.toml"), "description = \"Project role\"").unwrap();
    std::fs::write(
        personas.join("probe.toml"),
        "instructions = \"Project persona\"",
    )
    .unwrap();
}
fn folder_trust_on() -> crate::util::config::RemoteSettings {
    crate::util::config::RemoteSettings {
        folder_trust_enabled: Some(true),
        ..Default::default()
    }
}
#[test]
#[serial_test::serial]
fn subagent_spawn_context_reloads_project_definitions_after_trust_changes() {
    let repo = tempfile::tempdir().unwrap();
    git2::Repository::init(repo.path()).unwrap();
    write_project_subagent_definitions(repo.path());
    run_local_for_bridge_test(|| async {
        let (agent, _rx) = build_agent_with_gateway_rx();
        let sid = acp::SessionId::new("roles-personas-trust-transition");
        let (mut handle, _tx, _cmd_rx) = make_live_session_handle(&sid, None);
        handle.info.cwd = repo.path().display().to_string();
        agent.insert_resident(&sid, handle);
        {
            let mut cfg = agent.cfg.borrow_mut();
            cfg.subagent_roles.insert(
                "refreshed".into(),
                xai_grok_subagent_resolution::config::SubagentRole {
                    description: "Refreshed user role".into(),
                    source_dir: Some(repo.path().join("user-roles")),
                    ..Default::default()
                },
            );
            cfg.subagent_model_overrides
                .insert("probe".into(), "refreshed-model".into());
            cfg.subagent_toggle.insert("probe".into(), false);
        }
        crate::agent::folder_trust::record_for_test(repo.path(), false);
        let untrusted = agent.build_subagent_spawn_context(sid.0.as_ref());
        assert!(!untrusted.subagent_roles.contains_key("probe"));
        assert!(!untrusted.subagent_personas.contains_key("probe"));
        assert_eq!(
            untrusted
                .subagent_roles
                .get("refreshed")
                .map(|role| role.description.as_str()),
            Some("Refreshed user role")
        );
        assert_eq!(
            untrusted
                .subagent_model_overrides
                .get("probe")
                .map(String::as_str),
            Some("refreshed-model")
        );
        assert_eq!(untrusted.subagent_toggle.get("probe"), Some(&false));
        crate::agent::folder_trust::record_for_test(repo.path(), true);
        let trusted = agent.build_subagent_spawn_context(sid.0.as_ref());
        assert_eq!(
            trusted
                .subagent_roles
                .get("probe")
                .map(|role| role.description.as_str()),
            Some("Project role")
        );
        assert!(trusted.subagent_personas.contains_key("probe"));
        crate::agent::folder_trust::record_for_test(repo.path(), false);
        let revoked = agent.build_subagent_spawn_context(sid.0.as_ref());
        assert!(!revoked.subagent_roles.contains_key("probe"));
        assert!(!revoked.subagent_personas.contains_key("probe"));
    });
}
/// End-to-end gate wiring: project `.mlx-agent/roles` / `personas` alone must drive the real `resolve_and_record` untrusted.
/// No forced `record_for_test` verdict.
/// Project defs stay out of Task spawn context, then are re-admitted after grant.
#[test]
#[serial_test::serial]
fn project_roles_personas_gated_via_resolve_and_record_chain() {
    use xai_grok_test_support::EnvGuard;
    let home = tempfile::tempdir().unwrap();
    let _env = EnvGuard::set("GROK_HOME", home.path());
    let _sim = EnvGuard::set(xai_grok_version::TEST_VERSION_ENV, "0.0-sim");
    let _flag = EnvGuard::unset("GROK_FOLDER_TRUST");
    let repo = tempfile::tempdir().unwrap();
    git2::Repository::init(repo.path()).unwrap();
    write_project_subagent_definitions(repo.path());
    run_local_for_bridge_test(|| async {
        let (agent, _rx) = build_agent_with_gateway_rx();
        let sid = acp::SessionId::new("roles-personas-resolve-chain");
        let (mut handle, _tx, _cmd_rx) = make_live_session_handle(&sid, None);
        handle.info.cwd = repo.path().display().to_string();
        agent.insert_resident(&sid, handle);
        let allowed = crate::agent::folder_trust::resolve_and_record(
            repo.path(),
            Some(&folder_trust_on()),
            false,
        );
        assert!(
            !allowed,
            "roles/personas markers alone must resolve untrusted without a grant"
        );
        assert!(
            !crate::agent::folder_trust::project_scope_allowed(repo.path()),
            "cached verdict after resolve_and_record must stay untrusted"
        );
        let untrusted = agent.build_subagent_spawn_context(sid.0.as_ref());
        assert!(
            !untrusted.subagent_roles.contains_key("probe"),
            "untrusted: project role must stay out of spawn context"
        );
        assert!(
            !untrusted.subagent_personas.contains_key("probe"),
            "untrusted: project persona must stay out of spawn context"
        );
        xai_grok_workspace::folder_trust::grant_folder_trust(repo.path());
        let allowed = crate::agent::folder_trust::resolve_and_record(
            repo.path(),
            Some(&folder_trust_on()),
            false,
        );
        assert!(allowed, "store-granted folder must resolve trusted");
        let trusted = agent.build_subagent_spawn_context(sid.0.as_ref());
        assert_eq!(
            trusted
                .subagent_roles
                .get("probe")
                .map(|role| role.description.as_str()),
            Some("Project role")
        );
        assert!(
            trusted.subagent_personas.contains_key("probe"),
            "trusted: project persona must enter spawn context after grant"
        );
    });
}
/// Pull the next `x.ai/folder_trust/request` reverse-request off the gateway and answer it with `outcome`.
/// Returns the request's decoded params.
async fn answer_folder_trust_request(
    gw_rx: &mut tokio::sync::mpsc::UnboundedReceiver<xai_acp_lib::AcpClientMessage>,
    outcome: &str,
) -> serde_json::Value {
    let msg = tokio::time::timeout(std::time::Duration::from_secs(2), gw_rx.recv())
        .await
        .expect("trust request must be sent")
        .expect("gateway channel open");
    let xai_acp_lib::AcpClientMessage::ExtMethod(args) = msg else {
        panic!("expected an ext_method reverse-request, got a different message");
    };
    assert_eq!(args.request.method.as_ref(), "x.ai/folder_trust/request");
    let params: serde_json::Value = serde_json::from_str(args.request.params.get()).unwrap();
    let resp: acp::ExtResponse = acp::ExtResponse::new(std::sync::Arc::from(
        serde_json::value::to_raw_value(&serde_json::json!({ "outcome": outcome })).unwrap(),
    ));
    let _ = args.response_tx.send(Ok(resp));
    params
}
#[test]
#[serial_test::serial]
fn interactive_trust_prompt_grant_reloads_project_mcp() {
    use xai_grok_test_support::EnvGuard;
    use xai_grok_workspace::trust::{TrustStore, workspace_key};
    let home = tempfile::tempdir().unwrap();
    let _env = EnvGuard::set("GROK_HOME", home.path());
    let _sim = EnvGuard::set(xai_grok_version::TEST_VERSION_ENV, "0.0-sim");
    let _flag = EnvGuard::unset("GROK_FOLDER_TRUST");
    let repo = repo_with_project_mcp_server();
    let repo_path = repo.path().to_path_buf();
    let remote = folder_trust_on();
    run_local_for_bridge_test(|| async {
        let (agent, mut gw_rx) = build_agent_with_gateway_rx();
        agent.interactive_trust_client.set(true);
        crate::agent::folder_trust::resolve_and_record(&repo_path, Some(&remote), false);
        assert!(
            !crate::agent::folder_trust::project_scope_allowed(&repo_path),
            "untrusted-with-configs workspace must gate project scope before the grant"
        );
        let sid = acp::SessionId::new("sess-trust");
        let (mut handle, _tx, mut cmd_rx) = make_live_session_handle(&sid, None);
        handle.info.cwd = repo_path.to_string_lossy().to_string();
        agent.insert_resident(&sid, handle);
        agent.maybe_spawn_interactive_trust_prompt(&sid, &repo_path, Some(&remote));
        let params = answer_folder_trust_request(&mut gw_rx, "trust").await;
        assert!(
            params
                .get("configKinds")
                .and_then(|v| v.as_array())
                .is_some_and(|k| k.iter().any(|v| v == "mcp")),
            "request must summarize detected config kinds; got {params}"
        );
        assert_eq!(
            params.get("sessionId").and_then(|v| v.as_str()),
            Some("sess-trust"),
            "trust request must carry the session id for leader routing; got {params}"
        );
        let mut saw_project_mcp = false;
        let mut saw_reload_plugins = false;
        let mut saw_reload_hooks = false;
        for _ in 0..8 {
            match tokio::time::timeout(std::time::Duration::from_secs(2), cmd_rx.recv()).await {
                Ok(Some(TestSessionCommand::UpdateMcpServers { mcp_servers, .. })) => {
                    saw_project_mcp |= mcp_servers
                        .iter()
                        .any(|s| crate::session::managed_mcp::mcp_server_name(s) == "projsrv");
                }
                Ok(Some(TestSessionCommand::ReloadPlugins { .. })) => {
                    saw_reload_plugins = true;
                }
                Ok(Some(TestSessionCommand::ReloadHooks)) => saw_reload_hooks = true,
                Ok(Some(_other)) => continue,
                _ => break,
            }
            if saw_project_mcp && saw_reload_plugins && saw_reload_hooks {
                break;
            }
        }
        assert!(
            saw_project_mcp,
            "trust grant must reload the session's now-trusted project MCP server"
        );
        assert!(
            saw_reload_plugins,
            "trust grant must reload plugins (plugin-contributed hooks/MCP)"
        );
        assert!(
            saw_reload_hooks,
            "trust grant must reload the session's own project hooks"
        );
        assert!(
            TrustStore::load().is_trusted(&workspace_key(&repo_path)),
            "accepting the prompt must persist the trust grant"
        );
        assert!(
            crate::agent::folder_trust::project_scope_allowed(&repo_path),
            "the in-process gate must flip to trusted after the grant"
        );
    });
}
#[test]
#[serial_test::serial]
fn interactive_trust_prompt_reject_keeps_gated() {
    use xai_grok_test_support::EnvGuard;
    use xai_grok_workspace::trust::{TrustStore, workspace_key};
    let home = tempfile::tempdir().unwrap();
    let _env = EnvGuard::set("GROK_HOME", home.path());
    let _sim = EnvGuard::set(xai_grok_version::TEST_VERSION_ENV, "0.0-sim");
    let _flag = EnvGuard::unset("GROK_FOLDER_TRUST");
    let repo = repo_with_project_mcp_server();
    let repo_path = repo.path().to_path_buf();
    let remote = folder_trust_on();
    run_local_for_bridge_test(|| async {
        let (agent, mut gw_rx) = build_agent_with_gateway_rx();
        agent.interactive_trust_client.set(true);
        crate::agent::folder_trust::resolve_and_record(&repo_path, Some(&remote), false);
        let sid = acp::SessionId::new("sess-reject");
        let (mut handle, _tx, mut cmd_rx) = make_live_session_handle(&sid, None);
        handle.info.cwd = repo_path.to_string_lossy().to_string();
        agent.insert_resident(&sid, handle);
        agent.maybe_spawn_interactive_trust_prompt(&sid, &repo_path, Some(&remote));
        let _ = answer_folder_trust_request(&mut gw_rx, "reject").await;
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(300), cmd_rx.recv())
                .await
                .is_err(),
            "rejecting trust must leave the session's project servers gated (no reload)"
        );
        assert!(
            !TrustStore::load().is_trusted(&workspace_key(&repo_path)),
            "rejecting trust must leave the store unchanged"
        );
        assert!(
            !crate::agent::folder_trust::project_scope_allowed(&repo_path),
            "rejecting trust must keep the workspace gated"
        );
    });
}
#[test]
#[serial_test::serial]
fn interactive_trust_prompt_dormant_when_feature_off() {
    use xai_grok_test_support::EnvGuard;
    let home = tempfile::tempdir().unwrap();
    let _env = EnvGuard::set("GROK_HOME", home.path());
    let _sim = EnvGuard::set(xai_grok_version::TEST_VERSION_ENV, "0.0-sim");
    let _flag = EnvGuard::unset("GROK_FOLDER_TRUST");
    let repo = repo_with_project_mcp_server();
    let repo_path = repo.path().to_path_buf();
    let remote = crate::util::config::RemoteSettings {
        folder_trust_enabled: Some(false),
        ..Default::default()
    };
    run_local_for_bridge_test(|| async {
        let (agent, mut gw_rx) = build_agent_with_gateway_rx();
        agent.interactive_trust_client.set(true);
        let sid = acp::SessionId::new("sess-dormant");
        let (mut handle, _tx, _cmd_rx) = make_live_session_handle(&sid, None);
        handle.info.cwd = repo_path.to_string_lossy().to_string();
        agent.insert_resident(&sid, handle);
        agent.maybe_spawn_interactive_trust_prompt(&sid, &repo_path, Some(&remote));
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(300), gw_rx.recv())
                .await
                .is_err(),
            "feature off must emit no trust request (dormant)"
        );
    });
}
#[test]
#[serial_test::serial]
fn interactive_trust_prompt_no_request_without_capability() {
    use xai_grok_test_support::EnvGuard;
    let home = tempfile::tempdir().unwrap();
    let _env = EnvGuard::set("GROK_HOME", home.path());
    let _sim = EnvGuard::set(xai_grok_version::TEST_VERSION_ENV, "0.0-sim");
    let _flag = EnvGuard::unset("GROK_FOLDER_TRUST");
    let repo = repo_with_project_mcp_server();
    let repo_path = repo.path().to_path_buf();
    let remote = folder_trust_on();
    run_local_for_bridge_test(|| async {
        let (agent, mut gw_rx) = build_agent_with_gateway_rx();
        assert!(!agent.interactive_trust_client.get());
        let sid = acp::SessionId::new("sess-nocap");
        let (mut handle, _tx, _cmd_rx) = make_live_session_handle(&sid, None);
        handle.info.cwd = repo_path.to_string_lossy().to_string();
        agent.insert_resident(&sid, handle);
        agent.maybe_spawn_interactive_trust_prompt(&sid, &repo_path, Some(&remote));
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(300), gw_rx.recv())
                .await
                .is_err(),
            "a client without the capability must get no trust request"
        );
    });
}
#[test]
#[serial_test::serial]
fn interactive_trust_prompt_client_error_fails_closed() {
    use xai_grok_test_support::EnvGuard;
    use xai_grok_workspace::trust::{TrustStore, workspace_key};
    let home = tempfile::tempdir().unwrap();
    let _env = EnvGuard::set("GROK_HOME", home.path());
    let _sim = EnvGuard::set(xai_grok_version::TEST_VERSION_ENV, "0.0-sim");
    let _flag = EnvGuard::unset("GROK_FOLDER_TRUST");
    let repo = repo_with_project_mcp_server();
    let repo_path = repo.path().to_path_buf();
    let remote = folder_trust_on();
    run_local_for_bridge_test(|| async {
        let (agent, mut gw_rx) = build_agent_with_gateway_rx();
        agent.interactive_trust_client.set(true);
        crate::agent::folder_trust::resolve_and_record(&repo_path, Some(&remote), false);
        let sid = acp::SessionId::new("sess-err");
        let (mut handle, _tx, mut cmd_rx) = make_live_session_handle(&sid, None);
        handle.info.cwd = repo_path.to_string_lossy().to_string();
        agent.insert_resident(&sid, handle);
        agent.maybe_spawn_interactive_trust_prompt(&sid, &repo_path, Some(&remote));
        let msg = tokio::time::timeout(std::time::Duration::from_secs(2), gw_rx.recv())
            .await
            .expect("trust request must be sent")
            .expect("gateway channel open");
        assert!(matches!(msg, xai_acp_lib::AcpClientMessage::ExtMethod(_)));
        drop(msg);
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(300), cmd_rx.recv())
                .await
                .is_err(),
            "a failed client round-trip must not reload the session"
        );
        assert!(
            !TrustStore::load().is_trusted(&workspace_key(&repo_path)),
            "a failed client round-trip must not grant trust"
        );
        assert!(!crate::agent::folder_trust::project_scope_allowed(
            &repo_path
        ));
    });
}
#[test]
#[serial_test::serial]
fn interactive_trust_prompt_dedups_same_workspace() {
    use xai_grok_test_support::EnvGuard;
    let home = tempfile::tempdir().unwrap();
    let _env = EnvGuard::set("GROK_HOME", home.path());
    let _sim = EnvGuard::set(xai_grok_version::TEST_VERSION_ENV, "0.0-sim");
    let _flag = EnvGuard::unset("GROK_FOLDER_TRUST");
    let repo = repo_with_project_mcp_server();
    let repo_path = repo.path().to_path_buf();
    let remote = folder_trust_on();
    run_local_for_bridge_test(|| async {
        let (agent, mut gw_rx) = build_agent_with_gateway_rx();
        agent.interactive_trust_client.set(true);
        crate::agent::folder_trust::resolve_and_record(&repo_path, Some(&remote), false);
        let sid = acp::SessionId::new("sess-dedup");
        let (mut handle, _tx, _cmd_rx) = make_live_session_handle(&sid, None);
        handle.info.cwd = repo_path.to_string_lossy().to_string();
        agent.insert_resident(&sid, handle);
        agent.maybe_spawn_interactive_trust_prompt(&sid, &repo_path, Some(&remote));
        let first = tokio::time::timeout(std::time::Duration::from_secs(2), gw_rx.recv()).await;
        assert!(
            matches!(first, Ok(Some(xai_acp_lib::AcpClientMessage::ExtMethod(_)))),
            "first prompt for an untrusted workspace must emit a request"
        );
        agent.maybe_spawn_interactive_trust_prompt(&sid, &repo_path, Some(&remote));
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(300), gw_rx.recv())
                .await
                .is_err(),
            "a workspace already prompted this process must not be re-prompted"
        );
    });
}
/// Which reload commands a session received after a grant.
struct ReloadCmds {
    update_mcp: bool,
    reload_plugins: bool,
    reload_hooks: bool,
    mcp_names: Vec<String>,
}
/// Drain a session's command channel for the post-grant reload trio (`UpdateMcpServers`, `ReloadPlugins`, `ReloadHooks`).
/// Captures the merged MCP server names so a test can assert per-cwd reload.
async fn drain_reload_commands(
    cmd_rx: &mut tokio::sync::mpsc::UnboundedReceiver<TestSessionCommand>,
) -> ReloadCmds {
    let mut out = ReloadCmds {
        update_mcp: false,
        reload_plugins: false,
        reload_hooks: false,
        mcp_names: Vec::new(),
    };
    for _ in 0..8 {
        match tokio::time::timeout(std::time::Duration::from_secs(2), cmd_rx.recv()).await {
            Ok(Some(TestSessionCommand::UpdateMcpServers { mcp_servers, .. })) => {
                out.update_mcp = true;
                out.mcp_names = mcp_servers
                    .iter()
                    .map(|s| crate::session::managed_mcp::mcp_server_name(s).to_string())
                    .collect();
            }
            Ok(Some(TestSessionCommand::ReloadPlugins { .. })) => {
                out.reload_plugins = true;
            }
            Ok(Some(TestSessionCommand::ReloadHooks)) => out.reload_hooks = true,
            Ok(Some(_other)) => continue,
            _ => break,
        }
        if out.update_mcp && out.reload_plugins && out.reload_hooks {
            break;
        }
    }
    out
}
#[test]
#[serial_test::serial]
fn interactive_trust_prompt_reloads_all_same_workspace_sessions() {
    use xai_grok_test_support::EnvGuard;
    let home = tempfile::tempdir().unwrap();
    let _env = EnvGuard::set("GROK_HOME", home.path());
    let _sim = EnvGuard::set(xai_grok_version::TEST_VERSION_ENV, "0.0-sim");
    let _flag = EnvGuard::unset("GROK_FOLDER_TRUST");
    let repo = repo_with_project_mcp_server();
    let root = repo.path().to_path_buf();
    let subdir = root.join("sub");
    std::fs::create_dir_all(&subdir).unwrap();
    std::fs::write(
        subdir.join(".mcp.json"),
        r#"{"mcpServers":{"subsrv":{"command":"echo","args":["hi"]}}}"#,
    )
    .unwrap();
    let other = repo_with_project_mcp_server();
    let other_path = other.path().to_path_buf();
    let remote = folder_trust_on();
    run_local_for_bridge_test(|| async {
        let (agent, mut gw_rx) = build_agent_with_gateway_rx();
        agent.interactive_trust_client.set(true);
        crate::agent::folder_trust::resolve_and_record(&root, Some(&remote), false);
        let sid_root = acp::SessionId::new("sess-root");
        let (mut h_root, _t1, mut rx_root) = make_live_session_handle(&sid_root, None);
        h_root.info.cwd = root.to_string_lossy().to_string();
        agent.insert_resident(&sid_root, h_root);
        let sid_sub = acp::SessionId::new("sess-sub");
        let (mut h_sub, _t2, mut rx_sub) = make_live_session_handle(&sid_sub, None);
        h_sub.info.cwd = subdir.to_string_lossy().to_string();
        agent.insert_resident(&sid_sub, h_sub);
        let sid_other = acp::SessionId::new("sess-other");
        let (mut h_other, _t3, mut rx_other) = make_live_session_handle(&sid_other, None);
        h_other.info.cwd = other_path.to_string_lossy().to_string();
        agent.insert_resident(&sid_other, h_other);
        agent.maybe_spawn_interactive_trust_prompt(&sid_root, &root, Some(&remote));
        let _ = answer_folder_trust_request(&mut gw_rx, "trust").await;
        let root_cmds = drain_reload_commands(&mut rx_root).await;
        assert!(
            root_cmds.update_mcp && root_cmds.reload_plugins && root_cmds.reload_hooks,
            "root session must get UpdateMcpServers + ReloadPlugins + ReloadHooks"
        );
        let sub_cmds = drain_reload_commands(&mut rx_sub).await;
        assert!(
            sub_cmds.update_mcp && sub_cmds.reload_plugins && sub_cmds.reload_hooks,
            "subdir session must get UpdateMcpServers + ReloadPlugins + ReloadHooks"
        );
        assert!(
            sub_cmds.mcp_names.iter().any(|n| n == "subsrv"),
            "subdir session must reload against its own cwd (expect subsrv); got {:?}",
            sub_cmds.mcp_names
        );
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(300), rx_other.recv())
                .await
                .is_err(),
            "a session under a different workspace_key must not be reloaded"
        );
    });
}
#[test]
#[serial_test::serial]
fn interactive_trust_prompt_reprompts_after_untrust() {
    use xai_grok_test_support::EnvGuard;
    use xai_hooks_plugins_types::HooksAction;
    let home = tempfile::tempdir().unwrap();
    let _env = EnvGuard::set("GROK_HOME", home.path());
    let _sim = EnvGuard::set(xai_grok_version::TEST_VERSION_ENV, "0.0-sim");
    let _flag = EnvGuard::unset("GROK_FOLDER_TRUST");
    let repo = repo_with_project_mcp_server();
    let repo_path = repo.path().to_path_buf();
    let remote = folder_trust_on();
    run_local_for_bridge_test(|| async {
        let (agent, mut gw_rx) = build_agent_with_gateway_rx();
        agent.interactive_trust_client.set(true);
        crate::agent::folder_trust::resolve_and_record(&repo_path, Some(&remote), false);
        let sid = acp::SessionId::new("sess-reprompt");
        let (mut handle, _tx, _cmd_rx) = make_live_session_handle(&sid, None);
        handle.info.cwd = repo_path.to_string_lossy().to_string();
        agent.insert_resident(&sid, handle);
        agent.maybe_spawn_interactive_trust_prompt(&sid, &repo_path, Some(&remote));
        assert!(
            matches!(
                tokio::time::timeout(std::time::Duration::from_secs(2), gw_rx.recv()).await,
                Ok(Some(xai_acp_lib::AcpClientMessage::ExtMethod(_)))
            ),
            "first prompt must emit a request"
        );
        agent.maybe_spawn_interactive_trust_prompt(&sid, &repo_path, Some(&remote));
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(200), gw_rx.recv())
                .await
                .is_err(),
            "a prompted workspace must be suppressed before untrust"
        );
        let _ = tokio::time::timeout(
            std::time::Duration::from_millis(200),
            agent.execute_hooks_action(&sid, HooksAction::Untrust),
        )
        .await;
        agent.maybe_spawn_interactive_trust_prompt(&sid, &repo_path, Some(&remote));
        assert!(
            matches!(
                tokio::time::timeout(std::time::Duration::from_secs(2), gw_rx.recv()).await,
                Ok(Some(xai_acp_lib::AcpClientMessage::ExtMethod(_)))
            ),
            "after untrust clears the dedup, the workspace must be promptable again"
        );
    });
}
/// The request-encoding advertisement is read per turn, so a poll must carry it:
/// turning the proxy flag off has to stop compression before the next `/new` or restart.
#[tokio::test]
#[serial_test::serial]
#[serial_test::serial(remote_sig_disarm)]
async fn polled_settings_apply_refreshes_accept_request_encodings() {
    use xai_grok_config_types::RemoteRequestEncoding;
    use xai_grok_sampler::RequestCompression;
    let _env = crate::env::EnvVarGuard::remove("GROK_REQUEST_COMPRESSION");
    let agent = build_minimal_agent_for_tests();
    let proxy = agent.cfg.borrow().endpoints.proxy_url();
    let mut stored = crate::util::config::RemoteSettings::default();
    stored.accept_request_encodings = vec![RemoteRequestEncoding::Zstd];
    crate::util::config::cache_remote_accept_request_encodings(
        &proxy,
        &stored.accept_request_encodings,
    );
    agent.cfg.borrow_mut().remote_settings = Some(stored);
    assert_eq!(
        crate::util::config::request_compression_for_url(&proxy),
        RequestCompression::Zstd
    );
    agent.apply_polled_settings(
        crate::util::config::RemoteSettings::default(),
        Some(vec![RemoteRequestEncoding::Zstd]),
    );
    assert_eq!(
        crate::util::config::request_compression_for_url(&proxy),
        RequestCompression::None,
        "a poll that no longer advertises zstd must disarm compression"
    );
    assert!(
        agent
            .cfg
            .borrow()
            .remote_settings
            .as_ref()
            .is_some_and(|s| s.accept_request_encodings.is_empty()),
        "the stored copy must match so a later re-apply cannot re-arm it"
    );
}
/// `--cli-chat-proxy-base-url` points `cfg.endpoints` away from the disk config and the
/// post-auth fetch reads `/v1/settings` from `cfg.endpoints`: the advertisement must be
/// keyed under that origin, the one the poll and the model routes also use.
#[tokio::test]
#[serial_test::serial]
#[serial_test::serial(remote_sig_disarm)]
async fn settings_apply_keys_the_advertisement_under_the_configured_proxy() {
    use xai_grok_config_types::RemoteRequestEncoding;
    use xai_grok_sampler::RequestCompression;
    let _env = crate::env::EnvVarGuard::remove("GROK_REQUEST_COMPRESSION");
    let agent = build_minimal_agent_for_tests();
    let flag_proxy = "http://localhost:20016/v1";
    {
        let mut cfg = agent.cfg.borrow_mut();
        cfg.endpoints.cli_chat_proxy_base_url = Some(flag_proxy.to_owned());
        cfg.remote_settings = Some(crate::util::config::RemoteSettings {
            accept_request_encodings: vec![RemoteRequestEncoding::Zstd],
            ..Default::default()
        });
    }
    agent.on_remote_settings_changed();
    assert_eq!(
        crate::util::config::request_compression_for_url(flag_proxy),
        RequestCompression::Zstd,
        "the proxy that served the settings must be the one compressed toward"
    );
    let prod = crate::env::PROD_CLI_CHAT_PROXY_BASE_URL;
    assert_eq!(
        crate::util::config::request_compression_for_url(prod),
        RequestCompression::None,
        "{prod} did not serve these settings"
    );
    crate::util::config::cache_remote_accept_request_encodings(flag_proxy, &[]);
}
/// A poll response that straddles a full reapply carries an older server view: when the
/// reapply withdrew the advertisement mid-fetch, the poll must skip rather than re-arm it.
#[tokio::test]
#[serial_test::serial]
#[serial_test::serial(remote_sig_disarm)]
async fn polled_settings_apply_skips_when_the_advertisement_changed_mid_fetch() {
    use xai_grok_config_types::RemoteRequestEncoding;
    use xai_grok_sampler::RequestCompression;
    let _env = crate::env::EnvVarGuard::remove("GROK_REQUEST_COMPRESSION");
    let agent = build_minimal_agent_for_tests();
    let proxy = agent.cfg.borrow().endpoints.proxy_url();
    let mut advertised = crate::util::config::RemoteSettings::default();
    advertised.accept_request_encodings = vec![RemoteRequestEncoding::Zstd];
    let pre_fetch = Some(vec![RemoteRequestEncoding::Zstd]);
    agent.cfg.borrow_mut().remote_settings = Some(crate::util::config::RemoteSettings::default());
    crate::util::config::cache_remote_accept_request_encodings(&proxy, &[]);
    agent.apply_polled_settings(advertised, pre_fetch);
    assert_eq!(
        crate::util::config::request_compression_for_url(&proxy),
        RequestCompression::None,
        "a stale poll must not re-arm an advertisement a full reapply withdrew"
    );
    assert!(
        agent
            .cfg
            .borrow()
            .remote_settings
            .as_ref()
            .is_some_and(|s| s.accept_request_encodings.is_empty()),
        "the mid-fetch writer's store must win over the stale poll result"
    );
}
/// A poll apply must never fabricate `remote_settings` from scratch.
/// The full-refresh owners key their retry and gating on `is_none()`, so absence must stay observable.
#[tokio::test]
async fn polled_settings_apply_never_fabricates_settings() {
    let agent = build_minimal_agent_for_tests();
    agent.cfg.borrow_mut().remote_settings = None;
    agent.apply_polled_settings(crate::util::config::RemoteSettings::default(), None);
    assert!(
        agent.cfg.borrow().remote_settings.is_none(),
        "a poll must leave absent remote_settings absent"
    );
}
mod direct_hub_cloud_removed {
    use super::super::{DIRECT_HUB_CLOUD_REMOVED_MSG, reject_direct_hub_cloud_meta};
    use crate::agent::config::HubConfig;
    fn assert_direct_hub_error(err: xai_acp_lib::acp::Error) {
        assert_eq!(
            err.data.as_ref(),
            Some(&serde_json::Value::String(
                DIRECT_HUB_CLOUD_REMOVED_MSG.to_string()
            )),
            "error data must be the exact D8 message, got: {err:?}"
        );
        assert_eq!(
            err.code,
            xai_acp_lib::acp::ErrorCode::InvalidParams,
            "must be invalid_params, got: {err:?}"
        );
    }
    #[test]
    fn cloud_server_id_meta_is_hard_error() {
        let meta = serde_json::json!({ "x.ai/cloud_server_id": "srv-123" });
        let err = reject_direct_hub_cloud_meta(meta.as_object()).expect_err("must reject");
        assert_direct_hub_error(err);
    }
    #[test]
    fn cloud_server_id_null_still_present_is_hard_error() {
        let meta = serde_json::json!({ "x.ai/cloud_server_id": null });
        let err = reject_direct_hub_cloud_meta(meta.as_object()).expect_err("must reject");
        assert_direct_hub_error(err);
    }
    #[test]
    fn cloud_server_id_with_gateway_meta_still_hard_error() {
        let meta = serde_json::json!({
            "x.ai/cloud_server_id": "srv-legacy",
            "envId": "env-1",
            "x.ai/cloud_existing_workspace": {
                "server_id": "ws-1",
                "cwd": "/workspace"
            }
        });
        let err = reject_direct_hub_cloud_meta(meta.as_object()).expect_err("Direct stamp wins");
        assert_direct_hub_error(err);
    }
    #[test]
    fn absent_or_empty_meta_ok() {
        assert!(reject_direct_hub_cloud_meta(None).is_ok());
        assert!(reject_direct_hub_cloud_meta(serde_json::json!({}).as_object()).is_ok());
        assert!(
            reject_direct_hub_cloud_meta(
                serde_json::json!({
                    "envId": "env-1"
                })
                .as_object()
            )
            .is_ok()
        );
        assert!(
            reject_direct_hub_cloud_meta(
                serde_json::json!({
                    "x.ai/cloud_existing_workspace": {
                        "server_id": "ws-1",
                        "cwd": "/workspace"
                    }
                })
                .as_object()
            )
            .is_ok()
        );
    }
    #[test]
    fn hub_url_gating_matrix() {
        let with_url = HubConfig {
            url: Some("wss://hub.example/ws".into()),
        };
        let without_url = HubConfig { url: None };
        let blank = HubConfig {
            url: Some("   ".into()),
        };
        assert!(with_url.is_enabled());
        assert!(!without_url.is_enabled());
        assert!(!blank.is_enabled());
    }
    #[test]
    fn hub_config_is_url_only_workspace_default() {
        let json = serde_json::to_value(HubConfig {
            url: Some("wss://hub.example/ws".into()),
        })
        .expect("serialize");
        let obj = json.as_object().expect("object");
        assert_eq!(
            obj.keys().collect::<Vec<_>>(),
            vec!["url"],
            "HubConfig must only serialize url (no proxy-mode fields)"
        );
        let from_legacy: HubConfig = serde_json::from_value(serde_json::json!({
            "url": "wss://hub.example/ws",
            "workspace_mode": "remote",
            "send_turn_hooks": false,
        }))
        .expect("ignore unknown fields");
        assert_eq!(from_legacy.url.as_deref(), Some("wss://hub.example/ws"));
    }
}
mod soft_default_settings_emit {
    use super::*;
    #[tokio::test]
    async fn emit_settings_update_carries_permission_mode_from_cfg() {
        use crate::agent::config::Config as AgentConfig;
        use xai_grok_login::{AuthManager, GrokComConfig};
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let temp_dir = tempfile::tempdir().unwrap();
                let auth_manager = std::sync::Arc::new(AuthManager::new(
                    temp_dir.path(),
                    GrokComConfig::default(),
                ));
                let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
                let gateway = GatewaySender::new(tx);
                let cfg = AgentConfig {
                    remote_settings: Some(crate::util::config::RemoteSettings {
                        permission_mode: Some("always-approve".into()),
                        slash_command_tags: Some(
                            [("workflows".to_string(), "new".to_string())]
                                .into_iter()
                                .collect(),
                        ),
                        ..Default::default()
                    }),
                    ..Default::default()
                };
                let agent = MvpAgent::new(gateway, &cfg, auth_manager, None, None)
                    .expect("valid test config");
                agent.cfg.borrow_mut().remote_settings = cfg.remote_settings.clone();
                agent.emit_settings_update_notification();
                let msg = rx.try_recv().expect("settings/update must be emitted");
                let xai_acp_lib::AcpClientMessage::ExtNotification(args) = msg else {
                    panic!("expected ExtNotification, got {msg:?}");
                };
                assert_eq!(args.request.method.as_ref(), "x.ai/settings/update");
                let params: serde_json::Value =
                    serde_json::from_str(args.request.params.get()).expect("parse params");
                assert_eq!(
                    params.get("permission_mode").and_then(|v| v.as_str()),
                    Some("always-approve"),
                    "post-auth emit must carry remote permission_mode for first session"
                );
                assert_eq!(
                    params
                        .get("slash_command_tags")
                        .and_then(|v| v.get("workflows"))
                        .and_then(|v| v.as_str()),
                    Some("new"),
                    "post-auth emit must carry remote slash_command_tags"
                );
                let _ = args.response_tx.send(Ok(()));
            })
            .await;
    }
}
#[test]
fn subagent_rate_limit_max_attempts_resolution_precedence() {
    for (config_toml, remote, env, expected) in [
        (Some(3), Some(5), Some(7), 7),
        (Some(3), Some(5), None, 3),
        (None, Some(5), None, 5),
        (None, None, None, 8),
        (None, None, Some(100), 32),
        (Some(50), None, None, 32),
        (None, Some(99), None, 32),
    ] {
        assert_eq!(
            resolve_subagent_rate_limit_max_attempts(config_toml, remote, env),
            expected,
            "config={config_toml:?} remote={remote:?} env={env:?}"
        );
    }
}
#[test]
fn subagent_rate_limit_max_attempts_env_is_parsed_leniently() {
    for (input, expected) in [
        (None, None),
        (Some(""), None),
        (Some("   "), None),
        (Some("abc"), None),
        (Some("-1"), None),
        (Some("99999999999"), None),
        (Some(" 5 "), Some(5)),
    ] {
        assert_eq!(
            parse_subagent_rate_limit_max_attempts(input),
            expected,
            "input={input:?}"
        );
    }
}
#[cfg(feature = "dhat-heap")]
mod dhat_soak;
/// A leader multiplexes many clients behind one `initialize`, so the answer has to travel with the session.
/// Without the session-meta read, one terminal with the row off decides for every other terminal sharing the leader.
/// Silence means off, since the payload costs a git discovery and three round trips.
#[test]
fn session_meta_outranks_the_client_that_started_the_process() {
    let says_nothing = || {
        acp::InitializeRequest::new(acp::ProtocolVersion::V1).client_capabilities(
            acp::ClientCapabilities::new()
                .fs(acp::FileSystemCapabilities::new())
                .terminal(false),
        )
    };
    let wants_a_row = |meta: Option<acp::Meta>, init: acp::InitializeRequest| {
        MvpAgent::resolve_status_line_capability(meta.as_ref(), &init)
    };
    let on = init_advertising_status_line(true);
    let off = init_advertising_status_line(false);
    assert!(
        wants_a_row(Some(status_line_meta(true)), off),
        "a leader that wants a row outranks the client that started the process"
    );
    assert!(
        !wants_a_row(Some(status_line_meta(false)), on),
        "a `/minimal` client attaching to a leader a full-screen pager started \
         was charged for a row it cannot draw"
    );
    assert!(
        wants_a_row(None, init_advertising_status_line(true)),
        "with no leader the client that initialized is the client that asked"
    );
    assert!(!wants_a_row(None, init_advertising_status_line(false)));
    assert!(
        !wants_a_row(Some(acp::Meta::new()), says_nothing()),
        "a leader that injected nothing leaves a silent client off"
    );
    assert!(!wants_a_row(None, says_nothing()));
}
#[tokio::test(flavor = "current_thread")]
async fn an_attach_that_draws_a_row_switches_it_on_and_asks_for_a_fill() {
    let agent = build_minimal_agent_for_tests();
    let session_id = acp::SessionId::new("status-line-attach");
    let (cmd_tx, mut commands) =
        tokio::sync::mpsc::unbounded_channel::<crate::session::SessionCommand>();
    let mut handle = make_test_handle("test-model", false, None);
    handle.cmd_tx = cmd_tx;
    let row = handle.client_caps.status_line.clone();
    agent.insert_resident(&session_id, handle);
    let init = init_advertising_status_line(false);
    agent.attach_status_line(&session_id, Some(&status_line_meta(false)), &init);
    assert!(
        !row.load(std::sync::atomic::Ordering::Relaxed),
        "an attach that cannot draw a row switched it on"
    );
    assert!(
        commands.try_recv().is_err(),
        "an attach that cannot draw a row asked the actor to build one"
    );
    agent.attach_status_line(&session_id, Some(&status_line_meta(true)), &init);
    assert!(
        row.load(std::sync::atomic::Ordering::Relaxed),
        "the attach left the row off, so the emitter wakes and builds nothing"
    );
    assert!(
        matches!(
            commands.try_recv(),
            Ok(crate::session::SessionCommand::EmitStatusSnapshot)
        ),
        "the attach never asked for a snapshot, so the transient row never fills"
    );
}
/// A resident session outlives the client that drew its row, and the emitter re-reads the flag on every wake.
/// A latch that only ever rose would keep building payloads for a row nobody paints.
/// Driven through the real disconnect, not the setter, since the wiring is the part that can rot.
#[test]
fn a_disconnect_switches_the_row_off_and_the_next_attach_switches_it_on() {
    run_local_for_bridge_test(|| async {
        let agent = build_minimal_agent_for_tests();
        let sid = acp::SessionId::new("sess-status-line-busy");
        let (handle, _tx, rx) = make_live_session_handle(&sid, None);
        let row = handle.client_caps.status_line.clone();
        agent.insert_resident(&sid, handle);
        let _actor = spawn_fake_actor(rx, true);
        let init = init_advertising_status_line(true);
        agent.attach_status_line(&sid, Some(&status_line_meta(true)), &init);
        assert!(row.load(std::sync::atomic::Ordering::Relaxed));
        drive_disconnect_many(&agent, &[&sid]).await;
        assert!(
            agent.is_resident(&sid),
            "the busy session must stay resident"
        );
        assert!(
            !row.load(std::sync::atomic::Ordering::Relaxed),
            "the last client that could draw the row is gone, so the agent is \
             still assembling payloads nobody paints"
        );
        agent.attach_status_line(&sid, Some(&status_line_meta(true)), &init);
        assert!(
            row.load(std::sync::atomic::Ordering::Relaxed),
            "the row has to come back with the next client"
        );
    });
}
fn status_line_meta(enabled: bool) -> acp::Meta {
    let mut meta = acp::Meta::new();
    meta.insert(
        xai_grok_status_line::CLIENT_STATUS_LINE_META.to_string(),
        serde_json::json!(enabled),
    );
    meta
}
fn init_advertising_status_line(enabled: bool) -> acp::InitializeRequest {
    let mut meta = serde_json::Map::new();
    meta.insert(
        xai_grok_status_line::STATUS_LINE_CAPABILITY.to_string(),
        serde_json::json!(enabled),
    );
    acp::InitializeRequest::new(acp::ProtocolVersion::V1).client_capabilities(
        acp::ClientCapabilities::new()
            .fs(acp::FileSystemCapabilities::new())
            .terminal(false)
            .meta(meta),
    )
}
fn echo_session_meta(enabled: bool) -> acp::Meta {
    let mut meta = acp::Meta::new();
    meta.insert(
        crate::session::CLIENT_USER_MESSAGE_ECHO_META.to_string(),
        serde_json::json!(enabled),
    );
    meta
}
fn init_advertising_user_message_echo(enabled: bool) -> acp::InitializeRequest {
    let mut meta = serde_json::Map::new();
    meta.insert(
        crate::session::USER_MESSAGE_ECHO_CAPABILITY.to_string(),
        serde_json::json!(enabled),
    );
    acp::InitializeRequest::new(acp::ProtocolVersion::V1).client_capabilities(
        acp::ClientCapabilities::new()
            .fs(acp::FileSystemCapabilities::new())
            .terminal(false)
            .meta(meta),
    )
}
#[test]
fn user_message_echo_session_meta_outranks_the_client_that_started_the_process() {
    let says_nothing = || {
        acp::InitializeRequest::new(acp::ProtocolVersion::V1).client_capabilities(
            acp::ClientCapabilities::new()
                .fs(acp::FileSystemCapabilities::new())
                .terminal(false),
        )
    };
    let wanted = |meta: Option<acp::Meta>, init: acp::InitializeRequest| {
        MvpAgent::resolve_user_message_echo_capability(meta.as_ref(), &init)
    };
    assert!(wanted(
        Some(echo_session_meta(true)),
        init_advertising_user_message_echo(false)
    ));
    assert!(!wanted(
        Some(echo_session_meta(false)),
        init_advertising_user_message_echo(true)
    ));
    assert!(wanted(None, init_advertising_user_message_echo(true)));
    assert!(!wanted(None, init_advertising_user_message_echo(false)));
    assert!(!wanted(Some(acp::Meta::new()), says_nothing()));
    assert!(!wanted(None, says_nothing()));
}

/// Regression test for RefCell borrow across `.await` in `spawn_and_register_session`:
/// while `spawn_session_on_thread(...).await` is pending, concurrent ACP requests (e.g. model
/// reload calling `self.cfg.borrow_mut()`) must succeed without panicking.
#[tokio::test(flavor = "current_thread")]
#[serial_test::parallel]
async fn spawn_and_register_session_releases_cfg_borrow_before_await() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let agent = build_minimal_agent_for_tests();
            agent.set_auth_method(acp::AuthMethodId::new("cached_token"));
            let temp_dir = tempfile::tempdir().expect("temp session cwd");
            let cwd = xai_grok_paths::AbsPathBuf::new(temp_dir.path().to_path_buf())
                .expect("absolute temp session cwd");
            let session_id = acp::SessionId::new("cfg-borrow-across-await-session");
            let session_info = SessionInfo {
                id: session_id.clone(),
                cwd: cwd.as_str().to_owned(),
            };
            let model_id = agent.models_manager.current_model_id();
            let mut options =
                chat_session_spawn_options(session_info, cwd.clone(), None, None, model_id, false);
            options.is_chat_kind = false;
            // Pre-completed envrc so the only pending `.await` inside spawn_and_register_session
            // is `spawn_session_on_thread(...).await`.
            options.envrc = Some(xai_grok_workspace::envrc::spawn_envrc_load(
                cwd.as_path().to_path_buf(),
                false,
            ));
            let init = acp::InitializeRequest::new(acp::ProtocolVersion::V1).client_capabilities(
                acp::ClientCapabilities::new()
                    .fs(acp::FileSystemCapabilities::new())
                    .terminal(false),
            );

            let spawn_fut = agent.spawn_and_register_session(&init, options, None);
            tokio::pin!(spawn_fut);
            let mut pending_polls = 0usize;
            let result = std::future::poll_fn(|cx| {
                let poll = std::future::Future::poll(spawn_fut.as_mut(), cx);
                if poll.is_pending() {
                    pending_polls += 1;
                    let guard = agent.cfg.try_borrow_mut().expect(
                        "spawn_and_register_session must not hold a self.cfg borrow across .await",
                    );
                    drop(guard);
                }
                poll
            })
            .await;

            assert!(
                pending_polls > 0,
                "spawn_session_on_thread should yield Pending at least once"
            );
            result.expect("session spawns cleanly");
            agent.remove_session(&session_id);
        })
        .await;
}

/// End-to-end regression test for resuming legacy (`<memory-context>`) and v2 (`<memory>` +
/// `<memory-context>`) sessions: retired cross-session memory blocks must be stripped before
/// persistence, first sampled request, and subsequent compaction, while strictly preserving
/// custom system instructions and `<agent-memory>...</agent-memory>`.
#[tokio::test(flavor = "current_thread")]
async fn resumed_legacy_and_v2_memory_blocks_are_stripped_from_requests_and_compaction() {
    use axum::Router;
    use axum::body::Bytes;
    use axum::response::IntoResponse;
    use axum::response::sse::{Event, KeepAlive, Sse};
    use axum::routing::post;
    use serde_json::{Value, json};
    use xai_grok_sampling_types::conversation::ConversationItem;

    fn summary_sse_events() -> Vec<Event> {
        [
            json!({
                "type": "message_start",
                "message": {
                    "id": "msg_compact", "type": "message", "role": "assistant",
                    "content": [], "model": "mock-resume-model", "stop_reason": null,
                    "usage": {"input_tokens": 10, "output_tokens": 0}
                }
            }),
            json!({ "type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""} }),
            json!({ "type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "<summary>\n## Overview\nThe user resumed a prior coding session and asked a follow-up question after an initial investigation turn.\n\n## Key Details\n- Completed the initial investigation into the session persistence and prompt assembly flow and recorded the agreed approach.\n- Verified that custom system instructions and subagent frontmatter memory remain intact across session resume and compaction.\n- Confirmed that all retired cross-session memory sections and manifests were omitted before request building and summarization.\n- Ready to continue the follow-up implementation and verification work cleanly without repeating any completed steps.\n</summary>"} }),
            json!({ "type": "content_block_stop", "index": 0 }),
            json!({ "type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 5} }),
            json!({ "type": "message_stop" }),
        ]
        .into_iter()
        .map(|ev| Event::default().data(ev.to_string()))
        .collect()
    }

    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let captured_bodies: std::sync::Arc<std::sync::Mutex<Vec<Value>>> =
                std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let sink = captured_bodies.clone();
            let app = Router::new().route(
                "/v1/messages",
                post(move |body: Bytes| {
                    let sink = sink.clone();
                    async move {
                        let parsed: Value = serde_json::from_slice(&body).expect("json body");
                        sink.lock().unwrap().push(parsed);
                        let events = summary_sse_events()
                            .into_iter()
                            .map(Ok::<_, std::convert::Infallible>);
                        Sse::new(futures_util::stream::iter(events))
                            .keep_alive(KeepAlive::default())
                            .into_response()
                    }
                }),
            );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind mock server");
            let addr = listener.local_addr().expect("mock addr");
            let server_task = tokio::spawn(async move {
                axum::serve(listener, app).await.unwrap();
            });
            let mock_base_url = format!("http://{addr}/v1");

            let agent_memory_block = "<agent-memory>\nMemory directory: /repo/.mlx-agent/agent-memory/reviewer\n\nKeep reviewer convention.\n</agent-memory>";
            let custom_instruction = "CUSTOM_ORG_RULE: always preserve this instruction.";

            let cases: Vec<(&str, Vec<ConversationItem>, Vec<&str>)> = vec![
                (
                    "legacy",
                    vec![
                        ConversationItem::system(format!(
                            "Base system prompt.\n\n{custom_instruction}\n\n{agent_memory_block}\n\n<memory-context>\n## Relevant Memory from Past Sessions\n\n### Result 1 (score: 0.90, source: daily)\n**File:** memory/2026-01-01.md (lines 1-3)\n```\nLEGACY_RETIRED_SNIPPET\n```\n\n</memory-context>"
                        )),
                        ConversationItem::session_prefix("<user_info>OS: macos</user_info>"),
                        ConversationItem::user("<user_query>\nfirst question\n</user_query>"),
                        ConversationItem::assistant("first answer"),
                        ConversationItem::system_reminder(
                            "<system-reminder>\n## Active TODOs\n- keep-me\n\n<memory-context>\n## Relevant Memory from Past Sessions\n\nLEGACY_USER_REMINDER_SNIPPET\n</memory-context>\n</system-reminder>",
                        ),
                        ConversationItem::system_reminder(
                            "<system-reminder>\n<memory-context>\n## Relevant Memory from Past Sessions\n\nLEGACY_ONLY_MEMORY_REMINDER\n</memory-context>\n</system-reminder>",
                        ),
                        ConversationItem::user("<user_query>\nfollow-up question\n</user_query>"),
                        ConversationItem::assistant("follow-up answer"),
                    ],
                    vec![
                        "<memory-context>",
                        "</memory-context>",
                        "LEGACY_RETIRED_SNIPPET",
                        "LEGACY_USER_REMINDER_SNIPPET",
                        "LEGACY_ONLY_MEMORY_REMINDER",
                    ],
                ),
                (
                    "v2",
                    vec![
                        ConversationItem::system(format!(
                            "<work_policy>\nFollow user instructions.\n</work_policy>\n\n<memory>\nMemory is a user-controlled filesystem knowledge base of what earlier sessions learned.\nV2_RETIRED_INSTRUCTIONS\n</memory>\n\n{custom_instruction}\n\n{agent_memory_block}\n\n<memory-context>\n## Global memory manifest\n**Scope root:** `/tmp/global`\n\nV2_RETIRED_MANIFEST\n</memory-context>"
                        )),
                        ConversationItem::session_prefix("<user_info>OS: macos</user_info>"),
                        ConversationItem::user("<user_query>\nfirst question\n</user_query>"),
                        ConversationItem::assistant("first answer"),
                        ConversationItem::system_reminder(
                            "<system-reminder>\n## Files You Edited\n- src/main.rs\n</system-reminder>\n\n<memory-context>\n## Global memory manifest\n**Scope root:** `/tmp/global`\n\nV2_USER_COMPACT_MANIFEST\n</memory-context>",
                        ),
                        ConversationItem::user("<user_query>\nfollow-up question\n</user_query>"),
                        ConversationItem::assistant("follow-up answer"),
                    ],
                    vec![
                        "<memory>",
                        "</memory>",
                        "<memory-context>",
                        "</memory-context>",
                        "V2_RETIRED_INSTRUCTIONS",
                        "V2_RETIRED_MANIFEST",
                        "V2_USER_COMPACT_MANIFEST",
                    ],
                ),
            ];

            for (label, fixture_history, forbidden) in cases {
                captured_bodies.lock().unwrap().clear();
                let agent = build_minimal_agent_for_tests();
                agent.start_subagent_coordinator();
                agent.set_auth_method(acp::AuthMethodId::new("api_key"));
                {
                    let mut sc = agent.sampling_config.borrow_mut();
                    sc.base_url = mock_base_url.clone();
                    sc.api_key = Some("test-api-key".into());
                    sc.model = "mock-resume-model".into();
                    sc.api_backend = xai_grok_sampling_types::ApiBackend::Messages;
                    sc.context_window = 256_000;
                }
                let temp_dir = tempfile::tempdir().expect("temp session cwd");
                let cwd = xai_grok_paths::AbsPathBuf::new(temp_dir.path().to_path_buf())
                    .expect("absolute temp session cwd");
                let session_id = acp::SessionId::new(format!(
                    "resume-sanitize-{label}-{}",
                    uuid::Uuid::new_v4()
                ));
                let session_info = SessionInfo {
                    id: session_id.clone(),
                    cwd: cwd.as_str().to_owned(),
                };
                let mut options = chat_session_spawn_options(
                    session_info.clone(),
                    cwd,
                    None,
                    None,
                    acp::ModelId::new("mock-resume-model"),
                    false,
                );
                options.is_chat_kind = false;
                options.chat_history = fixture_history;
                let init = acp::InitializeRequest::new(acp::ProtocolVersion::V1)
                    .client_capabilities(
                        acp::ClientCapabilities::new()
                            .fs(acp::FileSystemCapabilities::new())
                            .terminal(false),
                    );

                agent
                    .spawn_and_register_session(&init, options, None)
                    .await
                    .unwrap_or_else(|e| panic!("{label}: resume spawn failed: {e:?}"));
                let handle = agent
                    .resident_handle(&session_id)
                    .expect("resumed session registered");

                // 1. Verify persisted history & system prompt on disk omit retired memory.
                let session_dir = crate::session::persistence::session_dir(&session_info);
                let persisted_jsonl = std::fs::read_to_string(session_dir.join("chat_history.jsonl"))
                    .expect("persisted chat_history.jsonl");
                for needle in &forbidden {
                    assert!(
                        !persisted_jsonl.contains(needle),
                        "{label}: persisted chat_history.jsonl still contains {needle}"
                    );
                }
                assert!(
                    persisted_jsonl.contains(custom_instruction),
                    "{label}: persisted history lost custom instruction"
                );
                assert!(
                    persisted_jsonl.contains("Keep reviewer convention."),
                    "{label}: persisted history lost <agent-memory>"
                );

                // 2. Verify first sampled request omits retired memory and preserves custom + <agent-memory>.
                let first_req = handle
                    .chat_state_handle
                    .build_request(vec![], None, "conv".into(), "req1".into())
                    .await
                    .expect("first sampled request");
                let first_req_text: String = first_req
                    .items
                    .iter()
                    .map(|item| item.text_content())
                    .collect::<Vec<_>>()
                    .join("\n---\n");
                for needle in &forbidden {
                    assert!(
                        !first_req_text.contains(needle),
                        "{label}: first sampled request still contains {needle}"
                    );
                }
                assert!(
                    first_req_text.contains(custom_instruction),
                    "{label}: first sampled request lost custom instruction"
                );
                assert!(
                    first_req_text.contains(agent_memory_block),
                    "{label}: first sampled request lost <agent-memory>"
                );

                // 3. Trigger real compaction and verify both compaction request and post-compaction history.
                let (compact_tx, compact_rx) = tokio::sync::oneshot::channel();
                handle
                    .cmd_tx
                    .send(crate::session::SessionCommand::CompactSession {
                        respond_to: compact_tx,
                    })
                    .expect("send CompactSession");
                tokio::time::timeout(std::time::Duration::from_secs(15), compact_rx)
                    .await
                    .expect("compaction completes in time")
                    .expect("compaction ack received")
                    .unwrap_or_else(|e| panic!("{label}: compaction failed: {e:?}"));

                let bodies = captured_bodies.lock().unwrap().clone();
                assert!(
                    !bodies.is_empty(),
                    "{label}: compaction should send summarization request"
                );
                let compact_req_serialized = serde_json::to_string(&bodies).unwrap();
                for needle in &forbidden {
                    assert!(
                        !compact_req_serialized.contains(needle),
                        "{label}: compaction request still contains {needle}"
                    );
                }
                assert!(
                    compact_req_serialized.contains(custom_instruction),
                    "{label}: compaction request lost custom instruction"
                );
                assert!(
                    compact_req_serialized.contains("Keep reviewer convention."),
                    "{label}: compaction request lost <agent-memory>"
                );

                let post_compact_req = handle
                    .chat_state_handle
                    .build_request(vec![], None, "conv".into(), "req2".into())
                    .await
                    .expect("post-compaction request");
                let post_compact_text: String = post_compact_req
                    .items
                    .iter()
                    .map(|item| item.text_content())
                    .collect::<Vec<_>>()
                    .join("\n---\n");
                for needle in &forbidden {
                    assert!(
                        !post_compact_text.contains(needle),
                        "{label}: post-compaction request still contains {needle}"
                    );
                }
                assert!(
                    post_compact_text.contains(custom_instruction),
                    "{label}: post-compaction history lost custom instruction"
                );
                assert!(
                    post_compact_text.contains(agent_memory_block),
                    "{label}: post-compaction history lost <agent-memory>"
                );

                agent.remove_session(&session_id);
                let _ = std::fs::remove_dir_all(&session_dir);
            }

            server_task.abort();
        })
        .await;
}
