//! The JSON-RPC 2.0 + HTTP+JSON (REST) transport adapter.
//!
//! `JsonRpcAdapter` is a **sibling** of [`ConnectRpcAdapter`](super::connectrpc::ConnectRpcAdapter):
//! a thin transport adapter that wraps the same inner [`TaskService`] but speaks
//! the spec-mandated, ecosystem-interoperable **JSON-RPC 2.0** wire format
//! (and, via [`rest_router`], HTTP+JSON / REST). Its only job is to parse a
//! JSON-RPC envelope, deserialize `params` into the matching A2A request type,
//! delegate to [`TaskService`], and re-encode the domain result — mapping
//! [`A2AError`] onto JSON-RPC error codes.
//!
//! All use-case orchestration lives in [`TaskService`]; this layer holds no port
//! traits directly — exactly the layering of `connectrpc.rs`.
//!
//! # Wire format
//!
//! Request `params` and the `result` body are the **generated proto types**
//! (`SendMessageRequest`, `Task`, `SendMessageResponse`, …). Those already
//! serialize as canonical ProtoJSON — camelCase fields, SCREAMING_SNAKE enums,
//! RFC3339 timestamps, base64 `bytes`, bare `Struct` metadata, and tag-free
//! field-presence unions (`{"task": …}` / `{"statusUpdate": …}`). This is the
//! same representation the official SDK and the Go/C#/Python SDKs use, so an
//! off-the-shelf A2A client can talk to this server. The decode/encode helpers
//! (`decode_send_message`, `list_request_to_params`, `map_update_event`) are
//! **shared with the Connect adapter** so both transports agree on the wire.
//!
//! The proto request types are the v1.0 contract on this path. The legacy
//! JSON-RPC v0.x param shape (`MessageSendParams` with
//! `pushNotificationConfig`/`blocking`) was never read here and has been
//! deleted.

use std::convert::Infallible;
use std::pin::Pin;
use std::sync::Arc;

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, Query, RawQuery, Request, State},
    http::{HeaderMap, StatusCode, header::CONTENT_TYPE},
    middleware::{self, Next},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
    routing::{get, post},
};
use connectrpc::ErrorCode;
use futures::{Stream, StreamExt};
use serde::Serialize;
use serde_json::Value;

use crate::{
    application::TaskService,
    domain::{
        self, A2AError, TaskId, TaskPushNotificationConfig,
        core::task::history_limit,
        generated::{
            CancelTaskRequest, DeleteTaskPushNotificationConfigRequest,
            GetTaskPushNotificationConfigRequest, GetTaskRequest,
            ListTaskPushNotificationConfigsRequest, ListTaskPushNotificationConfigsResponse,
            ListTasksRequest, ListTasksResponse, SendMessageResponse, StreamResponse,
            SubscribeToTaskRequest, send_message_response, stream_response,
        },
    },
    port::{
        AsyncMessageHandler, AsyncNotificationManager, AsyncStreamingHandler, AsyncTaskLifecycle,
        AsyncTaskQuery, AuthPrincipal, CallContext, CallInterceptor, CallSide, run_after,
        run_before,
    },
    services::server::AgentInfoProvider,
};

use super::connect_wire::connect_code;
use super::connectrpc::{
    NoopStreamingHandler, decode_send_message, list_request_to_params, map_update_event,
};
// Spec-compliant clients never send `Last-Event-ID`, so they always get a fresh
// stream from current state — the `SubscribeToTask` behavior the spec defines.
// The complementary SSE `id:` field is emitted by `jsonrpc_sse` / `rest_sse` and
// is inert for clients that don't use it.
use super::resume::parse_last_event_id;
use super::version::check_version;
// Re-exported so existing `transport::jsonrpc::{methods, error_code, JsonRpc*}`
// paths keep working now that these live in the shared wire module.
pub use super::jsonrpc_wire::{
    JsonRpcError, JsonRpcId, JsonRpcRequest, JsonRpcResponse, a2a_to_jsonrpc, error_code, methods,
};

/// The media type of what the HTTP+JSON binding answers (§11.1). A stream is
/// `text/event-stream`, and JSON-RPC stays `application/json`.
const REST_MEDIA_TYPE: &str = "application/a2a+json";

/// A stream of wire [`StreamResponse`]s — the unified output of both streaming
/// methods, before it is framed as SSE (enveloped for JSON-RPC, bare for REST).
/// A stream of wire responses, each tagged with an optional per-task event id.
/// The id (when present) is emitted as the SSE `id:` field so a client can
/// resume via `Last-Event-ID`. The initial task snapshot carries `None`.
type StreamResponseStream =
    Pin<Box<dyn Stream<Item = Result<(Option<u64>, StreamResponse), A2AError>> + Send>>;

// ---------------------------------------------------------------------------
// Adapter
// ---------------------------------------------------------------------------

