//! Wire-compatible JSON-RPC 2.0 client adapter.
//!
//! [`JsonRpcClient`] is the client-side counterpart of
//! [`JsonRpcAdapter`](super::jsonrpc::JsonRpcAdapter): it implements the
//! [`Transport`] port by speaking the spec-mandated JSON-RPC 2.0 wire format
//! (single `POST` endpoint, SSE for streaming) that the official Go/C#/Python
//! SDKs use. This lets our client talk to any standard A2A agent.
//!
//! Request `params` and response `result` bodies are the **generated proto
//! types** (`SendMessageRequest`, `Task`, `SendMessageResponse`, …), which
//! already serialize as canonical ProtoJSON — the same representation the server
//! adapter decodes. The method names, error codes, and envelopes come from the
//! shared [`jsonrpc_wire`](super::jsonrpc_wire) module so the two directions
//! cannot drift.

use async_trait::async_trait;
use futures::stream::Stream;
use reqwest::{
    Client, StatusCode,
    header::{HeaderMap, HeaderValue},
};
use serde::{Serialize, de::DeserializeOwned};
use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use crate::{
    adapter::error::HttpClientError,
    adapter::transport::codec::{answered_task, list_tasks_request, stream_response_to_item},
    adapter::transport::version::VERSION_HEADER,
    domain::{
        A2AError, AgentCard, ListTasksParams, ListTasksResult, Message, PROTOCOL_VERSION,
        SendCompletion, Task, TaskPushNotificationConfig,
        generated::{
            CancelTaskRequest, DeleteTaskPushNotificationConfigRequest,
            GetTaskPushNotificationConfigRequest, GetTaskRequest,
            ListTaskPushNotificationConfigsRequest, ListTaskPushNotificationConfigsResponse,
            ListTasksResponse, SendMessageConfiguration, SendMessageRequest, SendMessageResponse,
            StreamResponse, SubscribeToTaskRequest,
        },
    },
    port::{
        CallContext, CallInterceptor, CallSide, StreamEvent, StreamItem, Transport, run_after,
        run_before,
    },
};

use super::jsonrpc_wire::{JsonRpcId, JsonRpcRequest, JsonRpcResponse, jsonrpc_to_a2a, methods};

/// A wire-compatible JSON-RPC 2.0 client for the A2A protocol.
///
/// Mirrors [`HttpClient`](super::http::HttpClient)'s constructors so an
/// application can swap the ConnectRPC transport for JSON-RPC with one line.
pub struct JsonRpcClient {
    /// Base URL of the agent (also the JSON-RPC `POST` endpoint root).
    base_url: String,
    client: Client,
    auth_token: Option<String>,
    /// The tenant the agent's interface names, empty for none.
    tenant: String,
    /// Request timeout in seconds.
    timeout: u64,
    /// Client-side interceptor chain wrapping every call.
    interceptors: Vec<Arc<dyn CallInterceptor>>,
}

impl JsonRpcClient {
    /// Create a new JSON-RPC client targeting `base_url`.
    ///
    /// # Panics
    ///
    /// If the HTTP client cannot be built — since reqwest 0.13, a machine with
    /// no CA bundle. Use [`try_new`](Self::try_new) anywhere that is a
    /// deployment to report on rather than a program to abort.
    pub fn new(base_url: String) -> Self {
        Self::try_new(base_url).expect("HTTP client")
    }

    /// Create a JSON-RPC client with a bearer auth token.
    ///
    /// # Panics
    ///
    /// As [`new`](Self::new); see [`try_with_auth`](Self::try_with_auth).
    pub fn with_auth(base_url: String, auth_token: String) -> Self {
        Self::try_with_auth(base_url, auth_token).expect("HTTP client")
    }

