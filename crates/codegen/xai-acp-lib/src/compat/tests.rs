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
    io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader},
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

// ── 9. Codex Round 1 regressions: FIFO responses, writer backpressure, EOF deadline, scalar params, legacy protocolVersion ──

struct GatedWriterState {
    allow_writes: AtomicBool,
    stalled: Notify,
    waker: std::sync::Mutex<Option<std::task::Waker>>,
}

impl GatedWriterState {
    fn new(allow_writes: bool) -> Arc<Self> {
        Arc::new(Self {
            allow_writes: AtomicBool::new(allow_writes),
            stalled: Notify::new(),
            waker: std::sync::Mutex::new(None),
        })
    }

    fn stall(&self) {
        self.allow_writes.store(false, Ordering::Release);
    }

    fn release(&self) {
        self.allow_writes.store(true, Ordering::Release);
        if let Some(waker) = self.waker.lock().expect("waker mutex").take() {
            waker.wake();
        }
    }
}

struct GatedWriter<W> {
    inner: W,
    state: Arc<GatedWriterState>,
}

impl<W: AsyncWrite + Unpin> AsyncWrite for GatedWriter<W> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        if !this.state.allow_writes.load(Ordering::Acquire) {
            *this.state.waker.lock().expect("waker mutex") = Some(cx.waker().clone());
            if !this.state.allow_writes.load(Ordering::Acquire) {
                this.state.stalled.notify_waiters();
                return Poll::Pending;
            }
        }
        Pin::new(&mut this.inner).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_close(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_close(cx)
    }
}

struct FifoPromptAgent {
    client_conn: Rc<RefCell<Option<acp::AgentSideConnection>>>,
    prompt_returned: Arc<Notify>,
}

#[async_trait::async_trait(?Send)]
impl acp::Agent for FifoPromptAgent {
    async fn initialize(
        &self,
        _args: acp::InitializeRequest,
    ) -> acp::Result<acp::InitializeResponse> {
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
        Ok(acp::NewSessionResponse::new("sess-fifo"))
    }

    async fn prompt(&self, args: acp::PromptRequest) -> acp::Result<acp::PromptResponse> {
        let client = self
            .client_conn
            .borrow()
            .clone()
            .expect("client_conn installed");

        // Synchronously enqueue 12 `session/update` notifications into `out_tx`
        // without yielding to `drive_outbound_ops`, then immediately return the
        // `prompt` response on the very same poll. Without a unified FIFO for
        // responses + notifications, the response would overtake every queued
        // notification on the wire.
        for i in 0..12 {
            let client = client.clone();
            let session_id = args.session_id.clone();
            let mut notif_fut = Box::pin(async move {
                let _ = client
                    .session_notification(acp::SessionNotification::new(
                        session_id,
                        acp::SessionUpdate::AgentMessageChunk(acp::ContentChunk::new(
                            acp::ContentBlock::Text(acp::TextContent::new(format!("fifo-{i}"))),
                        )),
                    ))
                    .await;
            });
            let _ = futures::poll!(notif_fut.as_mut());
            tokio::task::spawn_local(notif_fut);
        }

        self.prompt_returned.notify_waiters();
        Ok(acp::PromptResponse::new(acp::StopReason::EndTurn))
    }

    async fn cancel(&self, _args: acp::CancelNotification) -> acp::Result<()> {
        Ok(())
    }
}

#[test]
fn queued_session_notifications_always_precede_prompt_response_on_wire() {
    run_local(async {
        let (c2a_client, c2a_agent) = tokio::io::duplex(1024 * 1024);
        let (a2c_agent, a2c_client) = tokio::io::duplex(1024 * 1024);

        let gate = GatedWriterState::new(false);
        let client_slot = Rc::new(RefCell::new(None));
        let prompt_returned = Arc::new(Notify::new());
        let agent = FifoPromptAgent {
            client_conn: Rc::clone(&client_slot),
            prompt_returned: Arc::clone(&prompt_returned),
        };

        let (agent_conn, agent_io) = acp::AgentSideConnection::new(
            agent,
            GatedWriter {
                inner: a2c_agent.compat_write(),
                state: Arc::clone(&gate),
            },
            c2a_agent.compat(),
            |fut| {
                tokio::task::spawn_local(fut);
            },
        );
        *client_slot.borrow_mut() = Some(agent_conn.clone());
        let agent_task = tokio::task::spawn_local(agent_io);

        let mut writer = c2a_client;
        let mut reader = BufReader::new(a2c_client);

        writer
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"id\":77,\"method\":\"session/prompt\",\"params\":{\"sessionId\":\"sess-fifo\",\"prompt\":[]}}\n",
            )
            .await
            .expect("write prompt");

        // Wait until `prompt` has queued all 12 notifications and returned its
        // response while the writer is still paused.
        tokio::time::timeout(Duration::from_secs(5), prompt_returned.notified())
            .await
            .expect("prompt should return promptly");
        tokio::task::yield_now().await;

        gate.release();

        let mut received_chunks = Vec::new();
        for idx in 0..13 {
            let mut line = String::new();
            tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut line))
                .await
                .expect("read wire line timeout")
                .expect("read wire line");
            let msg: Value = serde_json::from_str(&line).expect("valid json line");
            if idx < 12 {
                assert_eq!(
                    msg.get("method"),
                    Some(&json!("session/update")),
                    "line {idx} must be session/update before prompt response; saw: {msg}"
                );
                let text = msg
                    .pointer("/params/update/content/text")
                    .and_then(Value::as_str)
                    .expect("chunk text")
                    .to_owned();
                received_chunks.push(text);
            } else {
                assert_eq!(msg.get("id"), Some(&json!(77)));
                assert_eq!(
                    msg.pointer("/result/stopReason"),
                    Some(&json!("end_turn")),
                    "prompt response must arrive strictly last; saw: {msg}"
                );
            }
        }

        let expected: Vec<String> = (0..12).map(|i| format!("fifo-{i}")).collect();
        assert_eq!(received_chunks, expected);

        drop(writer);
        let res = tokio::time::timeout(Duration::from_secs(5), agent_task)
            .await
            .expect("eof timeout")
            .expect("join");
        assert!(res.is_ok());
        drop(agent_conn);
    });
}

struct FifoClient {
    conn: Rc<RefCell<Option<acp::ClientSideConnection>>>,
}

#[async_trait::async_trait(?Send)]
impl acp::Client for FifoClient {
    async fn request_permission(
        &self,
        _args: acp::RequestPermissionRequest,
    ) -> acp::Result<acp::RequestPermissionResponse> {
        let conn = self.conn.borrow().clone().expect("conn installed");
        let payload = serde_json::value::to_raw_value(&json!({ "seq": 1 }))
            .expect("raw")
            .into();
        let mut notif_fut = Box::pin(async move {
            let _ = conn
                .ext_notification(acp::ExtNotification::new("x.ai/before-reply", payload))
                .await;
        });
        let _ = futures::poll!(notif_fut.as_mut());
        tokio::task::spawn_local(notif_fut);
        Ok(acp::RequestPermissionResponse::new(
            acp::RequestPermissionOutcome::Cancelled,
        ))
    }

    async fn session_notification(&self, _args: acp::SessionNotification) -> acp::Result<()> {
        Ok(())
    }
}

#[test]
fn client_queued_notification_precedes_handler_response_on_wire() {
    run_local(async {
        let (c2a_client, c2a_raw) = tokio::io::duplex(1024 * 1024);
        let (a2c_raw, a2c_client) = tokio::io::duplex(1024 * 1024);

        let conn_slot = Rc::new(RefCell::new(None));
        let client = FifoClient {
            conn: Rc::clone(&conn_slot),
        };
        let (client_conn, client_io) = acp::ClientSideConnection::new(
            client,
            c2a_client.compat_write(),
            a2c_client.compat(),
            |fut| {
                tokio::task::spawn_local(fut);
            },
        );
        *conn_slot.borrow_mut() = Some(client_conn.clone());
        let client_task = tokio::task::spawn_local(client_io);

        let mut raw_writer = a2c_raw;
        let mut raw_reader = BufReader::new(c2a_raw);

        raw_writer
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"id\":88,\"method\":\"session/request_permission\",\"params\":{\"sessionId\":\"s1\",\"toolCall\":{\"toolCallId\":\"tc-1\"},\"options\":[]}}\n",
            )
            .await
            .expect("write permission request");

        let mut line1 = String::new();
        tokio::time::timeout(Duration::from_secs(5), raw_reader.read_line(&mut line1))
            .await
            .expect("read line1 timeout")
            .expect("read line1");
        let msg1: Value = serde_json::from_str(&line1).expect("json1");
        assert_eq!(msg1.get("method"), Some(&json!("_x.ai/before-reply")));

        let mut line2 = String::new();
        tokio::time::timeout(Duration::from_secs(5), raw_reader.read_line(&mut line2))
            .await
            .expect("read line2 timeout")
            .expect("read line2");
        let msg2: Value = serde_json::from_str(&line2).expect("json2");
        assert_eq!(msg2.get("id"), Some(&json!(88)));
        assert!(msg2.get("result").is_some());

        drop(raw_writer);
        let res = tokio::time::timeout(Duration::from_secs(5), client_task)
            .await
            .expect("eof timeout")
            .expect("join");
        assert!(res.is_ok());
        drop(client_conn);
    });
}

struct CountingAgent {
    handled_models: Arc<AtomicUsize>,
    drop_flag: Option<Arc<AtomicBool>>,
    seen_init_versions: Rc<RefCell<Vec<acp::ProtocolVersion>>>,
}

impl Drop for CountingAgent {
    fn drop(&mut self) {
        if let Some(flag) = &self.drop_flag {
            flag.store(true, Ordering::SeqCst);
        }
    }
}

#[async_trait::async_trait(?Send)]
impl acp::Agent for CountingAgent {
    async fn initialize(
        &self,
        args: acp::InitializeRequest,
    ) -> acp::Result<acp::InitializeResponse> {
        self.seen_init_versions
            .borrow_mut()
            .push(args.protocol_version);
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
        Ok(acp::NewSessionResponse::new("sess-1"))
    }

    async fn set_session_model(
        &self,
        _args: acp::SetSessionModelRequest,
    ) -> acp::Result<acp::SetSessionModelResponse> {
        self.handled_models.fetch_add(1, Ordering::SeqCst);
        Ok(acp::SetSessionModelResponse::new())
    }

    async fn prompt(&self, _args: acp::PromptRequest) -> acp::Result<acp::PromptResponse> {
        Ok(acp::PromptResponse::new(acp::StopReason::EndTurn))
    }

    async fn cancel(&self, _args: acp::CancelNotification) -> acp::Result<()> {
        Ok(())
    }
}

#[test]
fn stalled_writer_throttles_incoming_requests_and_backpressures_notifications() {
    run_local(async {
        let (c2a_client, c2a_agent) = tokio::io::duplex(256 * 1024);
        let (a2c_agent, a2c_client) = tokio::io::duplex(256 * 1024);

        let gate = GatedWriterState::new(false);
        let handled = Arc::new(AtomicUsize::new(0));
        let agent = CountingAgent {
            handled_models: Arc::clone(&handled),
            drop_flag: None,
            seen_init_versions: Rc::new(RefCell::new(Vec::new())),
        };

        let (agent_conn, agent_io) = acp::AgentSideConnection::new(
            agent,
            GatedWriter {
                inner: a2c_agent.compat_write(),
                state: Arc::clone(&gate),
            },
            c2a_agent.compat(),
            |fut| {
                tokio::task::spawn_local(fut);
            },
        );
        let agent_task = tokio::task::spawn_local(agent_io);

        let mut writer = c2a_client;
        let mut reader = BufReader::new(a2c_client);

        // Part A: send 40 requests while writer is stalled; only a tiny bounded
        // number should execute until the writer unblocks.
        let mut batch = String::new();
        for id in 1..=40_u64 {
            batch.push_str(&format!(
                "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"method\":\"session/set_model\",\"params\":{{\"sessionId\":\"s1\",\"modelId\":\"m-{id}\"}}}}\n"
            ));
        }
        writer
            .write_all(batch.as_bytes())
            .await
            .expect("write request batch");

        tokio::time::timeout(Duration::from_secs(5), gate.stalled.notified())
            .await
            .expect("writer should stall on first response");
        tokio::time::sleep(Duration::from_millis(30)).await;

        let executed_while_stalled = handled.load(Ordering::SeqCst);
        assert!(
            (1..=6).contains(&executed_while_stalled),
            "stalled writer must throttle incoming request admission; executed={executed_while_stalled} out of 40"
        );

        gate.release();

        let mut seen_ids = Vec::new();
        for _ in 0..40 {
            let mut line = String::new();
            tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut line))
                .await
                .expect("read response timeout")
                .expect("read response");
            let resp: Value = serde_json::from_str(&line).expect("json resp");
            assert!(resp.get("result").is_some(), "expected ok resp: {resp}");
            seen_ids.push(resp.get("id").and_then(Value::as_u64).expect("u64 id"));
        }
        seen_ids.sort_unstable();
        assert_eq!(seen_ids, (1..=40).collect::<Vec<_>>());
        assert_eq!(handled.load(Ordering::SeqCst), 40);

        // Part B: stall writer again and push 600 streaming notifications; the
        // bounded outbound queue + in-flight frame budget must backpressure the sender.
        gate.stall();
        let sent_count = Arc::new(AtomicUsize::new(0));
        let sender_task = tokio::task::spawn_local({
            let agent_conn = agent_conn.clone();
            let sent_count = Arc::clone(&sent_count);
            async move {
                for i in 0..600 {
                    agent_conn
                        .session_notification(acp::SessionNotification::new(
                            "s1",
                            acp::SessionUpdate::AgentMessageChunk(acp::ContentChunk::new(
                                acp::ContentBlock::Text(acp::TextContent::new(format!("bp-{i}"))),
                            )),
                        ))
                        .await
                        .expect("send backpressured notification");
                    sent_count.fetch_add(1, Ordering::SeqCst);
                }
            }
        });

        tokio::time::timeout(Duration::from_secs(5), gate.stalled.notified())
            .await
            .expect("writer should stall on first notification");
        tokio::time::sleep(Duration::from_millis(40)).await;

        let sent_while_stalled = sent_count.load(Ordering::SeqCst);
        assert!(
            sent_while_stalled < 600,
            "stalled writer must backpressure outbound notifications; sent={sent_while_stalled}"
        );

        gate.release();

        for i in 0..600 {
            let mut line = String::new();
            tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut line))
                .await
                .expect("read notif timeout")
                .expect("read notif");
            let msg: Value = serde_json::from_str(&line).expect("json notif");
            assert_eq!(
                msg.pointer("/params/update/content/text"),
                Some(&json!(format!("bp-{i}")))
            );
        }
        tokio::time::timeout(Duration::from_secs(5), sender_task)
            .await
            .expect("sender task timeout")
            .expect("sender task join");
        assert_eq!(sent_count.load(Ordering::SeqCst), 600);

        drop(writer);
        let res = tokio::time::timeout(Duration::from_secs(5), agent_task)
            .await
            .expect("eof timeout")
            .expect("join");
        assert!(res.is_ok());
        drop(agent_conn);
    });
}