/// JSON-RPC 2.0 / HTTP+JSON transport adapter over a [`TaskService`].
///
/// Mirrors [`ConnectRpcAdapter`](super::connectrpc::ConnectRpcAdapter)'s
/// constructors so an agent author swaps transports with one line.
#[derive(Clone)]
pub struct JsonRpcAdapter {
    service: TaskService,
    /// Server-side interceptor chain wrapping every unary/streaming dispatch.
    interceptors: Vec<Arc<dyn CallInterceptor>>,
}

impl JsonRpcAdapter {
    /// Create an adapter from separate handlers (no real streaming backend).
    ///
    /// `tasks` supplies both the lifecycle and query capabilities. Uses the same
    /// [`NoopStreamingHandler`] default as the Connect adapter.
    pub fn new(
        message_handler: impl AsyncMessageHandler + 'static,
        tasks: impl AsyncTaskLifecycle + AsyncTaskQuery + 'static,
        notification_manager: impl AsyncNotificationManager + 'static,
        agent_info: impl AgentInfoProvider + 'static,
    ) -> Self {
        Self {
            service: TaskService::new(
                message_handler,
                tasks,
                notification_manager,
                agent_info,
                NoopStreamingHandler,
                crate::port::NoopPushNotifier,
            ),
            interceptors: Vec::new(),
        }
    }

    /// Create an adapter from a single handler implementing every port.
    pub fn with_handler(
        handler: impl AsyncMessageHandler
        + AsyncTaskLifecycle
        + AsyncTaskQuery
        + AsyncNotificationManager
        + 'static,
        agent_info: impl AgentInfoProvider + 'static,
    ) -> Self {
        Self {
            service: TaskService::with_handler(
                handler,
                agent_info,
                NoopStreamingHandler,
                crate::port::NoopPushNotifier,
            ),
            interceptors: Vec::new(),
        }
    }

    /// Inject a real streaming handler (required for the streaming methods).
    pub fn with_streaming_handler(
        self,
        streaming_handler: impl AsyncStreamingHandler + 'static,
    ) -> Self {
        Self {
            service: self.service.with_streaming_handler(streaming_handler),
            interceptors: self.interceptors,
        }
    }

    /// Inject what delivers to webhooks, usually the store's `push_notifier()`.
    ///
    /// The message handler has one of its own for the updates it makes. This one
    /// is for what the adapter does itself, which is cancel a task: without it a
    /// webhook does not hear of that.
    pub fn with_push_notifier(
        self,
        push_notifier: impl crate::port::AsyncPushNotifier + 'static,
    ) -> Self {
        Self {
            service: self.service.with_push_notifier(push_notifier),
            interceptors: self.interceptors,
        }
    }

    /// Append a server-side [`CallInterceptor`] to the chain.
    ///
    /// Interceptors wrap every unary and streaming dispatch: `before` hooks run
    /// in registration order, then the method runs, then `after` hooks run in
    /// reverse. Chainable, so callers can register several.
    pub fn with_interceptor(mut self, interceptor: impl CallInterceptor + 'static) -> Self {
        self.interceptors.push(Arc::new(interceptor));
        self
    }
}

// ---------------------------------------------------------------------------
// Method dispatch (transport-neutral core, shared by JSON-RPC and REST)
// ---------------------------------------------------------------------------

impl JsonRpcAdapter {
    /// Handle a single non-streaming JSON-RPC request, producing a response
    /// envelope. Streaming methods are handled by the SSE path in the router and
    /// must not reach here.
    pub async fn handle_unary(
        &self,
        req: JsonRpcRequest,
        caller: Option<AuthPrincipal>,
    ) -> JsonRpcResponse {
        let id = req.id.clone();
        let result = self
            .dispatch_intercepted(&req.method, req.params, caller)
            .await;
        match result {
            Ok(value) => JsonRpcResponse::ok(id, value),
            Err(e) => JsonRpcResponse::err(id, a2a_to_jsonrpc(&e)),
        }
    }

    /// Run the server interceptor chain around a unary [`dispatch_unary`], so
    /// both the JSON-RPC and REST entry points share one interception point.
    ///
    /// [`dispatch_unary`]: Self::dispatch_unary
    async fn dispatch_intercepted(
        &self,
        method: &str,
        params: Option<Value>,
        caller: Option<AuthPrincipal>,
    ) -> Result<Value, A2AError> {
        if self.interceptors.is_empty() {
            return self.dispatch_unary(method, params, caller).await;
        }
        let ctx = CallContext::new(method, CallSide::Server);
        if let Err(e) = run_before(&self.interceptors, &ctx).await {
            run_after(&self.interceptors, &ctx, Err(&e)).await;
            return Err(e);
        }
        let result = self.dispatch_unary(method, params, caller).await;
        run_after(&self.interceptors, &ctx, result.as_ref().map(|_| ())).await;
        result
    }

