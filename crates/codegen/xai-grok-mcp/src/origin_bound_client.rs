//! The reqwest client under an MCP streamable-HTTP transport, which keeps the configured headers
//! (API keys among them) on the configured origin.
//!
//! reqwest drops only `Authorization`, `Cookie` and `Proxy-Authorization` when a redirect leaves
//! the scheme, host or port; every other header, `X-Api-Key` included, would go to the new origin.
//!
//! ```text
//! request ──► bound client (configured headers, Authorization)
//!               │ redirect, same scheme+host+port ──► followed with the headers
//!               │ redirect to another origin ──► not sent; the call goes again to that URL on
//!               │                                   the unbound client: no configured header,
//!               │                                   no Authorization, the default User-Agent,
//!               │                                   its redirects followed
//!               │   a POST answered 301/302/303 ──► not sent again (those make it a GET
//!               │   or leaving after a hop on its       without its body, and an earlier hop
//!               │   own origin                          may have); the call fails
//!               │   SameOrigin mode ──► never sent again: the call fails
//!               ▼
//!            response, or an error whose URL has its query values, userinfo and fragment
//!            redacted: the URL may hold a stored secret query value; a response body or
//!            `Content-Type` in an error, and a JSON-RPC error answering `initialize`, pass
//!            through [`ErrorTextScrub`]: a server may repeat the request in them
//! ```

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;

use futures::StreamExt;
use futures::stream::BoxStream;
use http::{HeaderName, HeaderValue};
use reqwest::StatusCode;
use reqwest::redirect::{Attempt, Policy};
use rmcp::model::{ClientJsonRpcMessage, ClientRequest, ErrorData, ServerJsonRpcMessage};
use rmcp::transport::streamable_http_client::{
    StreamableHttpClient, StreamableHttpError, StreamableHttpPostResponse,
};
use serde_json::Value;
use sse_stream::{Error as SseError, Sse};
use url::Url;
use xai_grok_config::mcp_servers::{encode_query_value, redact_url, redact_urls_in_text};
use zeroize::Zeroizing;

use crate::stderr_log::StderrScrubber;

/// One client per server definition; clones share both connection pools.
#[derive(Clone)]
pub struct OriginBoundClient {
    bound: reqwest::Client,
    /// `None` when no call is sent again off the configured origin ([`RedirectMode::Never`],
    /// [`RedirectMode::SameOrigin`]).
    unbound: Option<reqwest::Client>,
    scrub: ErrorTextScrub,
}

/// Cleans text a server writes into an error (a response body, a JSON-RPC error message), which
/// may repeat the request: every absolute URL is redacted, then each stored value the server is
/// sent, as it is, percent-encoded as a query value is sent, and with `+` for its spaces, and
/// every `Authorization` value and bearer token, become `[REDACTED]` (by the stderr log's rules,
/// so a value shorter than 8 bytes stays).
#[derive(Clone, Default)]
pub(crate) struct ErrorTextScrub {
    forms: Arc<[Zeroizing<String>]>,
}

impl ErrorTextScrub {
    pub(crate) fn new(values: &[Zeroizing<String>]) -> Self {
        let mut forms = Vec::with_capacity(values.len() * 3);
        for value in values {
            let encoded = Zeroizing::new(encode_query_value(value));
            forms.push(Zeroizing::new(encoded.replace("%20", "+")));
            forms.push(encoded);
            forms.push(value.clone());
        }
        Self {
            forms: forms.into(),
        }
    }

    pub(crate) fn text(&self, text: &str) -> String {
        // URLs first: the `]` of a `[REDACTED]` would end a URL before the rest of its query.
        let text = Zeroizing::new(redact_urls_in_text(text));
        let mut scrubber = StderrScrubber::new(self.forms.iter().map(|form| form.as_str()));
        let mut scrubbed = Zeroizing::new(scrubber.feed(text.as_bytes()));
        scrubbed.extend(scrubber.finish());
        String::from_utf8_lossy(&scrubbed).into_owned()
    }

