use std::{
    cell::RefCell,
    collections::HashMap,
    io,
    pin::Pin,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    task::{Context, Poll},
    time::Duration,
};

use futures::{AsyncRead, AsyncWrite};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader},
    sync::{Notify, oneshot},
};
use tokio_util::compat::{TokioAsyncReadCompatExt as _, TokioAsyncWriteCompatExt as _};

use crate::acp::{self, Agent as _, Client as _};

fn run_local<F: std::future::Future<Output = ()>>(fut: F) {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(async {
            tokio::task::LocalSet::new().run_until(fut).await;
        });
}

// ── 1. Model types, Session responses, and JSON null tolerance ──

#[test]
fn model_id_traits_and_serde() {
    let from_str: acp::ModelId = "grok-4".into();
    let from_string: acp::ModelId = String::from("grok-4").into();
    let from_arc: acp::ModelId = Arc::<str>::from("grok-4").into();
    let from_new = acp::ModelId::new("grok-4");

    assert_eq!(from_str, from_string);
    assert_eq!(from_str, from_arc);
    assert_eq!(from_str, from_new);
    assert_eq!(from_str.to_string(), "grok-4");
    assert_eq!(&*from_str, "grok-4");
    assert_eq!(from_str.as_ref(), "grok-4");

    let mut map = HashMap::new();
    map.insert(from_str.clone(), 1_u32);
    assert_eq!(map.get(&from_new), Some(&1));

    let json = serde_json::to_value(&from_str).expect("serialize ModelId");
    assert_eq!(json, json!("grok-4"));
    let decoded: acp::ModelId = serde_json::from_value(json).expect("deserialize ModelId");
    assert_eq!(decoded, from_str);
}

#[test]
fn session_responses_wire_json_with_models_config_options_and_meta() {
    let mut meta = acp::Meta::new();
    meta.insert("x.ai/custom".into(), json!(true));

    let model_info = acp::ModelInfo::new("grok-4", "Grok 4")
        .description("Fast reasoning model")
        .meta(meta.clone());
    let model_state = acp::SessionModelState::new("grok-4", vec![model_info]).meta(meta.clone());
    let modes = acp::SessionModeState::new(
        acp::SessionModeId::new("code"),
        vec![acp::SessionMode::new(
            acp::SessionModeId::new("code"),
            "Code",
        )],
    );
    let config_opt = acp::SessionConfigOption::select(
        "model",
        "Model",
        "grok-4",
        vec![acp::SessionConfigSelectOption::new("grok-4", "Grok 4")],
    );

    // NewSessionResponse
    let new_resp = acp::NewSessionResponse::new("sess-1")
        .modes(modes.clone())
        .models(model_state.clone())
        .config_options(vec![config_opt.clone()])
        .meta(meta.clone());
    let new_json = serde_json::to_value(&new_resp).expect("serialize NewSessionResponse");
    assert_eq!(new_json.get("sessionId"), Some(&json!("sess-1")));
    assert_eq!(
        new_json.get("models").and_then(|m| m.get("currentModelId")),
        Some(&json!("grok-4"))
    );
    assert_eq!(
        new_json
            .get("models")
            .and_then(|m| m.get("availableModels"))
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(|m| m.get("modelId")),
        Some(&json!("grok-4"))
    );
    assert!(new_json.get("configOptions").is_some());
    assert!(new_json.get("modes").is_some());
    assert_eq!(new_json.get("_meta"), Some(&json!({ "x.ai/custom": true })));
    let new_decoded: acp::NewSessionResponse =
        serde_json::from_value(new_json).expect("deserialize NewSessionResponse");
    assert_eq!(new_decoded, new_resp);
    // Required `sessionId` rejects null.
    assert!(serde_json::from_value::<acp::NewSessionResponse>(Value::Null).is_err());

    // LoadSessionResponse
    let load_resp = acp::LoadSessionResponse::new()
        .modes(modes.clone())
        .models(model_state.clone())
        .config_options(vec![config_opt.clone()])
        .meta(meta.clone());
    let load_json = serde_json::to_value(&load_resp).expect("serialize LoadSessionResponse");
    assert_eq!(
        load_json
            .get("models")
            .and_then(|m| m.get("currentModelId")),
        Some(&json!("grok-4"))
    );
    assert!(load_json.get("configOptions").is_some());
    assert_eq!(
        load_json.get("_meta"),
        Some(&json!({ "x.ai/custom": true }))
    );
    let load_decoded: acp::LoadSessionResponse =
        serde_json::from_value(load_json).expect("deserialize LoadSessionResponse");
    assert_eq!(load_decoded, load_resp);

    // ResumeSessionResponse
    let resume_resp = acp::ResumeSessionResponse::new()
        .modes(modes)
        .models(model_state)
        .config_options(vec![config_opt])
        .meta(meta);
    let resume_json = serde_json::to_value(&resume_resp).expect("serialize ResumeSessionResponse");
    assert_eq!(
        resume_json
            .get("models")
            .and_then(|m| m.get("currentModelId")),
        Some(&json!("grok-4"))
    );
    assert!(resume_json.get("configOptions").is_some());
    assert_eq!(
        resume_json.get("_meta"),
        Some(&json!({ "x.ai/custom": true }))
    );
    let resume_decoded: acp::ResumeSessionResponse =
        serde_json::from_value(resume_json).expect("deserialize ResumeSessionResponse");
    assert_eq!(resume_decoded, resume_resp);
}