    /// Route a unary method name + `params` to the service and return the wire
    /// `result` value. Reused by both JSON-RPC and REST.
    async fn dispatch_unary(
        &self,
        method: &str,
        params: Option<Value>,
        caller: Option<AuthPrincipal>,
    ) -> Result<Value, A2AError> {
        let acting = acting_for(caller.as_ref());
        match method {
            methods::GET_TASK => self.get_task(params, acting).await,
            methods::LIST_TASKS => self.list_tasks(params, acting).await,
            methods::CANCEL_TASK => self.cancel_task(params, acting).await,
            methods::SEND_MESSAGE => self.send_message(params, caller).await,
            methods::CREATE_PUSH_CONFIG => self.create_push_config(params, acting).await,
            methods::GET_PUSH_CONFIG => self.get_push_config(params, acting).await,
            methods::LIST_PUSH_CONFIGS => self.list_push_configs(params, acting).await,
            methods::DELETE_PUSH_CONFIG => self.delete_push_config(params, acting).await,
            methods::GET_EXTENDED_AGENT_CARD => self.extended_card().await,
            methods::SEND_STREAMING_MESSAGE | methods::SUBSCRIBE_TO_TASK => Err(
                A2AError::InvalidParams("streaming method requires SSE transport".to_string()),
            ),
            unknown => Err(A2AError::MethodNotFound(unknown.to_string())),
        }
    }

    async fn get_task(
        &self,
        params: Option<Value>,
        caller: domain::Caller<'_>,
    ) -> Result<Value, A2AError> {
        let req: GetTaskRequest = parse_params(params)?;
        let id: TaskId = req.id.parse()?;
        let task = self
            .service
            .get(&id, history_limit(req.history_length)?, caller)
            .await?;
        to_value(&task)
    }

    async fn list_tasks(
        &self,
        params: Option<Value>,
        caller: domain::Caller<'_>,
    ) -> Result<Value, A2AError> {
        let req: ListTasksRequest = parse_params(params)?;
        let result = self
            .service
            .list(&list_request_to_params(req)?, caller)
            .await?;
        let mut response = to_value(&ListTasksResponse {
            tasks: result.tasks,
            next_page_token: result.next_page_token,
            page_size: result.page_size,
            total_size: result.total_size,
            ..Default::default()
        })?;
        // ProtoJSON leaves out a field that holds its default, and these are
        // REQUIRED. The empty token is how a client knows the page is the last.
        for (field, empty) in [
            ("tasks", Value::Array(Vec::new())),
            ("nextPageToken", "".into()),
            ("totalSize", 0.into()),
        ] {
            if response.get(field).is_none() {
                response[field] = empty;
            }
        }
        Ok(response)
    }

    async fn cancel_task(
        &self,
        params: Option<Value>,
        caller: domain::Caller<'_>,
    ) -> Result<Value, A2AError> {
        let req: CancelTaskRequest = parse_params(params)?;
        let id: TaskId = req.id.parse()?;
        let task = self.service.cancel(&id, caller).await?;
        to_value(&task)
    }

    async fn send_message(
        &self,
        params: Option<Value>,
        caller: Option<AuthPrincipal>,
    ) -> Result<Value, A2AError> {
        let (message, ctx, opts) = decode_send_message(parse_params(params)?, caller)?;
        let task = self.service.send_message(message, &ctx, opts).await?;
        let response = SendMessageResponse {
            payload: Some(send_message_response::Payload::Task(Box::new(task))),
            ..Default::default()
        };
        to_value(&response)
    }

    async fn create_push_config(
        &self,
        params: Option<Value>,
        caller: domain::Caller<'_>,
    ) -> Result<Value, A2AError> {
        let config: TaskPushNotificationConfig = parse_params(params)?;
        let created = self.service.set_push_config(&config, caller).await?;
        to_value(&created)
    }

    async fn get_push_config(
        &self,
        params: Option<Value>,
        caller: domain::Caller<'_>,
    ) -> Result<Value, A2AError> {
        let req: GetTaskPushNotificationConfigRequest = parse_params(params)?;
        let domain_params = crate::domain::GetTaskPushNotificationConfigParams {
            id: req.task_id,
            push_notification_config_id: Some(req.id),
            metadata: None,
        };
        let config = self.service.get_push_config(&domain_params, caller).await?;
        to_value(&config)
    }

    async fn list_push_configs(
        &self,
        params: Option<Value>,
        caller: domain::Caller<'_>,
    ) -> Result<Value, A2AError> {
        let req: ListTaskPushNotificationConfigsRequest = parse_params(params)?;
        let domain_params = crate::domain::ListTaskPushNotificationConfigsParams {
            id: req.task_id,
            metadata: None,
        };
        let configs = self
            .service
            .list_push_configs(&domain_params, caller)
            .await?;
        let response = ListTaskPushNotificationConfigsResponse {
            configs,
            ..Default::default()
        };
        to_value(&response)
    }