    /// Create a new JSON-RPC client, reporting an HTTP client that will not
    /// build rather than panicking.
    pub fn try_new(base_url: String) -> Result<Self, A2AError> {
        Ok(Self {
            base_url,
            client: crate::adapter::error::http_client()?,
            auth_token: None,
            tenant: String::new(),
            timeout: 30,
            interceptors: Vec::new(),
        })
    }

    /// Create an authenticated JSON-RPC client, reporting an HTTP client that
    /// will not build rather than panicking. See [`try_new`](Self::try_new).
    pub fn try_with_auth(base_url: String, auth_token: String) -> Result<Self, A2AError> {
        Ok(Self {
            base_url,
            client: crate::adapter::error::http_client()?,
            auth_token: Some(auth_token),
            tenant: String::new(),
            timeout: 30,
            interceptors: Vec::new(),
        })
    }

    /// Set the request timeout (seconds). A subscription has to be answered in
    /// that time, and then lasts as long as its task.
    pub fn with_timeout(mut self, timeout: u64) -> Self {
        self.timeout = timeout;
        self
    }

    /// Send `tenant` with every request, as an agent card's interface asks for
    /// by naming one: it is how several agents are served at one URL. Empty
    /// sends none. A client negotiated from a card has it set already.
    pub fn with_tenant(mut self, tenant: impl Into<String>) -> Self {
        self.tenant = tenant.into();
        self
    }

    /// Append a client-side [`CallInterceptor`] to the chain.
    ///
    /// Interceptors wrap every call (`rpc` and the streaming subscribe):
    /// `before` hooks run in registration order, then the request is sent, then
    /// `after` hooks run in reverse. Chainable.
    pub fn with_interceptor(mut self, interceptor: impl CallInterceptor + 'static) -> Self {
        self.interceptors.push(Arc::new(interceptor));
        self
    }

