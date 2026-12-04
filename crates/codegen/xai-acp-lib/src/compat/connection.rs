//! `AgentSideConnection` and `ClientSideConnection` backed by `agent-client-protocol` 5.6.1.
//!
//! Bridges the `Send + 'static` SDK 5.6.1 protocol engine (`Builder::new(Agent)` /
//! `Builder::new(Client)`) to `0.10.4`'s `?Send` [`Agent`] / [`Client`] traits running on
//! a caller-supplied `LocalSet` spawner, while preserving wire compatibility for
//! `session/set_model`, `models` in session responses, legacy string `protocolVersion`,
//! correlated error responses for scalar `params`, automatic `_` extension method
//! prefixing/stripping, unified FIFO ordering across notifications and responses,
//! bounded writer backpressure with an EOF drain deadline, and cancellation-free
//! dropped caller futures.

use std::{
    future::Future,
    io,
    pin::pin,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use agent_client_protocol::{self as sdk, v1::schema as v1};
use futures::{
    AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, FutureExt as _, StreamExt as _,
    future::LocalBoxFuture,
};
use serde::{Serialize, de::DeserializeOwned};
use tokio::sync::{Notify, mpsc, oneshot};

use super::{
    model::{AGENT_METHOD_NAMES, SetSessionModelRequest, SetSessionModelResponse},
    session_responses::{LoadSessionResponse, NewSessionResponse, ResumeSessionResponse},
    traits::{Agent, Client},
};

const OUTBOUND_OP_CAPACITY: usize = 256;
pub(crate) const MAX_QUEUED_OUTBOUND_FRAMES: usize = 256;
const DEFAULT_EOF_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_LINE_SIZE: usize = 64 * 1024 * 1024;
/// Cap on unread incoming bytes staged by `PeekableLineReader::peek_for_eof` while
/// an outbound write is blocked. Because `AsyncRead` has no out-of-band peer-closure
/// signal, this is a deliberate tradeoff: bounding unread staging at 64 KiB prevents
/// unbounded memory growth while keeping live reconnecting writers (such as
/// `leader_bridge`) alive without spurious timeouts — matching `0.10.4` on live
/// connections while strictly improving post-EOF teardown.
const MAX_EOF_PEEK_BYTES: usize = 64 * 1024;
const READ_CHUNK_SIZE: usize = 8 * 1024;

#[derive(Clone, Copy)]
enum ConnectionRole {
    Agent,
    Client,
}

#[derive(Clone, Default)]
struct OutboundBudget {
    queued: Arc<AtomicUsize>,
    space_available: Arc<Notify>,
}

impl OutboundBudget {
    async fn acquire(&self) {
        loop {
            if self.queued.load(Ordering::Acquire) < MAX_QUEUED_OUTBOUND_FRAMES {
                self.queued.fetch_add(1, Ordering::AcqRel);
                return;
            }
            let notified = self.space_available.notified();
            tokio::pin!(notified);
            // Register the waiter before re-checking `queued` to avoid lost wakeups.
            notified.as_mut().enable();
            if self.queued.load(Ordering::Acquire) < MAX_QUEUED_OUTBOUND_FRAMES {
                self.queued.fetch_add(1, Ordering::AcqRel);
                return;
            }
            notified.await;
        }
    }

    fn release_one(&self) {
        let _ = self
            .queued
            .try_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
                cur.checked_sub(1)
            });
        self.space_available.notify_waiters();
    }
}

enum OutboundOp {
    Request {
        method: String,
        params: serde_json::Value,
        reply: oneshot::Sender<v1::Result<serde_json::Value>>,
    },
    Notification {
        method: String,
        params: serde_json::Value,
        reply: oneshot::Sender<v1::Result<()>>,
    },
    Respond {
        responder: Box<sdk::Responder<serde_json::Value>>,
        result: sdk::Result<serde_json::Value>,
    },
    Flush(oneshot::Sender<()>),
}

enum InboundItem {
    Request {
        method: String,
        params: serde_json::Value,
        responder: Box<sdk::Responder<serde_json::Value>>,
    },
    Notification {
        method: String,
        params: serde_json::Value,
    },
}

/// An agent-side connection to a client.
///
/// Implements [`Client`] so agents can invoke client RPC methods and send session updates.
#[derive(Clone, Debug)]
pub struct AgentSideConnection {
    out_tx: mpsc::Sender<OutboundOp>,
}