    async fn delete_push_config(
        &self,
        params: Option<Value>,
        caller: domain::Caller<'_>,
    ) -> Result<Value, A2AError> {
        let req: DeleteTaskPushNotificationConfigRequest = parse_params(params)?;
        let domain_params = crate::domain::DeleteTaskPushNotificationConfigParams {
            id: req.task_id,
            push_notification_config_id: req.id,
            metadata: None,
        };
        self.service
            .delete_push_config(&domain_params, caller)
            .await?;
        Ok(serde_json::json!({}))
    }

    async fn extended_card(&self) -> Result<Value, A2AError> {
        let card = self.service.extended_agent_card().await?;
        to_value(&card)
    }

    // -- streaming --------------------------------------------------------

    /// Open the SSE stream for a streaming method, running the server
    /// interceptor chain around the open (per-frame interception is out of
    /// scope — `after` observes whether the stream opened, not each event).
    async fn open_stream(
        &self,
        method: &str,
        params: Option<Value>,
        from_event_id: Option<u64>,
        caller: Option<AuthPrincipal>,
    ) -> Result<StreamResponseStream, A2AError> {
        if self.interceptors.is_empty() {
            return self
                .open_stream_inner(method, params, from_event_id, caller)
                .await;
        }
        let ctx = CallContext::new(method, CallSide::Server);
        if let Err(e) = run_before(&self.interceptors, &ctx).await {
            run_after(&self.interceptors, &ctx, Err(&e)).await;
            return Err(e);
        }
        let result = self
            .open_stream_inner(method, params, from_event_id, caller)
            .await;
        run_after(&self.interceptors, &ctx, result.as_ref().map(|_| ())).await;
        result
    }

    /// Open the SSE stream for a streaming method, returning a unified stream of
    /// wire [`StreamResponse`]s (initial task snapshot first, then updates).
    ///
    /// `from_event_id` carries the client's `Last-Event-ID` for resumption; it
    /// applies to `tasks/subscribe` (a fresh `message/stream` always starts from
    /// the beginning).
    async fn open_stream_inner(
        &self,
        method: &str,
        params: Option<Value>,
        from_event_id: Option<u64>,
        caller: Option<AuthPrincipal>,
    ) -> Result<StreamResponseStream, A2AError> {
        match method {
            methods::SEND_STREAMING_MESSAGE => {
                // As in the Connect adapter, `completion` does not apply to a
                // streaming call: the stream is the wait.
                let (message, ctx, opts) = decode_send_message(parse_params(params)?, caller)?;
                let (task, updates) = self
                    .service
                    .send_streaming_message(message, &ctx, opts.push_config, opts.history_limit)
                    .await?;
                Ok(chain_initial_task(task, updates))
            }
            methods::SUBSCRIBE_TO_TASK => {
                let req: SubscribeToTaskRequest = parse_params(params)?;
                let (task, updates) = self
                    .service
                    .subscribe(&req.id, from_event_id, acting_for(caller.as_ref()))
                    .await?;
                Ok(chain_initial_task(task, updates))
            }
            unknown => Err(A2AError::MethodNotFound(unknown.to_string())),
        }
    }
}

// ---------------------------------------------------------------------------
// Routers (axum)
// ---------------------------------------------------------------------------

/// Build the JSON-RPC 2.0 router: a single `POST /` endpoint.
///
/// Compose it at the edge with [`rest_router`] and the agent-card route, e.g.
/// `jsonrpc_router(adapter.clone()).merge(rest_router(adapter))`.
pub fn jsonrpc_router(adapter: Arc<JsonRpcAdapter>) -> Router {
    Router::new()
        .route("/", post(jsonrpc_handler))
        .with_state(adapter)
}

/// Who the service acts for: the authenticated principal, or an anonymous caller
/// on a server that authenticates nobody.
fn acting_for(principal: Option<&AuthPrincipal>) -> domain::Caller<'_> {
    domain::Caller::from(principal.map(|principal| principal.id.as_str()))
}

/// The principal the auth middleware attached to the request, if any.
///
/// An extractor rather than `Option<Extension<AuthPrincipal>>` at each call site
/// so an unauthenticated server — where nothing put a principal in the
/// extensions — is an ordinary `None` rather than a rejection.
struct Caller(Option<AuthPrincipal>);

impl<S: Send + Sync> axum::extract::FromRequestParts<S> for Caller {
    type Rejection = Infallible;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        _state: &S,
    ) -> Result<Self, Self::Rejection> {
        Ok(Self(parts.extensions.get::<AuthPrincipal>().cloned()))
    }
}