    /// Get the base URL of the client.
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    fn headers(&self) -> Result<HeaderMap, A2AError> {
        let mut headers = HeaderMap::new();
        headers.insert(
            reqwest::header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        headers.insert(VERSION_HEADER, HeaderValue::from_static(PROTOCOL_VERSION));
        if let Some(token) = &self.auth_token {
            let value = HeaderValue::from_str(&format!("Bearer {token}"))
                .map_err(|e| A2AError::Internal(format!("Invalid auth token for header: {e}")))?;
            headers.insert(reqwest::header::AUTHORIZATION, value);
        }
        Ok(headers)
    }

    /// Resolve a path relative to the base URL (handles trailing-slash variance).
    fn join(&self, path: &str) -> String {
        let base = self.base_url.trim_end_matches('/');
        let path = path.trim_start_matches('/');
        format!("{base}/{path}")
    }

    /// Fetch the agent card from the well-known endpoint (plain HTTP GET).
    ///
    /// Tries the spec path `/.well-known/agent-card.json` first, falling back to
    /// the legacy `/agent-card` path.
    pub async fn get_agent_card(&self) -> Result<AgentCard, A2AError> {
        for path in [".well-known/agent-card.json", "agent-card"] {
            let url = self.join(path);
            let resp = self
                .client
                .get(&url)
                .headers(self.headers()?)
                .timeout(Duration::from_secs(self.timeout))
                .send()
                .await
                .map_err(HttpClientError::Reqwest)?;
            if resp.status().is_success() {
                return resp.json::<AgentCard>().await.map_err(|e| {
                    A2AError::Internal(format!("Failed to parse agent card JSON: {e}"))
                });
            }
        }
        Err(A2AError::Internal(format!(
            "Agent card not found at {}",
            self.base_url
        )))
    }

    /// The envelope that asks for `method`.
    fn request<P: Serialize>(&self, method: &str, params: &P) -> Result<JsonRpcRequest, A2AError> {
        let mut params = serde_json::to_value(params)
            .map_err(|e| A2AError::Internal(format!("failed to encode params: {e}")))?;
        // Every request message has a `tenant`, so it is filled in here rather
        // than once for each of them.
        if !self.tenant.is_empty()
            && let Some(params) = params.as_object_mut()
        {
            params.insert("tenant".to_string(), self.tenant.clone().into());
        }
        Ok(JsonRpcRequest {
            jsonrpc: "2.0".to_string(),
            id: JsonRpcId::Num(1),
            method: method.to_string(),
            params: Some(params),
        })
    }

    /// Send a JSON-RPC request envelope and decode the typed `result`, running
    /// the client interceptor chain around the call.
    async fn rpc<P: Serialize, T: DeserializeOwned>(
        &self,
        method: &str,
        params: &P,
    ) -> Result<T, A2AError> {
        if self.interceptors.is_empty() {
            return self.rpc_inner(method, params).await;
        }
        let ctx = CallContext::new(method, CallSide::Client);
        run_before(&self.interceptors, &ctx).await?;
        let result = self.rpc_inner(method, params).await;
        run_after(&self.interceptors, &ctx, result.as_ref().map(|_| ())).await;
        result
    }

    /// The un-intercepted JSON-RPC round-trip.
    async fn rpc_inner<P: Serialize, T: DeserializeOwned>(
        &self,
        method: &str,
        params: &P,
    ) -> Result<T, A2AError> {
        let request = self.request(method, params)?;

        let response = self
            .client
            .post(&self.base_url)
            .headers(self.headers()?)
            .timeout(Duration::from_secs(self.timeout))
            .json(&request)
            .send()
            .await
            .map_err(HttpClientError::Reqwest)?;

        let status = response.status();
        let body = response.bytes().await.map_err(HttpClientError::Reqwest)?;
        let body: JsonRpcResponse = match serde_json::from_slice(&body) {
            Ok(body) => body,
            Err(_) if !status.is_success() => return Err(refusal(status, &body)),
            Err(e) => {
                return Err(A2AError::Internal(format!(
                    "invalid JSON-RPC response: {e}"
                )));
            }
        };

        if let Some(err) = body.error {
            return Err(jsonrpc_to_a2a(&err));
        }
        // A method with nothing to return may answer `null`, which reads the same
        // as no `result` at all. Whether that will do is up to the type asked for.
        serde_json::from_value(body.result.unwrap_or_default())
            .map_err(|e| A2AError::Internal(format!("failed to decode result: {e}")))
    }

    /// The un-intercepted streaming subscribe (SSE round-trip). `last_event_id`,
    /// when set, is sent as the `Last-Event-ID` header so the server replays
    /// events after that id before streaming live updates.
    async fn subscribe_inner(
        &self,
        task_id: &str,
        last_event_id: Option<&str>,
    ) -> Result<Pin<Box<dyn Stream<Item = Result<StreamEvent, A2AError>> + Send>>, A2AError> {
        let request = self.request(
            methods::SUBSCRIBE_TO_TASK,
            &SubscribeToTaskRequest {
                id: task_id.to_string(),
                ..Default::default()
            },
        )?;

        let mut builder = self
            .client
            .post(&self.base_url)
            .headers(self.headers()?)
            .header(reqwest::header::ACCEPT, "text/event-stream");
        if let Some(id) = last_event_id {
            builder = builder.header("last-event-id", id);
        }
        let opening = builder.json(&request).send();
        let response = tokio::time::timeout(Duration::from_secs(self.timeout), opening)
            .await
            .map_err(|_| HttpClientError::Timeout)?
            .map_err(HttpClientError::Reqwest)?;

        let status = response.status();
        if !status.is_success() {
            let body = response.bytes().await.unwrap_or_default();
            return Err(refusal(status, &body));
        }

        // A JSON-RPC error to a streaming call is HTTP 200 with a JSON body —
        // the transport succeeded, the call did not. Handing that body to the
        // SSE reader finds no `data:` frames, so the caller gets an empty
        // stream and reports nothing at all: the server said why, and the
        // client threw it away. Seen against the upstream a2aproject agent,
        // which answers `SubscribeToTask` on a finished task with
        // `-32001 task not found`.
        //
        // The content type is the discriminator. A server that sends none is
        // still read as a stream: consuming a body to inspect it would hang on
        // a stream that has nothing to say yet.
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(|v| v.split(';').next().unwrap_or(v).trim().to_ascii_lowercase());
        if let Some(content_type) = content_type.as_deref()
            && content_type != "text/event-stream"
        {
            let body = response.bytes().await.unwrap_or_default();
            return Err(jsonrpc_refusal(&body).unwrap_or_else(|| {
                A2AError::Internal(format!(
                    "expected an event stream, got a {content_type} response: {}",
                    start_of(&body)
                ))
            }));
        }

        Ok(Box::pin(sse_stream(response)))
    }
}

/// The error an unsuccessful response stands for: the agent's own when it sent
/// one, and otherwise the status, which something in front of the agent chose,
/// with the start of what it said.
fn refusal(status: StatusCode, body: &[u8]) -> A2AError {
    jsonrpc_refusal(body).unwrap_or_else(|| {
        HttpClientError::Response {
            status: status.as_u16(),
            message: start_of(body),
        }
        .into()
    })
}

/// The error in `body`, when it is a JSON-RPC response carrying one.
fn jsonrpc_refusal(body: &[u8]) -> Option<A2AError> {
    let response: JsonRpcResponse = serde_json::from_slice(body).ok()?;
    response.error.map(|error| jsonrpc_to_a2a(&error))
}

/// Enough of a body that is not JSON-RPC to recognise what sent it.
fn start_of(body: &[u8]) -> String {
    String::from_utf8_lossy(body).chars().take(500).collect()
}

#[async_trait]
impl Transport for JsonRpcClient {
    fn protocol(&self) -> &str {
        "JSONRPC"
    }