#[test]
fn blocked_writer_at_eof_terminates_within_drain_deadline_and_drops_agent() {
    run_local(async {
        let (c2a_client, c2a_agent) = tokio::io::duplex(64 * 1024);
        let (a2c_agent, _a2c_client) = tokio::io::duplex(64 * 1024);

        let gate = GatedWriterState::new(false);
        let agent_dropped = Arc::new(AtomicBool::new(false));
        let agent = CountingAgent {
            handled_models: Arc::new(AtomicUsize::new(0)),
            drop_flag: Some(Arc::clone(&agent_dropped)),
            seen_init_versions: Rc::new(RefCell::new(Vec::new())),
        };

        let drain_timeout = Duration::from_millis(100);
        let (agent_conn, agent_io) = acp::AgentSideConnection::new_with_eof_drain_timeout(
            agent,
            GatedWriter {
                inner: a2c_agent.compat_write(),
                state: Arc::clone(&gate),
            },
            c2a_agent.compat(),
            |fut| {
                tokio::task::spawn_local(fut);
            },
            drain_timeout,
        );
        let agent_task = tokio::task::spawn_local(agent_io);

        let mut writer = c2a_client;
        writer
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"session/set_model\",\"params\":{\"sessionId\":\"s1\",\"modelId\":\"m1\"}}\n",
            )
            .await
            .expect("write request");

        // Wait until the outbound write is actively blocked on the stalled writer.
        tokio::time::timeout(Duration::from_secs(5), gate.stalled.notified())
            .await
            .expect("writer should stall");

        // Close stdin (EOF) while writer stays permanently blocked AND `agent_conn`
        // handle remains alive.
        let started = tokio::time::Instant::now();
        drop(writer);

        let io_res = tokio::time::timeout(Duration::from_secs(2), agent_task)
            .await
            .expect("io_task must terminate within EOF drain deadline")
            .expect("join agent_task");
        assert!(
            io_res.is_ok(),
            "expected clean timeout termination: {io_res:?}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "expected termination near 100ms drain timeout, took {:?}",
            started.elapsed()
        );

        tokio::task::yield_now().await;
        assert!(
            agent_dropped.load(Ordering::SeqCst),
            "Agent must be dropped after EOF drain timeout even while AgentSideConnection is alive"
        );
        drop(agent_conn);
    });
}

#[test]
fn cancel_safe_line_reader_preserves_partial_lines_across_cancellation_and_eof() {
    run_local(async {
        let (mut tx, rx) = tokio::io::duplex(4096);
        let mut reader = super::connection::PeekableLineReader::new(rx.compat());
        let mut buf = Vec::new();

        // 1. Write half a line, poll once (returns Pending), drop the future
        //    (simulating `select_biased!` cancellation), then write the rest.
        tx.write_all(b"{\"part\":1")
            .await
            .expect("write first half");
        {
            let mut read_fut = Box::pin(reader.read_next_line_cancel_safe(&mut buf));
            assert!(futures::poll!(read_fut.as_mut()).is_pending());
        }
        assert_eq!(buf, b"{\"part\":1");

        tx.write_all(b",\"part\":2}\n")
            .await
            .expect("write second half");
        let n = reader
            .read_next_line_cancel_safe(&mut buf)
            .await
            .expect("read completed line");
        assert_eq!(n, b"{\"part\":1,\"part\":2}\n".len());
        assert_eq!(buf, b"{\"part\":1,\"part\":2}\n");
        buf.clear();

        // 2. Partial final line without trailing '\n', cancelled once before EOF.
        tx.write_all(b"{\"final\":true}")
            .await
            .expect("write partial final line");
        {
            let mut read_fut = Box::pin(reader.read_next_line_cancel_safe(&mut buf));
            assert!(futures::poll!(read_fut.as_mut()).is_pending());
        }
        drop(tx);

        let n = reader
            .read_next_line_cancel_safe(&mut buf)
            .await
            .expect("read partial final line at EOF");
        assert_eq!(n, b"{\"final\":true}".len());
        assert_eq!(buf, b"{\"final\":true}");
        buf.clear();

        // 3. Subsequent read at EOF returns 0.
        let eof = reader
            .read_next_line_cancel_safe(&mut buf)
            .await
            .expect("read eof");
        assert_eq!(eof, 0);

        // 4. Oversized line returns `InvalidData` without unbounded allocation.
        let (mut tx2, rx2) = tokio::io::duplex(256);
        let mut reader2 = super::connection::PeekableLineReader::new(rx2.compat());
        let mut buf2 = Vec::new();
        tx2.write_all(b"0123456789abcdef0123456789\n")
            .await
            .expect("write oversized line");
        let err = reader2
            .read_next_line_cancel_safe_with_limit(&mut buf2, 16)
            .await
            .expect_err("oversized line must fail");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);

        // 5. `peek_for_eof` detects EOF behind unread buffered bytes without dropping them.
        let (mut tx3, rx3) = tokio::io::duplex(256);
        let mut reader3 = super::connection::PeekableLineReader::new(rx3.compat());
        let mut buf3 = Vec::new();
        tx3.write_all(b"{\"queued\":1}\n")
            .await
            .expect("write queued line");
        drop(tx3);
        assert!(
            reader3.peek_for_eof().await.expect("peek_for_eof"),
            "peek_for_eof must detect EOF even behind buffered unread bytes"
        );
        let n3 = reader3
            .read_next_line_cancel_safe(&mut buf3)
            .await
            .expect("read staged line after peek_for_eof");
        assert_eq!(n3, b"{\"queued\":1}\n".len());
        assert_eq!(buf3, b"{\"queued\":1}\n");
        buf3.clear();
        assert_eq!(
            reader3
                .read_next_line_cancel_safe(&mut buf3)
                .await
                .expect("read eof after staged line"),
            0
        );
    });
}

#[test]
fn raw_wire_scalar_params_preserve_request_id_with_32602_and_32601() {
    run_local(async {
        // 1. Agent side
        let (c2a_client, c2a_agent) = tokio::io::duplex(64 * 1024);
        let (a2c_agent, a2c_client) = tokio::io::duplex(64 * 1024);

        let agent = CountingAgent {
            handled_models: Arc::new(AtomicUsize::new(0)),
            drop_flag: None,
            seen_init_versions: Rc::new(RefCell::new(Vec::new())),
        };
        let (agent_conn, agent_io) = acp::AgentSideConnection::new(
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
        let mut line = String::new();

        writer
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"id\":42,\"method\":\"session/set_model\",\"params\":\"scalar\"}\n\
                  {\"jsonrpc\":\"2.0\",\"id\":\"req-99\",\"method\":\"unknown/method\",\"params\":123}\n\
                  {\"jsonrpc\":\"2.0\",\"id\":\"ext-7\",\"method\":\"_x.ai/custom\",\"params\":true}\n\
                  {\"jsonrpc\":\"2.0\",\"id\":43,\"method\":\"session/set_model\",\"params\":{\"sessionId\":\"s1\",\"modelId\":\"ok\"}}\n",
            )
            .await
            .expect("write scalar param cases");

        // Known method -> -32602 with original integer id 42
        line.clear();
        reader.read_line(&mut line).await.expect("read resp 1");
        let resp1: Value = serde_json::from_str(&line).expect("json 1");
        assert_eq!(resp1.get("id"), Some(&json!(42)));
        assert_eq!(resp1.pointer("/error/code"), Some(&json!(-32602)));
        assert_eq!(
            resp1.pointer("/error/message"),
            Some(&json!("Invalid params"))
        );
        assert_eq!(
            resp1.pointer("/error/data"),
            Some(&json!("params must be an object or array"))
        );

        // Unknown non-`_` method -> -32601 with original string id "req-99"
        line.clear();
        reader.read_line(&mut line).await.expect("read resp 2");
        let resp2: Value = serde_json::from_str(&line).expect("json 2");
        assert_eq!(resp2.get("id"), Some(&json!("req-99")));
        assert_eq!(resp2.pointer("/error/code"), Some(&json!(-32601)));
        assert_eq!(
            resp2.pointer("/error/message"),
            Some(&json!("Method not found"))
        );

        // Extension `_` method -> -32602 with original string id "ext-7"
        line.clear();
        reader.read_line(&mut line).await.expect("read resp 3");
        let resp3: Value = serde_json::from_str(&line).expect("json 3");
        assert_eq!(resp3.get("id"), Some(&json!("ext-7")));
        assert_eq!(resp3.pointer("/error/code"), Some(&json!(-32602)));

        // Follow-up valid request still succeeds cleanly.
        line.clear();
        reader.read_line(&mut line).await.expect("read resp 4");
        let resp4: Value = serde_json::from_str(&line).expect("json 4");
        assert_eq!(resp4.get("id"), Some(&json!(43)));
        assert!(resp4.get("result").is_some());

        drop(writer);
        let res = tokio::time::timeout(Duration::from_secs(5), agent_task)
            .await
            .expect("agent eof")
            .expect("join agent");
        assert!(res.is_ok());
        drop(agent_conn);

        // 2. Client side
        let (c2a_client, c2a_raw) = tokio::io::duplex(64 * 1024);
        let (a2c_raw, a2c_client) = tokio::io::duplex(64 * 1024);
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

        let mut raw_writer = a2c_raw;
        let mut raw_reader = BufReader::new(c2a_raw);

        raw_writer
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"id\":55,\"method\":\"session/request_permission\",\"params\":\"bad\"}\n\
                  {\"jsonrpc\":\"2.0\",\"id\":\"c-88\",\"method\":\"unknown/client\",\"params\":false}\n",
            )
            .await
            .expect("write client scalar param cases");

        line.clear();
        raw_reader.read_line(&mut line).await.expect("read c1");
        let c1: Value = serde_json::from_str(&line).expect("json c1");
        assert_eq!(c1.get("id"), Some(&json!(55)));
        assert_eq!(c1.pointer("/error/code"), Some(&json!(-32602)));

        line.clear();
        raw_reader.read_line(&mut line).await.expect("read c2");
        let c2: Value = serde_json::from_str(&line).expect("json c2");
        assert_eq!(c2.get("id"), Some(&json!("c-88")));
        assert_eq!(c2.pointer("/error/code"), Some(&json!(-32601)));

        drop(raw_writer);
        let res = tokio::time::timeout(Duration::from_secs(5), client_task)
            .await
            .expect("client eof")
            .expect("join client");
        assert!(res.is_ok());
        drop(client_conn);
    });
}

#[test]
fn mixed_version_legacy_string_protocol_version_handshake() {
    run_local(async {
        // 1. Agent side receives legacy string `"protocolVersion": "1"` and maps it to V0,
        //    responding with numeric 1 (V1).
        let (c2a_client, c2a_agent) = tokio::io::duplex(64 * 1024);
        let (a2c_agent, a2c_client) = tokio::io::duplex(64 * 1024);

        let seen_versions = Rc::new(RefCell::new(Vec::new()));
        let agent = CountingAgent {
            handled_models: Arc::new(AtomicUsize::new(0)),
            drop_flag: None,
            seen_init_versions: Rc::clone(&seen_versions),
        };
        let (agent_conn, agent_io) = acp::AgentSideConnection::new(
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
        let mut line = String::new();

        writer
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"1\"}}\n\
                  {\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"initialize\",\"params\":{\"protocolVersion\":1}}\n",
            )
            .await
            .expect("write initialize requests");

        for expected_id in [1, 2] {
            line.clear();
            reader.read_line(&mut line).await.expect("read init resp");
            let resp: Value = serde_json::from_str(&line).expect("json");
            assert_eq!(resp.get("id"), Some(&json!(expected_id)));
            assert_eq!(resp.pointer("/result/protocolVersion"), Some(&json!(1)));
        }
        assert_eq!(
            *seen_versions.borrow(),
            vec![acp::ProtocolVersion::V0, acp::ProtocolVersion::V1]
        );

        drop(writer);
        let res = tokio::time::timeout(Duration::from_secs(5), agent_task)
            .await
            .expect("agent eof")
            .expect("join agent");
        assert!(res.is_ok());
        drop(agent_conn);

        // 2. Client side receives legacy string `"protocolVersion": "1"` (mapped to V0)
        //    alongside normal numeric `1` (V1).
        let (c2a_client, c2a_raw) = tokio::io::duplex(64 * 1024);
        let (a2c_raw, a2c_client) = tokio::io::duplex(64 * 1024);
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

        let peer_task = tokio::task::spawn_local(async move {
            let mut peer_reader = BufReader::new(c2a_raw);
            let mut peer_writer = a2c_raw;
            let mut peer_line = String::new();
            let reply_versions = [json!("1"), json!(1)];
            for version in reply_versions {
                peer_line.clear();
                peer_reader
                    .read_line(&mut peer_line)
                    .await
                    .expect("read client init");
                let req: Value = serde_json::from_str(&peer_line).expect("json");
                let id = req.get("id").cloned().expect("id");
                let reply = json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "protocolVersion": version,
                        "serverCapabilities": {},
                        "authMethods": []
                    }
                });
                peer_writer
                    .write_all(format!("{reply}\n").as_bytes())
                    .await
                    .expect("write init reply");
            }
        });

        let legacy_resp = client_conn
            .initialize(acp::InitializeRequest::new(acp::ProtocolVersion::V1))
            .await
            .expect("legacy string protocolVersion initialize should succeed");
        assert_eq!(legacy_resp.protocol_version, acp::ProtocolVersion::V0);

        let v1_resp = client_conn
            .initialize(acp::InitializeRequest::new(acp::ProtocolVersion::V1))
            .await
            .expect("numeric V1 protocolVersion initialize should succeed");
        assert_eq!(v1_resp.protocol_version, acp::ProtocolVersion::V1);

        peer_task.await.expect("peer join");
        let res = tokio::time::timeout(Duration::from_secs(5), client_task)
            .await
            .expect("client eof")
            .expect("join client");
        assert!(res.is_ok());
        drop(client_conn);
    });
}