async fn jsonrpc_handler(
    State(adapter): State<Arc<JsonRpcAdapter>>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
    Caller(caller): Caller,
    body: Bytes,
) -> Response {
    let read =
        read_envelope(&body).and_then(|req| match check_version(&headers, query.as_deref()) {
            Ok(()) => Ok(req),
            Err(e) => Err((req.id, e)),
        });
    let req = match read {
        Ok(req) => req,
        Err((id, e)) => {
            return Json(JsonRpcResponse::err(id, a2a_to_jsonrpc(&e))).into_response();
        }
    };

    if methods::is_streaming(&req.method) {
        let id = req.id.clone();
        let from_event_id = parse_last_event_id(&headers);
        match adapter
            .open_stream(&req.method, req.params, from_event_id, caller)
            .await
        {
            Ok(stream) => jsonrpc_sse(id, stream).into_response(),
            Err(e) => Json(JsonRpcResponse::err(id, a2a_to_jsonrpc(&e))).into_response(),
        }
    } else {
        Json(adapter.handle_unary(req, caller).await).into_response()
    }
}

/// Frame a [`StreamResponseStream`] as JSON-RPC SSE — each event is a
/// `JsonRpcResponse` whose `result` is the (tag-free union) `StreamResponse`.
fn jsonrpc_sse(
    id: JsonRpcId,
    stream: StreamResponseStream,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let events = stream.map(move |item| {
        let (seq_id, resp) = match item {
            Ok((seq_id, sr)) => (
                seq_id,
                JsonRpcResponse::ok(id.clone(), serde_json::to_value(&sr).unwrap_or(Value::Null)),
            ),
            Err(e) => (None, JsonRpcResponse::err(id.clone(), a2a_to_jsonrpc(&e))),
        };
        let event = Event::default().data(serde_json::to_string(&resp).unwrap_or_default());
        Ok(match seq_id {
            Some(n) => event.id(n.to_string()),
            None => event,
        })
    });
    Sse::new(events).keep_alive(KeepAlive::default())
}

/// Build the HTTP+JSON (REST) router with the official-SDK paths (no `/v1`
/// prefix). Bodies and responses are bare ProtoJSON (no JSON-RPC envelope).
///
/// `:subscribe` is served as a `POST`, as the specification's text has it
/// (§11.3.2), and as a `GET`, as its `a2a.proto` does. SDKs follow one or the
/// other.
///
/// The canonical custom-method paths use a `:`-suffix on a collection segment
/// (`/message:send`) — those work as pure-literal segments. The *task*
/// custom-method paths (`/tasks/{id}:cancel`, `/tasks/{id}:subscribe`) put the
/// `:`-suffix on the **same segment as a path parameter**, which axum's matchit
/// router cannot express: `{id}` already claims the whole segment, so the
/// literal form conflicts with `/tasks/{id}`. The verb therefore arrives inside
/// the captured id and is split off by the `/tasks/{id}` handlers (see
/// `strip_verb`). Slash-form aliases (`/tasks/{id}/cancel`) are served too.
///
/// Registering only the aliases was not enough, and failed in the two ways this
/// shape fails. The official `a2acli` sends the canonical path: `POST
/// /tasks/{id}:cancel` matched the `GET`-only `/tasks/{id}` route and came back
/// `405`, and `GET /tasks/{id}:subscribe` matched it outright and returned the
/// *task* — a JSON body to a client waiting on an event stream.
pub fn rest_router(adapter: Arc<JsonRpcAdapter>) -> Router {
    Router::new()
        .route("/message:send", post(rest_send_message))
        .route("/message/send", post(rest_send_message))
        .route("/message:stream", post(rest_stream_message))
        .route("/message/stream", post(rest_stream_message))
        .route("/tasks", get(rest_list_tasks))
        .route("/tasks/{id}", get(rest_task_get).post(rest_task_post))
        .route("/tasks/{id}/cancel", post(rest_cancel_task))
        .route(
            "/tasks/{id}/subscribe",
            get(rest_subscribe).post(rest_subscribe),
        )
        .route(
            "/tasks/{id}/pushNotificationConfigs",
            post(rest_create_push_config).get(rest_list_push_configs),
        )
        .route(
            "/tasks/{id}/pushNotificationConfigs/{cfg}",
            get(rest_get_push_config).delete(rest_delete_push_config),
        )
        .route("/extendedAgentCard", get(rest_extended_card))
        .route("/card", get(rest_extended_card))
        .route_layer(middleware::from_fn(rest_version))
        .with_state(adapter)
}

/// Turn away a request in a version of the protocol this server does not speak.
async fn rest_version(request: Request, next: Next) -> Response {
    match check_version(request.headers(), request.uri().query()) {
        Ok(()) => next.run(request).await,
        Err(e) => a2a_to_http(&e),
    }
}

