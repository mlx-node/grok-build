use xai_grok_sampling_types::conversation::ConversationItem;

use super::support::{build_actor, running_task_stub};
use crate::session::SwitchContextWindow;
use crate::session::compaction_config::AsyncCompactionCache;

const SWITCH_TARGET_LABEL: &str = "Aurora";

fn head_text(conv: &[ConversationItem]) -> String {
    let Some(ConversationItem::System(sys)) = conv.first() else {
        panic!(
            "conversation must start with a System item, got {:?}",
            conv.first()
        );
    };
    sys.content.as_ref().to_owned()
}

#[tokio::test(flavor = "current_thread")]
async fn model_switch_relabels_live_agent_and_system_head() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (actor, _gateway_rx) = build_actor().await;
            actor.chat_state_handle.replace_conversation(vec![
                ConversationItem::system("spawn-time prompt"),
                ConversationItem::user("hi"),
            ]);

            actor
                .handle_set_session_model(crate::session::SessionModelSwitch {
                    sampling_config: xai_grok_sampler::SamplerConfig {
                        model: "switch-target".to_owned(),
                        context_window: 256_000,
                        ..xai_grok_sampler::SamplerConfig::default()
                    },
                    model_key: xai_acp_lib::acp::ModelId::new("switch-target"),
                    use_concise: false,
                    is_family_switch: false,
                    apply_prompt_override: true,
                    skip_prompt_rewrite: false,
                    auto_compact_threshold_percent: 85,
                    system_prompt_label: SWITCH_TARGET_LABEL.to_owned(),
                    context_window_selection: SwitchContextWindow::Set(None),
                    supported_context_windows: Vec::new(),
                })
                .await
                .expect("model switch succeeds");

            let conv = actor.chat_state_handle.get_conversation().await;
            let head = head_text(&conv);
            assert!(
                head.contains(SWITCH_TARGET_LABEL),
                "system head must render the new model's label, got: {head:.120}"
            );
            let agent = actor.agent.borrow();
            assert_eq!(
                SWITCH_TARGET_LABEL,
                agent.prompt_context().system_prompt_label
            );
            assert_eq!(agent.system_prompt(), head);
            assert_eq!(2, conv.len(), "the switch swaps only the head");
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn relabel_skipped_mid_turn_keeps_prefire_cache() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (actor, _gateway_rx) = build_actor().await;
            actor.compaction.prefire.store(AsyncCompactionCache {
                note1: "NOTE1".to_owned(),
                prefix_len: 1,
                fingerprint: 42,
                model_slug: "switch-target".to_owned(),
                pass1_latency_ms: 5,
            });
            actor.state.lock().await.running_task = Some(running_task_stub("running"));

            actor
                .relabel_agent_system_prompt(SWITCH_TARGET_LABEL.to_owned())
                .await;

            assert!(
                actor.compaction.prefire.has_cache(),
                "a skipped relabel must not drop a prefire built on the still-live prompt"
            );
            assert_eq!(
                xai_grok_agent::DEFAULT_SYSTEM_PROMPT_LABEL,
                actor.agent.borrow().prompt_context().system_prompt_label
            );
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn zero_turn_rebuild_renders_switch_target_label() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (actor, _gateway_rx) = build_actor().await;

            actor
                .handle_rebuild_agent_for_definition(
                    xai_grok_agent::AgentDefinition::default_grok_build(),
                    SWITCH_TARGET_LABEL.to_owned(),
                )
                .await
                .expect("zero-turn rebuild succeeds");

            let conv = actor.chat_state_handle.get_conversation().await;
            let head = head_text(&conv);
            assert!(
                head.contains(SWITCH_TARGET_LABEL),
                "rebuilt head must render the new model's label, got: {head:.120}"
            );
            let agent = actor.agent.borrow();
            assert_eq!(
                SWITCH_TARGET_LABEL,
                agent.prompt_context().system_prompt_label
            );
            assert_eq!(agent.system_prompt(), head);
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn model_switch_preserves_human_rules_in_system_head() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (gateway_tx, _gateway_rx) =
                tokio::sync::mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
            let (persistence_tx, _persistence_rx) = tokio::sync::mpsc::unbounded_channel();
            let actor =
                super::support::create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await;
            let rules = "Always run unit tests before replying.";
            *actor.human_rules.lock().unwrap() = Some(std::sync::Arc::from(rules));
            let actor = std::sync::Arc::new(actor);
            actor.chat_state_handle.replace_conversation(vec![
                ConversationItem::system(
                    crate::agent::mvp_agent::system_prompt::append_human_rules(
                        "spawn-time prompt",
                        rules,
                    ),
                ),
                ConversationItem::user("hi"),
            ]);

            actor
                .handle_set_session_model(crate::session::SessionModelSwitch {
                    sampling_config: xai_grok_sampler::SamplerConfig {
                        model: "switch-target".to_owned(),
                        context_window: 256_000,
                        ..xai_grok_sampler::SamplerConfig::default()
                    },
                    model_key: xai_acp_lib::acp::ModelId::new("switch-target"),
                    use_concise: false,
                    is_family_switch: false,
                    apply_prompt_override: true,
                    skip_prompt_rewrite: false,
                    auto_compact_threshold_percent: 85,
                    system_prompt_label: SWITCH_TARGET_LABEL.to_owned(),
                    context_window_selection: SwitchContextWindow::Set(None),
                    supported_context_windows: Vec::new(),
                })
                .await
                .expect("model switch succeeds");

            let conv = actor.chat_state_handle.get_conversation().await;
            let head = head_text(&conv);
            assert!(
                head.contains(SWITCH_TARGET_LABEL),
                "system head must render the new model's label, got: {head:.120}"
            );
            let expected = crate::agent::mvp_agent::system_prompt::append_human_rules(
                actor.agent.borrow().system_prompt(),
                rules,
            );
            assert_eq!(
                head, expected,
                "model switch must preserve <human_rules> after relabeling"
            );
            assert_eq!(
                head.matches("<human_rules>").count(),
                1,
                "<human_rules> must appear exactly once"
            );
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn zero_turn_rebuild_preserves_human_rules_in_system_head() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (gateway_tx, _gateway_rx) =
                tokio::sync::mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
            let (persistence_tx, _persistence_rx) = tokio::sync::mpsc::unbounded_channel();
            let actor =
                super::support::create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await;
            let rules = "Work workspace rules block.";
            *actor.human_rules.lock().unwrap() = Some(std::sync::Arc::from(rules));
            let actor = std::sync::Arc::new(actor);

            actor
                .handle_rebuild_agent_for_definition(
                    xai_grok_agent::AgentDefinition::default_grok_build(),
                    SWITCH_TARGET_LABEL.to_owned(),
                )
                .await
                .expect("zero-turn rebuild succeeds");

            let conv = actor.chat_state_handle.get_conversation().await;
            let head = head_text(&conv);
            let expected = crate::agent::mvp_agent::system_prompt::append_human_rules(
                actor.agent.borrow().system_prompt(),
                rules,
            );
            assert_eq!(
                head, expected,
                "zero-turn rebuild must preserve <human_rules>"
            );
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
#[serial_test::serial]
async fn concise_model_switch_preserves_human_rules_and_syncs_system_prompt_file() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (gateway_tx, _gateway_rx) =
                tokio::sync::mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
            let (persistence_tx, _persistence_rx) = tokio::sync::mpsc::unbounded_channel();
            let mut actor =
                super::support::create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await;
            let unique = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            actor.session_info.id = xai_acp_lib::acp::SessionId::new(format!(
                "concise-rules-{unique}"
            ));
            let session_dir = crate::session::persistence::session_dir(&actor.session_info);
            let rules = "Keep diffs minimal and always verify with cargo test.";
            *actor.human_rules.lock().unwrap() = Some(std::sync::Arc::from(rules));
            let actor = std::sync::Arc::new(actor);
            actor.chat_state_handle.replace_conversation(vec![
                ConversationItem::system(
                    crate::agent::mvp_agent::system_prompt::append_human_rules(
                        "spawn-time prompt",
                        rules,
                    ),
                ),
                ConversationItem::user("hi"),
            ]);

            actor
                .handle_set_session_model(crate::session::SessionModelSwitch {
                    sampling_config: xai_grok_sampler::SamplerConfig {
                        model: "concise-target".to_owned(),
                        context_window: 256_000,
                        ..xai_grok_sampler::SamplerConfig::default()
                    },
                    model_key: xai_acp_lib::acp::ModelId::new("concise-target"),
                    use_concise: true,
                    is_family_switch: false,
                    apply_prompt_override: true,
                    skip_prompt_rewrite: false,
                    auto_compact_threshold_percent: 85,
                    system_prompt_label: SWITCH_TARGET_LABEL.to_owned(),
                    context_window_selection: SwitchContextWindow::Set(None),
                    supported_context_windows: Vec::new(),
                })
                .await
                .expect("concise model switch succeeds");

            let conv = actor.chat_state_handle.get_conversation().await;
            let head = head_text(&conv);
            let expected = crate::agent::mvp_agent::system_prompt::append_human_rules(
                xai_grok_agent::prompt::template::COMPACT_SYSTEM_PROMPT,
                rules,
            );
            let persisted = crate::session::acp_session::load_system_prompt(&actor.session_info);
            let _ = std::fs::remove_dir_all(&session_dir);

            assert_eq!(
                head, expected,
                "switching to a concise model must preserve <human_rules> on the system head"
            );
            assert_eq!(
                persisted.as_deref(),
                Some(expected.as_str()),
                "system_prompt.txt must mirror the effective concise prompt"
            );
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
#[serial_test::serial]
async fn replace_system_prompt_clears_cached_human_rules_across_model_switch() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (gateway_tx, _gateway_rx) =
                tokio::sync::mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
            let (persistence_tx, _persistence_rx) = tokio::sync::mpsc::unbounded_channel();
            let mut actor =
                super::support::create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await;
            let unique = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            actor.session_info.id = xai_acp_lib::acp::SessionId::new(format!(
                "replace-clears-rules-{unique}"
            ));
            let session_dir = crate::session::persistence::session_dir(&actor.session_info);
            let shared_handle_rules = std::sync::Arc::clone(&actor.human_rules);
            *actor.human_rules.lock().unwrap() = Some(std::sync::Arc::from("WORK_RULE"));
            let actor = std::sync::Arc::new(actor);
            actor.chat_state_handle.replace_conversation(vec![
                ConversationItem::system(
                    crate::agent::mvp_agent::system_prompt::append_human_rules(
                        "spawn-time prompt",
                        "WORK_RULE",
                    ),
                ),
                ConversationItem::user("hi"),
            ]);

            actor
                .handle_replace_system_prompt("FULL_OVERRIDE".to_owned())
                .await;

            assert!(
                actor.human_rules.lock().unwrap().is_none(),
                "replacing the live system prompt must clear cached human_rules"
            );
            assert!(
                shared_handle_rules.lock().unwrap().is_none(),
                "shared SessionHandle view of human_rules must clear in lockstep"
            );
            let conv_after_replace = actor.chat_state_handle.get_conversation().await;
            assert_eq!(head_text(&conv_after_replace), "FULL_OVERRIDE");

            actor
                .handle_set_session_model(crate::session::SessionModelSwitch {
                    sampling_config: xai_grok_sampler::SamplerConfig {
                        model: "switch-target".to_owned(),
                        context_window: 256_000,
                        ..xai_grok_sampler::SamplerConfig::default()
                    },
                    model_key: xai_acp_lib::acp::ModelId::new("switch-target"),
                    use_concise: false,
                    is_family_switch: false,
                    apply_prompt_override: true,
                    skip_prompt_rewrite: false,
                    auto_compact_threshold_percent: 85,
                    system_prompt_label: SWITCH_TARGET_LABEL.to_owned(),
                    context_window_selection: SwitchContextWindow::Set(None),
                    supported_context_windows: Vec::new(),
                })
                .await
                .expect("full model switch succeeds");

            let full_head = head_text(&actor.chat_state_handle.get_conversation().await);

            actor
                .handle_set_session_model(crate::session::SessionModelSwitch {
                    sampling_config: xai_grok_sampler::SamplerConfig {
                        model: "concise-target".to_owned(),
                        context_window: 256_000,
                        ..xai_grok_sampler::SamplerConfig::default()
                    },
                    model_key: xai_acp_lib::acp::ModelId::new("concise-target"),
                    use_concise: true,
                    is_family_switch: false,
                    apply_prompt_override: true,
                    skip_prompt_rewrite: false,
                    auto_compact_threshold_percent: 85,
                    system_prompt_label: SWITCH_TARGET_LABEL.to_owned(),
                    context_window_selection: SwitchContextWindow::Set(None),
                    supported_context_windows: Vec::new(),
                })
                .await
                .expect("concise model switch succeeds");

            let concise_head = head_text(&actor.chat_state_handle.get_conversation().await);
            let _ = std::fs::remove_dir_all(&session_dir);

            assert!(
                !full_head.contains("WORK_RULE") && !full_head.contains("<human_rules>"),
                "full model switch after replace_system_prompt must not revive old WORK_RULE"
            );
            assert_eq!(
                concise_head,
                xai_grok_agent::prompt::template::COMPACT_SYSTEM_PROMPT,
                "concise model switch after replace_system_prompt must not revive old WORK_RULE"
            );
        })
        .await;
}