// ── 10. Codex Round 2 regressions: buffered-unread stalled writes, legacy missing-jsonrpc envelopes, invalid UTF-8 rejection ──

#[test]
fn blocked_writer_with_buffered_unread_input_and_half_close_terminates_within_deadline() {
    run_local(async {
        let (c2a_client, c2a_agent) = tokio::io::duplex(64 * 1024);
        let (a2c_agent, _a2c_client) = tokio::io::duplex(64 * 1024);

        let gate = GatedWriterState::new(false);
        let handled = Arc::new(AtomicUsize::new(0));
        let agent_dropped = Arc::new(AtomicBool::new(false));
        let agent = CountingAgent {
            handled_models: Arc::clone(&handled),
            drop_flag: Some(Arc::clone(&agent_dropped)),
            seen_init_versions: Rc::new(RefCell::new(Vec::new())),
        };

        let drain_timeout = Duration::from_millis(150);
        let (agent_conn, agent_io) = acp::AgentSideConnection::new_with_eof_drain_timeout(
            agent,
            GatedWriter {
                inner: a2c_agent.compat_write(),
                state: Arc::clone(&gate),
            },
            c2a_agent.compat(),
            |fut| {
                tokio::task::spawn_local(fut);
            },
            drain_timeout,
        );
        let agent_task = tokio::task::spawn_local(agent_io);

        let mut writer = c2a_client;
        writer
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"session/set_model\",\"params\":{\"sessionId\":\"s1\",\"modelId\":\"m1\"}}\n",
            )
            .await
            .expect("write request 1");

        // Wait until Request #1's reply is actively blocked in `write_bytes_watching_eof`.
        tokio::time::timeout(Duration::from_secs(5), gate.stalled.notified())
            .await
            .expect("writer should stall on request 1 reply");

        // Queue an unread Request #2 into stdin AND half-close stdin so EOF sits
        // behind unread buffered bytes in `BufReader` while the writer remains stalled.
        let started = tokio::time::Instant::now();
        writer
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"session/set_model\",\"params\":{\"sessionId\":\"s1\",\"modelId\":\"m2\"}}\n",
            )
            .await
            .expect("write unread request 2");
        drop(writer);

        let io_res = tokio::time::timeout(Duration::from_secs(2), agent_task)
            .await
            .expect("io_task must terminate within stall timeout even with unread buffered input")
            .expect("join agent_task");
        assert!(
            io_res.is_ok(),
            "expected clean timeout termination: {io_res:?}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "expected termination near 150ms drain timeout, took {:?}",
            started.elapsed()
        );
        assert_eq!(
            handled.load(Ordering::SeqCst),
            1,
            "unread request #2 should not have been dispatched while writer stayed stalled"
        );

        tokio::task::yield_now().await;
        assert!(
            agent_dropped.load(Ordering::SeqCst),
            "Agent must be dropped after stalled-write timeout even while AgentSideConnection is alive"
        );
        drop(agent_conn);
    });
}

#[test]
fn legacy_jsonrpc_envelopes_without_jsonrpc_field_succeed_and_preserve_ids() {
    run_local(async {
        // 1. Agent side: valid request, scalar-params request, notification without "jsonrpc",
        //    plus explicit invalid "jsonrpc": "1.0" (must NOT be rewritten).
        let (c2a_client, c2a_agent) = tokio::io::duplex(64 * 1024);
        let (a2c_agent, a2c_client) = tokio::io::duplex(64 * 1024);

        let model = Rc::new(RefCell::new("initial".to_owned()));
        let ext_notifications = Rc::new(RefCell::new(Vec::new()));
        let agent = MockAgent {
            model: Rc::clone(&model),
            client_conn: Rc::new(RefCell::new(None)),
            ext_notifications: Rc::clone(&ext_notifications),
            init_calls: Rc::new(RefCell::new(0)),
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
        let agent_task = tokio::task::spawn_local(agent_io);

        let mut writer = c2a_client;
        let mut reader = BufReader::new(a2c_client);
        let mut line = String::new();

        // 1a. Valid legacy `session/set_model` missing `"jsonrpc"`
        writer
            .write_all(
                b"{\"id\":101,\"method\":\"session/set_model\",\"params\":{\"sessionId\":\"s1\",\"modelId\":\"grok-legacy\"}}\n",
            )
            .await
            .expect("write legacy set_model");
        line.clear();
        tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut line))
            .await
            .expect("read resp 101 timeout")
            .expect("read resp 101");
        let resp1: Value = serde_json::from_str(&line).expect("json 101");
        assert_eq!(resp1.get("id"), Some(&json!(101)));
        assert!(resp1.get("result").is_some(), "expected ok resp: {resp1}");
        assert_eq!(*model.borrow(), "grok-legacy");

        // 1b. Legacy scalar-params `session/set_model` missing `"jsonrpc"` -> correlated -32602
        writer
            .write_all(
                b"{\"id\":\"legacy-bad\",\"method\":\"session/set_model\",\"params\":\"scalar\"}\n",
            )
            .await
            .expect("write legacy scalar set_model");
        line.clear();
        tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut line))
            .await
            .expect("read resp legacy-bad timeout")
            .expect("read resp legacy-bad");
        let resp2: Value = serde_json::from_str(&line).expect("json legacy-bad");
        assert_eq!(resp2.get("id"), Some(&json!("legacy-bad")));
        assert_eq!(resp2.pointer("/error/code"), Some(&json!(-32602)));

        // 1c. Legacy notification missing `"jsonrpc"` -> delivered to `ext_notification`
        writer
            .write_all(b"{\"method\":\"_x.ai/legacy_note\",\"params\":{\"seq\":7}}\n")
            .await
            .expect("write legacy notification");
        tokio::time::timeout(Duration::from_secs(5), async {
            while ext_notifications.borrow().is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("legacy notification should be dispatched");
        assert_eq!(
            *ext_notifications.borrow(),
            vec![("x.ai/legacy_note".to_owned(), json!({ "seq": 7 }))]
        );

        // 1d. Explicit invalid `"jsonrpc": "1.0"` must NOT be overwritten to `"2.0"`
        //     and must return a correlated `-32600` preserving the original request id.
        writer
            .write_all(
                b"{\"jsonrpc\":\"1.0\",\"id\":102,\"method\":\"session/set_model\",\"params\":{\"sessionId\":\"s1\",\"modelId\":\"should-not-apply\"}}\n",
            )
            .await
            .expect("write invalid jsonrpc 1.0");
        line.clear();
        tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut line))
            .await
            .expect("read resp 102 timeout")
            .expect("read resp 102");
        let resp4: Value = serde_json::from_str(&line).expect("json 102");
        assert_eq!(resp4.get("id"), Some(&json!(102)));
        assert_eq!(resp4.pointer("/error/code"), Some(&json!(-32600)));
        assert_eq!(
            resp4.pointer("/error/data"),
            Some(&json!("unsupported jsonrpc version"))
        );
        assert_eq!(
            *model.borrow(),
            "grok-legacy",
            "explicit invalid jsonrpc 1.0 must not be dispatched"
        );

        drop(writer);
        let res = tokio::time::timeout(Duration::from_secs(5), agent_task)
            .await
            .expect("agent eof")
            .expect("join agent");
        assert!(res.is_ok());
        drop(agent_conn);

        // 2. Client side: legacy response missing `"jsonrpc"` correlates and resolves request.
        let (c2a_client, c2a_raw) = tokio::io::duplex(64 * 1024);
        let (a2c_raw, a2c_client) = tokio::io::duplex(64 * 1024);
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

        let peer_task = tokio::task::spawn_local(async move {
            let mut peer_reader = BufReader::new(c2a_raw);
            let mut peer_writer = a2c_raw;
            let mut peer_line = String::new();
            peer_reader
                .read_line(&mut peer_line)
                .await
                .expect("read client init");
            let req: Value = serde_json::from_str(&peer_line).expect("json");
            let id = req.get("id").cloned().expect("id");
            // Reply WITHOUT `"jsonrpc"` field.
            let reply = json!({
                "id": id,
                "result": {
                    "protocolVersion": 1,
                    "serverCapabilities": {},
                    "authMethods": []
                }
            });
            peer_writer
                .write_all(format!("{reply}\n").as_bytes())
                .await
                .expect("write legacy init reply");
        });

        let init_resp = client_conn
            .initialize(acp::InitializeRequest::new(acp::ProtocolVersion::V1))
            .await
            .expect("legacy response missing jsonrpc should succeed");
        assert_eq!(init_resp.protocol_version, acp::ProtocolVersion::V1);

        peer_task.await.expect("peer join");
        let res = tokio::time::timeout(Duration::from_secs(5), client_task)
            .await
            .expect("client eof")
            .expect("join client");
        assert!(res.is_ok());
        drop(client_conn);
    });
}

struct PromptCountingAgent {
    prompt_calls: Arc<AtomicUsize>,
}

#[async_trait::async_trait(?Send)]
impl acp::Agent for PromptCountingAgent {
    async fn initialize(
        &self,
        _args: acp::InitializeRequest,
    ) -> acp::Result<acp::InitializeResponse> {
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
        Ok(acp::NewSessionResponse::new("sess-1"))
    }

    async fn prompt(&self, _args: acp::PromptRequest) -> acp::Result<acp::PromptResponse> {
        self.prompt_calls.fetch_add(1, Ordering::SeqCst);
        Ok(acp::PromptResponse::new(acp::StopReason::EndTurn))
    }

    async fn cancel(&self, _args: acp::CancelNotification) -> acp::Result<()> {
        Ok(())
    }
}

#[test]
fn invalid_utf8_in_quoted_prompt_is_rejected_before_handler() {
    run_local(async {
        let (c2a_client, c2a_agent) = tokio::io::duplex(64 * 1024);
        let (a2c_agent, mut a2c_client) = tokio::io::duplex(64 * 1024);

        let prompt_calls = Arc::new(AtomicUsize::new(0));
        let agent = PromptCountingAgent {
            prompt_calls: Arc::clone(&prompt_calls),
        };
        let (agent_conn, agent_io) = acp::AgentSideConnection::new(
            agent,
            a2c_agent.compat_write(),
            c2a_agent.compat(),
            |fut| {
                tokio::task::spawn_local(fut);
            },
        );
        let agent_task = tokio::task::spawn_local(agent_io);

        let mut writer = c2a_client;
        writer
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"session/prompt\",\"params\":{\"sessionId\":\"s1\",\"prompt\":[{\"type\":\"text\",\"text\":\"hello\xffworld\"}]}}\n",
            )
            .await
            .expect("write invalid utf8 prompt");

        let io_res = tokio::time::timeout(Duration::from_secs(5), agent_task)
            .await
            .expect("io_task should fail promptly on invalid UTF-8")
            .expect("join agent_task");
        assert!(
            io_res.is_err(),
            "expected io_task error on invalid UTF-8 line, got Ok(())"
        );

        tokio::task::yield_now().await;
        assert_eq!(
            prompt_calls.load(Ordering::SeqCst),
            0,
            "invalid UTF-8 prompt must never reach Agent::prompt"
        );

        let mut outgoing = Vec::new();
        tokio::time::timeout(
            Duration::from_secs(2),
            a2c_client.read_to_end(&mut outgoing),
        )
        .await
        .expect("read outgoing timeout")
        .expect("read outgoing");
        assert!(
            outgoing.is_empty(),
            "expected zero responses written to outgoing_bytes, got: {:?}",
            String::from_utf8_lossy(&outgoing)
        );

        drop(writer);
        drop(agent_conn);
    });
}