#[test]
fn defaultable_compat_responses_accept_null_without_swallowing_option_null() {
    fn assert_null_tolerant<T>()
    where
        T: Default + serde::de::DeserializeOwned + serde::Serialize + PartialEq + std::fmt::Debug,
    {
        assert_eq!(
            serde_json::from_value::<T>(Value::Null).expect("null -> default"),
            T::default()
        );
        assert_eq!(
            serde_json::from_value::<T>(json!({})).expect("{} -> default"),
            T::default()
        );
        assert_eq!(
            serde_json::from_str::<T>("null").expect("str null -> default"),
            T::default()
        );
        assert_eq!(
            serde_json::to_value(T::default()).expect("default -> {}"),
            json!({})
        );
        // Option<T> must still deserialize `null` as `None`.
        assert_eq!(
            serde_json::from_value::<Option<T>>(Value::Null).expect("Option<T> null -> None"),
            None
        );
        assert_eq!(
            serde_json::from_value::<acp::MaybeUndefined<T>>(Value::Null)
                .expect("MaybeUndefined<T> null -> Null"),
            acp::MaybeUndefined::Null
        );
        // Invalid scalar payloads must still fail.
        for bad in [json!(false), json!(42), json!("invalid")] {
            assert!(serde_json::from_value::<T>(bad).is_err());
        }
    }

    assert_null_tolerant::<acp::LoadSessionResponse>();
    assert_null_tolerant::<acp::ResumeSessionResponse>();
    assert_null_tolerant::<acp::SetSessionModelResponse>();
}

#[test]
fn agent_method_names_include_legacy_session_set_model() {
    assert_eq!(acp::AGENT_METHOD_NAMES.initialize, "initialize");
    assert_eq!(acp::AGENT_METHOD_NAMES.authenticate, "authenticate");
    assert_eq!(acp::AGENT_METHOD_NAMES.logout, "logout");
    assert_eq!(acp::AGENT_METHOD_NAMES.session_new, "session/new");
    assert_eq!(acp::AGENT_METHOD_NAMES.session_load, "session/load");
    assert_eq!(acp::AGENT_METHOD_NAMES.session_list, "session/list");
    assert_eq!(acp::AGENT_METHOD_NAMES.session_resume, "session/resume");
    assert_eq!(acp::AGENT_METHOD_NAMES.session_close, "session/close");
    assert_eq!(acp::AGENT_METHOD_NAMES.session_set_mode, "session/set_mode");
    assert_eq!(
        acp::AGENT_METHOD_NAMES.session_set_model,
        "session/set_model"
    );
    assert_eq!(
        acp::AGENT_METHOD_NAMES.session_set_config_option,
        "session/set_config_option"
    );
    assert_eq!(acp::AGENT_METHOD_NAMES.session_prompt, "session/prompt");
    assert_eq!(acp::AGENT_METHOD_NAMES.session_cancel, "session/cancel");
}

// ── 2-8. End-to-end connection and wire protocol tests ──

struct MockAgent {
    model: Rc<RefCell<String>>,
    client_conn: Rc<RefCell<Option<acp::AgentSideConnection>>>,
    ext_notifications: Rc<RefCell<Vec<(String, Value)>>>,
    init_calls: Rc<RefCell<usize>>,
    init_barrier: Option<(Arc<AtomicUsize>, Arc<Notify>)>,
    prompt_gate: Option<Arc<Notify>>,
    prompt_seen: Option<Arc<Notify>>,
    drop_flag: Option<Arc<AtomicBool>>,
}

impl Drop for MockAgent {
    fn drop(&mut self) {
        if let Some(flag) = &self.drop_flag {
            flag.store(true, Ordering::SeqCst);
        }
    }
}

#[async_trait::async_trait(?Send)]
impl acp::Agent for MockAgent {
    async fn initialize(
        &self,
        _args: acp::InitializeRequest,
    ) -> acp::Result<acp::InitializeResponse> {
        *self.init_calls.borrow_mut() += 1;
        if let Some((arrived, release)) = &self.init_barrier {
            arrived.fetch_add(1, Ordering::SeqCst);
            release.notified().await;
        }
        Ok(acp::InitializeResponse::new(acp::ProtocolVersion::V1))
    }

    async fn authenticate(
        &self,
        _args: acp::AuthenticateRequest,
    ) -> acp::Result<acp::AuthenticateResponse> {
        Ok(acp::AuthenticateResponse::new())
    }