/// Convert a unary `Result<Value, A2AError>` into a REST HTTP response: 200 with
/// the bare ProtoJSON body, or the refusal of [`rest_error`].
fn rest_result(result: Result<Value, A2AError>) -> Response {
    match result {
        Ok(value) => rest_response(StatusCode::OK, value),
        Err(e) => a2a_to_http(&e),
    }
}

/// Map a domain [`A2AError`] onto an HTTP status + JSON error body for REST.
fn a2a_to_http(err: &A2AError) -> Response {
    let (status, body) = rest_error(err);
    rest_response(status, body)
}

fn rest_response(status: StatusCode, body: Value) -> Response {
    (status, [(CONTENT_TYPE, REST_MEDIA_TYPE)], Json(body)).into_response()
}

/// The HTTP status and the body the specification gives an error on this
/// binding (§5.4, §11.6). The body is a `google.rpc.Status` as Google's own
/// APIs write one, so its `code` is the HTTP status, and which A2A error it is
/// stands in the `ErrorInfo` among its `details`.
fn rest_error(err: &A2AError) -> (StatusCode, Value) {
    let JsonRpcError {
        code,
        message,
        data,
    } = a2a_to_jsonrpc(err);
    let category = match connect_code(code) {
        // A method that does not exist has a code of its own over Connect. Over
        // HTTP it is a path that does not.
        ErrorCode::Unimplemented => ErrorCode::NotFound,
        category => category,
    };
    let status = category.http_status();
    let body = serde_json::json!({ "error": {
        "code": status.as_u16(),
        "status": category.as_str().to_ascii_uppercase(),
        "message": message,
        "details": data,
    }});
    (status, body)
}

async fn rest_send_message(
    State(a): State<Arc<JsonRpcAdapter>>,
    Caller(caller): Caller,
    body: Bytes,
) -> Response {
    let params = match parse_body(&body) {
        Ok(params) => params,
        Err(e) => return a2a_to_http(&e),
    };
    rest_result(
        a.dispatch_intercepted(methods::SEND_MESSAGE, Some(params), caller)
            .await,
    )
}

async fn rest_list_tasks(
    State(a): State<Arc<JsonRpcAdapter>>,
    Caller(caller): Caller,
    Query(q): Query<QueryParams>,
) -> Response {
    let req = match query_to_list_request(&q) {
        Ok(req) => req,
        Err(e) => return a2a_to_http(&e),
    };
    rest_result(
        a.dispatch_intercepted(methods::LIST_TASKS, Some(req), caller)
            .await,
    )
}

/// Strip a canonical `:verb` suffix off a captured task id.
///
/// Returns the id without the verb, or `None` if this request is not that verb.
/// Only an exact `:{verb}` ending counts, so a task id that merely contains a
/// colon (`urn:uuid:…`) is left alone. An id that genuinely ends in `:cancel`
/// is ambiguous in the spec's own path template too; the verb wins.
fn strip_verb<'a>(id: &'a str, verb: &str) -> Option<&'a str> {
    id.strip_suffix(verb)?.strip_suffix(':')
}

/// `GET /tasks/{id}`, and the canonical `GET /tasks/{id}:subscribe` that lands
/// on the same route.
async fn rest_task_get(
    state: State<Arc<JsonRpcAdapter>>,
    headers: HeaderMap,
    caller: Caller,
    Path(id): Path<String>,
    query: Query<QueryParams>,
) -> Response {
    match strip_verb(&id, "subscribe") {
        Some(task_id) => rest_subscribe(state, headers, caller, Path(task_id.to_string())).await,
        None => rest_get_task(state, caller, Path(id), query).await,
    }
}

/// The canonical `POST /tasks/{id}:cancel` and `POST /tasks/{id}:subscribe`,
/// which land on `/tasks/{id}` because the verb is part of the captured segment.
async fn rest_task_post(
    state: State<Arc<JsonRpcAdapter>>,
    headers: HeaderMap,
    caller: Caller,
    Path(id): Path<String>,
) -> Response {
    if let Some(task_id) = strip_verb(&id, "cancel") {
        return rest_cancel_task(state, caller, Path(task_id.to_string())).await;
    }
    if let Some(task_id) = strip_verb(&id, "subscribe") {
        return rest_subscribe(state, headers, caller, Path(task_id.to_string())).await;
    }
    a2a_to_http(&A2AError::MethodNotFound(format!(
        "POST /tasks/{id} is not a method; /tasks/{{id}}:cancel and /tasks/{{id}}:subscribe are"
    )))
}