#[test]
fn responses_with_null_companion_error_or_result_resolve_while_peer_stays_open() {
    run_local(async {
        // 1. ClientSideConnection: keep raw peer OPEN across all replies so EOF cannot
        //    mask a dropped response.
        let (c2a_client, c2a_raw) = tokio::io::duplex(64 * 1024);
        let (a2c_raw, a2c_client) = tokio::io::duplex(64 * 1024);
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

        let (close_client_peer_tx, close_client_peer_rx) = oneshot::channel::<()>();
        let client_peer_task = tokio::task::spawn_local(async move {
            let mut peer_reader = BufReader::new(c2a_raw);
            let mut peer_writer = a2c_raw;
            let mut peer_line = String::new();

            let replies = [
                // 1a. Legacy versionless success reply with `"error": null`
                |id: Value| {
                    json!({
                        "id": id,
                        "result": {
                            "protocolVersion": 1,
                            "serverCapabilities": {},
                            "authMethods": []
                        },
                        "error": null
                    })
                },
                // 1b. JSON-RPC 2.0 success reply with `"error": null`
                |id: Value| {
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": { "ok": true },
                        "error": null
                    })
                },
                // 1c. Legacy versionless void success (`"result": null, "error": null`)
                |id: Value| {
                    json!({
                        "id": id,
                        "result": null,
                        "error": null
                    })
                },
                // 1d. Legacy versionless error reply with `"result": null`
                |id: Value| {
                    json!({
                        "id": id,
                        "result": null,
                        "error": { "code": -32000, "message": "boom" }
                    })
                },
                // 1e. JSON-RPC 2.0 error reply with `"result": null`
                |id: Value| {
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": null,
                        "error": { "code": -32000, "message": "boom" }
                    })
                },
                // 1f. Legacy versionless void reply carrying only `"error": null` (`"result"` omitted)
                |id: Value| {
                    json!({
                        "id": id,
                        "error": null
                    })
                },
                // 1g. JSON-RPC 2.0 void reply carrying only `"error": null` (`"result"` omitted)
                |id: Value| {
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": null
                    })
                },
            ];

            for build_reply in replies {
                peer_line.clear();
                let n = peer_reader
                    .read_line(&mut peer_line)
                    .await
                    .expect("read client request");
                assert!(n > 0, "unexpected EOF while waiting for client request");
                let req: Value = serde_json::from_str(&peer_line).expect("parse client request");
                let id = req.get("id").cloned().expect("request id");
                let reply = build_reply(id);
                peer_writer
                    .write_all(format!("{reply}\n").as_bytes())
                    .await
                    .expect("write reply");
                peer_writer.flush().await.expect("flush reply");
            }

            // Keep both halves of the raw peer open until the test finishes asserting all RPCs.
            let _ = close_client_peer_rx.await;
            drop(peer_writer);
            drop(peer_reader);
        });

        let init_resp = tokio::time::timeout(
            Duration::from_secs(5),
            client_conn.initialize(acp::InitializeRequest::new(acp::ProtocolVersion::V1)),
        )
        .await
        .expect("versionless success reply with error:null must resolve while peer is open")
        .expect("versionless success reply with error:null should succeed");
        assert_eq!(init_resp.protocol_version, acp::ProtocolVersion::V1);

        let ok_v2 = tokio::time::timeout(
            Duration::from_secs(5),
            client_conn.ext_method(acp::ExtRequest::new(
                "x.ai/null_error_v2",
                serde_json::value::to_raw_value(&json!({}))
                    .expect("raw")
                    .into(),
            )),
        )
        .await
        .expect("2.0 success reply with error:null must resolve while peer is open")
        .expect("2.0 success reply with error:null should succeed");
        let ok_v2_val: Value = serde_json::from_str(ok_v2.0.get()).expect("json ok_v2");
        assert_eq!(ok_v2_val, json!({ "ok": true }));

        let ok_null = tokio::time::timeout(
            Duration::from_secs(5),
            client_conn.ext_method(acp::ExtRequest::new(
                "x.ai/null_result_and_error",
                serde_json::value::to_raw_value(&json!({}))
                    .expect("raw")
                    .into(),
            )),
        )
        .await
        .expect("versionless void reply (result:null, error:null) must resolve while peer is open")
        .expect("versionless void reply should succeed");
        let ok_null_val: Value = serde_json::from_str(ok_null.0.get()).expect("json ok_null");
        assert_eq!(ok_null_val, Value::Null);

        let err_legacy = tokio::time::timeout(
            Duration::from_secs(5),
            client_conn.ext_method(acp::ExtRequest::new(
                "x.ai/null_result_err_legacy",
                serde_json::value::to_raw_value(&json!({}))
                    .expect("raw")
                    .into(),
            )),
        )
        .await
        .expect("versionless error reply with result:null must resolve while peer is open")
        .expect_err("versionless error reply with result:null should return Err");
        assert_eq!(i32::from(err_legacy.code), -32000);
        assert_eq!(err_legacy.message, "boom");

        let err_v2 = tokio::time::timeout(
            Duration::from_secs(5),
            client_conn.ext_method(acp::ExtRequest::new(
                "x.ai/null_result_err_v2",
                serde_json::value::to_raw_value(&json!({}))
                    .expect("raw")
                    .into(),
            )),
        )
        .await
        .expect("2.0 error reply with result:null must resolve while peer is open")
        .expect_err("2.0 error reply with result:null should return Err");
        assert_eq!(i32::from(err_v2.code), -32000);
        assert_eq!(err_v2.message, "boom");

        let load_void_legacy = tokio::time::timeout(
            Duration::from_secs(5),
            client_conn.load_session(acp::LoadSessionRequest::new("s1", "/tmp")),
        )
        .await
        .expect("versionless error:null void reply must resolve while peer is open")
        .expect("versionless error:null void reply should succeed");
        assert_eq!(load_void_legacy, acp::LoadSessionResponse::default());

        let set_model_void_v2 = tokio::time::timeout(
            Duration::from_secs(5),
            client_conn.set_session_model(acp::SetSessionModelRequest::new("s1", "grok-4")),
        )
        .await
        .expect("2.0 error:null void reply must resolve while peer is open")
        .expect("2.0 error:null void reply should succeed");
        assert_eq!(set_model_void_v2, acp::SetSessionModelResponse::default());

        let _ = close_client_peer_tx.send(());
        client_peer_task.await.expect("join client peer");
        let res = tokio::time::timeout(Duration::from_secs(5), client_task)
            .await
            .expect("client eof")
            .expect("join client");
        assert!(res.is_ok());
        drop(client_conn);

        // 2. AgentSideConnection outbound RPCs also resolve cleanly while the peer stays open.
        let (c2a_raw, c2a_agent) = tokio::io::duplex(64 * 1024);
        let (a2c_agent, a2c_raw) = tokio::io::duplex(64 * 1024);
        let agent = MockAgent {
            model: Rc::new(RefCell::new("initial".to_owned())),
            client_conn: Rc::new(RefCell::new(None)),
            ext_notifications: Rc::new(RefCell::new(Vec::new())),
            init_calls: Rc::new(RefCell::new(0)),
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
        let agent_task = tokio::task::spawn_local(agent_io);

        let (close_agent_peer_tx, close_agent_peer_rx) = oneshot::channel::<()>();
        let agent_peer_task = tokio::task::spawn_local(async move {
            let mut peer_reader = BufReader::new(a2c_raw);
            let mut peer_writer = c2a_raw;
            let mut peer_line = String::new();

            let replies = [
                |id: Value| {
                    json!({
                        "id": id,
                        "result": { "agentSide": true },
                        "error": null
                    })
                },
                |id: Value| {
                    json!({
                        "id": id,
                        "result": null,
                        "error": { "code": -32000, "message": "boom" }
                    })
                },
            ];

            for build_reply in replies {
                peer_line.clear();
                let n = peer_reader
                    .read_line(&mut peer_line)
                    .await
                    .expect("read agent outbound request");
                assert!(n > 0, "unexpected EOF while waiting for agent request");
                let req: Value = serde_json::from_str(&peer_line).expect("parse agent request");
                let id = req.get("id").cloned().expect("request id");
                let reply = build_reply(id);
                peer_writer
                    .write_all(format!("{reply}\n").as_bytes())
                    .await
                    .expect("write agent reply");
                peer_writer.flush().await.expect("flush agent reply");
            }

            let _ = close_agent_peer_rx.await;
            drop(peer_writer);
            drop(peer_reader);
        });

        let agent_ok = tokio::time::timeout(
            Duration::from_secs(5),
            agent_conn.ext_method(acp::ExtRequest::new(
                "x.ai/agent_null_error",
                serde_json::value::to_raw_value(&json!({}))
                    .expect("raw")
                    .into(),
            )),
        )
        .await
        .expect("agent outbound success with error:null must resolve while peer is open")
        .expect("agent outbound success with error:null should succeed");
        let agent_ok_val: Value = serde_json::from_str(agent_ok.0.get()).expect("json agent_ok");
        assert_eq!(agent_ok_val, json!({ "agentSide": true }));

        let agent_err = tokio::time::timeout(
            Duration::from_secs(5),
            agent_conn.ext_method(acp::ExtRequest::new(
                "x.ai/agent_null_result",
                serde_json::value::to_raw_value(&json!({}))
                    .expect("raw")
                    .into(),
            )),
        )
        .await
        .expect("agent outbound error with result:null must resolve while peer is open")
        .expect_err("agent outbound error with result:null should return Err");
        assert_eq!(i32::from(agent_err.code), -32000);
        assert_eq!(agent_err.message, "boom");

        let _ = close_agent_peer_tx.send(());
        agent_peer_task.await.expect("join agent peer");
        let res = tokio::time::timeout(Duration::from_secs(5), agent_task)
            .await
            .expect("agent eof")
            .expect("join agent");
        assert!(res.is_ok());
        drop(agent_conn);
    });
}

// ── 11. Codex Round 4 regressions: live blocked writes across reconnect stalls, null/conflicting request fields ──

#[test]
fn live_blocked_write_survives_past_eof_drain_timeout_and_resumes_on_reconnect() {
    run_local(async {
        let (c2a_client, c2a_raw) = tokio::io::duplex(64 * 1024);
        let (mut a2c_raw, a2c_client) = tokio::io::duplex(64 * 1024);

        let gate = GatedWriterState::new(false);
        let client_events = Rc::new(RefCell::new(Vec::new()));
        let client = MockClient {
            events: Rc::clone(&client_events),
            ext_notifications: Rc::new(RefCell::new(Vec::new())),
        };

        let drain_timeout = Duration::from_millis(80);
        let (client_conn, client_io) = acp::ClientSideConnection::new_with_eof_drain_timeout(
            client,
            GatedWriter {
                inner: c2a_client.compat_write(),
                state: Arc::clone(&gate),
            },
            a2c_client.compat(),
            |fut| {
                tokio::task::spawn_local(fut);
            },
            drain_timeout,
        );
        let client_task = tokio::task::spawn_local(client_io);

        // Start a request whose outbound write blocks on the stalled writer (simulating
        // a full pipe during a >5s `leader_bridge` reconnect outage while `incoming_bytes`
        // stays OPEN).
        let req1_task = tokio::task::spawn_local({
            let client_conn = client_conn.clone();
            async move {
                client_conn
                    .set_session_model(acp::SetSessionModelRequest::new("s1", "grok-4"))
                    .await
            }
        });

        tokio::time::timeout(Duration::from_secs(5), gate.stalled.notified())
            .await
            .expect("writer should stall on first outbound request");

        // Send a live incoming notification while the outbound write is blocked, keeping
        // `a2c_raw` OPEN (no EOF). It must be staged without dispatching or timing out.
        a2c_raw
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"method\":\"session/update\",\"params\":{\"sessionId\":\"s1\",\"update\":{\"sessionUpdate\":\"agent_message_chunk\",\"content\":{\"type\":\"text\",\"text\":\"staged-during-stall\"}}}}\n",
            )
            .await
            .expect("write live incoming notification during stall");
        a2c_raw.flush().await.expect("flush incoming notification");

        // Wait > 3x `eof_drain_timeout` while writer remains blocked and `incoming_bytes`
        // remains OPEN. A live connection must NOT be torn down!
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert!(
            !client_task.is_finished(),
            "live blocked write with open incoming stream must survive past eof_drain_timeout"
        );
        assert!(
            client_events.borrow().is_empty(),
            "staged incoming notification must not dispatch while writer is blocked"
        );

        // Release the writer (simulating reconnect completing) and reply to Request #1.
        gate.release();

        let mut peer_reader = BufReader::new(c2a_raw);
        let mut line = String::new();
        tokio::time::timeout(Duration::from_secs(5), peer_reader.read_line(&mut line))
            .await
            .expect("read req1 timeout")
            .expect("read req1");
        let req1: Value = serde_json::from_str(&line).expect("json req1");
        assert_eq!(req1.get("method"), Some(&json!("session/set_model")));
        let req1_id = req1.get("id").cloned().expect("req1 id");
        let resp1 = json!({ "jsonrpc": "2.0", "id": req1_id, "result": {} });
        a2c_raw
            .write_all(format!("{resp1}\n").as_bytes())
            .await
            .expect("write resp1");
        a2c_raw.flush().await.expect("flush resp1");

        let req1_res = tokio::time::timeout(Duration::from_secs(5), req1_task)
            .await
            .expect("req1 completion timeout")
            .expect("join req1")
            .expect("req1 should succeed after reconnect");
        assert_eq!(req1_res, acp::SetSessionModelResponse::default());

        // Send a second request (simulating reconnect re-initialization) and verify it succeeds.
        let req2_task = tokio::task::spawn_local({
            let client_conn = client_conn.clone();
            async move {
                client_conn
                    .initialize(acp::InitializeRequest::new(acp::ProtocolVersion::V1))
                    .await
            }
        });

        line.clear();
        tokio::time::timeout(Duration::from_secs(5), peer_reader.read_line(&mut line))
            .await
            .expect("read req2 timeout")
            .expect("read req2");
        let req2: Value = serde_json::from_str(&line).expect("json req2");
        assert_eq!(req2.get("method"), Some(&json!("initialize")));
        let req2_id = req2.get("id").cloned().expect("req2 id");
        let resp2 = json!({
            "jsonrpc": "2.0",
            "id": req2_id,
            "result": {
                "protocolVersion": 1,
                "serverCapabilities": {},
                "authMethods": []
            }
        });
        a2c_raw
            .write_all(format!("{resp2}\n").as_bytes())
            .await
            .expect("write resp2");
        a2c_raw.flush().await.expect("flush resp2");

        let init_resp = tokio::time::timeout(Duration::from_secs(5), req2_task)
            .await
            .expect("req2 completion timeout")
            .expect("join req2")
            .expect("reconnect initialize should succeed");
        assert_eq!(init_resp.protocol_version, acp::ProtocolVersion::V1);

        // Staged notification from during the stall was preserved and delivered cleanly.
        assert_eq!(
            client_events.borrow().as_slice(),
            &["staged-during-stall".to_owned()]
        );

        drop(a2c_raw);
        let res = tokio::time::timeout(Duration::from_secs(5), client_task)
            .await
            .expect("client eof timeout")
            .expect("join client_task");
        assert!(res.is_ok());
        drop(client_conn);
    });
}