    async fn new_session(
        &self,
        _args: acp::NewSessionRequest,
    ) -> acp::Result<acp::NewSessionResponse> {
        let cur = self.model.borrow().clone();
        Ok(
            acp::NewSessionResponse::new("sess-1").models(acp::SessionModelState::new(
                acp::ModelId::new(cur.clone()),
                vec![acp::ModelInfo::new(cur, "Mock Model")],
            )),
        )
    }

    async fn load_session(
        &self,
        _args: acp::LoadSessionRequest,
    ) -> acp::Result<acp::LoadSessionResponse> {
        let cur = self.model.borrow().clone();
        Ok(
            acp::LoadSessionResponse::new().models(acp::SessionModelState::new(
                acp::ModelId::new(cur.clone()),
                vec![acp::ModelInfo::new(cur, "Mock Model")],
            )),
        )
    }

    async fn resume_session(
        &self,
        _args: acp::ResumeSessionRequest,
    ) -> acp::Result<acp::ResumeSessionResponse> {
        let cur = self.model.borrow().clone();
        Ok(
            acp::ResumeSessionResponse::new().models(acp::SessionModelState::new(
                acp::ModelId::new(cur.clone()),
                vec![acp::ModelInfo::new(cur, "Mock Model")],
            )),
        )
    }

    async fn set_session_model(
        &self,
        args: acp::SetSessionModelRequest,
    ) -> acp::Result<acp::SetSessionModelResponse> {
        *self.model.borrow_mut() = args.model_id.0.to_string();
        Ok(acp::SetSessionModelResponse::new())
    }

    async fn prompt(&self, args: acp::PromptRequest) -> acp::Result<acp::PromptResponse> {
        if let Some(seen) = &self.prompt_seen {
            seen.notify_one();
        }
        if let Some(gate) = &self.prompt_gate {
            gate.notified().await;
            return Ok(acp::PromptResponse::new(acp::StopReason::EndTurn));
        }

        let client = self
            .client_conn
            .borrow()
            .clone()
            .expect("client_conn installed");

        // Emit 25 sequential session/update notifications in strict order.
        for i in 0..25 {
            client
                .session_notification(acp::SessionNotification::new(
                    args.session_id.clone(),
                    acp::SessionUpdate::AgentMessageChunk(acp::ContentChunk::new(
                        acp::ContentBlock::Text(acp::TextContent::new(format!("chunk-{i}"))),
                    )),
                ))
                .await?;
        }

        // Send a reverse ext_notification and ext_method while prompt is in flight.
        let ext_payload = serde_json::value::to_raw_value(&json!({ "phase": "mid-turn" }))
            .expect("raw")
            .into();
        client
            .ext_notification(acp::ExtNotification::new("x.ai/turn/progress", ext_payload))
            .await?;

        let reverse_req_payload = serde_json::value::to_raw_value(&json!({ "ask": "confirm" }))
            .expect("raw")
            .into();
        let reverse_resp = client
            .ext_method(acp::ExtRequest::new(
                "x.ai/client/echo",
                reverse_req_payload,
            ))
            .await?;
        let echoed: Value = serde_json::from_str(reverse_resp.0.get()).expect("json");
        assert_eq!(echoed.get("echo"), Some(&json!("confirm")));

        // Reverse permission request while prompt is still in flight.
        let perm = client
            .request_permission(acp::RequestPermissionRequest::new(
                args.session_id,
                acp::ToolCallUpdate::new("tc-1", acp::ToolCallUpdateFields::new()),
                vec![],
            ))
            .await?;
        assert!(matches!(
            perm.outcome,
            acp::RequestPermissionOutcome::Cancelled
        ));

        Ok(acp::PromptResponse::new(acp::StopReason::EndTurn))
    }

    async fn cancel(&self, _args: acp::CancelNotification) -> acp::Result<()> {
        Ok(())
    }

    async fn ext_method(&self, args: acp::ExtRequest) -> acp::Result<acp::ExtResponse> {
        if &*args.method == "x.ai/error/not_found" {
            return Err(acp::Error::resource_not_found(Some(
                "file:///missing.rs".into(),
            )));
        }
        assert_eq!(&*args.method, "x.ai/session/info");
        let raw = serde_json::value::to_raw_value(&json!({
            "model": self.model.borrow().clone(),
        }))
        .expect("raw");
        Ok(acp::ExtResponse::new(raw.into()))
    }

    async fn ext_notification(&self, args: acp::ExtNotification) -> acp::Result<()> {
        let val: Value = serde_json::from_str(args.params.get()).expect("json");
        self.ext_notifications
            .borrow_mut()
            .push((args.method.to_string(), val));
        Ok(())
    }
}

struct MockClient {
    events: Rc<RefCell<Vec<String>>>,
    ext_notifications: Rc<RefCell<Vec<(String, Value)>>>,
}