impl AgentSideConnection {
    /// Creates a new agent-side connection to a client.
    pub fn new(
        agent: impl Agent + 'static,
        outgoing_bytes: impl Unpin + AsyncWrite,
        incoming_bytes: impl Unpin + AsyncRead,
        spawn: impl Fn(LocalBoxFuture<'static, ()>) + 'static,
    ) -> (Self, impl Future<Output = v1::Result<()>>) {
        Self::new_with_eof_drain_timeout(
            agent,
            outgoing_bytes,
            incoming_bytes,
            spawn,
            DEFAULT_EOF_DRAIN_TIMEOUT,
        )
    }

    pub(crate) fn new_with_eof_drain_timeout(
        agent: impl Agent + 'static,
        outgoing_bytes: impl Unpin + AsyncWrite,
        incoming_bytes: impl Unpin + AsyncRead,
        spawn: impl Fn(LocalBoxFuture<'static, ()>) + 'static,
        eof_drain_timeout: Duration,
    ) -> (Self, impl Future<Output = v1::Result<()>>) {
        let (out_tx, mut out_rx) = mpsc::channel::<OutboundOp>(OUTBOUND_OP_CAPACITY);
        let (in_tx, mut in_rx) = mpsc::unbounded_channel::<InboundItem>();
        let outbound_budget = OutboundBudget::default();

        let agent = Rc::new(agent);
        let spawn = Rc::new(spawn);
        let inbound_out_tx = out_tx.clone();
        spawn({
            let spawn = Rc::clone(&spawn);
            async move {
                while let Some(item) = in_rx.recv().await {
                    let agent = Rc::clone(&agent);
                    match item {
                        InboundItem::Request {
                            method,
                            params,
                            responder,
                        } => {
                            let out_tx = inbound_out_tx.clone();
                            spawn(
                                async move {
                                    let res =
                                        dispatch_agent_request(&*agent, &method, params).await;
                                    let _ = out_tx
                                        .send(OutboundOp::Respond {
                                            responder,
                                            result: res.map_err(sdk::Error::from),
                                        })
                                        .await;
                                }
                                .boxed_local(),
                            );
                        }
                        InboundItem::Notification { method, params } => {
                            spawn(
                                async move {
                                    if let Err(err) =
                                        dispatch_agent_notification(&*agent, &method, params).await
                                    {
                                        tracing::error!(
                                            %method,
                                            error = ?err,
                                            "failed to handle agent notification"
                                        );
                                    }
                                }
                                .boxed_local(),
                            );
                        }
                    }
                }
            }
            .boxed_local()
        });

        let (sdk_channel, bridge_channel) = sdk::Channel::duplex();
        let sdk_budget = outbound_budget.clone();
        let sdk_fut = async move {
            sdk::Builder::new(sdk::Agent)
                .on_receive_dispatch(
                    async move |dispatch: sdk::Dispatch<
                        sdk::UntypedMessage,
                        sdk::UntypedMessage,
                    >,
                                _cx| {
                        route_inbound_dispatch(dispatch, &in_tx)
                    },
                    sdk::on_receive_dispatch!(),
                )
                .with_spawned(move |cx| async move {
                    drive_outbound_ops(&cx, &mut out_rx, &sdk_budget).await;
                    Ok(())
                })
                .connect_to(sdk_channel)
                .await
        };

        let io_task = drive_connection_io(
            sdk_fut,
            bridge_channel,
            outgoing_bytes,
            incoming_bytes,
            ConnectionIoOptions {
                role: ConnectionRole::Agent,
                out_tx: out_tx.clone(),
                outbound_budget,
                eof_drain_timeout,
            },
        );
        (Self { out_tx }, io_task)
    }
}

#[async_trait::async_trait(?Send)]
impl Client for AgentSideConnection {
    async fn request_permission(
        &self,
        args: v1::RequestPermissionRequest,
    ) -> v1::Result<v1::RequestPermissionResponse> {
        send_request(
            &self.out_tx,
            v1::CLIENT_METHOD_NAMES.session_request_permission,
            args,
        )
        .await
    }

    async fn write_text_file(
        &self,
        args: v1::WriteTextFileRequest,
    ) -> v1::Result<v1::WriteTextFileResponse> {
        send_request(
            &self.out_tx,
            v1::CLIENT_METHOD_NAMES.fs_write_text_file,
            args,
        )
        .await
    }

    async fn read_text_file(
        &self,
        args: v1::ReadTextFileRequest,
    ) -> v1::Result<v1::ReadTextFileResponse> {
        send_request(
            &self.out_tx,
            v1::CLIENT_METHOD_NAMES.fs_read_text_file,
            args,
        )
        .await
    }

    async fn create_terminal(
        &self,
        args: v1::CreateTerminalRequest,
    ) -> v1::Result<v1::CreateTerminalResponse> {
        send_request(&self.out_tx, v1::CLIENT_METHOD_NAMES.terminal_create, args).await
    }

    async fn terminal_output(
        &self,
        args: v1::TerminalOutputRequest,
    ) -> v1::Result<v1::TerminalOutputResponse> {
        send_request(&self.out_tx, v1::CLIENT_METHOD_NAMES.terminal_output, args).await
    }

    async fn release_terminal(
        &self,
        args: v1::ReleaseTerminalRequest,
    ) -> v1::Result<v1::ReleaseTerminalResponse> {
        send_request(&self.out_tx, v1::CLIENT_METHOD_NAMES.terminal_release, args).await
    }

    async fn wait_for_terminal_exit(
        &self,
        args: v1::WaitForTerminalExitRequest,
    ) -> v1::Result<v1::WaitForTerminalExitResponse> {
        send_request(
            &self.out_tx,
            v1::CLIENT_METHOD_NAMES.terminal_wait_for_exit,
            args,
        )
        .await
    }

    async fn kill_terminal(
        &self,
        args: v1::KillTerminalRequest,
    ) -> v1::Result<v1::KillTerminalResponse> {
        send_request(&self.out_tx, v1::CLIENT_METHOD_NAMES.terminal_kill, args).await
    }

    async fn session_notification(&self, args: v1::SessionNotification) -> v1::Result<()> {
        send_notification(&self.out_tx, v1::CLIENT_METHOD_NAMES.session_update, args).await
    }

    async fn ext_method(&self, args: v1::ExtRequest) -> v1::Result<v1::ExtResponse> {
        send_ext_request(&self.out_tx, args).await
    }

    async fn ext_notification(&self, args: v1::ExtNotification) -> v1::Result<()> {
        send_ext_notification(&self.out_tx, args).await
    }
}

/// A client-side connection to an agent.
///
/// Implements [`Agent`] so clients can initialize sessions, send prompts, and manage sessions.
#[derive(Clone, Debug)]
pub struct ClientSideConnection {
    out_tx: mpsc::Sender<OutboundOp>,
}

impl ClientSideConnection {
    /// Creates a new client-side connection to an agent.
    pub fn new(
        client: impl Client + 'static,
        outgoing_bytes: impl Unpin + AsyncWrite,
        incoming_bytes: impl Unpin + AsyncRead,
        spawn: impl Fn(LocalBoxFuture<'static, ()>) + 'static,
    ) -> (Self, impl Future<Output = v1::Result<()>>) {
        Self::new_with_eof_drain_timeout(
            client,
            outgoing_bytes,
            incoming_bytes,
            spawn,
            DEFAULT_EOF_DRAIN_TIMEOUT,
        )
    }

    pub(crate) fn new_with_eof_drain_timeout(
        client: impl Client + 'static,
        outgoing_bytes: impl Unpin + AsyncWrite,
        incoming_bytes: impl Unpin + AsyncRead,
        spawn: impl Fn(LocalBoxFuture<'static, ()>) + 'static,
        eof_drain_timeout: Duration,
    ) -> (Self, impl Future<Output = v1::Result<()>>) {
        let (out_tx, mut out_rx) = mpsc::channel::<OutboundOp>(OUTBOUND_OP_CAPACITY);
        let (in_tx, mut in_rx) = mpsc::unbounded_channel::<InboundItem>();
        let outbound_budget = OutboundBudget::default();

        let client = Rc::new(client);
        let spawn = Rc::new(spawn);
        let inbound_out_tx = out_tx.clone();
        spawn({
            let spawn = Rc::clone(&spawn);
            async move {
                while let Some(item) = in_rx.recv().await {
                    let client = Rc::clone(&client);
                    match item {
                        InboundItem::Request {
                            method,
                            params,
                            responder,
                        } => {
                            let out_tx = inbound_out_tx.clone();
                            spawn(
                                async move {
                                    let res =
                                        dispatch_client_request(&*client, &method, params).await;
                                    let _ = out_tx
                                        .send(OutboundOp::Respond {
                                            responder,
                                            result: res.map_err(sdk::Error::from),
                                        })
                                        .await;
                                }
                                .boxed_local(),
                            );
                        }
                        InboundItem::Notification { method, params } => {
                            spawn(
                                async move {
                                    if let Err(err) =
                                        dispatch_client_notification(&*client, &method, params)
                                            .await
                                    {
                                        tracing::error!(
                                            %method,
                                            error = ?err,
                                            "failed to handle client notification"
                                        );
                                    }
                                }
                                .boxed_local(),
                            );
                        }
                    }
                }
            }
            .boxed_local()
        });

        let (sdk_channel, bridge_channel) = sdk::Channel::duplex();
        let sdk_budget = outbound_budget.clone();
        let sdk_fut = async move {
            sdk::Builder::new(sdk::Client)
                .on_receive_dispatch(
                    async move |dispatch: sdk::Dispatch<
                        sdk::UntypedMessage,
                        sdk::UntypedMessage,
                    >,
                                _cx| {
                        route_inbound_dispatch(dispatch, &in_tx)
                    },
                    sdk::on_receive_dispatch!(),
                )
                .with_spawned(move |cx| async move {
                    drive_outbound_ops(&cx, &mut out_rx, &sdk_budget).await;
                    Ok(())
                })
                .connect_to(sdk_channel)
                .await
        };

        let io_task = drive_connection_io(
            sdk_fut,
            bridge_channel,
            outgoing_bytes,
            incoming_bytes,
            ConnectionIoOptions {
                role: ConnectionRole::Client,
                out_tx: out_tx.clone(),
                outbound_budget,
                eof_drain_timeout,
            },
        );
        (Self { out_tx }, io_task)
    }
}

#[async_trait::async_trait(?Send)]
impl Agent for ClientSideConnection {
    async fn initialize(&self, args: v1::InitializeRequest) -> v1::Result<v1::InitializeResponse> {
        let params = serde_json::to_value(args).map_err(v1::Error::into_internal_error)?;
        let mut value = send_raw_request(
            &self.out_tx,
            AGENT_METHOD_NAMES.initialize.to_owned(),
            params,
        )
        .await?;
        normalize_legacy_protocol_version(&mut value);
        serde_json::from_value(value).map_err(|err| {
            v1::Error::internal_error().data(format!("failed to deserialize response: {err}"))
        })
    }

    async fn authenticate(
        &self,
        args: v1::AuthenticateRequest,
    ) -> v1::Result<v1::AuthenticateResponse> {
        send_request(&self.out_tx, AGENT_METHOD_NAMES.authenticate, args).await
    }

    async fn logout(&self, args: v1::LogoutRequest) -> v1::Result<v1::LogoutResponse> {
        send_request(&self.out_tx, AGENT_METHOD_NAMES.logout, args).await
    }

    async fn new_session(&self, args: v1::NewSessionRequest) -> v1::Result<NewSessionResponse> {
        send_request(&self.out_tx, AGENT_METHOD_NAMES.session_new, args).await
    }

    async fn load_session(&self, args: v1::LoadSessionRequest) -> v1::Result<LoadSessionResponse> {
        send_request(&self.out_tx, AGENT_METHOD_NAMES.session_load, args).await
    }

    async fn set_session_mode(
        &self,
        args: v1::SetSessionModeRequest,
    ) -> v1::Result<v1::SetSessionModeResponse> {
        send_request(&self.out_tx, AGENT_METHOD_NAMES.session_set_mode, args).await
    }

    async fn set_session_model(
        &self,
        args: SetSessionModelRequest,
    ) -> v1::Result<SetSessionModelResponse> {
        send_request(&self.out_tx, AGENT_METHOD_NAMES.session_set_model, args).await
    }

    async fn set_session_config_option(
        &self,
        args: v1::SetSessionConfigOptionRequest,
    ) -> v1::Result<v1::SetSessionConfigOptionResponse> {
        send_request(
            &self.out_tx,
            AGENT_METHOD_NAMES.session_set_config_option,
            args,
        )
        .await
    }

    async fn list_sessions(
        &self,
        args: v1::ListSessionsRequest,
    ) -> v1::Result<v1::ListSessionsResponse> {
        send_request(&self.out_tx, AGENT_METHOD_NAMES.session_list, args).await
    }

    async fn resume_session(
        &self,
        args: v1::ResumeSessionRequest,
    ) -> v1::Result<ResumeSessionResponse> {
        send_request(&self.out_tx, AGENT_METHOD_NAMES.session_resume, args).await
    }

    async fn close_session(
        &self,
        args: v1::CloseSessionRequest,
    ) -> v1::Result<v1::CloseSessionResponse> {
        send_request(&self.out_tx, AGENT_METHOD_NAMES.session_close, args).await
    }

    async fn prompt(&self, args: v1::PromptRequest) -> v1::Result<v1::PromptResponse> {
        send_request(&self.out_tx, AGENT_METHOD_NAMES.session_prompt, args).await
    }

    async fn cancel(&self, args: v1::CancelNotification) -> v1::Result<()> {
        send_notification(&self.out_tx, AGENT_METHOD_NAMES.session_cancel, args).await
    }

    async fn ext_method(&self, args: v1::ExtRequest) -> v1::Result<v1::ExtResponse> {
        send_ext_request(&self.out_tx, args).await
    }

    async fn ext_notification(&self, args: v1::ExtNotification) -> v1::Result<()> {
        send_ext_notification(&self.out_tx, args).await
    }
}

// ── Shared SDK dispatch, outbound pump, and byte-stream bridge ──

fn route_inbound_dispatch(
    dispatch: sdk::Dispatch<sdk::UntypedMessage, sdk::UntypedMessage>,
    in_tx: &mpsc::UnboundedSender<InboundItem>,
) -> sdk::Result<sdk::Handled<sdk::Dispatch<sdk::UntypedMessage, sdk::UntypedMessage>>> {
    match dispatch {
        sdk::Dispatch::Request(msg, responder) => {
            let (method, params) = msg.into_parts();
            if let Err(send_err) = in_tx.send(InboundItem::Request {
                method,
                params,
                responder: Box::new(responder),
            }) && let InboundItem::Request { responder, .. } = send_err.0
            {
                let _ = responder
                    .respond_with_error(sdk::Error::internal_error().data("local handler stopped"));
            }
            Ok(sdk::Handled::Yes)
        }
        sdk::Dispatch::Notification(msg) => {
            let (method, params) = msg.into_parts();
            let _ = in_tx.send(InboundItem::Notification { method, params });
            Ok(sdk::Handled::Yes)
        }
        sdk::Dispatch::Response(res, router) => {
            router.route_with_result(res)?;
            Ok(sdk::Handled::Yes)
        }
    }
}

fn is_valid_jsonrpc_params(params: &serde_json::Value) -> bool {
    matches!(
        params,
        serde_json::Value::Null | serde_json::Value::Array(_) | serde_json::Value::Object(_)
    )
}

async fn drive_outbound_ops<Peer>(
    cx: &sdk::ConnectionTo<Peer>,
    out_rx: &mut mpsc::Receiver<OutboundOp>,
    outbound_budget: &OutboundBudget,
) where
    Peer: sdk::Role + sdk::role::HasPeer<Peer>,
{
    while let Some(op) = out_rx.recv().await {
        match op {
            OutboundOp::Request {
                method,
                params,
                reply,
            } => {
                if !is_valid_jsonrpc_params(&params) {
                    let _ = reply.send(Err(v1::Error::invalid_params()
                        .data("JSON-RPC params must be an object or array")));
                    continue;
                }
                let untyped = match sdk::UntypedMessage::new(&method, params) {
                    Ok(msg) => msg,
                    Err(err) => {
                        let _ = reply.send(Err(err.into()));
                        continue;
                    }
                };
                outbound_budget.acquire().await;
                spawn_outbound_request(cx, untyped, reply);
            }
            OutboundOp::Notification {
                method,
                params,
                reply,
            } => {
                if !is_valid_jsonrpc_params(&params) {
                    let _ = reply.send(Err(v1::Error::invalid_params()
                        .data("JSON-RPC params must be an object or array")));
                    continue;
                }
                let untyped = match sdk::UntypedMessage::new(&method, params) {
                    Ok(msg) => msg,
                    Err(err) => {
                        let _ = reply.send(Err(err.into()));
                        continue;
                    }
                };
                outbound_budget.acquire().await;
                let res = cx.send_notification(untyped).map_err(v1::Error::from);
                if res.is_err() {
                    outbound_budget.release_one();
                }
                let _ = reply.send(res);
            }
            OutboundOp::Respond { responder, result } => {
                outbound_budget.acquire().await;
                if responder.respond_with_result(result).is_err() {
                    outbound_budget.release_one();
                }
            }
            OutboundOp::Flush(done) => {
                let _ = done.send(());
            }
        }
    }
}

fn spawn_outbound_request<Peer>(
    cx: &sdk::ConnectionTo<Peer>,
    untyped: sdk::UntypedMessage,
    reply: oneshot::Sender<v1::Result<serde_json::Value>>,
) where
    Peer: sdk::Role + sdk::role::HasPeer<Peer>,
{
    let sent = cx.send_request(untyped);
    // Drive `sent.block_task()` inside `cx.spawn(...)` so dropping the caller's
    // future only drops `reply_rx` and never emits spurious `$/cancel_request`.
    let _ = cx.spawn(async move {
        let res = sent.block_task().await.map_err(v1::Error::from);
        let _ = reply.send(res);
        Ok(())
    });
}

fn is_known_request_method(role: ConnectionRole, method: &str) -> bool {
    match role {
        ConnectionRole::Agent => {
            method == AGENT_METHOD_NAMES.initialize
                || method == AGENT_METHOD_NAMES.authenticate
                || method == AGENT_METHOD_NAMES.logout
                || method == AGENT_METHOD_NAMES.session_new
                || method == AGENT_METHOD_NAMES.session_load
                || method == AGENT_METHOD_NAMES.session_list
                || method == AGENT_METHOD_NAMES.session_resume
                || method == AGENT_METHOD_NAMES.session_close
                || method == AGENT_METHOD_NAMES.session_set_mode
                || method == AGENT_METHOD_NAMES.session_set_model
                || method == AGENT_METHOD_NAMES.session_set_config_option
                || method == AGENT_METHOD_NAMES.session_prompt
        }
        ConnectionRole::Client => {
            method == v1::CLIENT_METHOD_NAMES.session_request_permission
                || method == v1::CLIENT_METHOD_NAMES.fs_write_text_file
                || method == v1::CLIENT_METHOD_NAMES.fs_read_text_file
                || method == v1::CLIENT_METHOD_NAMES.terminal_create
                || method == v1::CLIENT_METHOD_NAMES.terminal_output
                || method == v1::CLIENT_METHOD_NAMES.terminal_release
                || method == v1::CLIENT_METHOD_NAMES.terminal_wait_for_exit
                || method == v1::CLIENT_METHOD_NAMES.terminal_kill
        }
    }
}

fn is_valid_non_null_request_id(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::String(_) => true,
        serde_json::Value::Number(n) => n.as_i64().is_some(),
        _ => false,
    }
}

/// Normalizes recognizable legacy JSON-RPC envelopes before `agent-client-protocol`
/// 5.6.1 parses them:
///
/// 1. Backfills `"jsonrpc": "2.0"` on requests, notifications, and responses that omit
///    `"jsonrpc"` (messages that already carry `"jsonrpc"`, valid or invalid, keep their
///    value).
/// 2. Strips `"id": null` (which `0.10.4` deserialized as `None`, i.e. a notification)
///    and null `"result": null` / `"error": null` placeholder keys from requests and
///    notifications.
/// 3. Normalizes JSON-RPC 2.0 (or newly backfilled) responses: treats `"method": null`
///    as absent (stripping it), strips a null companion `"error": null` or `"result": null`
///    field, and turns legacy void responses that omit `"result"` (either carrying only
///    `"error": null` or neither `"result"` nor `"error"`) into `"result": null`.
fn normalize_legacy_jsonrpc_envelope(value: &mut serde_json::Value) -> bool {
    let Some(obj) = value.as_object_mut() else {
        return false;
    };
    let mut normalized = false;
    let is_request_or_notification = obj.get("method").is_some_and(serde_json::Value::is_string);
    let has_null_method = obj.get("method").is_some_and(serde_json::Value::is_null);
    let is_response = (!obj.contains_key("method") || has_null_method)
        && obj.get("id").is_some_and(is_valid_non_null_request_id);
    if !obj.contains_key("jsonrpc") && (is_request_or_notification || is_response) {
        obj.insert(
            "jsonrpc".to_owned(),
            serde_json::Value::String("2.0".to_owned()),
        );
        normalized = true;
    }
    if is_request_or_notification {
        if obj.get("id").is_some_and(serde_json::Value::is_null) {
            obj.remove("id");
            normalized = true;
        }
        if obj.get("result").is_some_and(serde_json::Value::is_null) {
            obj.remove("result");
            normalized = true;
        }
        if obj.get("error").is_some_and(serde_json::Value::is_null) {
            obj.remove("error");
            normalized = true;
        }
    }
    if is_response && obj.get("jsonrpc").and_then(serde_json::Value::as_str) == Some("2.0") {
        if has_null_method {
            obj.remove("method");
            normalized = true;
        }
        if obj.contains_key("result") && obj.get("error").is_some_and(serde_json::Value::is_null) {
            obj.remove("error");
            normalized = true;
        } else if !obj.contains_key("result")
            && obj.get("error").is_some_and(serde_json::Value::is_null)
        {
            obj.remove("error");
            obj.insert("result".to_owned(), serde_json::Value::Null);
            normalized = true;
        } else if !obj.contains_key("result") && !obj.contains_key("error") {
            obj.insert("result".to_owned(), serde_json::Value::Null);
            normalized = true;
        } else if obj.get("result").is_some_and(serde_json::Value::is_null)
            && obj.get("error").is_some_and(|e| !e.is_null())
        {
            obj.remove("result");
            normalized = true;
        }
    }
    normalized
}

/// Intercepts recognizable JSON-RPC requests that `agent-client-protocol` 5.6.1 would
/// reject inside `TransportFrame::parse_json` with an uncorrelated `-32600` (`id: null`):
///
/// 1. Conflicting non-null `"result"` or `"error"` fields on a request -> correlated
///    `-32600` (`Invalid Request`).
/// 2. Explicit unsupported `"jsonrpc"` version (anything other than `"2.0"` after legacy
///    versionless backfill) -> correlated `-32600` (`Invalid Request`).
/// 3. Scalar `params` (`bool`, `number`, or `string`) -> correlated `-32602` / `-32601`.
///
/// Returning a correlated error preserves request-ID routing and prevents leader
/// pending-request counters and `session/load` live buffers from leaking.
fn pre_sdk_request_error_response(
    role: ConnectionRole,
    value: &serde_json::Value,
) -> Option<serde_json::Value> {
    let obj = value.as_object()?;
    let id = obj.get("id")?;
    if !is_valid_non_null_request_id(id) {
        return None;
    }
    let method = obj.get("method").and_then(serde_json::Value::as_str)?;
    if obj.get("result").is_some_and(|v| !v.is_null())
        || obj.get("error").is_some_and(|v| !v.is_null())
    {
        return Some(serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {
                "code": -32600,
                "message": "Invalid Request",
                "data": "request must not include result or error",
            },
        }));
    }
    if obj.get("jsonrpc").and_then(serde_json::Value::as_str) != Some("2.0") {
        return Some(serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {
                "code": -32600,
                "message": "Invalid Request",
                "data": "unsupported jsonrpc version",
            },
        }));
    }
    let params = obj.get("params")?;
    if !matches!(
        params,
        serde_json::Value::Bool(_) | serde_json::Value::Number(_) | serde_json::Value::String(_)
    ) {
        return None;
    }

    let error = if is_known_request_method(role, method) || method.starts_with('_') {
        serde_json::json!({
            "code": -32602,
            "message": "Invalid params",
            "data": "params must be an object or array",
        })
    } else {
        serde_json::json!({
            "code": -32601,
            "message": "Method not found",
        })
    };

    Some(serde_json::json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": error,
    }))
}