    async fn send_task_message(
        &self,
        task_id: Option<&str>,
        message: &Message,
        context_id: Option<&str>,
        history_length: Option<u32>,
        completion: SendCompletion,
    ) -> Result<Task, A2AError> {
        let mut msg = message.clone();
        // Left empty when the caller passed `None`: the wire treats an absent
        // task id as "server assigns one".
        if let Some(id) = task_id {
            msg.task_id = id.to_string();
        }
        if let Some(sid) = context_id {
            msg.context_id = sid.to_string();
        }

        let request = SendMessageRequest {
            message: ::buffa::MessageField::some(msg),
            configuration: ::buffa::MessageField::some(SendMessageConfiguration {
                history_length: history_length.map(|l| l as i32),
                return_immediately: completion.return_immediately(),
                ..Default::default()
            }),
            ..Default::default()
        };

        let response: SendMessageResponse = self.rpc(methods::SEND_MESSAGE, &request).await?;
        answered_task(response)
    }

    async fn get_task(&self, task_id: &str, history_length: Option<u32>) -> Result<Task, A2AError> {
        let request = GetTaskRequest {
            id: task_id.to_string(),
            history_length: history_length.map(|l| l as i32),
            ..Default::default()
        };
        self.rpc(methods::GET_TASK, &request).await
    }

    async fn cancel_task(&self, task_id: &str) -> Result<Task, A2AError> {
        let request = CancelTaskRequest {
            id: task_id.to_string(),
            ..Default::default()
        };
        self.rpc(methods::CANCEL_TASK, &request).await
    }

    async fn set_task_push_notification(
        &self,
        config: &TaskPushNotificationConfig,
    ) -> Result<TaskPushNotificationConfig, A2AError> {
        self.rpc(methods::CREATE_PUSH_CONFIG, config).await
    }

    async fn get_task_push_notification(
        &self,
        task_id: &str,
    ) -> Result<TaskPushNotificationConfig, A2AError> {
        // Mirrors the ConnectRPC client: list configs and take the first.
        let configs = self.list_push_notification_configs(task_id).await?;
        configs.into_iter().next().ok_or_else(|| {
            A2AError::TaskNotFound(format!(
                "No push notification config found for task {task_id}"
            ))
        })
    }