#[test]
fn requests_with_null_or_conflicting_result_error_fields() {
    run_local(async {
        let (c2a_client, c2a_agent) = tokio::io::duplex(64 * 1024);
        let (a2c_agent, a2c_client) = tokio::io::duplex(64 * 1024);

        let model = Rc::new(RefCell::new("initial".to_owned()));
        let agent = MockAgent {
            model: Rc::clone(&model),
            client_conn: Rc::new(RefCell::new(None)),
            ext_notifications: Rc::new(RefCell::new(Vec::new())),
            init_calls: Rc::new(RefCell::new(0)),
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
        let agent_task = tokio::task::spawn_local(agent_io);

        let mut writer = c2a_client;
        let mut reader = BufReader::new(a2c_client);
        let mut line = String::new();

        // 1. Request with `"result": null, "error": null` placeholders succeeds.
        writer
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"id\":201,\"method\":\"session/set_model\",\"params\":{\"sessionId\":\"s1\",\"modelId\":\"null-placeholders\"},\"result\":null,\"error\":null}\n",
            )
            .await
            .expect("write null placeholder request");
        line.clear();
        tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut line))
            .await
            .expect("read resp 201 timeout")
            .expect("read resp 201");
        let resp1: Value = serde_json::from_str(&line).expect("json 201");
        assert_eq!(resp1.get("id"), Some(&json!(201)));
        assert!(resp1.get("result").is_some(), "expected ok resp: {resp1}");
        assert_eq!(*model.borrow(), "null-placeholders");

        // 2. `"jsonrpc": "1.0"` request with `"result": null` -> correlated -32600 with original id.
        writer
            .write_all(
                b"{\"jsonrpc\":\"1.0\",\"id\":\"v1-null-res\",\"method\":\"session/set_model\",\"params\":{\"sessionId\":\"s1\",\"modelId\":\"bad-v1\"},\"result\":null}\n",
            )
            .await
            .expect("write jsonrpc 1.0 with result:null");
        line.clear();
        tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut line))
            .await
            .expect("read resp v1-null-res timeout")
            .expect("read resp v1-null-res");
        let resp2: Value = serde_json::from_str(&line).expect("json v1-null-res");
        assert_eq!(resp2.get("id"), Some(&json!("v1-null-res")));
        assert_eq!(resp2.pointer("/error/code"), Some(&json!(-32600)));
        assert_eq!(
            resp2.pointer("/error/data"),
            Some(&json!("unsupported jsonrpc version"))
        );
        assert_eq!(*model.borrow(), "null-placeholders");

        // 3. Request with conflicting non-null `"result": {}` -> correlated -32600 with original id.
        writer
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"id\":203,\"method\":\"session/set_model\",\"params\":{\"sessionId\":\"s1\",\"modelId\":\"bad-conflict-result\"},\"result\":{}}\n",
            )
            .await
            .expect("write conflicting result request");
        line.clear();
        tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut line))
            .await
            .expect("read resp 203 timeout")
            .expect("read resp 203");
        let resp3: Value = serde_json::from_str(&line).expect("json 203");
        assert_eq!(resp3.get("id"), Some(&json!(203)));
        assert_eq!(resp3.pointer("/error/code"), Some(&json!(-32600)));
        assert_eq!(
            resp3.pointer("/error/data"),
            Some(&json!("request must not include result or error"))
        );
        assert_eq!(*model.borrow(), "null-placeholders");

        // 4. Request with conflicting non-null `"error": {...}` -> correlated -32600 with original id.
        writer
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"id\":\"conflict-err-204\",\"method\":\"session/set_model\",\"params\":{\"sessionId\":\"s1\",\"modelId\":\"bad-conflict-err\"},\"error\":{\"code\":-32000,\"message\":\"nope\"}}\n",
            )
            .await
            .expect("write conflicting error request");
        line.clear();
        tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut line))
            .await
            .expect("read resp 204 timeout")
            .expect("read resp 204");
        let resp4: Value = serde_json::from_str(&line).expect("json 204");
        assert_eq!(resp4.get("id"), Some(&json!("conflict-err-204")));
        assert_eq!(resp4.pointer("/error/code"), Some(&json!(-32600)));
        assert_eq!(
            resp4.pointer("/error/data"),
            Some(&json!("request must not include result or error"))
        );
        assert_eq!(*model.borrow(), "null-placeholders");

        // 5. Subsequent valid request still succeeds cleanly.
        writer
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"id\":205,\"method\":\"session/set_model\",\"params\":{\"sessionId\":\"s1\",\"modelId\":\"recovered\"}}\n",
            )
            .await
            .expect("write follow-up valid request");
        line.clear();
        tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut line))
            .await
            .expect("read resp 205 timeout")
            .expect("read resp 205");
        let resp5: Value = serde_json::from_str(&line).expect("json 205");
        assert_eq!(resp5.get("id"), Some(&json!(205)));
        assert!(resp5.get("result").is_some(), "expected ok resp: {resp5}");
        assert_eq!(*model.borrow(), "recovered");

        drop(writer);
        let res = tokio::time::timeout(Duration::from_secs(5), agent_task)
            .await
            .expect("agent eof")
            .expect("join agent");
        assert!(res.is_ok());
        drop(agent_conn);
    });
}

// ── 12. Shared post-EOF deadline, legacy null-id notifications, and ID-only void replies ──

struct FrameGatedWriterState {
    permits: AtomicUsize,
    flushed: AtomicUsize,
    is_stalled: AtomicBool,
    stalled: Notify,
    waker: std::sync::Mutex<Option<std::task::Waker>>,
}

impl FrameGatedWriterState {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            permits: AtomicUsize::new(0),
            flushed: AtomicUsize::new(0),
            is_stalled: AtomicBool::new(false),
            stalled: Notify::new(),
            waker: std::sync::Mutex::new(None),
        })
    }

    fn allow_one_frame(&self) {
        self.is_stalled.store(false, Ordering::Release);
        self.permits.fetch_add(1, Ordering::Release);
        if let Some(waker) = self.waker.lock().expect("waker mutex").take() {
            waker.wake();
        }
    }

    async fn wait_stalled_after(&self, expected_flushed: usize) {
        loop {
            let notified = self.stalled.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.flushed.load(Ordering::Acquire) == expected_flushed
                && self.is_stalled.load(Ordering::Acquire)
            {
                return;
            }
            notified.await;
        }
    }
}

struct FrameGatedWriter<W> {
    inner: W,
    state: Arc<FrameGatedWriterState>,
    wrote_since_flush: bool,
}

impl<W: AsyncWrite + Unpin> AsyncWrite for FrameGatedWriter<W> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        if this.state.permits.load(Ordering::Acquire) == 0 {
            *this.state.waker.lock().expect("waker mutex") = Some(cx.waker().clone());
            if this.state.permits.load(Ordering::Acquire) == 0 {
                this.state.is_stalled.store(true, Ordering::Release);
                this.state.stalled.notify_waiters();
                return Poll::Pending;
            }
        }
        this.state.is_stalled.store(false, Ordering::Release);
        let res = Pin::new(&mut this.inner).poll_write(cx, buf);
        if matches!(res, Poll::Ready(Ok(n)) if n > 0) {
            this.wrote_since_flush = true;
        }
        res
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let res = Pin::new(&mut this.inner).poll_flush(cx);
        if matches!(res, Poll::Ready(Ok(()))) && this.wrote_since_flush {
            this.wrote_since_flush = false;
            this.state.permits.fetch_sub(1, Ordering::AcqRel);
            this.state.flushed.fetch_add(1, Ordering::Release);
        }
        res
    }

    fn poll_close(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_close(cx)
    }
}

#[test]
fn consecutive_slow_writes_after_eof_share_single_eof_deadline() {
    run_local(async {
        let drain_timeout = Duration::from_millis(120);

        // Part 1: Frame 1 stalls while Frame 2 (a queued `session/update`) is already buffered
        // in `bridge_rx` and an unread line sits ahead of EOF. Once Frame 1 finishes after 70ms,
        // `io_pump` continues (unread input remains) and enters `write_bytes_watching_eof` for
        // Frame 2 — which must share the same 120ms `eof_deadline` (~50ms remaining), not start
        // a fresh 120ms timeout.
        {
            let (c2a_client, c2a_agent) = tokio::io::duplex(64 * 1024);
            let (a2c_agent, a2c_client) = tokio::io::duplex(64 * 1024);

            let gate = FrameGatedWriterState::new();
            let handled = Arc::new(AtomicUsize::new(0));
            let agent_dropped = Arc::new(AtomicBool::new(false));
            let agent = CountingAgent {
                handled_models: Arc::clone(&handled),
                drop_flag: Some(Arc::clone(&agent_dropped)),
                seen_init_versions: Rc::new(RefCell::new(Vec::new())),
            };

            let (agent_conn, agent_io) = acp::AgentSideConnection::new_with_eof_drain_timeout(
                agent,
                FrameGatedWriter {
                    inner: a2c_agent.compat_write(),
                    state: Arc::clone(&gate),
                    wrote_since_flush: false,
                },
                c2a_agent.compat(),
                |fut| {
                    tokio::task::spawn_local(fut);
                },
                drain_timeout,
            );
            let agent_task = tokio::task::spawn_local(agent_io);

            let mut writer = c2a_client;
            writer
                .write_all(
                    b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"session/set_model\",\"params\":{\"sessionId\":\"s1\",\"modelId\":\"m1\"}}\n",
                )
                .await
                .expect("write request 1");

            tokio::time::timeout(Duration::from_secs(5), gate.wait_stalled_after(0))
                .await
                .expect("frame 1 should stall");

            // Queue Frame 2 into `bridge_rx` behind stalled Frame 1.
            agent_conn
                .session_notification(acp::SessionNotification::new(
                    "s1",
                    acp::SessionUpdate::AgentMessageChunk(acp::ContentChunk::new(
                        acp::ContentBlock::Text(acp::TextContent::new("frame-2")),
                    )),
                ))
                .await
                .expect("queue frame 2 notification");

            // Write an unread line and close stdin (EOF behind unread input), latching the single shared deadline.
            let eof_at = tokio::time::Instant::now();
            writer
                .write_all(
                    b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"session/set_model\",\"params\":{\"sessionId\":\"s1\",\"modelId\":\"m2\"}}\n",
                )
                .await
                .expect("write unread request 2");
            drop(writer);

            // Let Frame 1 take 70ms after EOF before unblocking it.
            tokio::time::sleep(Duration::from_millis(70)).await;
            gate.allow_one_frame();

            // Wait until Frame 1 flushes and Frame 2 stalls in the next `write_bytes_watching_eof`.
            tokio::time::timeout(Duration::from_secs(2), gate.wait_stalled_after(1))
                .await
                .expect("frame 2 should stall after frame 1 flushes");
            let frame2_stalled_at = tokio::time::Instant::now();

            // Schedule Frame 2 to unblock after 100ms (~170ms post-EOF): strictly AFTER the
            // shared 120ms deadline, yet strictly BEFORE a buggy fresh 70ms + 120ms = 190ms deadline.
            let release_frame2 = tokio::task::spawn_local({
                let gate = Arc::clone(&gate);
                async move {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    gate.allow_one_frame();
                }
            });

            let io_res = tokio::time::timeout(Duration::from_secs(2), agent_task)
                .await
                .expect("io_task must terminate at shared eof_deadline")
                .expect("join agent_task");
            let total_elapsed = eof_at.elapsed();
            let frame2_elapsed = frame2_stalled_at.elapsed();
            release_frame2.abort();

            assert!(
                io_res.is_ok(),
                "expected clean timeout termination: {io_res:?}"
            );
            assert_eq!(
                gate.flushed.load(Ordering::Acquire),
                1,
                "frame 2 must time out on the shared deadline before its 100ms stall completes"
            );
            assert!(
                total_elapsed >= Duration::from_millis(100),
                "expected termination near 120ms shared deadline, finished too early in {total_elapsed:?}"
            );
            assert!(
                total_elapsed < Duration::from_millis(180),
                "consecutive writes must share one 120ms eof_deadline (not 190ms/240ms), took {total_elapsed:?}"
            );
            assert!(
                frame2_elapsed < Duration::from_millis(100),
                "frame 2 should only get remaining ~50ms budget (not a fresh 120ms), waited {frame2_elapsed:?}"
            );

            let mut reader = BufReader::new(a2c_client);
            let mut line = String::new();
            reader.read_line(&mut line).await.expect("read frame 1");
            let resp1: Value = serde_json::from_str(&line).expect("json resp 1");
            assert_eq!(resp1.get("id"), Some(&json!(1)));
            assert!(resp1.get("result").is_some());

            let mut trailing = Vec::new();
            reader
                .read_to_end(&mut trailing)
                .await
                .expect("read remaining bytes");
            assert!(
                trailing.is_empty(),
                "expected EOF after frame 1 with no frame 2 written, got: {:?}",
                String::from_utf8_lossy(&trailing)
            );

            tokio::task::yield_now().await;
            assert!(
                agent_dropped.load(Ordering::SeqCst),
                "Agent must be dropped after shared EOF deadline expires"
            );
            drop(agent_conn);
        }

        // Part 2: Frame 1 stalls while an unread scalar-params request sits ahead of EOF.
        // Once Frame 1 finishes after 70ms, `io_pump` reads the unread line and writes the
        // pre-SDK `-32602` error response as Frame 2 — which must also share the same 120ms
        // `eof_deadline` (~50ms remaining), not start a fresh 120ms timeout.
        {
            let (c2a_client, c2a_agent) = tokio::io::duplex(64 * 1024);
            let (a2c_agent, a2c_client) = tokio::io::duplex(64 * 1024);

            let gate = FrameGatedWriterState::new();
            let agent_dropped = Arc::new(AtomicBool::new(false));
            let agent = CountingAgent {
                handled_models: Arc::new(AtomicUsize::new(0)),
                drop_flag: Some(Arc::clone(&agent_dropped)),
                seen_init_versions: Rc::new(RefCell::new(Vec::new())),
            };

            let (agent_conn, agent_io) = acp::AgentSideConnection::new_with_eof_drain_timeout(
                agent,
                FrameGatedWriter {
                    inner: a2c_agent.compat_write(),
                    state: Arc::clone(&gate),
                    wrote_since_flush: false,
                },
                c2a_agent.compat(),
                |fut| {
                    tokio::task::spawn_local(fut);
                },
                drain_timeout,
            );
            let agent_task = tokio::task::spawn_local(agent_io);

            let mut writer = c2a_client;
            writer
                .write_all(
                    b"{\"jsonrpc\":\"2.0\",\"id\":10,\"method\":\"session/set_model\",\"params\":{\"sessionId\":\"s1\",\"modelId\":\"m1\"}}\n",
                )
                .await
                .expect("write request 10");

            tokio::time::timeout(Duration::from_secs(5), gate.wait_stalled_after(0))
                .await
                .expect("frame 1 should stall");

            let eof_at = tokio::time::Instant::now();
            writer
                .write_all(
                    b"{\"jsonrpc\":\"2.0\",\"id\":11,\"method\":\"session/set_model\",\"params\":\"scalar\"}\n",
                )
                .await
                .expect("write unread scalar-params request 11");
            drop(writer);

            tokio::time::sleep(Duration::from_millis(70)).await;
            gate.allow_one_frame();

            tokio::time::timeout(Duration::from_secs(2), gate.wait_stalled_after(1))
                .await
                .expect("pre-sdk error frame 2 should stall after frame 1 flushes");
            let frame2_stalled_at = tokio::time::Instant::now();

            let release_frame2 = tokio::task::spawn_local({
                let gate = Arc::clone(&gate);
                async move {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    gate.allow_one_frame();
                }
            });

            let io_res = tokio::time::timeout(Duration::from_secs(2), agent_task)
                .await
                .expect("io_task must terminate at shared eof_deadline")
                .expect("join agent_task");
            let total_elapsed = eof_at.elapsed();
            let frame2_elapsed = frame2_stalled_at.elapsed();
            release_frame2.abort();

            assert!(
                io_res.is_ok(),
                "expected clean timeout termination: {io_res:?}"
            );
            assert_eq!(
                gate.flushed.load(Ordering::Acquire),
                1,
                "pre-sdk error frame 2 must time out on the shared deadline"
            );
            assert!(
                total_elapsed >= Duration::from_millis(100)
                    && total_elapsed < Duration::from_millis(180),
                "pre-sdk error write must share one 120ms eof_deadline, took {total_elapsed:?}"
            );
            assert!(
                frame2_elapsed < Duration::from_millis(100),
                "pre-sdk error frame 2 should only get remaining ~50ms budget, waited {frame2_elapsed:?}"
            );

            let mut reader = BufReader::new(a2c_client);
            let mut line = String::new();
            reader.read_line(&mut line).await.expect("read frame 1");
            let resp1: Value = serde_json::from_str(&line).expect("json resp 10");
            assert_eq!(resp1.get("id"), Some(&json!(10)));
            assert!(resp1.get("result").is_some());

            let mut trailing = Vec::new();
            reader
                .read_to_end(&mut trailing)
                .await
                .expect("read remaining bytes");
            assert!(trailing.is_empty());

            tokio::task::yield_now().await;
            assert!(agent_dropped.load(Ordering::SeqCst));
            drop(agent_conn);
        }
    });
}