pub(crate) struct PeekableLineReader<R> {
    inner: R,
    buf: Vec<u8>,
    pos: usize,
    eof_seen: bool,
    scratch: Box<[u8]>,
}

impl<R> PeekableLineReader<R> {
    pub(crate) fn new(inner: R) -> Self {
        Self {
            inner,
            buf: Vec::new(),
            pos: 0,
            eof_seen: false,
            scratch: vec![0u8; READ_CHUNK_SIZE].into_boxed_slice(),
        }
    }

    fn buffered(&self) -> &[u8] {
        self.buf.get(self.pos..).unwrap_or(&[])
    }

    fn eof_seen(&self) -> bool {
        self.eof_seen
    }

    fn compact_if_empty(&mut self) {
        if self.pos >= self.buf.len() {
            self.buf.clear();
            self.pos = 0;
        } else if self.pos >= MAX_EOF_PEEK_BYTES {
            self.buf.drain(..self.pos);
            self.pos = 0;
        }
    }
}

impl<R: AsyncRead + Unpin> PeekableLineReader<R> {
    pub(crate) async fn read_next_line_cancel_safe(
        &mut self,
        out: &mut Vec<u8>,
    ) -> io::Result<usize> {
        self.read_next_line_cancel_safe_with_limit(out, MAX_LINE_SIZE)
            .await
    }

