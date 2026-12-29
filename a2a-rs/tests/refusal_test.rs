//! How the JSON-RPC and HTTP+JSON bindings say no.
//!
//! A client that is not ours has nothing but the specification to read a refusal
//! by: the number and the reason on one binding, the HTTP status and the reason
//! on the other. These tests hold both to its table (§5.4, §9.5 and §11.6 of
//! 1.0.1) rather than to our own client, which reads whatever we write.

#![cfg(feature = "jsonrpc-server")]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header::CONTENT_TYPE};
use serde_json::{Value, json};
use tower::ServiceExt;

use a2a_rs::adapter::business::ResponderMessageHandler;
use a2a_rs::adapter::streaming::InMemoryStreamingHandler;
use a2a_rs::adapter::{
    InMemoryTaskStorage, JsonRpcAdapter, SimpleAgentInfo, jsonrpc_router, rest_router,
};
use a2a_rs::domain::{A2AError, Message, Task, TaskState};
use a2a_rs::port::{AsyncMessageHandler, AsyncTaskLifecycle, RequestContext};

/// Makes the error an agent refuses with. `A2AError` cannot be cloned.
type Refusal = fn() -> A2AError;

/// An agent that answers with whatever `refusal` gives, or leaves its task
/// working if there is none.
#[derive(Clone)]
struct Agent {
    storage: InMemoryTaskStorage,
    refusal: Option<Refusal>,
    asked: Arc<AtomicUsize>,
}

#[async_trait]
impl AsyncMessageHandler for Agent {
    async fn process_message(
        &self,
        task_id: &str,
        message: &Message,
        ctx: &RequestContext,
    ) -> Result<Task, A2AError> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        if let Some(refusal) = self.refusal {
            return Err(refusal());
        }
        let id = task_id.parse()?;
        self.storage
            .create(&id, &ctx.context_id().unwrap().parse()?)
            .await?;
        self.storage
            .update_status(&id, TaskState::Working, Some(message.clone()))
            .await
    }
}

impl Agent {
    fn new(refusal: Option<Refusal>) -> Self {
        Self {
            storage: InMemoryTaskStorage::new(),
            refusal,
            asked: Arc::default(),
        }
    }

    /// Both bindings side by side, JSON-RPC at `/`.
    fn router(&self) -> Router {
        let info = SimpleAgentInfo::new("refusals".to_string(), "http://localhost".to_string());
        let adapter = Arc::new(
            JsonRpcAdapter::new(
                self.clone(),
                self.storage.clone(),
                self.storage.clone(),
                info,
            )
            .with_streaming_handler(InMemoryStreamingHandler::new()),
        );
        jsonrpc_router(adapter.clone()).merge(rest_router(adapter))
    }

    /// Leave a task working under this id.
    async fn has_task(&self, id: &str) {
        let id = id.parse().unwrap();
        self.storage
            .create(&id, &"ctx".parse().unwrap())
            .await
            .unwrap();
        self.storage
            .update_status(&id, TaskState::Working, None)
            .await
            .unwrap();
    }

    async fn call(&self, request: Request<Body>) -> (StatusCode, String, Value) {
        let response = self.router().oneshot(request).await.unwrap();
        let status = response.status();
        let media_type = response
            .headers()
            .get(CONTENT_TYPE)
            .map(|value| value.to_str().unwrap().to_string());
        let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
        let body = serde_json::from_slice(&body)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&body).into_owned()));
        (status, media_type.unwrap_or_default(), body)
    }

    async fn rest(&self, method: Method, path: &str, body: &str) -> (StatusCode, String, Value) {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header(CONTENT_TYPE, "application/a2a+json")
            .body(Body::from(body.to_string()))
            .unwrap();
        self.call(request).await
    }

    async fn jsonrpc(&self, body: &str) -> Value {
        let request = Request::builder()
            .method(Method::POST)
            .uri("/")
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let (status, _, body) = self.call(request).await;
        // JSON-RPC errors ride in the body, not the HTTP status.
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    }
}

fn message() -> Value {
    json!({ "message": {
        "role": "ROLE_USER", "messageId": "m1", "parts": [{ "text": "hello" }],
    }})
}

fn envelope(method: &str, params: Value) -> String {
    json!({ "jsonrpc": "2.0", "id": 7, "method": method, "params": params }).to_string()
}