async fn rest_get_task(
    State(a): State<Arc<JsonRpcAdapter>>,
    Caller(caller): Caller,
    Path(id): Path<String>,
    Query(q): Query<QueryParams>,
) -> Response {
    let mut req = serde_json::json!({ "id": id });
    match query_param::<i32>(&q, "historyLength") {
        Ok(None) => {}
        Ok(Some(length)) => req["historyLength"] = length.into(),
        Err(e) => return a2a_to_http(&e),
    }
    rest_result(
        a.dispatch_intercepted(methods::GET_TASK, Some(req), caller)
            .await,
    )
}

async fn rest_cancel_task(
    State(a): State<Arc<JsonRpcAdapter>>,
    Caller(caller): Caller,
    Path(id): Path<String>,
) -> Response {
    rest_result(
        a.dispatch_intercepted(
            methods::CANCEL_TASK,
            Some(serde_json::json!({ "id": id })),
            caller,
        )
        .await,
    )
}

async fn rest_create_push_config(
    State(a): State<Arc<JsonRpcAdapter>>,
    Caller(caller): Caller,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    let mut config = match parse_body(&body) {
        Ok(config) => config,
        Err(e) => return a2a_to_http(&e),
    };
    // The path task id is authoritative for the config's parent.
    config["taskId"] = id.into();
    rest_result(
        a.dispatch_intercepted(methods::CREATE_PUSH_CONFIG, Some(config), caller)
            .await,
    )
}

async fn rest_list_push_configs(
    State(a): State<Arc<JsonRpcAdapter>>,
    Caller(caller): Caller,
    Path(id): Path<String>,
) -> Response {
    rest_result(
        a.dispatch_intercepted(
            methods::LIST_PUSH_CONFIGS,
            Some(serde_json::json!({ "taskId": id })),
            caller,
        )
        .await,
    )
}

async fn rest_get_push_config(
    State(a): State<Arc<JsonRpcAdapter>>,
    Caller(caller): Caller,
    Path((id, cfg)): Path<(String, String)>,
) -> Response {
    rest_result(
        a.dispatch_intercepted(
            methods::GET_PUSH_CONFIG,
            Some(serde_json::json!({ "taskId": id, "id": cfg })),
            caller,
        )
        .await,
    )
}

async fn rest_delete_push_config(
    State(a): State<Arc<JsonRpcAdapter>>,
    Caller(caller): Caller,
    Path((id, cfg)): Path<(String, String)>,
) -> Response {
    rest_result(
        a.dispatch_intercepted(
            methods::DELETE_PUSH_CONFIG,
            Some(serde_json::json!({ "taskId": id, "id": cfg })),
            caller,
        )
        .await,
    )
}

async fn rest_extended_card(
    State(a): State<Arc<JsonRpcAdapter>>,
    Caller(caller): Caller,
) -> Response {
    rest_result(
        a.dispatch_intercepted(methods::GET_EXTENDED_AGENT_CARD, None, caller)
            .await,
    )
}

async fn rest_stream_message(
    State(a): State<Arc<JsonRpcAdapter>>,
    headers: HeaderMap,
    Caller(caller): Caller,
    body: Bytes,
) -> Response {
    let params = match parse_body(&body) {
        Ok(params) => params,
        Err(e) => return a2a_to_http(&e),
    };
    let from_event_id = parse_last_event_id(&headers);
    match a
        .open_stream(
            methods::SEND_STREAMING_MESSAGE,
            Some(params),
            from_event_id,
            caller,
        )
        .await
    {
        Ok(stream) => rest_sse(stream).into_response(),
        Err(e) => a2a_to_http(&e),
    }
}

async fn rest_subscribe(
    State(a): State<Arc<JsonRpcAdapter>>,
    headers: HeaderMap,
    Caller(caller): Caller,
    Path(id): Path<String>,
) -> Response {
    let from_event_id = parse_last_event_id(&headers);
    match a
        .open_stream(
            methods::SUBSCRIBE_TO_TASK,
            Some(serde_json::json!({ "id": id })),
            from_event_id,
            caller,
        )
        .await
    {
        Ok(stream) => rest_sse(stream).into_response(),
        Err(e) => a2a_to_http(&e),
    }
}

/// Frame a [`StreamResponseStream`] as bare-ProtoJSON SSE (REST has no envelope).
fn rest_sse(stream: StreamResponseStream) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let events = stream.map(|item| {
        let (seq_id, data) = match item {
            Ok((seq_id, sr)) => (seq_id, serde_json::to_string(&sr).unwrap_or_default()),
            Err(e) => (None, rest_error(&e).1.to_string()),
        };
        let event = Event::default().data(data);
        Ok(match seq_id {
            Some(n) => event.id(n.to_string()),
            None => event,
        })
    });
    Sse::new(events).keep_alive(KeepAlive::default())
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Read a JSON-RPC request. One that is refused is refused under its own id,
/// where it has one that can be read.
///
/// JSON-RPC tells a body that is not JSON (`-32700`) from one that is and is not
/// a request (`-32600`). A client that is told the first looks for a broken
/// encoder, or a proxy that cut its request short.
fn read_envelope(body: &[u8]) -> Result<JsonRpcRequest, (JsonRpcId, A2AError)> {
    let envelope: Value = serde_json::from_slice(body).map_err(|e| (JsonRpcId::Null, e.into()))?;
    let id = envelope
        .get("id")
        .and_then(|id| serde_json::from_value(id.clone()).ok())
        .unwrap_or_default();
    let refused = if envelope.is_array() {
        "batches are not supported".to_string()
    } else {
        match serde_json::from_value::<JsonRpcRequest>(envelope) {
            Ok(request) if request.jsonrpc == "2.0" => return Ok(request),
            Ok(_) => "jsonrpc must be \"2.0\"".to_string(),
            Err(e) => e.to_string(),
        }
    };
    Err((id, A2AError::InvalidRequest(refused)))
}