struct CancelRecordingAgent {
    cancels: Rc<RefCell<Vec<String>>>,
}

#[async_trait::async_trait(?Send)]
impl acp::Agent for CancelRecordingAgent {
    async fn initialize(
        &self,
        _args: acp::InitializeRequest,
    ) -> acp::Result<acp::InitializeResponse> {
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
        Ok(acp::NewSessionResponse::new("sess-1"))
    }

    async fn prompt(&self, _args: acp::PromptRequest) -> acp::Result<acp::PromptResponse> {
        Ok(acp::PromptResponse::new(acp::StopReason::EndTurn))
    }

    async fn cancel(&self, args: acp::CancelNotification) -> acp::Result<()> {
        self.cancels
            .borrow_mut()
            .push(args.session_id.0.to_string());
        Ok(())
    }
}

#[test]
fn legacy_null_id_notifications_reach_handlers_and_emit_zero_replies() {
    run_local(async {
        // 1. Client -> Agent: `session/cancel` carrying `"id": null` (both 2.0 and legacy versionless)
        //    reaches `Agent::cancel` and emits zero JSON-RPC replies.
        let (c2a_client, c2a_agent) = tokio::io::duplex(64 * 1024);
        let (a2c_agent, a2c_client) = tokio::io::duplex(64 * 1024);

        let cancels = Rc::new(RefCell::new(Vec::new()));
        let agent = CancelRecordingAgent {
            cancels: Rc::clone(&cancels),
        };
        let (agent_conn, agent_io) = acp::AgentSideConnection::new(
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

        writer
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"id\":null,\"method\":\"session/cancel\",\"params\":{\"sessionId\":\"cancel-null-v2\"}}\n\
                  {\"id\":null,\"method\":\"session/cancel\",\"params\":{\"sessionId\":\"cancel-null-legacy\"}}\n",
            )
            .await
            .expect("write null-id session/cancel notifications");

        tokio::time::timeout(Duration::from_secs(5), async {
            while cancels.borrow().len() < 2 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("both null-id session/cancel notifications should reach Agent::cancel");
        assert_eq!(
            cancels.borrow().as_slice(),
            &["cancel-null-v2".to_owned(), "cancel-null-legacy".to_owned()]
        );

        // Send a follow-up request as a FIFO fence: its reply must be the very first line on the wire.
        writer
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"id\":501,\"method\":\"initialize\",\"params\":{\"protocolVersion\":1}}\n",
            )
            .await
            .expect("write fence request");
        let mut line = String::new();
        tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut line))
            .await
            .expect("read fence response timeout")
            .expect("read fence response");
        let fence_resp: Value = serde_json::from_str(&line).expect("json fence resp");
        assert_eq!(
            fence_resp.get("id"),
            Some(&json!(501)),
            "null-id session/cancel must emit zero replies before fence response; saw: {fence_resp}"
        );
        assert_eq!(
            fence_resp.pointer("/result/protocolVersion"),
            Some(&json!(1))
        );

        drop(writer);
        let res = tokio::time::timeout(Duration::from_secs(5), agent_task)
            .await
            .expect("agent eof")
            .expect("join agent");
        assert!(res.is_ok());

        let mut trailing = Vec::new();
        reader
            .read_to_end(&mut trailing)
            .await
            .expect("read trailing agent bytes");
        assert!(
            trailing.is_empty(),
            "expected zero extra bytes after fence response, got: {:?}",
            String::from_utf8_lossy(&trailing)
        );
        drop(agent_conn);

        // 2. Agent -> Client: `session/update` carrying `"id": null` (both 2.0 and legacy versionless)
        //    reaches `Client::session_notification` and emits zero JSON-RPC replies.
        let (c2a_client, c2a_raw) = tokio::io::duplex(64 * 1024);
        let (a2c_raw, a2c_client) = tokio::io::duplex(64 * 1024);

        let events = Rc::new(RefCell::new(Vec::new()));
        let client = MockClient {
            events: Rc::clone(&events),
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

        let mut raw_writer = a2c_raw;
        let mut raw_reader = BufReader::new(c2a_raw);

        raw_writer
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"id\":null,\"method\":\"session/update\",\"params\":{\"sessionId\":\"s1\",\"update\":{\"sessionUpdate\":\"agent_message_chunk\",\"content\":{\"type\":\"text\",\"text\":\"update-null-v2\"}}}}\n\
                  {\"id\":null,\"method\":\"session/update\",\"params\":{\"sessionId\":\"s1\",\"update\":{\"sessionUpdate\":\"agent_message_chunk\",\"content\":{\"type\":\"text\",\"text\":\"update-null-legacy\"}}}}\n",
            )
            .await
            .expect("write null-id session/update notifications");

        tokio::time::timeout(Duration::from_secs(5), async {
            while events.borrow().len() < 2 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect(
            "both null-id session/update notifications should reach Client::session_notification",
        );
        assert_eq!(
            events.borrow().as_slice(),
            &["update-null-v2".to_owned(), "update-null-legacy".to_owned()]
        );

        // Send a follow-up request as a FIFO fence: its reply must be the very first line on the wire.
        raw_writer
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"id\":502,\"method\":\"session/request_permission\",\"params\":{\"sessionId\":\"s1\",\"toolCall\":{\"toolCallId\":\"tc-1\"},\"options\":[]}}\n",
            )
            .await
            .expect("write client fence request");
        line.clear();
        tokio::time::timeout(Duration::from_secs(5), raw_reader.read_line(&mut line))
            .await
            .expect("read client fence response timeout")
            .expect("read client fence response");
        let client_fence: Value = serde_json::from_str(&line).expect("json client fence");
        assert_eq!(
            client_fence.get("id"),
            Some(&json!(502)),
            "null-id session/update must emit zero replies before fence response; saw: {client_fence}"
        );
        assert!(client_fence.get("result").is_some());

        drop(raw_writer);
        let res = tokio::time::timeout(Duration::from_secs(5), client_task)
            .await
            .expect("client eof")
            .expect("join client");
        assert!(res.is_ok());

        let mut client_trailing = Vec::new();
        raw_reader
            .read_to_end(&mut client_trailing)
            .await
            .expect("read trailing client bytes");
        assert!(
            client_trailing.is_empty(),
            "expected zero extra bytes after client fence response, got: {:?}",
            String::from_utf8_lossy(&client_trailing)
        );
        drop(client_conn);
    });
}