    pub(crate) async fn read_next_line_cancel_safe_with_limit(
        &mut self,
        out: &mut Vec<u8>,
        max_line_size: usize,
    ) -> io::Result<usize> {
        loop {
            let available = self.buffered();
            if !available.is_empty() {
                let newline_pos = available.iter().position(|&b| b == b'\n');
                let take = newline_pos.map_or(available.len(), |pos| pos + 1);
                let new_len = out.len().saturating_add(take);
                if new_len > max_line_size {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("ACP incoming line exceeded maximum size of {max_line_size} bytes"),
                    ));
                }

                let Some(chunk) = available.get(..take) else {
                    return Err(io::Error::other("buffer slice out of bounds"));
                };
                out.extend_from_slice(chunk);
                self.pos = self.pos.saturating_add(take);
                self.compact_if_empty();

                if newline_pos.is_some() {
                    return Ok(out.len());
                }
                continue;
            }

            if self.eof_seen {
                // EOF: if a partial final line without trailing '\n' was buffered
                // (even across a prior `select_biased!` cancellation), return it now.
                // The caller clears `out` after consuming it so the next call returns `Ok(0)`.
                return Ok(out.len());
            }

            match self.inner.read(&mut self.scratch).await {
                Ok(0) => {
                    self.eof_seen = true;
                    return Ok(out.len());
                }
                Ok(n) => {
                    let Some(read_bytes) = self.scratch.get(..n) else {
                        return Err(io::Error::other("read length exceeded buffer size"));
                    };
                    self.buf.extend_from_slice(read_bytes);
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(err),
            }
        }
    }

    /// Peeks `self.inner` for EOF while staging at most `MAX_EOF_PEEK_BYTES` unread
    /// bytes in `self.buf` (without dispatching them). Returns `Ok(true)` once EOF is
    /// observed (even behind buffered unread bytes), or `Ok(false)` once the staging
    /// cap is reached while the stream is still open.
    pub(crate) async fn peek_for_eof(&mut self) -> io::Result<bool> {
        self.compact_if_empty();
        while !self.eof_seen {
            let staged = self.buffered().len();
            if staged >= MAX_EOF_PEEK_BYTES {
                return Ok(false);
            }
            let max_read = READ_CHUNK_SIZE.min(MAX_EOF_PEEK_BYTES - staged);
            let Some(slice) = self.scratch.get_mut(..max_read) else {
                return Err(io::Error::other("peek slice out of bounds"));
            };
            match self.inner.read(slice).await {
                Ok(0) => {
                    self.eof_seen = true;
                    return Ok(true);
                }
                Ok(n) => {
                    let Some(read_bytes) = slice.get(..n) else {
                        return Err(io::Error::other("read length exceeded buffer size"));
                    };
                    self.buf.extend_from_slice(read_bytes);
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(err),
            }
        }
        Ok(true)
    }
}