/// The reason in an array of error details, and who gives it.
fn reason(details: &Value) -> (&str, &str) {
    let info = details
        .as_array()
        .into_iter()
        .flatten()
        .find(|detail| detail["@type"] == "type.googleapis.com/google.rpc.ErrorInfo")
        .unwrap_or_else(|| panic!("no ErrorInfo in {details}"));
    let text = |key: &str| info[key].as_str().unwrap_or_default();
    (text("reason"), text("domain"))
}

type Row = (Refusal, i32, u16, &'static str, &'static str);

/// §5.4, row by row. The reasons are the error's name in upper snake case
/// without `Error` (§11.6).
const TABLE: [Row; 9] = [
    (
        || A2AError::TaskNotFound("t".into()),
        -32001,
        404,
        "NOT_FOUND",
        "TASK_NOT_FOUND",
    ),
    (
        || A2AError::TaskNotCancelable("t".into()),
        -32002,
        400,
        "FAILED_PRECONDITION",
        "TASK_NOT_CANCELABLE",
    ),
    (
        || A2AError::PushNotificationNotSupported,
        -32003,
        400,
        "FAILED_PRECONDITION",
        "PUSH_NOTIFICATION_NOT_SUPPORTED",
    ),
    (
        || A2AError::UnsupportedOperation("x".into()),
        -32004,
        400,
        "FAILED_PRECONDITION",
        "UNSUPPORTED_OPERATION",
    ),
    (
        || A2AError::ContentTypeNotSupported("x".into()),
        -32005,
        400,
        "INVALID_ARGUMENT",
        "CONTENT_TYPE_NOT_SUPPORTED",
    ),
    (
        || A2AError::InvalidAgentResponse("x".into()),
        -32006,
        500,
        "INTERNAL",
        "INVALID_AGENT_RESPONSE",
    ),
    (
        || A2AError::AuthenticatedExtendedCardNotConfigured,
        -32007,
        400,
        "FAILED_PRECONDITION",
        "EXTENDED_AGENT_CARD_NOT_CONFIGURED",
    ),
    (
        || A2AError::ExtensionSupportRequired("x".into()),
        -32008,
        400,
        "FAILED_PRECONDITION",
        "EXTENSION_SUPPORT_REQUIRED",
    ),
    (
        || A2AError::VersionNotSupported("x".into()),
        -32009,
        400,
        "FAILED_PRECONDITION",
        "VERSION_NOT_SUPPORTED",
    ),
];

#[tokio::test]
async fn every_error_of_the_specification_is_told_as_it_says() {
    for (refusal, code, http, status, expected_reason) in TABLE {
        let agent = Agent::new(Some(refusal));
        let expected = (expected_reason, "a2a-protocol.org");

        let answer = agent.jsonrpc(&envelope("SendMessage", message())).await;
        let error = &answer["error"];
        assert_eq!(error["code"], code, "{answer}");
        assert_eq!(reason(&error["data"]), expected, "{answer}");

        let (http_status, media_type, answer) = agent
            .rest(Method::POST, "/message:send", &message().to_string())
            .await;
        let error = &answer["error"];
        assert_eq!(http_status.as_u16(), http, "{answer}");
        assert_eq!(media_type, "application/a2a+json");
        assert_eq!(error["code"], http, "{answer}");
        assert_eq!(error["status"], status, "{answer}");
        assert!(error["message"].is_string(), "{answer}");
        assert_eq!(reason(&error["details"]), expected, "{answer}");
    }
}

/// What the specification has no name for is ours to name, and says so.
#[tokio::test]
async fn an_error_of_our_own_is_told_as_ours() {
    let rows: [(Refusal, u16, &str, &str); 3] = [
        (
            || A2AError::ContextAccessDenied {
                context_id: "c".into(),
            },
            403,
            "PERMISSION_DENIED",
            "CONTEXT_ACCESS_DENIED",
        ),
        (
            || A2AError::VersionConflict {
                id: "t".into(),
                expected: 1,
                actual: 2,
            },
            409,
            "ABORTED",
            "VERSION_CONFLICT",
        ),
        (
            || A2AError::DatabaseError("x".into()),
            500,
            "INTERNAL",
            "DATABASE_ERROR",
        ),
    ];
    for (refusal, http, status, expected_reason) in rows {
        let (http_status, _, answer) = Agent::new(Some(refusal))
            .rest(Method::POST, "/message:send", &message().to_string())
            .await;
        assert_eq!(http_status.as_u16(), http, "{answer}");
        assert_eq!(answer["error"]["status"], status, "{answer}");
        assert_eq!(
            reason(&answer["error"]["details"]),
            (expected_reason, "a2a-rs"),
            "{answer}"
        );
    }
}

