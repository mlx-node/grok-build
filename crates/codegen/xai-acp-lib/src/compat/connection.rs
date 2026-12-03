//! `AgentSideConnection` and `ClientSideConnection` backed by `agent-client-protocol` 5.6.1.
//!
//! Bridges the `Send + 'static` SDK 5.6.1 protocol engine (`Agent.v1()` / `Client.v1()`)
//! to `0.10.4`'s `?Send` [`Agent`] / [`Client`] traits running on a caller-supplied
//! `LocalSet` spawner, while preserving wire compatibility for `session/set_model`,
//! `models` in session responses, automatic `_` extension method prefixing/stripping,
//! FIFO notification ordering, and cancellation-free dropped caller futures.

use std::{future::Future, io, rc::Rc};

use agent_client_protocol::{self as sdk, v1::schema as v1};
use futures::{
    AsyncBufReadExt as _, AsyncRead, AsyncWrite, AsyncWriteExt as _, FutureExt as _,
    StreamExt as _, future::LocalBoxFuture,
};
use serde::{Serialize, de::DeserializeOwned};
use tokio::sync::{mpsc, oneshot};

use super::{
    model::{AGENT_METHOD_NAMES, SetSessionModelRequest, SetSessionModelResponse},
    session_responses::{LoadSessionResponse, NewSessionResponse, ResumeSessionResponse},
    traits::{Agent, Client},
};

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
}