#[test]
fn id_only_legacy_void_replies_resolve_while_peer_stays_open() {
    run_local(async {
        // 1. ClientSideConnection: keep raw peer OPEN across all ID-only replies so EOF
        //    cannot mask a dropped response.
        let (c2a_client, c2a_raw) = tokio::io::duplex(64 * 1024);
        let (a2c_raw, a2c_client) = tokio::io::duplex(64 * 1024);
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

        let (close_client_peer_tx, close_client_peer_rx) = oneshot::channel::<()>();
        let client_peer_task = tokio::task::spawn_local(async move {
            let mut peer_reader = BufReader::new(c2a_raw);
            let mut peer_writer = a2c_raw;
            let mut peer_line = String::new();

            let replies = [
                // 1a. Legacy versionless ID-only void reply for `ext_method`
                |id: Value| json!({ "id": id }),
                // 1b. JSON-RPC 2.0 ID-only void reply for `ext_method`
                |id: Value| json!({ "jsonrpc": "2.0", "id": id }),
                // 1c. Legacy versionless ID-only void reply for `session/load`
                |id: Value| json!({ "id": id }),
                // 1d. JSON-RPC 2.0 ID-only void reply for `session/load`
                |id: Value| json!({ "jsonrpc": "2.0", "id": id }),
            ];

            for build_reply in replies {
                peer_line.clear();
                let n = peer_reader
                    .read_line(&mut peer_line)
                    .await
                    .expect("read client request");
                assert!(n > 0, "unexpected EOF while waiting for client request");
                let req: Value = serde_json::from_str(&peer_line).expect("parse client request");
                let id = req.get("id").cloned().expect("request id");
                let reply = build_reply(id);
                peer_writer
                    .write_all(format!("{reply}\n").as_bytes())
                    .await
                    .expect("write ID-only reply");
                peer_writer.flush().await.expect("flush ID-only reply");
            }

            // 1e. Explicit invalid `"jsonrpc": "1.0"` ID-only frame must NOT be normalized
            //     to `"result": null`; send it before the real 2.0 reply and verify the real
            //     reply resolves the pending request.
            peer_line.clear();
            let n = peer_reader
                .read_line(&mut peer_line)
                .await
                .expect("read client request 1e");
            assert!(n > 0, "unexpected EOF waiting for request 1e");
            let req: Value = serde_json::from_str(&peer_line).expect("parse client request 1e");
            let id = req.get("id").cloned().expect("request id 1e");
            let invalid_v1 = json!({ "jsonrpc": "1.0", "id": id });
            let valid_v2 = json!({ "jsonrpc": "2.0", "id": id, "result": { "v2Fallback": true } });
            peer_writer
                .write_all(format!("{invalid_v1}\n{valid_v2}\n").as_bytes())
                .await
                .expect("write v1 + v2 replies");
            peer_writer.flush().await.expect("flush v1 + v2 replies");

            let _ = close_client_peer_rx.await;
            drop(peer_writer);
            drop(peer_reader);
        });

        let ext_legacy = tokio::time::timeout(
            Duration::from_secs(5),
            client_conn.ext_method(acp::ExtRequest::new(
                "x.ai/void_id_only_legacy",
                serde_json::value::to_raw_value(&json!({}))
                    .expect("raw")
                    .into(),
            )),
        )
        .await
        .expect("versionless ID-only void reply must resolve while peer is open")
        .expect("versionless ID-only void reply should succeed");
        let ext_legacy_val: Value =
            serde_json::from_str(ext_legacy.0.get()).expect("json ext_legacy");
        assert_eq!(ext_legacy_val, Value::Null);

        let ext_v2 = tokio::time::timeout(
            Duration::from_secs(5),
            client_conn.ext_method(acp::ExtRequest::new(
                "x.ai/void_id_only_v2",
                serde_json::value::to_raw_value(&json!({}))
                    .expect("raw")
                    .into(),
            )),
        )
        .await
        .expect("2.0 ID-only void reply must resolve while peer is open")
        .expect("2.0 ID-only void reply should succeed");
        let ext_v2_val: Value = serde_json::from_str(ext_v2.0.get()).expect("json ext_v2");
        assert_eq!(ext_v2_val, Value::Null);

        let load_legacy = tokio::time::timeout(
            Duration::from_secs(5),
            client_conn.load_session(acp::LoadSessionRequest::new("s1", "/tmp")),
        )
        .await
        .expect("versionless ID-only session/load reply must resolve while peer is open")
        .expect("versionless ID-only session/load reply should succeed");
        assert_eq!(load_legacy, acp::LoadSessionResponse::default());

        let load_v2 = tokio::time::timeout(
            Duration::from_secs(5),
            client_conn.load_session(acp::LoadSessionRequest::new("s2", "/tmp")),
        )
        .await
        .expect("2.0 ID-only session/load reply must resolve while peer is open")
        .expect("2.0 ID-only session/load reply should succeed");
        assert_eq!(load_v2, acp::LoadSessionResponse::default());

        let v1_rejected = tokio::time::timeout(
            Duration::from_secs(5),
            client_conn.ext_method(acp::ExtRequest::new(
                "x.ai/v1_not_rewritten",
                serde_json::value::to_raw_value(&json!({}))
                    .expect("raw")
                    .into(),
            )),
        )
        .await
        .expect("fallback 2.0 reply must resolve after ignored 1.0 ID-only frame")
        .expect("fallback 2.0 reply should succeed");
        let v1_rejected_val: Value =
            serde_json::from_str(v1_rejected.0.get()).expect("json v1_rejected");
        assert_eq!(
            v1_rejected_val,
            json!({ "v2Fallback": true }),
            "explicit jsonrpc 1.0 ID-only frame must not be normalized into result:null"
        );

        let _ = close_client_peer_tx.send(());
        client_peer_task.await.expect("join client peer");
        let res = tokio::time::timeout(Duration::from_secs(5), client_task)
            .await
            .expect("client eof")
            .expect("join client");
        assert!(res.is_ok());
        drop(client_conn);

        // 2. AgentSideConnection outbound RPCs also resolve against ID-only replies while peer stays open.
        let (c2a_raw, c2a_agent) = tokio::io::duplex(64 * 1024);
        let (a2c_agent, a2c_raw) = tokio::io::duplex(64 * 1024);
        let agent = MockAgent {
            model: Rc::new(RefCell::new("initial".to_owned())),
            client_conn: Rc::new(RefCell::new(None)),
            ext_notifications: Rc::new(RefCell::new(Vec::new())),
            init_calls: Rc::new(RefCell::new(0)),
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
        let agent_task = tokio::task::spawn_local(agent_io);

        let (close_agent_peer_tx, close_agent_peer_rx) = oneshot::channel::<()>();
        let agent_peer_task = tokio::task::spawn_local(async move {
            let mut peer_reader = BufReader::new(a2c_raw);
            let mut peer_writer = c2a_raw;
            let mut peer_line = String::new();

            let replies = [
                |id: Value| json!({ "id": id }),
                |id: Value| json!({ "jsonrpc": "2.0", "id": id }),
            ];

            for build_reply in replies {
                peer_line.clear();
                let n = peer_reader
                    .read_line(&mut peer_line)
                    .await
                    .expect("read agent outbound request");
                assert!(n > 0, "unexpected EOF waiting for agent request");
                let req: Value = serde_json::from_str(&peer_line).expect("parse agent request");
                let id = req.get("id").cloned().expect("request id");
                let reply = build_reply(id);
                peer_writer
                    .write_all(format!("{reply}\n").as_bytes())
                    .await
                    .expect("write agent ID-only reply");
                peer_writer
                    .flush()
                    .await
                    .expect("flush agent ID-only reply");
            }

            let _ = close_agent_peer_rx.await;
            drop(peer_writer);
            drop(peer_reader);
        });

        for method in [
            "x.ai/agent_void_id_only_legacy",
            "x.ai/agent_void_id_only_v2",
        ] {
            let resp = tokio::time::timeout(
                Duration::from_secs(5),
                agent_conn.ext_method(acp::ExtRequest::new(
                    method,
                    serde_json::value::to_raw_value(&json!({}))
                        .expect("raw")
                        .into(),
                )),
            )
            .await
            .expect("agent outbound ID-only reply must resolve while peer is open")
            .expect("agent outbound ID-only reply should succeed");
            let val: Value = serde_json::from_str(resp.0.get()).expect("json agent resp");
            assert_eq!(val, Value::Null);
        }

        let _ = close_agent_peer_tx.send(());
        agent_peer_task.await.expect("join agent peer");
        let res = tokio::time::timeout(Duration::from_secs(5), agent_task)
            .await
            .expect("agent eof")
            .expect("join agent");
        assert!(res.is_ok());
        drop(agent_conn);
    });
}

// ── 13. Codex Round 6 regressions: EOF out_tx flush behind full budget, `"method": null` legacy replies ──

struct FullBudgetReplyAgent {
    client_conn: Rc<RefCell<Option<acp::AgentSideConnection>>>,
    extra_queued: usize,
    prompt_completed: Arc<Notify>,
    drop_flag: Arc<AtomicBool>,
}

impl Drop for FullBudgetReplyAgent {
    fn drop(&mut self) {
        self.drop_flag.store(true, Ordering::SeqCst);
    }
}

#[async_trait::async_trait(?Send)]
impl acp::Agent for FullBudgetReplyAgent {
    async fn initialize(
        &self,
        _args: acp::InitializeRequest,
    ) -> acp::Result<acp::InitializeResponse> {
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
        Ok(acp::NewSessionResponse::new("sess-budget"))
    }

    async fn prompt(&self, args: acp::PromptRequest) -> acp::Result<acp::PromptResponse> {
        let client = self
            .client_conn
            .borrow()
            .clone()
            .expect("client_conn installed");

        let budget_frames = super::connection::MAX_QUEUED_OUTBOUND_FRAMES;
        for i in 0..budget_frames {
            client
                .session_notification(acp::SessionNotification::new(
                    args.session_id.clone(),
                    acp::SessionUpdate::AgentMessageChunk(acp::ContentChunk::new(
                        acp::ContentBlock::Text(acp::TextContent::new(format!("budget-{i}"))),
                    )),
                ))
                .await?;
        }

        // Queue additional notifications into `out_tx` behind the full outbound
        // budget before returning the completed `prompt` response (whose
        // `OutboundOp::Respond` will queue strictly after them in `out_tx`).
        for i in budget_frames..(budget_frames + self.extra_queued) {
            let client = client.clone();
            let session_id = args.session_id.clone();
            let mut notif_fut = Box::pin(async move {
                let _ = client
                    .session_notification(acp::SessionNotification::new(
                        session_id,
                        acp::SessionUpdate::AgentMessageChunk(acp::ContentChunk::new(
                            acp::ContentBlock::Text(acp::TextContent::new(format!("budget-{i}"))),
                        )),
                    ))
                    .await;
            });
            let _ = futures::poll!(notif_fut.as_mut());
            tokio::task::spawn_local(notif_fut);
        }

        self.prompt_completed.notify_waiters();
        Ok(acp::PromptResponse::new(acp::StopReason::EndTurn))
    }

    async fn cancel(&self, _args: acp::CancelNotification) -> acp::Result<()> {
        Ok(())
    }
}

#[test]
fn eof_drains_queued_reply_behind_full_outbound_budget_when_writer_recovers() {
    run_local(async {
        let (c2a_client, c2a_agent) = tokio::io::duplex(64 * 1024);
        let (a2c_agent, a2c_client) = tokio::io::duplex(1024 * 1024);

        let gate = GatedWriterState::new(false);
        let client_slot = Rc::new(RefCell::new(None));
        let prompt_completed = Arc::new(Notify::new());
        let agent_dropped = Arc::new(AtomicBool::new(false));
        let extra_queued = 4;
        let total_notifs = super::connection::MAX_QUEUED_OUTBOUND_FRAMES + extra_queued;

        let agent = FullBudgetReplyAgent {
            client_conn: Rc::clone(&client_slot),
            extra_queued,
            prompt_completed: Arc::clone(&prompt_completed),
            drop_flag: Arc::clone(&agent_dropped),
        };

        let drain_timeout = Duration::from_millis(500);
        let (agent_conn, agent_io) = acp::AgentSideConnection::new_with_eof_drain_timeout(
            agent,
            GatedWriter {
                inner: a2c_agent.compat_write(),
                state: Arc::clone(&gate),
            },
            c2a_agent.compat(),
            |fut| {
                tokio::task::spawn_local(fut);
            },
            drain_timeout,
        );
        *client_slot.borrow_mut() = Some(agent_conn.clone());
        let agent_task = tokio::task::spawn_local(agent_io);

        let stalled = gate.stalled.notified();
        tokio::pin!(stalled);
        stalled.as_mut().enable();

        let completed = prompt_completed.notified();
        tokio::pin!(completed);
        completed.as_mut().enable();

        let mut writer = c2a_client;
        writer
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"id\":9001,\"method\":\"session/prompt\",\"params\":{\"sessionId\":\"sess-budget\",\"prompt\":[]}}\n",
            )
            .await
            .expect("write prompt request");

        tokio::time::timeout(Duration::from_secs(5), stalled)
            .await
            .expect("writer should stall on first notification");
        tokio::time::timeout(Duration::from_secs(5), completed)
            .await
            .expect("prompt should fill outbound budget and return");

        // Let the inbound request task enqueue `OutboundOp::Respond` into `out_tx`
        // behind the full outbound budget while the writer remains stalled.
        tokio::time::sleep(Duration::from_millis(20)).await;

        // Half-close stdin (EOF) while the writer is still blocked and budget is full.
        drop(writer);

        // Pause briefly (well under 500ms `eof_drain_timeout`) so `write_bytes_watching_eof`
        // observes EOF and latches `eof_deadline` before the writer recovers.
        tokio::time::sleep(Duration::from_millis(50)).await;
        gate.release();

        let io_res = tokio::time::timeout(Duration::from_secs(5), agent_task)
            .await
            .expect("io_task should drain and finish cleanly")
            .expect("join agent_task");
        assert!(
            io_res.is_ok(),
            "expected clean EOF drain Ok(()), got {io_res:?}"
        );

        let mut reader = BufReader::new(a2c_client);
        let mut received_chunks = Vec::with_capacity(total_notifs);
        for idx in 0..total_notifs {
            let mut line = String::new();
            let n = tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut line))
                .await
                .expect("read notification timeout")
                .expect("read notification");
            assert!(
                n > 0,
                "unexpected EOF on outgoing wire after {idx} of {total_notifs} notifications"
            );
            let msg: Value = serde_json::from_str(&line).expect("json notification");
            assert_eq!(
                msg.get("method"),
                Some(&json!("session/update")),
                "line {idx} must be session/update before prompt response; saw: {msg}"
            );
            let text = msg
                .pointer("/params/update/content/text")
                .and_then(Value::as_str)
                .expect("chunk text")
                .to_owned();
            received_chunks.push(text);
        }
        let expected_chunks: Vec<String> =
            (0..total_notifs).map(|i| format!("budget-{i}")).collect();
        assert_eq!(received_chunks, expected_chunks);

        let mut resp_line = String::new();
        let resp_n = tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut resp_line))
            .await
            .expect("read prompt response timeout")
            .expect("read prompt response");
        assert!(
            resp_n > 0,
            "completed prompt response queued behind full outbound budget must not be lost on EOF"
        );
        let resp: Value = serde_json::from_str(&resp_line).expect("json prompt response");
        assert_eq!(resp.get("id"), Some(&json!(9001)));
        assert_eq!(
            resp.pointer("/result/stopReason"),
            Some(&json!("end_turn")),
            "expected prompt response after all notifications; saw: {resp}"
        );

        let mut trailing = Vec::new();
        reader
            .read_to_end(&mut trailing)
            .await
            .expect("read trailing outgoing bytes");
        assert!(
            trailing.is_empty(),
            "expected EOF immediately after prompt response, got: {:?}",
            String::from_utf8_lossy(&trailing)
        );

        tokio::task::yield_now().await;
        assert!(
            agent_dropped.load(Ordering::SeqCst),
            "Agent must be dropped cleanly after EOF drain completes"
        );
        drop(agent_conn);
    });
}