fn encode_frame_line(frame: &sdk::TransportFrame) -> v1::Result<Vec<u8>> {
    let mut bytes = frame.to_json().map_err(v1::Error::from)?.into_bytes();
    bytes.push(b'\n');
    Ok(bytes)
}

fn encode_json_line(value: &serde_json::Value) -> v1::Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec(value).map_err(v1::Error::into_internal_error)?;
    bytes.push(b'\n');
    Ok(bytes)
}

async fn write_all_and_flush<W: Unpin + AsyncWrite>(
    outgoing_bytes: &mut W,
    bytes: &[u8],
) -> v1::Result<()> {
    outgoing_bytes
        .write_all(bytes)
        .await
        .map_err(v1::Error::into_internal_error)?;
    outgoing_bytes
        .flush()
        .await
        .map_err(v1::Error::into_internal_error)?;
    Ok(())
}

async fn close_outgoing<W: Unpin + AsyncWrite>(outgoing_bytes: &mut W) -> v1::Result<()> {
    if let Err(err) = outgoing_bytes.close().await
        && !matches!(
            err.kind(),
            io::ErrorKind::BrokenPipe | io::ErrorKind::NotConnected
        )
    {
        return Err(v1::Error::into_internal_error(err));
    }
    Ok(())
}

enum WriteOutcome {
    Written,
    WrittenAfterEof { deadline: tokio::time::Instant },
    EofTimedOut,
}

fn latch_eof_deadline(
    eof_deadline: &mut Option<tokio::time::Instant>,
    eof_drain_timeout: Duration,
) -> tokio::time::Instant {
    *eof_deadline.get_or_insert_with(|| tokio::time::Instant::now() + eof_drain_timeout)
}