#[async_trait::async_trait(?Send)]
impl acp::Client for MockClient {
    async fn request_permission(
        &self,
        _args: acp::RequestPermissionRequest,
    ) -> acp::Result<acp::RequestPermissionResponse> {
        self.events.borrow_mut().push("permission".into());
        Ok(acp::RequestPermissionResponse::new(
            acp::RequestPermissionOutcome::Cancelled,
        ))
    }

    async fn session_notification(&self, args: acp::SessionNotification) -> acp::Result<()> {
        if let acp::SessionUpdate::AgentMessageChunk(chunk) = args.update
            && let acp::ContentBlock::Text(text) = chunk.content
        {
            self.events.borrow_mut().push(text.text);
        }
        Ok(())
    }

    async fn ext_method(&self, args: acp::ExtRequest) -> acp::Result<acp::ExtResponse> {
        assert_eq!(&*args.method, "x.ai/client/echo");
        let val: Value = serde_json::from_str(args.params.get()).expect("json");
        let raw = serde_json::value::to_raw_value(&json!({
            "echo": val.get("ask").cloned().unwrap_or(Value::Null),
        }))
        .expect("raw");
        Ok(acp::ExtResponse::new(raw.into()))
    }

    async fn ext_notification(&self, args: acp::ExtNotification) -> acp::Result<()> {
        let val: Value = serde_json::from_str(args.params.get()).expect("json");
        self.events
            .borrow_mut()
            .push(format!("ext:{}", args.method));
        self.ext_notifications
            .borrow_mut()
            .push((args.method.to_string(), val));
        Ok(())
    }
}

#[test]
fn e2e_agent_and_client_side_connections_model_ext_prompt_fifo_and_errors() {
    run_local(async {
        let (c2a_client, c2a_agent) = tokio::io::duplex(1024 * 1024);
        let (a2c_agent, a2c_client) = tokio::io::duplex(1024 * 1024);

        let agent_model = Rc::new(RefCell::new("mlx-qwen".to_string()));
        let agent_client_slot = Rc::new(RefCell::new(None));
        let agent_ext_notifs = Rc::new(RefCell::new(Vec::new()));
        let init_calls = Rc::new(RefCell::new(0));
        let agent = MockAgent {
            model: Rc::clone(&agent_model),
            client_conn: Rc::clone(&agent_client_slot),
            ext_notifications: Rc::clone(&agent_ext_notifs),
            init_calls: Rc::clone(&init_calls),
            init_barrier: None,
            prompt_gate: None,
            prompt_seen: None,
            drop_flag: None,
        };

        let (agent_conn, agent_io) = acp::AgentSideConnection::new(
            agent,
            a2c_agent.compat_write(),
            c2a_agent.compat(),
            |fut| {
                tokio::task::spawn_local(fut);
            },
        );
        *agent_client_slot.borrow_mut() = Some(agent_conn.clone());
        let agent_task = tokio::task::spawn_local(agent_io);

        let client_events = Rc::new(RefCell::new(Vec::new()));
        let client_ext_notifs = Rc::new(RefCell::new(Vec::new()));
        let client = MockClient {
            events: Rc::clone(&client_events),
            ext_notifications: Rc::clone(&client_ext_notifs),
        };
        let (client_conn, client_io) = acp::ClientSideConnection::new(
            client,
            c2a_client.compat_write(),
            a2c_client.compat(),
            |fut| {
                tokio::task::spawn_local(fut);
            },
        );
        let client_task = tokio::task::spawn_local(client_io);

        // 1. Initialize + repeated initialize on the same connection (leader daemon pattern).
        let init1 = client_conn
            .initialize(acp::InitializeRequest::new(acp::ProtocolVersion::V1))
            .await
            .expect("init1");
        assert_eq!(init1.protocol_version, acp::ProtocolVersion::V1);
        let init2 = client_conn
            .initialize(acp::InitializeRequest::new(acp::ProtocolVersion::V1))
            .await
            .expect("init2");
        assert_eq!(init2.protocol_version, acp::ProtocolVersion::V1);

        // 2. session/new returns `models` compat field.
        let new_resp = client_conn
            .new_session(acp::NewSessionRequest::new("/tmp"))
            .await
            .expect("new_session");
        assert_eq!(new_resp.session_id, acp::SessionId::new("sess-1"));
        assert_eq!(
            new_resp.models.as_ref().map(|m| &m.current_model_id),
            Some(&acp::ModelId::new("mlx-qwen"))
        );

        // Repeat initialize even AFTER a non-initialize request (leader reconnect).
        let init3 = client_conn
            .initialize(acp::InitializeRequest::new(acp::ProtocolVersion::V1))
            .await
            .expect("init3");
        assert_eq!(init3.protocol_version, acp::ProtocolVersion::V1);
        assert_eq!(*init_calls.borrow(), 3);

        // 3. session/set_model updates agent state and propagates to load_session & resume_session.
        client_conn
            .set_session_model(acp::SetSessionModelRequest::new("sess-1", "mlx-llama"))
            .await
            .expect("set_session_model");
        let load_resp = client_conn
            .load_session(acp::LoadSessionRequest::new("sess-1", "/tmp"))
            .await
            .expect("load_session");
        assert_eq!(
            load_resp.models.as_ref().map(|m| &m.current_model_id),
            Some(&acp::ModelId::new("mlx-llama"))
        );
        let resume_resp = client_conn
            .resume_session(acp::ResumeSessionRequest::new("sess-1", "/tmp"))
            .await
            .expect("resume_session");
        assert_eq!(
            resume_resp.models.as_ref().map(|m| &m.current_model_id),
            Some(&acp::ModelId::new("mlx-llama"))
        );

        // 4. Client -> Agent ExtRequest & ExtNotification (unprefixed in Rust).
        let info_resp = client_conn
            .ext_method(acp::ExtRequest::new(
                "x.ai/session/info",
                serde_json::value::to_raw_value(&json!({}))
                    .expect("raw")
                    .into(),
            ))
            .await
            .expect("ext_method");
        let info_val: Value = serde_json::from_str(info_resp.0.get()).expect("json");
        assert_eq!(info_val.get("model"), Some(&json!("mlx-llama")));

        client_conn
            .ext_notification(acp::ExtNotification::new(
                "x.ai/client/ping",
                serde_json::value::to_raw_value(&json!({ "n": 7 }))
                    .expect("raw")
                    .into(),
            ))
            .await
            .expect("ext_notification");

        // 5. Error::resource_not_found preserves code and data over the wire.
        let err = client_conn
            .ext_method(acp::ExtRequest::new(
                "x.ai/error/not_found",
                serde_json::value::to_raw_value(&json!({}))
                    .expect("raw")
                    .into(),
            ))
            .await
            .expect_err("expected resource_not_found error");
        assert_eq!(err.code, acp::ErrorCode::ResourceNotFound);
        assert_eq!(err.data, Some(json!({ "uri": "file:///missing.rs" })));

        // 6. Concurrent prompt + 25 FIFO session/update + reverse ext + reverse request_permission.
        let prompt_resp = client_conn
            .prompt(acp::PromptRequest::new("sess-1", vec![]))
            .await
            .expect("prompt");
        assert_eq!(prompt_resp.stop_reason, acp::StopReason::EndTurn);

        let events = client_events.borrow().clone();
        let expected: Vec<String> = (0..25)
            .map(|i| format!("chunk-{i}"))
            .chain(["ext:x.ai/turn/progress".into(), "permission".into()])
            .collect();
        assert_eq!(events, expected);
        assert_eq!(
            client_ext_notifs.borrow().as_slice(),
            &[(
                "x.ai/turn/progress".to_string(),
                json!({ "phase": "mid-turn" })
            )]
        );
        assert_eq!(
            agent_ext_notifs.borrow().as_slice(),
            &[("x.ai/client/ping".to_string(), json!({ "n": 7 }))]
        );

        drop(agent_task);
        drop(client_task);
        drop(agent_conn);
        drop(client_conn);
    });
}