/// A field that is wrong is named, on both bindings, and the reason is one a
/// client knows.
#[tokio::test]
async fn a_field_that_is_wrong_is_named() {
    let agent = Agent::new(None);
    let params = json!({ "id": "t1", "historyLength": -1 });
    let answer = agent.jsonrpc(&envelope("GetTask", params)).await;
    let path = "/tasks/t1?historyLength=-1";
    let (status, _, rest) = agent.rest(Method::GET, path, "").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    for details in [&answer["error"]["data"], &rest["error"]["details"]] {
        assert_eq!(reason(details), ("INVALID_PARAMS", "a2a-protocol.org"));
        assert_eq!(
            details[0]["@type"],
            "type.googleapis.com/google.rpc.BadRequest"
        );
        assert_eq!(details[0]["fieldViolations"][0]["field"], "history_length");
    }
}

/// A message without parts, or with one that says nothing, used to reach the
/// agent. The first line of many of them is `message.parts[0]`.
#[tokio::test]
async fn a_message_that_says_nothing_does_not_reach_the_agent() {
    for (parts, field) in [
        (json!([]), "message.parts"),
        (
            json!([{ "text": "hello" }, { "mediaType": "text/plain" }]),
            "message.parts[1]",
        ),
    ] {
        let agent = Agent::new(None);
        let mut params = message();
        params["message"]["parts"] = parts;

        let sent = agent
            .jsonrpc(&envelope("SendMessage", params.clone()))
            .await;
        assert_eq!(sent["error"]["code"], -32602, "{sent}");
        let streamed = agent
            .jsonrpc(&envelope("SendStreamingMessage", params.clone()))
            .await;
        assert_eq!(streamed["error"]["code"], -32602, "{streamed}");
        let (status, _, rest) = agent
            .rest(Method::POST, "/message:send", &params.to_string())
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{rest}");

        for details in [
            &sent["error"]["data"],
            &streamed["error"]["data"],
            &rest["error"]["details"],
        ] {
            assert_eq!(details[0]["fieldViolations"][0]["field"], field);
        }
        assert_eq!(agent.asked.load(Ordering::SeqCst), 0);
    }
}