/// Writes `bytes` + flush to `outgoing_bytes` without timing out a live connection
/// (no EOF on `incoming_bytes`), so live reconnect stalls survive past
/// `eof_drain_timeout`. While the write is blocked, peeks `reader.peek_for_eof()`
/// (staging up to `MAX_EOF_PEEK_BYTES` unread bytes without dispatching them) so an
/// incoming EOF — even behind buffered unread input — latches the shared
/// `eof_deadline` without dropping `bridge_tx` before queued `out_tx` operations
/// have been drained. Once `eof_deadline` is latched, every subsequent write shares
/// the remaining budget until that single deadline rather than starting a fresh
/// `eof_drain_timeout`.
async fn write_bytes_watching_eof<W, R>(
    outgoing_bytes: &mut W,
    bytes: &[u8],
    reader: &mut PeekableLineReader<R>,
    eof_drain_timeout: Duration,
    eof_deadline: &mut Option<tokio::time::Instant>,
) -> v1::Result<WriteOutcome>
where
    W: Unpin + AsyncWrite,
    R: Unpin + AsyncRead,
{
    let write_fut = write_all_and_flush(outgoing_bytes, bytes);
    tokio::pin!(write_fut);

    if let Some(deadline) = *eof_deadline {
        if deadline <= tokio::time::Instant::now() {
            return Ok(WriteOutcome::EofTimedOut);
        }
        return match tokio::time::timeout_at(deadline, &mut write_fut).await {
            Ok(res) => {
                res?;
                Ok(WriteOutcome::WrittenAfterEof { deadline })
            }
            Err(_) => Ok(WriteOutcome::EofTimedOut),
        };
    }

    let mut watch_eof = true;

    loop {
        if !watch_eof {
            write_fut.await?;
            return Ok(WriteOutcome::Written);
        }

        tokio::select! {
            biased;
            res = &mut write_fut => {
                res?;
                return Ok(WriteOutcome::Written);
            }
            eof_res = reader.peek_for_eof() => {
                match eof_res {
                    Ok(true) => {
                        let deadline = latch_eof_deadline(eof_deadline, eof_drain_timeout);
                        if deadline <= tokio::time::Instant::now() {
                            return Ok(WriteOutcome::EofTimedOut);
                        }
                        match tokio::time::timeout_at(deadline, &mut write_fut).await {
                            Ok(res) => {
                                res?;
                                return Ok(WriteOutcome::WrittenAfterEof { deadline });
                            }
                            Err(_) => {
                                return Ok(WriteOutcome::EofTimedOut);
                            }
                        }
                    }
                    Ok(false) => {
                        // Staging buffer hit `MAX_EOF_PEEK_BYTES` while the peer is still
                        // live (no EOF). Stop reading `incoming_bytes` so OS pipe
                        // backpressure halts the peer without killing a live connection.
                        watch_eof = false;
                    }
                    Err(err) => return Err(v1::Error::into_internal_error(err)),
                }
            }
        }
    }
}

enum DrainOutcome {
    Drained,
    TimedOut,
}

async fn drain_outgoing_with_timeout<W: Unpin + AsyncWrite>(
    bridge_tx: &mut Option<futures::channel::mpsc::UnboundedSender<sdk::TransportFrame>>,
    out_tx: &mpsc::Sender<OutboundOp>,
    bridge_rx: &mut futures::channel::mpsc::UnboundedReceiver<sdk::TransportFrame>,
    outgoing_bytes: &mut W,
    outbound_budget: &OutboundBudget,
    deadline: tokio::time::Instant,
) -> v1::Result<DrainOutcome> {
    if deadline <= tokio::time::Instant::now() {
        drop(bridge_tx.take());
        return Ok(DrainOutcome::TimedOut);
    }
    let drain_fut = async {
        if bridge_tx.is_some() {
            let (flushed_tx, flushed_rx) = oneshot::channel();
            let flush_fut = async {
                if out_tx.send(OutboundOp::Flush(flushed_tx)).await.is_ok() {
                    let _ = flushed_rx.await;
                }
            }
            .fuse();
            tokio::pin!(flush_fut);

            while bridge_tx.is_some() {
                futures::select_biased! {
                    maybe_frame = bridge_rx.next().fuse() => {
                        match maybe_frame {
                            Some(frame) => {
                                let bytes = encode_frame_line(&frame)?;
                                write_all_and_flush(outgoing_bytes, &bytes).await?;
                                outbound_budget.release_one();
                            }
                            None => {
                                drop(bridge_tx.take());
                                break;
                            }
                        }
                    }
                    _ = &mut flush_fut => {
                        drop(bridge_tx.take());
                        break;
                    }
                }
            }
        }

        while let Some(frame) = bridge_rx.next().await {
            let bytes = encode_frame_line(&frame)?;
            write_all_and_flush(outgoing_bytes, &bytes).await?;
            outbound_budget.release_one();
        }
        close_outgoing(outgoing_bytes).await?;
        Ok::<(), v1::Error>(())
    };
    match tokio::time::timeout_at(deadline, drain_fut).await {
        Ok(res) => {
            res?;
            Ok(DrainOutcome::Drained)
        }
        Err(_) => {
            drop(bridge_tx.take());
            Ok(DrainOutcome::TimedOut)
        }
    }
}

enum IoPumpOutcome {
    Drained,
    TimedOut,
}

struct ConnectionIoOptions {
    role: ConnectionRole,
    out_tx: mpsc::Sender<OutboundOp>,
    outbound_budget: OutboundBudget,
    eof_drain_timeout: Duration,
}