#[test]
fn raw_wire_ext_prefixing_set_model_unknown_methods_and_clean_eof_while_handle_alive() {
    run_local(async {
        let (c2a_client, c2a_agent) = tokio::io::duplex(1024 * 1024);
        let (a2c_agent, a2c_client) = tokio::io::duplex(1024 * 1024);

        let agent_client_slot = Rc::new(RefCell::new(None));
        let agent_ext_notifs = Rc::new(RefCell::new(Vec::new()));
        let agent_dropped = Arc::new(AtomicBool::new(false));
        let agent = MockAgent {
            model: Rc::new(RefCell::new("grok-4".into())),
            client_conn: Rc::clone(&agent_client_slot),
            ext_notifications: Rc::clone(&agent_ext_notifs),
            init_calls: Rc::new(RefCell::new(0)),
            init_barrier: None,
            prompt_gate: None,
            prompt_seen: None,
            drop_flag: Some(Arc::clone(&agent_dropped)),
        };

        let (agent_conn, agent_io) = acp::AgentSideConnection::new(
            agent,
            a2c_agent.compat_write(),
            c2a_agent.compat(),
            |fut| {
                tokio::task::spawn_local(fut);
            },
        );
        // Intentionally hold `agent_conn` alive across peer EOF!
        *agent_client_slot.borrow_mut() = Some(agent_conn.clone());
        let agent_task = tokio::task::spawn_local(agent_io);

        let mut writer = c2a_client;
        let mut reader = BufReader::new(a2c_client);
        let mut line = String::new();

        // 1. Verify raw `session/set_model` on the wire.
        writer
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"session/set_model\",\"params\":{\"sessionId\":\"sess-1\",\"modelId\":\"grok-fast\"}}\n",
            )
            .await
            .expect("write set_model");
        line.clear();
        reader.read_line(&mut line).await.expect("read set_model");
        let set_model_resp: Value = serde_json::from_str(&line).expect("json");
        assert_eq!(set_model_resp.get("id"), Some(&json!(1)));
        assert!(set_model_resp.get("result").is_some());

        // 2. Verify raw `_x.ai/*` strips `_` on receive, while unprefixed `x.ai/*` returns -32601.
        writer
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"_x.ai/session/info\",\"params\":{}}\n",
            )
            .await
            .expect("write ext");
        line.clear();
        reader.read_line(&mut line).await.expect("read ext");
        let ext_resp: Value = serde_json::from_str(&line).expect("json");
        assert_eq!(
            ext_resp.get("result").and_then(|r| r.get("model")),
            Some(&json!("grok-fast"))
        );

        writer
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"x.ai/session/info\",\"params\":{}}\n",
            )
            .await
            .expect("write unprefixed");
        line.clear();
        reader.read_line(&mut line).await.expect("read unprefixed");
        let not_found_resp: Value = serde_json::from_str(&line).expect("json");
        assert_eq!(
            not_found_resp.get("error").and_then(|e| e.get("code")),
            Some(&json!(-32601))
        );

        // 3. Unknown non-`_` notification is ignored cleanly without killing connection.
        writer
            .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"unknown/notif\",\"params\":{}}\n")
            .await
            .expect("write unknown notif");

        // 4. Agent -> Client outbound ExtNotification prepends `_` on the wire!
        agent_conn
            .ext_notification(acp::ExtNotification::new(
                "x.ai/agent/event",
                serde_json::value::to_raw_value(&json!({ "ok": true }))
                    .expect("raw")
                    .into(),
            ))
            .await
            .expect("send agent ext_notification");
        line.clear();
        reader.read_line(&mut line).await.expect("read agent ext");
        let wire_notif: Value = serde_json::from_str(&line).expect("json");
        assert_eq!(wire_notif.get("method"), Some(&json!("_x.ai/agent/event")));
        assert_eq!(wire_notif.get("params"), Some(&json!({ "ok": true })));

        // 5. Clean EOF while `agent_conn` handle is STILL alive -> `agent_io` finishes `Ok(())`
        //    and the LocalSet inbound dispatch loop exits and drops `MockAgent`!
        drop(writer);
        let io_res = tokio::time::timeout(Duration::from_secs(5), agent_task)
            .await
            .expect("EOF should terminate agent_io promptly")
            .expect("join agent_io");
        assert!(io_res.is_ok(), "expected clean EOF Ok(()), got {io_res:?}");

        // Yield once so LocalSet finishes dropping the inbound loop task.
        tokio::task::yield_now().await;
        assert!(
            agent_dropped.load(Ordering::SeqCst),
            "LocalSet inbound loop must exit and drop agent once io_task finishes"
        );
        // `agent_conn` was intentionally kept alive until after EOF!
        drop(agent_conn);
    });
}