/// JSON-RPC 2.0 tells a body that is not JSON from one that is and is not a
/// request, and answers the second under its own id. Every one of these was a
/// parse error with no id.
#[tokio::test]
async fn an_envelope_that_is_not_a_request_is_told_apart_from_bad_json() {
    let agent = Agent::new(None);
    for (body, code, id) in [
        ("{", -32700, Value::Null),
        (r#"{"foo":1,"id":9}"#, -32600, json!(9)),
        (r#"{"jsonrpc":"2.0","id":"a"}"#, -32600, json!("a")),
        (
            r#"{"jsonrpc":"1.0","id":3,"method":"GetTask"}"#,
            -32600,
            json!(3),
        ),
        (
            r#"[{"jsonrpc":"2.0","id":1,"method":"GetTask"}]"#,
            -32600,
            Value::Null,
        ),
        ("7", -32600, Value::Null),
        (
            r#"{"jsonrpc":"2.0","id":4,"method":"tasks/get"}"#,
            -32601,
            json!(4),
        ),
    ] {
        let answer = agent.jsonrpc(body).await;
        assert_eq!(answer["error"]["code"], code, "{body} gave {answer}");
        assert_eq!(answer["id"], id, "{body} gave {answer}");
    }
}

/// `params` may be left out, which is the same as leaving out all of them.
#[tokio::test]
async fn a_method_that_needs_no_params_can_be_called_without() {
    let answer = Agent::new(None)
        .jsonrpc(r#"{"jsonrpc":"2.0","id":1,"method":"ListTasks"}"#)
        .await;
    assert_eq!(answer["result"]["tasks"], json!([]), "{answer}");
}

/// A body that cannot be read is refused, and says why. One that was not JSON
/// was taken for no body at all, and one that was JSON but no object took the
/// connection down with it.
#[tokio::test]
async fn a_rest_body_that_cannot_be_read_is_refused() {
    let agent = Agent::new(None);
    agent.has_task("t1").await;
    for path in [
        "/message:send",
        "/message:stream",
        "/tasks/t1/pushNotificationConfigs",
    ] {
        for body in ["{\"message\":", "[]", "7", "\"text\""] {
            let (status, _, answer) = agent.rest(Method::POST, path, body).await;
            assert_eq!(
                status,
                StatusCode::BAD_REQUEST,
                "{path} {body} gave {answer}"
            );
            assert_eq!(answer["error"]["status"], "INVALID_ARGUMENT", "{answer}");
        }
        let (_, _, answer) = agent.rest(Method::POST, path, "{\"message\":").await;
        let message = answer["error"]["message"].as_str().unwrap();
        assert!(message.contains("JSON"), "{path} gave {message}");
    }
}

/// What the binding answers is a media type of its own.
#[tokio::test]
async fn rest_answers_in_the_a2a_media_type() {
    let agent = Agent::new(None);
    agent.has_task("t1").await;
    for path in ["/tasks/t1", "/tasks"] {
        let (status, media_type, _) = agent.rest(Method::GET, path, "").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(media_type, "application/a2a+json", "{path}");
    }
}

/// §11.3.2 has `POST /tasks/{id}:subscribe`, and `a2a.proto` a `GET`. SDKs do
/// one or the other.
#[tokio::test]
async fn subscribing_is_a_post_as_well_as_a_get() {
    let agent = Agent::new(None);
    agent.has_task("t1").await;
    for method in [Method::POST, Method::GET] {
        for path in ["/tasks/t1:subscribe", "/tasks/t1/subscribe"] {
            let request = Request::builder()
                .method(method.clone())
                .uri(path)
                .body(Body::empty())
                .unwrap();
            let response = agent.router().oneshot(request).await.unwrap();
            let media_type = response.headers().get(CONTENT_TYPE).cloned();
            assert_eq!(response.status(), StatusCode::OK, "{method} {path}");
            assert_eq!(
                media_type.unwrap(),
                "text/event-stream",
                "{method} {path} has to answer with a stream"
            );
        }
    }
    let (status, _, answer) = agent
        .rest(Method::POST, "/tasks/nobody:subscribe", "")
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(reason(&answer["error"]["details"]).0, "TASK_NOT_FOUND");
}

/// The versions a client may name, and whether ours is the one. A patch release
/// does not count, and naming none is taken for ours.
const VERSIONS: [(&str, bool); 7] = [
    ("1.0", true),
    ("1.0.1", true),
    ("", true),
    ("0.3", false),
    ("1.1", false),
    ("2.0", false),
    ("latest", false),
];

/// §3.6: a request says which version of the protocol it is written in, in a
/// header or in the query, and one this server does not speak is refused.
#[tokio::test]
async fn a_version_this_server_does_not_speak_is_refused() {
    let agent = Agent::new(None);
    agent.has_task("t1").await;
    let get_task = envelope("GetTask", json!({ "id": "t1" }));

    for (version, spoken) in VERSIONS {
        let query = format!("?A2A-Version={version}");
        for (query, header) in [("", Some(version)), (query.as_str(), None)] {
            let request = |method: Method, path: &str, body: String| {
                let mut request = Request::builder()
                    .method(method)
                    .uri(format!("{path}{query}"));
                if let Some(version) = header {
                    request = request.header("A2A-Version", version);
                }
                request.body(Body::from(body)).unwrap()
            };
            let (_, _, rpc) = agent
                .call(request(Method::POST, "/", get_task.clone()))
                .await;
            let (status, _, rest) = agent
                .call(request(Method::GET, "/tasks/t1", String::new()))
                .await;

            assert_eq!(rpc["id"], 7, "{version:?} gave {rpc}");
            if spoken {
                assert_eq!(rpc["result"]["id"], "t1", "{version:?} gave {rpc}");
                assert_eq!(status, StatusCode::OK, "{version:?} gave {rest}");
            } else {
                assert_eq!(rpc["error"]["code"], -32009, "{version:?} gave {rpc}");
                assert_eq!(status, StatusCode::BAD_REQUEST, "{version:?} gave {rest}");
                assert_eq!(
                    reason(&rest["error"]["details"]).0,
                    "VERSION_NOT_SUPPORTED",
                    "{version:?} gave {rest}"
                );
            }
        }
    }
}

/// The same over ConnectRPC, for a call with one answer and for a stream, whose
/// refusal comes in the last frame of an answer that is a 200.
#[cfg(feature = "http-server")]
#[tokio::test]
async fn connectrpc_refuses_the_same_versions() {
    use a2a_rs::adapter::{ConnectRpcAdapter, HttpServer};

    let agent = Agent::new(None);
    agent.has_task("t1").await;
    let info = SimpleAgentInfo::new("refusals".to_string(), "http://localhost".to_string());
    let adapter = ConnectRpcAdapter::new(
        agent.clone(),
        agent.storage.clone(),
        agent.storage.clone(),
        info.clone(),
    );
    let router = HttpServer::new(adapter, info, "unused".to_string()).router();
    let call = async |method: &str, media_type: &str, version: &str, body: Vec<u8>| {
        let request = Request::post(format!("/lf.a2a.v1.A2AService/{method}"))
            .header(CONTENT_TYPE, media_type)
            .header("A2A-Version", version)
            .body(Body::from(body))
            .unwrap();
        let response = router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
        (status, String::from_utf8_lossy(&body).into_owned())
    };

    let body = br#"{"id":"t1"}"#.to_vec();
    // A frame of a Connect stream is a byte of flags and the length before it.
    let mut frame = vec![0, 0, 0, 0, body.len() as u8];
    frame.extend(&body);
    for (version, spoken) in VERSIONS {
        let (status, answer) = call("GetTask", "application/json", version, body.clone()).await;
        assert_eq!(status.is_success(), spoken, "{version:?} gave {answer}");
        assert_eq!(
            answer.contains("-32009"),
            !spoken,
            "{version:?} gave {answer}"
        );

        let (_, answer) = call(
            "SubscribeToTask",
            "application/connect+json",
            version,
            frame.clone(),
        )
        .await;
        assert_eq!(
            answer.contains("-32009"),
            !spoken,
            "{version:?} gave {answer}"
        );
    }
}

/// A finished task takes no more messages (§3.1.1). It used to be set back to
/// work, and a new answer took the place of the one its client had read.
#[tokio::test]
async fn a_finished_task_takes_no_more_messages() {
    for state in [
        TaskState::Completed,
        TaskState::Failed,
        TaskState::Canceled,
        TaskState::Rejected,
    ] {
        let agent = Agent::new(None);
        agent.has_task("t1").await;
        let id = "t1".parse().unwrap();
        let storage = &agent.storage;
        storage.update_status(&id, state, None).await.unwrap();
        let before = storage.get(&id, None).await.unwrap();

        for method in ["SendMessage", "SendStreamingMessage"] {
            let answer = agent
                .jsonrpc(
                    &json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": {
                        "message": {"messageId": "m", "taskId": "t1", "role": "ROLE_USER",
                                    "parts": [{"text": "change your answer"}]},
                        "configuration": {"taskPushNotificationConfig": {
                            "url": "https://example.com/hook"}},
                    }})
                    .to_string(),
                )
                .await;
            assert_eq!(
                answer["error"]["code"], -32004,
                "{state:?} {method}: {answer}"
            );
        }

        let configs = agent
            .jsonrpc(
                r#"{"jsonrpc":"2.0","id":1,"method":"ListTaskPushNotificationConfigs",
                    "params":{"taskId":"t1"}}"#,
            )
            .await;
        assert_eq!(
            configs["result"]["configs"],
            Value::Null,
            "{state:?}: {configs}"
        );
        assert_eq!(storage.get(&id, None).await.unwrap(), before);
        assert_eq!(agent.asked.load(Ordering::SeqCst), 0, "the agent was asked");
    }
}

/// The stock handler can be called without the service in front of it, and
/// refuses the same. What it does with a task that waits for its client is the
/// other half.
#[tokio::test]
async fn the_stock_handler_leaves_a_finished_task_alone() {
    let storage = InMemoryTaskStorage::new();
    let handler = ResponderMessageHandler::echo(
        storage.clone(),
        InMemoryStreamingHandler::new(),
        storage.push_notifier(),
    );
    let id = "t1".parse().unwrap();
    storage.create(&id, &"c1".parse().unwrap()).await.unwrap();
    let ask = |state| storage.update_status(&id, state, None);
    ask(TaskState::InputRequired).await.unwrap();

    let message = Message::user_text("hello".to_string(), "m1".to_string());
    let ctx = RequestContext::anonymous();
    let answered = handler.process_message("t1", &message, &ctx).await.unwrap();
    assert_eq!(answered.status.state, TaskState::Completed);

    let refused = handler.process_message("t1", &message, &ctx).await;
    assert!(
        matches!(refused, Err(A2AError::UnsupportedOperation(_))),
        "{refused:?}"
    );
    assert_eq!(storage.get(&id, None).await.unwrap(), answered);
}