async fn drive_connection_io<F>(
    sdk_fut: F,
    bridge_channel: sdk::Channel,
    mut outgoing_bytes: impl Unpin + AsyncWrite,
    incoming_bytes: impl Unpin + AsyncRead,
    options: ConnectionIoOptions,
) -> v1::Result<()>
where
    F: Future<Output = sdk::Result<()>>,
{
    let ConnectionIoOptions {
        role,
        out_tx,
        outbound_budget,
        eof_drain_timeout,
    } = options;
    let (mut bridge_rx, bridge_tx) = bridge_channel.into_parts();

    let io_pump = async move {
        let mut reader = PeekableLineReader::new(incoming_bytes);
        let mut raw_line = Vec::new();
        let mut bridge_tx = Some(bridge_tx);
        let mut eof_deadline: Option<tokio::time::Instant> = None;

        loop {
            futures::select_biased! {
                maybe_frame = bridge_rx.next().fuse() => {
                    let Some(frame) = maybe_frame else {
                        drop(bridge_tx.take());
                        let timeout = eof_deadline.map_or(eof_drain_timeout, |deadline| {
                            deadline.saturating_duration_since(tokio::time::Instant::now())
                        });
                        if timeout.is_zero() {
                            return Ok(IoPumpOutcome::TimedOut);
                        }
                        return match tokio::time::timeout(
                            timeout,
                            close_outgoing(&mut outgoing_bytes),
                        )
                        .await
                        {
                            Ok(res) => {
                                res?;
                                Ok::<IoPumpOutcome, v1::Error>(IoPumpOutcome::Drained)
                            }
                            Err(_) => Ok(IoPumpOutcome::TimedOut),
                        };
                    };

                    let bytes = encode_frame_line(&frame)?;
                    match write_bytes_watching_eof(
                        &mut outgoing_bytes,
                        &bytes,
                        &mut reader,
                        eof_drain_timeout,
                        &mut eof_deadline,
                    )
                    .await?
                    {
                        WriteOutcome::Written => {
                            outbound_budget.release_one();
                        }
                        WriteOutcome::WrittenAfterEof { deadline } => {
                            outbound_budget.release_one();
                            if !raw_line.is_empty() || !reader.buffered().is_empty() {
                                continue;
                            }
                            return match drain_outgoing_with_timeout(
                                &mut bridge_tx,
                                &out_tx,
                                &mut bridge_rx,
                                &mut outgoing_bytes,
                                &outbound_budget,
                                deadline,
                            )
                            .await?
                            {
                                DrainOutcome::Drained => Ok(IoPumpOutcome::Drained),
                                DrainOutcome::TimedOut => Ok(IoPumpOutcome::TimedOut),
                            };
                        }
                        WriteOutcome::EofTimedOut => {
                            drop(bridge_tx.take());
                            return Ok(IoPumpOutcome::TimedOut);
                        }
                    }
                }
                read_res = reader.read_next_line_cancel_safe(&mut raw_line).fuse() => {
                    let read = read_res.map_err(v1::Error::into_internal_error)?;
                    if reader.eof_seen() {
                        let _ = latch_eof_deadline(&mut eof_deadline, eof_drain_timeout);
                    }
                    if read == 0 {
                        let deadline = latch_eof_deadline(&mut eof_deadline, eof_drain_timeout);
                        return match drain_outgoing_with_timeout(
                            &mut bridge_tx,
                            &out_tx,
                            &mut bridge_rx,
                            &mut outgoing_bytes,
                            &outbound_budget,
                            deadline,
                        )
                        .await?
                        {
                            DrainOutcome::Drained => Ok(IoPumpOutcome::Drained),
                            DrainOutcome::TimedOut => Ok(IoPumpOutcome::TimedOut),
                        };
                    }
                    if raw_line.ends_with(b"\n") {
                        raw_line.pop();
                        if raw_line.ends_with(b"\r") {
                            raw_line.pop();
                        }
                    }
                    let line = String::from_utf8(std::mem::take(&mut raw_line)).map_err(|_| {
                        v1::Error::into_internal_error(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "stream did not contain valid UTF-8",
                        ))
                    })?;
                    if line.trim().is_empty() {
                        continue;
                    }

                    let mut normalized_line: Option<String> = None;
                    if let Ok(mut parsed) = serde_json::from_str::<serde_json::Value>(&line) {
                        let normalized = normalize_legacy_jsonrpc_envelope(&mut parsed);
                        if let Some(err_resp) = pre_sdk_request_error_response(role, &parsed) {
                            let bytes = encode_json_line(&err_resp)?;
                            match write_bytes_watching_eof(
                                &mut outgoing_bytes,
                                &bytes,
                                &mut reader,
                                eof_drain_timeout,
                                &mut eof_deadline,
                            )
                            .await?
                            {
                                WriteOutcome::Written => continue,
                                WriteOutcome::WrittenAfterEof { deadline } => {
                                    if !reader.buffered().is_empty() {
                                        continue;
                                    }
                                    return match drain_outgoing_with_timeout(
                                        &mut bridge_tx,
                                        &out_tx,
                                        &mut bridge_rx,
                                        &mut outgoing_bytes,
                                        &outbound_budget,
                                        deadline,
                                    )
                                    .await?
                                    {
                                        DrainOutcome::Drained => Ok(IoPumpOutcome::Drained),
                                        DrainOutcome::TimedOut => Ok(IoPumpOutcome::TimedOut),
                                    };
                                }
                                WriteOutcome::EofTimedOut => {
                                    drop(bridge_tx.take());
                                    return Ok(IoPumpOutcome::TimedOut);
                                }
                            }
                        }
                        if normalized {
                            normalized_line = Some(
                                serde_json::to_string(&parsed)
                                    .map_err(v1::Error::into_internal_error)?,
                            );
                        }
                    }

                    let frame =
                        sdk::TransportFrame::parse_json(normalized_line.as_deref().unwrap_or(&line));
                    if let Some(tx) = &bridge_tx
                        && tx.unbounded_send(frame).is_err()
                    {
                        drop(bridge_tx.take());
                        let deadline = latch_eof_deadline(&mut eof_deadline, eof_drain_timeout);
                        return match drain_outgoing_with_timeout(
                            &mut bridge_tx,
                            &out_tx,
                            &mut bridge_rx,
                            &mut outgoing_bytes,
                            &outbound_budget,
                            deadline,
                        )
                        .await?
                        {
                            DrainOutcome::Drained => Ok(IoPumpOutcome::Drained),
                            DrainOutcome::TimedOut => Ok(IoPumpOutcome::TimedOut),
                        };
                    }
                    // Yield once after forwarding an incoming frame so `sdk_driver`
                    // and local handlers can enqueue responses into `bridge_rx`
                    // before we pull another buffered line out of `PeekableLineReader`.
                    tokio::task::yield_now().await;
                }
            }
        }
    };

    let sdk_driver = async move { sdk_fut.await.map_err(v1::Error::from) };

    let sdk_driver = pin!(sdk_driver);
    let io_pump = pin!(io_pump);

    match futures::future::select(sdk_driver, io_pump).await {
        futures::future::Either::Left((sdk_res, io_pump)) => {
            sdk_res?;
            match tokio::time::timeout(eof_drain_timeout, io_pump).await {
                Ok(Ok(IoPumpOutcome::Drained)) => Ok(()),
                Ok(Ok(IoPumpOutcome::TimedOut)) | Err(_) => {
                    tracing::warn!(
                        timeout = ?eof_drain_timeout,
                        "ACP outgoing drain timed out after SDK shutdown; closing connection"
                    );
                    Ok(())
                }
                Ok(Err(err)) => Err(err),
            }
        }
        futures::future::Either::Right((io_res, sdk_driver)) => match io_res? {
            IoPumpOutcome::Drained => sdk_driver.await,
            IoPumpOutcome::TimedOut => {
                tracing::warn!(
                    timeout = ?eof_drain_timeout,
                    "ACP outgoing drain timed out after EOF; dropping SDK driver"
                );
                Ok(())
            }
        },
    }
}

// ── Outbound typed helpers ──

async fn send_raw_request(
    out_tx: &mpsc::Sender<OutboundOp>,
    method: String,
    params: serde_json::Value,
) -> v1::Result<serde_json::Value> {
    let (reply_tx, reply_rx) = oneshot::channel();
    out_tx
        .send(OutboundOp::Request {
            method,
            params,
            reply: reply_tx,
        })
        .await
        .map_err(|_| v1::Error::internal_error().data("connection closed"))?;
    reply_rx
        .await
        .map_err(|_| v1::Error::internal_error().data("connection closed"))?
}

async fn send_raw_notification(
    out_tx: &mpsc::Sender<OutboundOp>,
    method: String,
    params: serde_json::Value,
) -> v1::Result<()> {
    let (reply_tx, reply_rx) = oneshot::channel();
    out_tx
        .send(OutboundOp::Notification {
            method,
            params,
            reply: reply_tx,
        })
        .await
        .map_err(|_| v1::Error::internal_error().data("connection closed"))?;
    reply_rx
        .await
        .map_err(|_| v1::Error::internal_error().data("connection closed"))?
}

async fn send_request<Req: Serialize, Res: DeserializeOwned>(
    out_tx: &mpsc::Sender<OutboundOp>,
    method: &str,
    args: Req,
) -> v1::Result<Res> {
    let params = serde_json::to_value(args).map_err(v1::Error::into_internal_error)?;
    let value = send_raw_request(out_tx, method.to_owned(), params).await?;
    serde_json::from_value(value).map_err(|err| {
        v1::Error::internal_error().data(format!("failed to deserialize response: {err}"))
    })
}

async fn send_notification<N: Serialize>(
    out_tx: &mpsc::Sender<OutboundOp>,
    method: &str,
    args: N,
) -> v1::Result<()> {
    let params = serde_json::to_value(args).map_err(v1::Error::into_internal_error)?;
    send_raw_notification(out_tx, method.to_owned(), params).await
}

async fn send_ext_request(
    out_tx: &mpsc::Sender<OutboundOp>,
    args: v1::ExtRequest,
) -> v1::Result<v1::ExtResponse> {
    let method = format!("_{}", args.method);
    let params: serde_json::Value = serde_json::from_str(args.params.get())?;
    let value = send_raw_request(out_tx, method, params).await?;
    let raw = serde_json::value::to_raw_value(&value).map_err(v1::Error::into_internal_error)?;
    Ok(v1::ExtResponse::new(raw.into()))
}