#[test]
fn concurrent_initialize_calls_on_same_agent_connection_both_succeed() {
    run_local(async {
        let (c2a_client, c2a_agent) = tokio::io::duplex(1024 * 1024);
        let (a2c_agent, a2c_client) = tokio::io::duplex(1024 * 1024);

        let arrived = Arc::new(AtomicUsize::new(0));
        let release = Arc::new(Notify::new());
        let init_calls = Rc::new(RefCell::new(0));
        let agent = MockAgent {
            model: Rc::new(RefCell::new("grok-4".into())),
            client_conn: Rc::new(RefCell::new(None)),
            ext_notifications: Rc::new(RefCell::new(Vec::new())),
            init_calls: Rc::clone(&init_calls),
            init_barrier: Some((Arc::clone(&arrived), Arc::clone(&release))),
            prompt_gate: None,
            prompt_seen: None,
            drop_flag: None,
        };

        let (_agent_conn, agent_io) = acp::AgentSideConnection::new(
            agent,
            a2c_agent.compat_write(),
            c2a_agent.compat(),
            |fut| {
                tokio::task::spawn_local(fut);
            },
        );
        let agent_task = tokio::task::spawn_local(agent_io);

        let mut writer = c2a_client;
        let mut reader = BufReader::new(a2c_client);

        // Send two `initialize` requests back-to-back before either completes.
        writer
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"id\":10,\"method\":\"initialize\",\"params\":{\"protocolVersion\":1}}\n\
                  {\"jsonrpc\":\"2.0\",\"id\":11,\"method\":\"initialize\",\"params\":{\"protocolVersion\":1}}\n",
            )
            .await
            .expect("write concurrent initialize");

        // Wait until both handlers are concurrently parked inside `Agent::initialize`.
        tokio::time::timeout(Duration::from_secs(5), async {
            while arrived.load(Ordering::SeqCst) < 2 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("both initialize calls should run concurrently");

        release.notify_waiters();

        let mut ids = Vec::new();
        for _ in 0..2 {
            let mut line = String::new();
            reader.read_line(&mut line).await.expect("read init resp");
            let resp: Value = serde_json::from_str(&line).expect("json");
            assert_eq!(
                resp.get("result").and_then(|r| r.get("protocolVersion")),
                Some(&json!(1))
            );
            ids.push(resp.get("id").and_then(Value::as_i64));
        }
        ids.sort();
        assert_eq!(ids, vec![Some(10), Some(11)]);
        assert_eq!(*init_calls.borrow(), 2);

        drop(writer);
        let res = tokio::time::timeout(Duration::from_secs(5), agent_task)
            .await
            .expect("eof timeout")
            .expect("join");
        assert!(res.is_ok());
    });
}

#[test]
fn dropped_caller_future_does_not_emit_cancel_request_on_wire() {
    run_local(async {
        let (c2a_client, c2a_raw) = tokio::io::duplex(1024 * 1024);
        let (a2c_raw, a2c_client) = tokio::io::duplex(1024 * 1024);

        let client = MockClient {
            events: Rc::new(RefCell::new(Vec::new())),
            ext_notifications: Rc::new(RefCell::new(Vec::new())),
        };
        let (client_conn, client_io) = acp::ClientSideConnection::new(
            client,
            c2a_client.compat_write(),
            a2c_client.compat(),
            |fut| {
                tokio::task::spawn_local(fut);
            },
        );
        let client_task = tokio::task::spawn_local(client_io);

        let mut raw_reader = BufReader::new(c2a_raw);
        let mut raw_writer = a2c_raw;

        // Spawn a request whose caller future we drop via a short timeout.
        let (dropped_tx, dropped_rx) = oneshot::channel();
        tokio::task::spawn_local({
            let client_conn = client_conn.clone();
            async move {
                let res = tokio::time::timeout(
                    Duration::from_millis(20),
                    client_conn.prompt(acp::PromptRequest::new("sess-1", vec![])),
                )
                .await;
                assert!(res.is_err(), "prompt should time out while peer holds it");
                let _ = dropped_tx.send(());
            }
        });

        // Read the `session/prompt` request on the raw wire.
        let mut line = String::new();
        raw_reader.read_line(&mut line).await.expect("read prompt");
        let prompt_msg: Value = serde_json::from_str(&line).expect("json");
        assert_eq!(prompt_msg.get("method"), Some(&json!("session/prompt")));
        let prompt_id = prompt_msg.get("id").cloned().expect("id");

        // Wait until the caller future has definitely been dropped!
        dropped_rx.await.expect("caller future dropped");
        tokio::task::yield_now().await;

        // Send a second request (`_x.ai/ping`) to flush the client's outbound wire stream.
        let second_task = tokio::task::spawn_local({
            let client_conn = client_conn.clone();
            async move {
                client_conn
                    .ext_method(acp::ExtRequest::new(
                        "x.ai/ping",
                        serde_json::value::to_raw_value(&json!({}))
                            .expect("raw")
                            .into(),
                    ))
                    .await
            }
        });

        // The very next line on the wire MUST be `_x.ai/ping`, NOT `$/cancel_request`!
        line.clear();
        raw_reader
            .read_line(&mut line)
            .await
            .expect("read second line");
        let second_msg: Value = serde_json::from_str(&line).expect("json");
        assert_eq!(
            second_msg.get("method"),
            Some(&json!("_x.ai/ping")),
            "dropping a caller future must not emit $/cancel_request; saw: {second_msg}"
        );
        let second_id = second_msg.get("id").cloned().expect("id");

        // Reply to both requests (including the earlier dropped one) cleanly.
        let reply1 = json!({
            "jsonrpc": "2.0",
            "id": prompt_id,
            "result": { "stopReason": "end_turn" }
        });
        let reply2 = json!({
            "jsonrpc": "2.0",
            "id": second_id,
            "result": { "pong": true }
        });
        raw_writer
            .write_all(format!("{reply1}\n{reply2}\n").as_bytes())
            .await
            .expect("write replies");

        let second_resp = second_task
            .await
            .expect("join second")
            .expect("second ext_method");
        let second_val: Value = serde_json::from_str(second_resp.0.get()).expect("json");
        assert_eq!(second_val.get("pong"), Some(&json!(true)));

        // Peer closes stdout -> client_io finishes cleanly even while `client_conn` is alive!
        drop(raw_writer);
        let client_res = tokio::time::timeout(Duration::from_secs(5), client_task)
            .await
            .expect("client EOF timeout")
            .expect("join client_task");
        assert!(client_res.is_ok(), "client EOF failed: {client_res:?}");
        drop(client_conn);
    });
}

#[test]
fn client_side_accepts_null_result_for_load_resume_and_set_model() {
    run_local(async {
        let (c2a_client, c2a_raw) = tokio::io::duplex(1024 * 1024);
        let (a2c_raw, a2c_client) = tokio::io::duplex(1024 * 1024);

        let client = MockClient {
            events: Rc::new(RefCell::new(Vec::new())),
            ext_notifications: Rc::new(RefCell::new(Vec::new())),
        };
        let (client_conn, client_io) = acp::ClientSideConnection::new(
            client,
            c2a_client.compat_write(),
            a2c_client.compat(),
            |fut| {
                tokio::task::spawn_local(fut);
            },
        );
        let client_task = tokio::task::spawn_local(client_io);

        // Fake peer that replies `{"jsonrpc":"2.0","id":<id>,"result":null}` to every request.
        let peer_task = tokio::task::spawn_local(async move {
            let mut reader = BufReader::new(c2a_raw);
            let mut writer = a2c_raw;
            let mut line = String::new();
            let mut methods = Vec::new();
            while reader.read_line(&mut line).await.expect("read") > 0 {
                let msg: Value = serde_json::from_str(&line).expect("json");
                let id = msg.get("id").cloned().expect("id");
                let method = msg
                    .get("method")
                    .and_then(Value::as_str)
                    .expect("method")
                    .to_owned();
                methods.push(method);
                let reply = json!({ "jsonrpc": "2.0", "id": id, "result": null });
                writer
                    .write_all(format!("{reply}\n").as_bytes())
                    .await
                    .expect("write");
                line.clear();
                if methods.len() == 3 {
                    break;
                }
            }
            methods
        });

        let load_resp = client_conn
            .load_session(acp::LoadSessionRequest::new("s1", "/tmp"))
            .await
            .expect("load_session null result");
        assert_eq!(load_resp, acp::LoadSessionResponse::default());

        let resume_resp = client_conn
            .resume_session(acp::ResumeSessionRequest::new("s1", "/tmp"))
            .await
            .expect("resume_session null result");
        assert_eq!(resume_resp, acp::ResumeSessionResponse::default());

        let set_model_resp = client_conn
            .set_session_model(acp::SetSessionModelRequest::new("s1", "grok-4"))
            .await
            .expect("set_session_model null result");
        assert_eq!(set_model_resp, acp::SetSessionModelResponse::default());

        let methods = peer_task.await.expect("peer join");
        assert_eq!(
            methods,
            vec!["session/load", "session/resume", "session/set_model"]
        );

        let res = tokio::time::timeout(Duration::from_secs(5), client_task)
            .await
            .expect("eof timeout")
            .expect("join");
        assert!(res.is_ok());
    });
}

/// `!Send` byte-stream wrapper proving `AgentSideConnection::new` and `ClientSideConnection::new`
/// accept non-`Send` `AsyncRead` / `AsyncWrite` just like `agent-client-protocol` 0.10.4.
struct NotSendStream<T> {
    inner: T,
    _not_send: Rc<()>,
}

impl<T: AsyncRead + Unpin> AsyncRead for NotSendStream<T> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().inner).poll_read(cx, buf)
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for NotSendStream<T> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().inner).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_close(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_close(cx)
    }
}