/// Deserialize JSON-RPC `params` into a concrete proto request type, mapping
/// serde failures to `InvalidParams`. Leaving them out is leaving out each.
fn parse_params<T: serde::de::DeserializeOwned>(params: Option<Value>) -> Result<T, A2AError> {
    serde_json::from_value(params.unwrap_or_else(|| serde_json::json!({})))
        .map_err(|e| A2AError::InvalidParams(format!("invalid params: {e}")))
}

/// Read a REST request body, which is a JSON object. No body is an empty one.
fn parse_body(body: &Bytes) -> Result<Value, A2AError> {
    if body.is_empty() {
        return Ok(serde_json::json!({}));
    }
    match serde_json::from_slice(body)? {
        object @ Value::Object(_) => Ok(object),
        _ => Err(A2AError::InvalidParams(
            "the request body has to be a JSON object".to_string(),
        )),
    }
}

/// Serialize a domain/wire value into a JSON `result`, mapping failures to an
/// internal error.
fn to_value<T: Serialize>(value: &T) -> Result<Value, A2AError> {
    serde_json::to_value(value)
        .map_err(|e| A2AError::Internal(format!("failed to serialize result: {e}")))
}

/// Build the SSE stream: initial task snapshot followed by the mapped update
/// events. Mirrors `connectrpc.rs`'s `stream::once(task).chain(...)`.
fn chain_initial_task(
    task: crate::domain::Task,
    updates: crate::application::UpdateStream,
) -> StreamResponseStream {
    let head = StreamResponse {
        payload: Some(stream_response::Payload::Task(Box::new(task))),
        ..Default::default()
    };
    let mapped = updates.map(|item| item.map(|seq| (Some(seq.id), map_update_event(seq.event))));
    Box::pin(futures::stream::once(async move { Ok((None, head)) }).chain(mapped))
}

/// Assemble a `ListTasksRequest`-shaped JSON object from REST query parameters,
/// coercing numeric/boolean fields to their proto JSON types.
fn query_to_list_request(q: &QueryParams) -> Result<Value, A2AError> {
    let mut req = serde_json::Map::new();
    for name in ["contextId", "status", "pageToken", "statusTimestampAfter"] {
        if let Some(text) = query_param::<String>(q, name)? {
            req.insert(name.to_string(), text.into());
        }
    }
    for name in ["pageSize", "historyLength"] {
        if let Some(number) = query_param::<i32>(q, name)? {
            req.insert(name.to_string(), number.into());
        }
    }
    if let Some(include) = query_param::<bool>(q, "includeArtifacts")? {
        req.insert("includeArtifacts".to_string(), include.into());
    }
    Ok(Value::Object(req))
}

type QueryParams = std::collections::HashMap<String, String>;

/// Read one query parameter, an empty one being the same as none.
///
/// One that does not parse is refused. Ignoring it would answer a question the
/// client did not ask.
fn query_param<T>(q: &QueryParams, name: &str) -> Result<Option<T>, A2AError>
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    let Some(value) = q.get(name).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    match value.parse() {
        Ok(parsed) => Ok(Some(parsed)),
        Err(e) => Err(A2AError::ValidationError {
            field: name.to_string(),
            message: format!("cannot be read from {value:?}: {e}"),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// This binding has no event type for an error, so a client tells one by
    /// its body, which is the one it would have had without a stream.
    #[tokio::test]
    async fn an_error_inside_a_stream_has_the_body_of_a_refusal() {
        let gone = || A2AError::TaskNotFound("t1".to_string());
        let stream = futures::stream::iter([Err(gone())]);

        let response = rest_sse(Box::pin(stream)).into_response();

        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let event = std::str::from_utf8(&body).unwrap().trim();
        let data: Value = serde_json::from_str(event.strip_prefix("data: ").unwrap()).unwrap();
        assert_eq!(data["error"]["status"], "NOT_FOUND");
        assert_eq!(data, rest_error(&gone()).1);
    }
}