    /// `data`'s message and its `data` as [`ErrorTextScrub::json`] cleans it.
    pub(crate) fn error_data(&self, data: &mut ErrorData) {
        data.message = Cow::Owned(self.text(&data.message));
        if let Some(value) = &mut data.data {
            self.json(value);
        }
    }

    /// Every string and object key in `value`; a number whose digits hold a stored value becomes
    /// the cleaned string.
    pub(crate) fn json(&self, value: &mut Value) {
        match value {
            Value::String(text) => *text = self.text(text),
            Value::Number(number) => {
                let digits = number.to_string();
                let scrubbed = self.text(&digits);
                if scrubbed != digits {
                    *value = Value::String(scrubbed);
                }
            }
            Value::Array(items) => items.iter_mut().for_each(|item| self.json(item)),
            Value::Object(fields) => {
                *fields = std::mem::take(fields)
                    .into_iter()
                    .map(|(key, mut item)| {
                        self.json(&mut item);
                        (self.text(&key), item)
                    })
                    .collect();
            }
            Value::Null | Value::Bool(_) => {}
        }
    }

    /// The JSON-RPC errors in an answer to `initialize`. rmcp turns the answer to the
    /// `initialize` it sends again to recover an expired session into an error of its own, which
    /// no handshake cleaning sees.
    fn initialize_answer(&self, answer: StreamableHttpPostResponse) -> StreamableHttpPostResponse {
        match answer {
            StreamableHttpPostResponse::Json(ServerJsonRpcMessage::Error(mut error), session) => {
                self.error_data(&mut error.error);
                StreamableHttpPostResponse::Json(ServerJsonRpcMessage::Error(error), session)
            }
            StreamableHttpPostResponse::Sse(events, session) => {
                let scrub = self.clone();
                StreamableHttpPostResponse::Sse(
                    events
                        .map(move |event| event.map(|event| scrub.sse_event(event)))
                        .boxed(),
                    session,
                )
            }
            other => other,
        }
    }

    fn sse_event(&self, mut event: Sse) -> Sse {
        let error = event
            .data
            .as_deref()
            .and_then(|data| serde_json::from_str::<ServerJsonRpcMessage>(data).ok());
        if let Some(ServerJsonRpcMessage::Error(mut error)) = error {
            self.error_data(&mut error.error);
            event.data = serde_json::to_string(&ServerJsonRpcMessage::Error(error)).ok();
        }
        event
    }
}

/// How an [`OriginBoundClient`] treats redirects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RedirectMode {
    /// Same-origin redirects keep the headers; a redirect to another origin is followed without them.
    Follow,
    /// Same-origin redirects keep the headers; a redirect to another origin fails the call. For a
    /// URL that holds a stored value: a redirect target may repeat it.
    SameOrigin,
    /// No redirect is followed; the 3xx response is the answer.
    Never,
}

/// The redirect left the configured origin. Carried out of reqwest as the source of its redirect
/// error, so the call can go again on the unbound client.
struct LeftOrigin {
    to: Url,
    status: StatusCode,
    /// A redirect on the configured origin was followed first.
    after_a_hop: bool,
}

/// Prints `to` redacted: a server may echo the configured URL, query values and all, into the
/// redirect target.
impl std::fmt::Debug for LeftOrigin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LeftOrigin")
            .field("to", &redact_url(self.to.as_str()))
            .field("status", &self.status)
            .field("after_a_hop", &self.after_a_hop)
            .finish()
    }
}

impl std::fmt::Display for LeftOrigin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the redirect leaves the configured origin")
    }
}

impl std::error::Error for LeftOrigin {}