async fn send_ext_notification(
    out_tx: &mpsc::Sender<OutboundOp>,
    args: v1::ExtNotification,
) -> v1::Result<()> {
    let method = format!("_{}", args.method);
    let params: serde_json::Value = serde_json::from_str(args.params.get())?;
    send_raw_notification(out_tx, method, params).await
}

// ── Inbound dispatch helpers ──

/// Maps legacy string `protocolVersion` values (e.g. `"1"`, `"0.1.0"`) to numeric `0`
/// (`ProtocolVersion::V0`), matching `agent-client-protocol-schema` 0.11.4's
/// `ProtocolVersionVisitor::visit_str`.
fn normalize_legacy_protocol_version(value: &mut serde_json::Value) {
    if let Some(obj) = value.as_object_mut()
        && matches!(
            obj.get("protocolVersion"),
            Some(serde_json::Value::String(_))
        )
    {
        obj.insert(
            "protocolVersion".to_owned(),
            serde_json::Value::Number(0.into()),
        );
    }
}

fn serialize_response<T: Serialize>(resp: T) -> v1::Result<serde_json::Value> {
    serde_json::to_value(resp).map_err(v1::Error::into_internal_error)
}

async fn dispatch_agent_request<A: Agent>(
    agent: &A,
    method: &str,
    mut params: serde_json::Value,
) -> v1::Result<serde_json::Value> {
    match method {
        m if m == AGENT_METHOD_NAMES.initialize => {
            normalize_legacy_protocol_version(&mut params);
            let req = serde_json::from_value(params)?;
            serialize_response(agent.initialize(req).await?)
        }
        m if m == AGENT_METHOD_NAMES.authenticate => {
            let req = serde_json::from_value(params)?;
            serialize_response(agent.authenticate(req).await?)
        }
        m if m == AGENT_METHOD_NAMES.logout => {
            let req = serde_json::from_value(params)?;
            serialize_response(agent.logout(req).await?)
        }
        m if m == AGENT_METHOD_NAMES.session_new => {
            let req = serde_json::from_value(params)?;
            serialize_response(agent.new_session(req).await?)
        }
        m if m == AGENT_METHOD_NAMES.session_load => {
            let req = serde_json::from_value(params)?;
            serialize_response(agent.load_session(req).await?)
        }
        m if m == AGENT_METHOD_NAMES.session_list => {
            let req = serde_json::from_value(params)?;
            serialize_response(agent.list_sessions(req).await?)
        }
        m if m == AGENT_METHOD_NAMES.session_resume => {
            let req = serde_json::from_value(params)?;
            serialize_response(agent.resume_session(req).await?)
        }
        m if m == AGENT_METHOD_NAMES.session_close => {
            let req = serde_json::from_value(params)?;
            serialize_response(agent.close_session(req).await?)
        }
        m if m == AGENT_METHOD_NAMES.session_set_mode => {
            let req = serde_json::from_value(params)?;
            serialize_response(agent.set_session_mode(req).await?)
        }
        m if m == AGENT_METHOD_NAMES.session_set_model => {
            let req = serde_json::from_value(params)?;
            serialize_response(agent.set_session_model(req).await?)
        }
        m if m == AGENT_METHOD_NAMES.session_set_config_option => {
            let req = serde_json::from_value(params)?;
            serialize_response(agent.set_session_config_option(req).await?)
        }
        m if m == AGENT_METHOD_NAMES.session_prompt => {
            let req = serde_json::from_value(params)?;
            serialize_response(agent.prompt(req).await?)
        }
        _ => {
            if let Some(custom_method) = method.strip_prefix('_') {
                let raw = serde_json::value::to_raw_value(&params)?;
                let resp = agent
                    .ext_method(v1::ExtRequest::new(custom_method, raw.into()))
                    .await?;
                serde_json::from_str(resp.0.get()).map_err(v1::Error::into_internal_error)
            } else {
                Err(v1::Error::method_not_found())
            }
        }
    }
}

async fn dispatch_agent_notification<A: Agent>(
    agent: &A,
    method: &str,
    params: serde_json::Value,
) -> v1::Result<()> {
    match method {
        m if m == AGENT_METHOD_NAMES.session_cancel => {
            let notif = serde_json::from_value(params)?;
            agent.cancel(notif).await
        }
        _ => {
            if let Some(custom_method) = method.strip_prefix('_') {
                let raw = serde_json::value::to_raw_value(&params)?;
                agent
                    .ext_notification(v1::ExtNotification::new(custom_method, raw.into()))
                    .await
            } else {
                tracing::debug!(%method, "ignoring unknown agent notification");
                Ok(())
            }
        }
    }
}

async fn dispatch_client_request<C: Client>(
    client: &C,
    method: &str,
    params: serde_json::Value,
) -> v1::Result<serde_json::Value> {
    match method {
        m if m == v1::CLIENT_METHOD_NAMES.session_request_permission => {
            let req = serde_json::from_value(params)?;
            serialize_response(client.request_permission(req).await?)
        }
        m if m == v1::CLIENT_METHOD_NAMES.fs_write_text_file => {
            let req = serde_json::from_value(params)?;
            serialize_response(client.write_text_file(req).await?)
        }
        m if m == v1::CLIENT_METHOD_NAMES.fs_read_text_file => {
            let req = serde_json::from_value(params)?;
            serialize_response(client.read_text_file(req).await?)
        }
        m if m == v1::CLIENT_METHOD_NAMES.terminal_create => {
            let req = serde_json::from_value(params)?;
            serialize_response(client.create_terminal(req).await?)
        }
        m if m == v1::CLIENT_METHOD_NAMES.terminal_output => {
            let req = serde_json::from_value(params)?;
            serialize_response(client.terminal_output(req).await?)
        }
        m if m == v1::CLIENT_METHOD_NAMES.terminal_release => {
            let req = serde_json::from_value(params)?;
            serialize_response(client.release_terminal(req).await?)
        }
        m if m == v1::CLIENT_METHOD_NAMES.terminal_wait_for_exit => {
            let req = serde_json::from_value(params)?;
            serialize_response(client.wait_for_terminal_exit(req).await?)
        }
        m if m == v1::CLIENT_METHOD_NAMES.terminal_kill => {
            let req = serde_json::from_value(params)?;
            serialize_response(client.kill_terminal(req).await?)
        }
        _ => {
            if let Some(custom_method) = method.strip_prefix('_') {
                let raw = serde_json::value::to_raw_value(&params)?;
                let resp = client
                    .ext_method(v1::ExtRequest::new(custom_method, raw.into()))
                    .await?;
                serde_json::from_str(resp.0.get()).map_err(v1::Error::into_internal_error)
            } else {
                Err(v1::Error::method_not_found())
            }
        }
    }
}

async fn dispatch_client_notification<C: Client>(
    client: &C,
    method: &str,
    params: serde_json::Value,
) -> v1::Result<()> {
    match method {
        m if m == v1::CLIENT_METHOD_NAMES.session_update => {
            let notif = serde_json::from_value(params)?;
            client.session_notification(notif).await
        }
        _ => {
            if let Some(custom_method) = method.strip_prefix('_') {
                let raw = serde_json::value::to_raw_value(&params)?;
                client
                    .ext_notification(v1::ExtNotification::new(custom_method, raw.into()))
                    .await
            } else {
                tracing::debug!(%method, "ignoring unknown client notification");
                Ok(())
            }
        }
    }
}