enum InboundItem {
    Request {
        method: String,
        params: serde_json::Value,
        responder: Box<sdk::v1::Responder<serde_json::Value>>,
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
    out_tx: mpsc::UnboundedSender<OutboundOp>,
}

impl AgentSideConnection {
    /// Creates a new agent-side connection to a client.
    pub fn new(
        agent: impl Agent + 'static,
        outgoing_bytes: impl Unpin + AsyncWrite,
        incoming_bytes: impl Unpin + AsyncRead,
        spawn: impl Fn(LocalBoxFuture<'static, ()>) + 'static,
    ) -> (Self, impl Future<Output = v1::Result<()>>) {
        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<OutboundOp>();
        let (in_tx, mut in_rx) = mpsc::unbounded_channel::<InboundItem>();

        let agent = Rc::new(agent);
        let spawn = Rc::new(spawn);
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
                            spawn(
                                async move {
                                    let res =
                                        dispatch_agent_request(&*agent, &method, params).await;
                                    let _ = responder
                                        .respond_with_result(res.map_err(sdk::Error::from));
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
        let sdk_fut = async move {
            sdk::Agent
                .v1()
                .on_receive_dispatch(
                    async move |dispatch: sdk::v1::Dispatch<
                        sdk::UntypedMessage,
                        sdk::UntypedMessage,
                    >,
                                _cx| {
                        route_inbound_dispatch(dispatch, &in_tx)
                    },
                    sdk::on_receive_dispatch!(),
                )
                .with_spawned(move |cx| async move {
                    drive_outbound_ops(&cx, &mut out_rx).await;
                    Ok(())
                })
                .connect_to(sdk_channel)
                .await
        };

        let io_task = drive_connection_io(sdk_fut, bridge_channel, outgoing_bytes, incoming_bytes);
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
    out_tx: mpsc::UnboundedSender<OutboundOp>,
}

impl ClientSideConnection {
    /// Creates a new client-side connection to an agent.
    pub fn new(
        client: impl Client + 'static,
        outgoing_bytes: impl Unpin + AsyncWrite,
        incoming_bytes: impl Unpin + AsyncRead,
        spawn: impl Fn(LocalBoxFuture<'static, ()>) + 'static,
    ) -> (Self, impl Future<Output = v1::Result<()>>) {
        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<OutboundOp>();
        let (in_tx, mut in_rx) = mpsc::unbounded_channel::<InboundItem>();

        let client = Rc::new(client);
        let spawn = Rc::new(spawn);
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
                            spawn(
                                async move {
                                    let res =
                                        dispatch_client_request(&*client, &method, params).await;
                                    let _ = responder
                                        .respond_with_result(res.map_err(sdk::Error::from));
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
        let sdk_fut = async move {
            sdk::Client
                .v1()
                .on_receive_dispatch(
                    async move |dispatch: sdk::v1::Dispatch<
                        sdk::UntypedMessage,
                        sdk::UntypedMessage,
                    >,
                                _cx| {
                        route_inbound_dispatch(dispatch, &in_tx)
                    },
                    sdk::on_receive_dispatch!(),
                )
                .with_spawned(move |cx| async move {
                    drive_outbound_ops(&cx, &mut out_rx).await;
                    Ok(())
                })
                .connect_to(sdk_channel)
                .await
        };

        let io_task = drive_connection_io(sdk_fut, bridge_channel, outgoing_bytes, incoming_bytes);
        (Self { out_tx }, io_task)
    }
}

#[async_trait::async_trait(?Send)]
impl Agent for ClientSideConnection {
    async fn initialize(&self, args: v1::InitializeRequest) -> v1::Result<v1::InitializeResponse> {
        send_request(&self.out_tx, AGENT_METHOD_NAMES.initialize, args).await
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
    dispatch: sdk::v1::Dispatch<sdk::UntypedMessage, sdk::UntypedMessage>,
    in_tx: &mpsc::UnboundedSender<InboundItem>,
) -> sdk::Result<sdk::Handled<sdk::v1::Dispatch<sdk::UntypedMessage, sdk::UntypedMessage>>> {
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

async fn drive_outbound_ops<Peer>(
    cx: &sdk::v1::ConnectionTo<Peer>,
    out_rx: &mut mpsc::UnboundedReceiver<OutboundOp>,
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
                spawn_outbound_request(cx, method, params, reply);
            }
            OutboundOp::Notification {
                method,
                params,
                reply,
            } => {
                let res = sdk::UntypedMessage::new(&method, params)
                    .and_then(|msg| cx.send_notification(msg))
                    .map_err(v1::Error::from);
                let _ = reply.send(res);
            }
        }
    }
}

fn spawn_outbound_request<Peer>(
    cx: &sdk::v1::ConnectionTo<Peer>,
    method: String,
    params: serde_json::Value,
    reply: oneshot::Sender<v1::Result<serde_json::Value>>,
) where
    Peer: sdk::Role + sdk::role::HasPeer<Peer>,
{
    let untyped = match sdk::UntypedMessage::new(&method, params) {
        Ok(msg) => msg,
        Err(err) => {
            let _ = reply.send(Err(err.into()));
            return;
        }
    };
    let sent = cx.send_request(untyped);
    // Drive `sent.block_task()` inside `cx.spawn(...)` so dropping the caller's
    // future only drops `reply_rx` and never emits spurious `$/cancel_request`.
    let _ = cx.spawn(async move {
        let res = sent.block_task().await.map_err(v1::Error::from);
        let _ = reply.send(res);
        Ok(())
    });
}

async fn drive_connection_io<F>(
    sdk_fut: F,
    bridge_channel: sdk::Channel,
    mut outgoing_bytes: impl Unpin + AsyncWrite,
    incoming_bytes: impl Unpin + AsyncRead,
) -> v1::Result<()>
where
    F: Future<Output = sdk::Result<()>>,
{
    let (mut bridge_rx, bridge_tx) = bridge_channel.into_parts();

    let incoming_bridge = async move {
        let mut reader = futures::io::BufReader::new(incoming_bytes);
        let mut raw_line = Vec::new();
        loop {
            raw_line.clear();
            let read = reader
                .read_until(b'\n', &mut raw_line)
                .await
                .map_err(v1::Error::into_internal_error)?;
            if read == 0 {
                break;
            }
            if raw_line.ends_with(b"\n") {
                raw_line.pop();
                if raw_line.ends_with(b"\r") {
                    raw_line.pop();
                }
            }
            let line = String::from_utf8(std::mem::take(&mut raw_line)).unwrap_or_else(|err| {
                tracing::debug!("Replaced invalid UTF-8 in incoming ACP line");
                String::from_utf8_lossy(err.as_bytes()).into_owned()
            });
            if line.trim().is_empty() {
                continue;
            }
            let frame = sdk::TransportFrame::parse_json(&line);
            if bridge_tx.unbounded_send(frame).is_err() {
                break;
            }
        }
        drop(bridge_tx);
        Ok::<(), v1::Error>(())
    };

    let outgoing_bridge = async move {
        while let Some(frame) = bridge_rx.next().await {
            let mut bytes = frame.to_json().map_err(v1::Error::from)?.into_bytes();
            bytes.push(b'\n');
            outgoing_bytes
                .write_all(&bytes)
                .await
                .map_err(v1::Error::into_internal_error)?;
            outgoing_bytes
                .flush()
                .await
                .map_err(v1::Error::into_internal_error)?;
        }
        if let Err(err) = outgoing_bytes.close().await
            && !matches!(
                err.kind(),
                io::ErrorKind::BrokenPipe | io::ErrorKind::NotConnected
            )
        {
            return Err(v1::Error::into_internal_error(err));
        }
        Ok::<(), v1::Error>(())
    };

    let sdk_driver = async move { sdk_fut.await.map_err(v1::Error::from) };

    futures::future::try_join3(sdk_driver, incoming_bridge, outgoing_bridge).await?;
    Ok(())
}

// ── Outbound typed helpers ──

async fn send_raw_request(
    out_tx: &mpsc::UnboundedSender<OutboundOp>,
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
        .map_err(|_| v1::Error::internal_error().data("connection closed"))?;
    reply_rx
        .await
        .map_err(|_| v1::Error::internal_error().data("connection closed"))?
}

async fn send_raw_notification(
    out_tx: &mpsc::UnboundedSender<OutboundOp>,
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
        .map_err(|_| v1::Error::internal_error().data("connection closed"))?;
    reply_rx
        .await
        .map_err(|_| v1::Error::internal_error().data("connection closed"))?
}

async fn send_request<Req: Serialize, Res: DeserializeOwned>(
    out_tx: &mpsc::UnboundedSender<OutboundOp>,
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
    out_tx: &mpsc::UnboundedSender<OutboundOp>,
    method: &str,
    args: N,
) -> v1::Result<()> {
    let params = serde_json::to_value(args).map_err(v1::Error::into_internal_error)?;
    send_raw_notification(out_tx, method.to_owned(), params).await
}

async fn send_ext_request(
    out_tx: &mpsc::UnboundedSender<OutboundOp>,
    args: v1::ExtRequest,
) -> v1::Result<v1::ExtResponse> {
    let method = format!("_{}", args.method);
    let params: serde_json::Value = serde_json::from_str(args.params.get())?;
    let value = send_raw_request(out_tx, method, params).await?;
    let raw = serde_json::value::to_raw_value(&value).map_err(v1::Error::into_internal_error)?;
    Ok(v1::ExtResponse::new(raw.into()))
}

async fn send_ext_notification(
    out_tx: &mpsc::UnboundedSender<OutboundOp>,
    args: v1::ExtNotification,
) -> v1::Result<()> {
    let method = format!("_{}", args.method);
    let params: serde_json::Value = serde_json::from_str(args.params.get())?;
    send_raw_notification(out_tx, method, params).await
}

// ── Inbound dispatch helpers ──

fn serialize_response<T: Serialize>(resp: T) -> v1::Result<serde_json::Value> {
    serde_json::to_value(resp).map_err(v1::Error::into_internal_error)
}

async fn dispatch_agent_request<A: Agent>(
    agent: &A,
    method: &str,
    params: serde_json::Value,
) -> v1::Result<serde_json::Value> {
    match method {
        m if m == AGENT_METHOD_NAMES.initialize => {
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