impl OriginBoundClient {
    /// `configure` sets everything but headers and redirects (TLS roots, timeouts, proxy); it is
    /// applied to both clients. `headers` go only to the bound one; the unbound one sends
    /// `unbound_user_agent` and nothing else, as a configured `User-Agent` may be a stored value.
    pub fn build(
        headers: reqwest::header::HeaderMap,
        unbound_user_agent: HeaderValue,
        mode: RedirectMode,
        configure: impl Fn(reqwest::ClientBuilder) -> reqwest::ClientBuilder,
    ) -> reqwest::Result<Self> {
        let unbound = match mode {
            RedirectMode::Never | RedirectMode::SameOrigin => None,
            RedirectMode::Follow => {
                let mut unbound_headers = reqwest::header::HeaderMap::new();
                unbound_headers.insert(reqwest::header::USER_AGENT, unbound_user_agent);
                // reqwest 0.13; the policy chokepoint is typed for 0.12 and cannot wrap this builder.
                #[allow(clippy::disallowed_methods)]
                let client = configure(reqwest::Client::builder())
                    .default_headers(unbound_headers)
                    .build()?;
                Some(client)
            }
        };
        let policy = match mode {
            RedirectMode::Never => Policy::none(),
            RedirectMode::Follow | RedirectMode::SameOrigin => same_origin_policy(),
        };
        // reqwest 0.13; the policy chokepoint is typed for 0.12 and cannot wrap this builder.
        #[allow(clippy::disallowed_methods)]
        let bound = configure(reqwest::Client::builder())
            .default_headers(headers)
            .redirect(policy)
            .build()?;
        Ok(Self {
            bound,
            unbound,
            scrub: ErrorTextScrub::default(),
        })
    }

    /// The stored values that went into the server's URL and headers, kept out of the error text
    /// it writes.
    pub(crate) fn with_stored_values(mut self, values: &[Zeroizing<String>]) -> Self {
        self.scrub = ErrorTextScrub::new(values);
        self
    }

    /// The unbound client and the URL to call on it, when `result` failed because a redirect left
    /// the configured origin with a status `send_again` accepts.
    fn reroute<T>(
        &self,
        result: &Result<T, StreamableHttpError<reqwest::Error>>,
        send_again: impl Fn(&LeftOrigin) -> bool,
    ) -> Option<(&reqwest::Client, Arc<str>)> {
        let Err(StreamableHttpError::Client(error)) = result else {
            return None;
        };
        let left = left_origin(error)?;
        let unbound = self.unbound.as_ref()?;
        let host = left.to.host_str().unwrap_or_default();
        if !send_again(left) {
            tracing::debug!(
                host,
                status = left.status.as_u16(),
                "MCP HTTP redirect to another origin would drop the request body; not sent again"
            );
            return None;
        }
        tracing::debug!(
            host,
            "MCP HTTP redirect to another origin; following it without the configured headers"
        );
        Some((unbound, Arc::from(left.to.as_str())))
    }

    /// `error` with the URL a reqwest error names passed through [`redact_url`], or dropped when
    /// the redacted text is no URL, and a response body or `Content-Type` passed through
    /// [`ErrorTextScrub`]. Runs after [`OriginBoundClient::reroute`], which reads the error's
    /// source chain.
    fn without_secrets(
        &self,
        error: StreamableHttpError<reqwest::Error>,
    ) -> StreamableHttpError<reqwest::Error> {
        let mut error = match error {
            StreamableHttpError::Client(error) => error,
            StreamableHttpError::UnexpectedServerResponse(text) => {
                return StreamableHttpError::UnexpectedServerResponse(Cow::Owned(
                    self.scrub.text(&text),
                ));
            }
            StreamableHttpError::UnexpectedContentType(Some(content_type)) => {
                return StreamableHttpError::UnexpectedContentType(Some(
                    self.scrub.text(&content_type),
                ));
            }
            other => return other,
        };
        let redacted = error
            .url()
            .and_then(|url| Url::parse(&redact_url(url.as_str())).ok());
        StreamableHttpError::Client(match (error.url_mut(), redacted) {
            (Some(url), Some(redacted)) => {
                *url = redacted;
                error
            }
            (Some(_), None) => error.without_url(),
            (None, _) => error,
        })
    }
}

/// reqwest's default limit, but a redirect that changes scheme, host or port is not followed.
fn same_origin_policy() -> Policy {
    let default = Policy::default();
    Policy::custom(move |attempt: Attempt<'_>| {
        let leaves = attempt
            .previous()
            .last()
            .is_some_and(|previous| !same_origin(previous, attempt.url()));
        if leaves {
            let to = attempt.url().clone();
            let status = attempt.status();
            // `previous` starts with the URL first requested.
            let after_a_hop = attempt.previous().len() > 1;
            attempt.error(LeftOrigin {
                to,
                status,
                after_a_hop,
            })
        } else {
            default.redirect(attempt)
        }
    })
}