#[test]
fn connections_accept_not_send_byte_streams() {
    run_local(async {
        let (c2a_client, c2a_agent) = tokio::io::duplex(64 * 1024);
        let (a2c_agent, a2c_client) = tokio::io::duplex(64 * 1024);

        let agent = MockAgent {
            model: Rc::new(RefCell::new("grok-4".into())),
            client_conn: Rc::new(RefCell::new(None)),
            ext_notifications: Rc::new(RefCell::new(Vec::new())),
            init_calls: Rc::new(RefCell::new(0)),
            init_barrier: None,
            prompt_gate: None,
            prompt_seen: None,
            drop_flag: None,
        };
        let (_agent_conn, agent_io) = acp::AgentSideConnection::new(
            agent,
            NotSendStream {
                inner: a2c_agent.compat_write(),
                _not_send: Rc::new(()),
            },
            NotSendStream {
                inner: c2a_agent.compat(),
                _not_send: Rc::new(()),
            },
            |fut| {
                tokio::task::spawn_local(fut);
            },
        );
        let agent_task = tokio::task::spawn_local(agent_io);

        let client = MockClient {
            events: Rc::new(RefCell::new(Vec::new())),
            ext_notifications: Rc::new(RefCell::new(Vec::new())),
        };
        let (client_conn, client_io) = acp::ClientSideConnection::new(
            client,
            NotSendStream {
                inner: c2a_client.compat_write(),
                _not_send: Rc::new(()),
            },
            NotSendStream {
                inner: a2c_client.compat(),
                _not_send: Rc::new(()),
            },
            |fut| {
                tokio::task::spawn_local(fut);
            },
        );
        let client_task = tokio::task::spawn_local(client_io);

        let resp = client_conn
            .initialize(acp::InitializeRequest::new(acp::ProtocolVersion::V1))
            .await
            .expect("initialize over !Send streams");
        assert_eq!(resp.protocol_version, acp::ProtocolVersion::V1);

        drop(client_task);
        drop(agent_task);
    });
}