    async fn list_tasks(&self, params: &ListTasksParams) -> Result<ListTasksResult, A2AError> {
        let request = list_tasks_request(params)?;
        let response: ListTasksResponse = self.rpc(methods::LIST_TASKS, &request).await?;
        Ok(ListTasksResult {
            tasks: response.tasks,
            total_size: response.total_size,
            page_size: response.page_size,
            next_page_token: response.next_page_token,
        })
    }

    async fn list_push_notification_configs(
        &self,
        task_id: &str,
    ) -> Result<Vec<TaskPushNotificationConfig>, A2AError> {
        let request = ListTaskPushNotificationConfigsRequest {
            task_id: task_id.to_string(),
            ..Default::default()
        };
        let response: ListTaskPushNotificationConfigsResponse =
            self.rpc(methods::LIST_PUSH_CONFIGS, &request).await?;
        Ok(response.configs)
    }

    async fn get_push_notification_config(
        &self,
        task_id: &str,
        config_id: &str,
    ) -> Result<TaskPushNotificationConfig, A2AError> {
        let request = GetTaskPushNotificationConfigRequest {
            task_id: task_id.to_string(),
            id: config_id.to_string(),
            ..Default::default()
        };
        self.rpc(methods::GET_PUSH_CONFIG, &request).await
    }

    async fn delete_push_notification_config(
        &self,
        task_id: &str,
        config_id: &str,
    ) -> Result<(), A2AError> {
        let request = DeleteTaskPushNotificationConfigRequest {
            task_id: task_id.to_string(),
            id: config_id.to_string(),
            ..Default::default()
        };
        // The server replies with an empty object `{}`; we only care that it
        // succeeded.
        let _: serde::de::IgnoredAny = self.rpc(methods::DELETE_PUSH_CONFIG, &request).await?;
        Ok(())
    }

    async fn subscribe_to_task(
        &self,
        task_id: &str,
        _history_length: Option<u32>,
        last_event_id: Option<&str>,
    ) -> Result<Pin<Box<dyn Stream<Item = Result<StreamEvent, A2AError>> + Send>>, A2AError> {
        if self.interceptors.is_empty() {
            return self.subscribe_inner(task_id, last_event_id).await;
        }
        let ctx = CallContext::new(methods::SUBSCRIBE_TO_TASK, CallSide::Client);
        run_before(&self.interceptors, &ctx).await?;
        let result = self.subscribe_inner(task_id, last_event_id).await;
        run_after(&self.interceptors, &ctx, result.as_ref().map(|_| ())).await;
        result
    }
}

// ---------------------------------------------------------------------------
// SSE consumption
// ---------------------------------------------------------------------------

/// Reassemble a `text/event-stream` body into a stream of [`StreamEvent`]s.
///
/// Each SSE event is a `data:` payload carrying a [`JsonRpcResponse`] whose
/// `result` is a [`StreamResponse`] union (this is exactly what
/// [`JsonRpcAdapter`](super::jsonrpc::JsonRpcAdapter)'s SSE path emits), plus an
/// optional `id:` line carrying the server's per-task event id (surfaced on the
/// [`StreamEvent`] for `Last-Event-ID` resumption).
fn sse_stream(
    response: reqwest::Response,
) -> impl Stream<Item = Result<StreamEvent, A2AError>> + Send {
    struct State {
        response: reqwest::Response,
        reader: SseReader,
        pending: VecDeque<Result<StreamEvent, A2AError>>,
        done: bool,
    }

    let state = State {
        response,
        reader: SseReader::default(),
        pending: VecDeque::new(),
        done: false,
    };

    futures::stream::unfold(state, |mut st| async move {
        loop {
            if let Some(item) = st.pending.pop_front() {
                return Some((item, st));
            }
            if st.done {
                return None;
            }
            let events = match st.response.chunk().await {
                Ok(Some(chunk)) => st.reader.read(&chunk),
                Ok(None) => {
                    st.done = true;
                    st.reader.finish().into_iter().collect()
                }
                Err(e) => {
                    st.pending
                        .push_back(Err(A2AError::Internal(format!("SSE read error: {e}"))));
                    st.done = true;
                    continue;
                }
            };
            st.pending.extend(
                events.into_iter().map(|(id, data)| {
                    parse_sse_frame(&data).map(|item| StreamEvent::new(id, item))
                }),
            );
        }
    })
}

/// One event of an event stream: its numeric id, if it has one, and its data.
type SseEvent = (Option<u64>, String);

/// Splits an event stream into events, a chunk at a time.
///
/// It works on bytes and decodes a line only once it is whole, because a chunk
/// ends where the network cut it, inside a character as readily as between two.
/// A line ends in `\n`, `\r\n` or `\r`: this crate's server writes the first and
/// the official Python SDK's the second.
#[derive(Default)]
struct SseReader {
    /// The line still arriving.
    line: Vec<u8>,
    /// The last byte was a `\r`, so a `\n` right after it ends the same line.
    after_cr: bool,
    /// The event still arriving.
    id: Option<u64>,
    data: String,
}

impl SseReader {
    /// Take in a chunk and return the events it completes.
    fn read(&mut self, chunk: &[u8]) -> Vec<SseEvent> {
        let mut events = Vec::new();
        for &byte in chunk {
            let same_ending = byte == b'\n' && self.after_cr;
            self.after_cr = byte == b'\r';
            match byte {
                _ if same_ending => {}
                b'\n' | b'\r' => events.extend(self.end_line()),
                _ => self.line.push(byte),
            }
        }
        events
    }