/// The same check reqwest uses before it drops `Authorization`.
fn same_origin(a: &Url, b: &Url) -> bool {
    a.scheme() == b.scheme()
        && a.host_str() == b.host_str()
        && a.port_or_known_default() == b.port_or_known_default()
}

fn left_origin(error: &reqwest::Error) -> Option<&LeftOrigin> {
    let mut source: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(error) = source {
        if let Some(left) = error.downcast_ref::<LeftOrigin>() {
            return Some(left);
        }
        source = error.source();
    }
    None
}

/// Only 307 and 308 keep a POST's method and body; 301, 302 and 303 make it a body-less GET. The
/// statuses of earlier hops are not known, so a POST that left after one is not sent again.
fn keeps_method_and_body(left: &LeftOrigin) -> bool {
    !left.after_a_hop
        && matches!(
            left.status,
            StatusCode::TEMPORARY_REDIRECT | StatusCode::PERMANENT_REDIRECT
        )
}

// A call that goes again on the unbound client keeps its method and body, and drops its
// `Authorization` token. A POST goes again only on a first hop of 307/308; a GET or DELETE on any
// redirect.
impl StreamableHttpClient for OriginBoundClient {
    type Error = reqwest::Error;

    async fn post_message(
        &self,
        uri: Arc<str>,
        message: ClientJsonRpcMessage,
        session_id: Option<Arc<str>>,
        auth_token: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
    ) -> Result<StreamableHttpPostResponse, StreamableHttpError<Self::Error>> {
        let initialize = matches!(
            &message,
            ClientJsonRpcMessage::Request(request)
                if matches!(request.request, ClientRequest::InitializeRequest(_))
        );
        let replay = self
            .unbound
            .is_some()
            .then(|| (message.clone(), session_id.clone(), custom_headers.clone()));
        let result = self
            .bound
            .post_message(uri, message, session_id, auth_token, custom_headers)
            .await;
        let result = match (self.reroute(&result, keeps_method_and_body), replay) {
            (Some((unbound, to)), Some((message, session_id, custom_headers))) => {
                unbound
                    .post_message(to, message, session_id, None, custom_headers)
                    .await
            }
            _ => result,
        };
        match result {
            Ok(answer) if initialize => Ok(self.scrub.initialize_answer(answer)),
            Ok(answer) => Ok(answer),
            Err(error) => Err(self.without_secrets(error)),
        }
    }

    async fn delete_session(
        &self,
        uri: Arc<str>,
        session_id: Arc<str>,
        auth_token: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
    ) -> Result<(), StreamableHttpError<Self::Error>> {
        let result = self
            .bound
            .delete_session(
                uri,
                Arc::clone(&session_id),
                auth_token,
                custom_headers.clone(),
            )
            .await;
        let result = match self.reroute(&result, |_| true) {
            Some((unbound, to)) => {
                unbound
                    .delete_session(to, session_id, None, custom_headers)
                    .await
            }
            None => result,
        };
        result.map_err(|error| self.without_secrets(error))
    }

    async fn get_stream(
        &self,
        uri: Arc<str>,
        session_id: Option<Arc<str>>,
        last_event_id: Option<String>,
        auth_token: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
    ) -> Result<BoxStream<'static, Result<Sse, SseError>>, StreamableHttpError<Self::Error>> {
        let result = self
            .bound
            .get_stream(
                uri,
                session_id.clone(),
                last_event_id.clone(),
                auth_token,
                custom_headers.clone(),
            )
            .await;
        let result = match self.reroute(&result, |_| true) {
            Some((unbound, to)) => {
                unbound
                    .get_stream(to, session_id, last_event_id, None, custom_headers)
                    .await
            }
            None => result,
        };
        result.map_err(|error| self.without_secrets(error))
    }
}

#[cfg(test)]
#[path = "origin_bound_client_tests.rs"]
mod tests;