#[test]
fn responses_with_null_method_resolve_while_peer_stays_open() {
    run_local(async {
        // 1. ClientSideConnection: keep raw peer OPEN across all replies so EOF cannot
        //    mask a dropped response.
        let (c2a_client, c2a_raw) = tokio::io::duplex(64 * 1024);
        let (a2c_raw, a2c_client) = tokio::io::duplex(64 * 1024);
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

        let (close_client_peer_tx, close_client_peer_rx) = oneshot::channel::<()>();
        let client_peer_task = tokio::task::spawn_local(async move {
            let mut peer_reader = BufReader::new(c2a_raw);
            let mut peer_writer = a2c_raw;
            let mut peer_line = String::new();

            let replies = [
                // 1a. Versionless success reply with `"method": null`
                |id: Value| {
                    json!({
                        "id": id,
                        "method": null,
                        "result": { "ok": "legacy" }
                    })
                },
                // 1b. JSON-RPC 2.0 success reply with `"method": null` and companion `"error": null`
                |id: Value| {
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "method": null,
                        "result": { "ok": "v2" },
                        "error": null
                    })
                },
                // 1c. Versionless error reply with `"method": null`
                |id: Value| {
                    json!({
                        "id": id,
                        "method": null,
                        "error": { "code": -32000, "message": "legacy-null-method" }
                    })
                },
                // 1d. JSON-RPC 2.0 error reply with `"method": null` and companion `"result": null`
                |id: Value| {
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "method": null,
                        "result": null,
                        "error": { "code": -32001, "message": "v2-null-method" }
                    })
                },
            ];

            for build_reply in replies {
                peer_line.clear();
                let n = peer_reader
                    .read_line(&mut peer_line)
                    .await
                    .expect("read client request");
                assert!(n > 0, "unexpected EOF waiting for client request");
                let req: Value = serde_json::from_str(&peer_line).expect("parse client request");
                let id = req.get("id").cloned().expect("request id");
                let reply = build_reply(id);
                peer_writer
                    .write_all(format!("{reply}\n").as_bytes())
                    .await
                    .expect("write null-method reply");
                peer_writer.flush().await.expect("flush null-method reply");
            }

            // 1e. Explicit `"jsonrpc": "1.0"` with `"method": null` must NOT be normalized
            //     into a valid 2.0 reply; send it ahead of the real 2.0 reply and verify the
            //     real 2.0 reply resolves the pending request.
            peer_line.clear();
            let n = peer_reader
                .read_line(&mut peer_line)
                .await
                .expect("read client request 1e");
            assert!(n > 0, "unexpected EOF waiting for request 1e");
            let req: Value = serde_json::from_str(&peer_line).expect("parse client request 1e");
            let id = req.get("id").cloned().expect("request id 1e");
            let invalid_v1 = json!({
                "jsonrpc": "1.0",
                "id": id,
                "method": null,
                "result": { "shouldIgnore": true }
            });
            let valid_v2 = json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": { "v2Fallback": true }
            });
            peer_writer
                .write_all(format!("{invalid_v1}\n{valid_v2}\n").as_bytes())
                .await
                .expect("write v1 + v2 replies");
            peer_writer.flush().await.expect("flush v1 + v2 replies");

            let _ = close_client_peer_rx.await;
            drop(peer_writer);
            drop(peer_reader);
        });

        let ok_legacy = tokio::time::timeout(
            Duration::from_secs(5),
            client_conn.ext_method(acp::ExtRequest::new(
                "x.ai/null_method_ok_legacy",
                serde_json::value::to_raw_value(&json!({}))
                    .expect("raw")
                    .into(),
            )),
        )
        .await
        .expect("versionless success reply with method:null must resolve while peer is open")
        .expect("versionless success reply with method:null should succeed");
        let ok_legacy_val: Value = serde_json::from_str(ok_legacy.0.get()).expect("json ok_legacy");
        assert_eq!(ok_legacy_val, json!({ "ok": "legacy" }));

        let ok_v2 = tokio::time::timeout(
            Duration::from_secs(5),
            client_conn.ext_method(acp::ExtRequest::new(
                "x.ai/null_method_ok_v2",
                serde_json::value::to_raw_value(&json!({}))
                    .expect("raw")
                    .into(),
            )),
        )
        .await
        .expect("2.0 success reply with method:null must resolve while peer is open")
        .expect("2.0 success reply with method:null should succeed");
        let ok_v2_val: Value = serde_json::from_str(ok_v2.0.get()).expect("json ok_v2");
        assert_eq!(ok_v2_val, json!({ "ok": "v2" }));

        let err_legacy = tokio::time::timeout(
            Duration::from_secs(5),
            client_conn.ext_method(acp::ExtRequest::new(
                "x.ai/null_method_err_legacy",
                serde_json::value::to_raw_value(&json!({}))
                    .expect("raw")
                    .into(),
            )),
        )
        .await
        .expect("versionless error reply with method:null must resolve while peer is open")
        .expect_err("versionless error reply with method:null should return Err");
        assert_eq!(i32::from(err_legacy.code), -32000);
        assert_eq!(err_legacy.message, "legacy-null-method");

        let err_v2 = tokio::time::timeout(
            Duration::from_secs(5),
            client_conn.ext_method(acp::ExtRequest::new(
                "x.ai/null_method_err_v2",
                serde_json::value::to_raw_value(&json!({}))
                    .expect("raw")
                    .into(),
            )),
        )
        .await
        .expect("2.0 error reply with method:null must resolve while peer is open")
        .expect_err("2.0 error reply with method:null should return Err");
        assert_eq!(i32::from(err_v2.code), -32001);
        assert_eq!(err_v2.message, "v2-null-method");

        let v1_untouched = tokio::time::timeout(
            Duration::from_secs(5),
            client_conn.ext_method(acp::ExtRequest::new(
                "x.ai/null_method_v1_untouched",
                serde_json::value::to_raw_value(&json!({}))
                    .expect("raw")
                    .into(),
            )),
        )
        .await
        .expect("fallback 2.0 reply must resolve after untouched 1.0 method:null frame")
        .expect("fallback 2.0 reply should succeed");
        let v1_untouched_val: Value =
            serde_json::from_str(v1_untouched.0.get()).expect("json v1_untouched");
        assert_eq!(
            v1_untouched_val,
            json!({ "v2Fallback": true }),
            "explicit jsonrpc 1.0 frame with method:null must be left untouched"
        );

        let _ = close_client_peer_tx.send(());
        client_peer_task.await.expect("join client peer");
        let res = tokio::time::timeout(Duration::from_secs(5), client_task)
            .await
            .expect("client eof")
            .expect("join client");
        assert!(res.is_ok());
        drop(client_conn);

        // 2. AgentSideConnection outbound RPCs also resolve `"method": null` replies while
        //    keeping the peer open and leaving `"jsonrpc": "1.0"` untouched.
        let (c2a_raw, c2a_agent) = tokio::io::duplex(64 * 1024);
        let (a2c_agent, a2c_raw) = tokio::io::duplex(64 * 1024);
        let agent = MockAgent {
            model: Rc::new(RefCell::new("initial".to_owned())),
            client_conn: Rc::new(RefCell::new(None)),
            ext_notifications: Rc::new(RefCell::new(Vec::new())),
            init_calls: Rc::new(RefCell::new(0)),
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
        let agent_task = tokio::task::spawn_local(agent_io);

        let (close_agent_peer_tx, close_agent_peer_rx) = oneshot::channel::<()>();
        let agent_peer_task = tokio::task::spawn_local(async move {
            let mut peer_reader = BufReader::new(a2c_raw);
            let mut peer_writer = c2a_raw;
            let mut peer_line = String::new();

            let replies = [
                // 2a. Versionless success reply with `"method": null`
                |id: Value| {
                    json!({
                        "id": id,
                        "method": null,
                        "result": { "agentOk": "legacy" }
                    })
                },
                // 2b. JSON-RPC 2.0 success reply with `"method": null` and companion `"error": null`
                |id: Value| {
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "method": null,
                        "result": { "agentOk": "v2" },
                        "error": null
                    })
                },
                // 2c. Versionless error reply with `"method": null`
                |id: Value| {
                    json!({
                        "id": id,
                        "method": null,
                        "error": { "code": -32000, "message": "agent-legacy-null-method" }
                    })
                },
                // 2d. JSON-RPC 2.0 error reply with `"method": null` and companion `"result": null`
                |id: Value| {
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "method": null,
                        "result": null,
                        "error": { "code": -32001, "message": "agent-v2-null-method" }
                    })
                },
            ];

            for build_reply in replies {
                peer_line.clear();
                let n = peer_reader
                    .read_line(&mut peer_line)
                    .await
                    .expect("read agent outbound request");
                assert!(n > 0, "unexpected EOF waiting for agent request");
                let req: Value = serde_json::from_str(&peer_line).expect("parse agent request");
                let id = req.get("id").cloned().expect("request id");
                let reply = build_reply(id);
                peer_writer
                    .write_all(format!("{reply}\n").as_bytes())
                    .await
                    .expect("write agent null-method reply");
                peer_writer
                    .flush()
                    .await
                    .expect("flush agent null-method reply");
            }

            // 2e. Explicit `"jsonrpc": "1.0"` with `"method": null` left untouched on agent side too.
            peer_line.clear();
            let n = peer_reader
                .read_line(&mut peer_line)
                .await
                .expect("read agent request 2e");
            assert!(n > 0, "unexpected EOF waiting for agent request 2e");
            let req: Value = serde_json::from_str(&peer_line).expect("parse agent request 2e");
            let id = req.get("id").cloned().expect("request id 2e");
            let invalid_v1 = json!({
                "jsonrpc": "1.0",
                "id": id,
                "method": null,
                "result": { "shouldIgnore": true }
            });
            let valid_v2 = json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": { "v2Fallback": true }
            });
            peer_writer
                .write_all(format!("{invalid_v1}\n{valid_v2}\n").as_bytes())
                .await
                .expect("write agent v1 + v2 replies");
            peer_writer
                .flush()
                .await
                .expect("flush agent v1 + v2 replies");

            let _ = close_agent_peer_rx.await;
            drop(peer_writer);
            drop(peer_reader);
        });

        let agent_ok_legacy = tokio::time::timeout(
            Duration::from_secs(5),
            agent_conn.ext_method(acp::ExtRequest::new(
                "x.ai/agent_null_method_ok_legacy",
                serde_json::value::to_raw_value(&json!({}))
                    .expect("raw")
                    .into(),
            )),
        )
        .await
        .expect("agent versionless success with method:null must resolve while peer is open")
        .expect("agent versionless success with method:null should succeed");
        let agent_ok_legacy_val: Value =
            serde_json::from_str(agent_ok_legacy.0.get()).expect("json agent_ok_legacy");
        assert_eq!(agent_ok_legacy_val, json!({ "agentOk": "legacy" }));

        let agent_ok_v2 = tokio::time::timeout(
            Duration::from_secs(5),
            agent_conn.ext_method(acp::ExtRequest::new(
                "x.ai/agent_null_method_ok_v2",
                serde_json::value::to_raw_value(&json!({}))
                    .expect("raw")
                    .into(),
            )),
        )
        .await
        .expect("agent 2.0 success with method:null must resolve while peer is open")
        .expect("agent 2.0 success with method:null should succeed");
        let agent_ok_v2_val: Value =
            serde_json::from_str(agent_ok_v2.0.get()).expect("json agent_ok_v2");
        assert_eq!(agent_ok_v2_val, json!({ "agentOk": "v2" }));

        let agent_err_legacy = tokio::time::timeout(
            Duration::from_secs(5),
            agent_conn.ext_method(acp::ExtRequest::new(
                "x.ai/agent_null_method_err_legacy",
                serde_json::value::to_raw_value(&json!({}))
                    .expect("raw")
                    .into(),
            )),
        )
        .await
        .expect("agent versionless error with method:null must resolve while peer is open")
        .expect_err("agent versionless error with method:null should return Err");
        assert_eq!(i32::from(agent_err_legacy.code), -32000);
        assert_eq!(agent_err_legacy.message, "agent-legacy-null-method");

        let agent_err_v2 = tokio::time::timeout(
            Duration::from_secs(5),
            agent_conn.ext_method(acp::ExtRequest::new(
                "x.ai/agent_null_method_err_v2",
                serde_json::value::to_raw_value(&json!({}))
                    .expect("raw")
                    .into(),
            )),
        )
        .await
        .expect("agent 2.0 error with method:null must resolve while peer is open")
        .expect_err("agent 2.0 error with method:null should return Err");
        assert_eq!(i32::from(agent_err_v2.code), -32001);
        assert_eq!(agent_err_v2.message, "agent-v2-null-method");

        let agent_v1_untouched = tokio::time::timeout(
            Duration::from_secs(5),
            agent_conn.ext_method(acp::ExtRequest::new(
                "x.ai/agent_null_method_v1_untouched",
                serde_json::value::to_raw_value(&json!({}))
                    .expect("raw")
                    .into(),
            )),
        )
        .await
        .expect("agent fallback 2.0 reply must resolve after untouched 1.0 method:null frame")
        .expect("agent fallback 2.0 reply should succeed");
        let agent_v1_untouched_val: Value =
            serde_json::from_str(agent_v1_untouched.0.get()).expect("json agent_v1_untouched");
        assert_eq!(
            agent_v1_untouched_val,
            json!({ "v2Fallback": true }),
            "agent explicit jsonrpc 1.0 frame with method:null must be left untouched"
        );

        let _ = close_agent_peer_tx.send(());
        agent_peer_task.await.expect("join agent peer");
        let res = tokio::time::timeout(Duration::from_secs(5), agent_task)
            .await
            .expect("agent eof")
            .expect("join agent");
        assert!(res.is_ok());
        drop(agent_conn);
    });
}