    /// The stream is over: whatever is still arriving is all there will be. An
    /// event nothing closed is taken as it stands, for a server that leaves out
    /// the last blank line.
    fn finish(&mut self) -> Option<SseEvent> {
        let last = if self.line.is_empty() {
            None
        } else {
            self.end_line()
        };
        last.or_else(|| self.end_event())
    }

    fn end_line(&mut self) -> Option<SseEvent> {
        let line = std::mem::take(&mut self.line);
        if line.is_empty() {
            return self.end_event();
        }
        let line = String::from_utf8_lossy(&line);
        let (field, value) = line.split_once(':').unwrap_or((&line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "data" => {
                if !self.data.is_empty() {
                    self.data.push('\n');
                }
                self.data.push_str(value);
            }
            "id" => self.id = value.trim().parse().ok(),
            // A comment, which has no name before its colon, or a field that
            // changes nothing here (`event`, `retry`).
            _ => {}
        }
        None
    }

    fn end_event(&mut self) -> Option<SseEvent> {
        let event = (self.id.take(), std::mem::take(&mut self.data));
        (!event.1.is_empty()).then_some(event)
    }
}

/// Decode one SSE `data:` payload (a JSON-RPC response frame) into a [`StreamItem`].
fn parse_sse_frame(data: &str) -> Result<StreamItem, A2AError> {
    let frame: JsonRpcResponse = serde_json::from_str(data)
        .map_err(|e| A2AError::Internal(format!("invalid SSE JSON-RPC frame: {e}")))?;
    if let Some(err) = frame.error {
        return Err(jsonrpc_to_a2a(&err));
    }
    let value = frame
        .result
        .ok_or_else(|| A2AError::Internal("SSE frame missing result".to_string()))?;
    let stream_response: StreamResponse = serde_json::from_value(value)
        .map_err(|e| A2AError::Internal(format!("invalid StreamResponse: {e}")))?;
    stream_response_to_item(stream_response)
        .ok_or_else(|| A2AError::Internal("empty stream response payload".to_string()))
}
