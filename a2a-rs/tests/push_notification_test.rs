//! What reaches a webhook, seen from the webhook: a real HTTP server that keeps
//! what it is sent.
//!
//! Which webhooks a store holds, and that each of them is called, is one of the
//! cases of `storage_parity_test`.

#![cfg(all(feature = "http-client", feature = "jsonrpc-server"))]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::http::header::{CONTENT_TYPE, LOCATION};
use axum::http::{HeaderMap, Request, StatusCode};
use axum::{Json, Router, extract::State, routing::post};
use serde_json::{Value, json};
use tower::ServiceExt;

use a2a_rs::adapter::business::ResponderMessageHandler;
use a2a_rs::adapter::{
    InMemoryStreamingHandler, InMemoryTaskStorage, JsonRpcAdapter, SimpleAgentInfo, rest_router,
};
use a2a_rs::domain::generated::AuthenticationInfo;
use a2a_rs::domain::{
    A2AError, Artifact, Caller, ListTasksParams, Part, TaskArtifactUpdateEvent,
    TaskPushNotificationConfig, TaskState, TaskStatus, TaskStatusUpdateEvent,
};
use a2a_rs::port::{
    AsyncNotificationManager, AsyncPushNotifier, AsyncTaskLifecycle, AsyncTaskQuery,
};
use a2a_rs::{HttpPushNotificationSender, PushNotificationSender};

/// A webhook on this machine. It answers with `answers` in turn, and with 200
/// once they run out.
#[derive(Clone)]
struct Webhook {
    url: String,
    received: Arc<Mutex<Vec<(HeaderMap, Value)>>>,
    answers: Arc<Mutex<Vec<StatusCode>>>,
}

impl Webhook {
    async fn answering(answers: impl IntoIterator<Item = StatusCode>) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let webhook = Self {
            url: format!("http://{}/hook", listener.local_addr().unwrap()),
            received: Arc::default(),
            answers: Arc::new(Mutex::new(answers.into_iter().collect())),
        };
        let router = Router::new()
            .route("/hook", post(Self::receive))
            .with_state(webhook.clone());
        tokio::spawn(async move { axum::serve(listener, router).await });
        webhook
    }

    async fn receive(
        State(webhook): State<Webhook>,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> (StatusCode, &'static str) {
        webhook.received.lock().unwrap().push((headers, body));
        let mut answers = webhook.answers.lock().unwrap();
        let answer = match answers.is_empty() {
            true => StatusCode::OK,
            false => answers.remove(0),
        };
        (answer, "said the webhook")
    }

    fn received(&self) -> Vec<(HeaderMap, Value)> {
        self.received.lock().unwrap().clone()
    }

    /// The task states it was told of, in the order it was told.
    fn states(&self) -> Vec<String> {
        self.received()
            .iter()
            .map(|(_, body)| {
                let state = &body["statusUpdate"]["status"]["state"];
                state.as_str().unwrap_or("not a status").to_string()
            })
            .collect()
    }

    /// The task states it was told of, once the last of them is `last`. A client
    /// has its answer without waiting for the webhook to have its own.
    async fn states_until(&self, last: &str) -> Vec<String> {
        let told = tokio::time::timeout(Duration::from_secs(5), async {
            while self.states().last().is_none_or(|state| state != last) {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        });
        let _ = told.await;
        self.states()
    }

    fn config(&self) -> TaskPushNotificationConfig {
        TaskPushNotificationConfig {
            id: "hook".to_string(),
            task_id: "t".to_string(),
            url: self.url.clone(),
            ..Default::default()
        }
    }
}

/// A sender that does not make a test wait between tries.
fn sender() -> HttpPushNotificationSender {
    HttpPushNotificationSender::any_address()
        .unwrap()
        .with_backoff_ms(1)
        .with_max_retries(2)
}

fn working() -> TaskStatusUpdateEvent {
    TaskStatusUpdateEvent {
        task_id: "t".to_string(),
        context_id: "c".to_string(),
        kind: "status-update".to_string(),
        status: TaskStatus {
            state: TaskState::Working.into(),
            ..Default::default()
        },
        metadata: None,
    }
}

/// The body is the `StreamResponse` a stream would have carried, which is what
/// a receiver written to the specification parses. It was the bare event.
#[tokio::test]
async fn a_webhook_is_sent_what_a_stream_carries() {
    let webhook = Webhook::answering([]).await;
    let sender = sender();

    sender
        .send_status_update(&webhook.config(), &working())
        .await
        .unwrap();
    let artifact = Artifact {
        artifact_id: "report".to_string(),
        parts: vec![Part::text("body".to_string())],
        ..Default::default()
    };
    let chunk = TaskArtifactUpdateEvent {
        task_id: "t".to_string(),
        context_id: "c".to_string(),
        kind: "artifact-update".to_string(),
        artifact,
        append: Some(false),
        last_chunk: Some(true),
        metadata: json!({ "page": 1 }).as_object().cloned(),
    };
    sender
        .send_artifact_update(&webhook.config(), &chunk)
        .await
        .unwrap();

    let (headers, bodies): (Vec<_>, Vec<_>) = webhook.received().into_iter().unzip();
    assert_eq!(
        bodies,
        [
            json!({ "statusUpdate": {
                "taskId": "t",
                "contextId": "c",
                "status": { "state": "TASK_STATE_WORKING" },
            }}),
            json!({ "artifactUpdate": {
                "taskId": "t",
                "contextId": "c",
                "artifact": { "artifactId": "report", "parts": [{ "text": "body" }] },
                "lastChunk": true,
                "metadata": { "page": 1.0 },
            }}),
        ]
    );
    assert_eq!(headers[0][CONTENT_TYPE], "application/json");
}

/// The token a client gave, for it to know the task by, and the credentials it
/// asked to be called with go in headers of their own. The token was sent as a
/// bearer token and dropped when there were credentials, so a client that gave
/// both could check only one.
#[tokio::test]
async fn a_webhook_is_told_who_is_calling() {
    let webhook = Webhook::answering([]).await;
    let sender = sender();

    for (token, scheme, credentials, expected) in [
        ("", "", "", (None, None)),
        ("mine", "", "", (Some("mine"), Some("Bearer mine"))),
        (
            "mine",
            "Bearer",
            "secret",
            (Some("mine"), Some("Bearer secret")),
        ),
        ("", "basic", "dTpw", (None, Some("Basic dTpw"))),
        ("", "Custom", "k=v", (None, Some("Custom k=v"))),
        ("mine", "Bearer", "", (Some("mine"), Some("Bearer mine"))),
    ] {
        let config = TaskPushNotificationConfig {
            token: token.to_string(),
            authentication: AuthenticationInfo {
                scheme: scheme.to_string(),
                credentials: credentials.to_string(),
                ..Default::default()
            }
            .into(),
            ..webhook.config()
        };
        sender
            .send_status_update(&config, &working())
            .await
            .unwrap();
        let (headers, _) = webhook.received().pop().unwrap();
        let header = |name: &str| headers.get(name).map(|value| value.to_str().unwrap());
        assert_eq!(
            (header("x-a2a-notification-token"), header("authorization")),
            expected,
            "token {token:?}, scheme {scheme:?}, credentials {credentials:?}"
        );
    }

    // What cannot be sent is not replaced by something else.
    let calls = webhook.received().len();
    let config = TaskPushNotificationConfig {
        token: "two\nlines".to_string(),
        ..webhook.config()
    };
    let refused = sender.send_status_update(&config, &working()).await;
    assert!(
        matches!(&refused, Err(A2AError::ValidationError { field, .. }) if field == "token"),
        "{refused:?}"
    );
    assert_eq!(webhook.received().len(), calls);
}

/// A webhook in trouble is tried again. One that refuses is not, since it would
/// refuse the same request again.
#[tokio::test]
async fn a_webhook_in_trouble_is_tried_again() {
    let down = StatusCode::SERVICE_UNAVAILABLE;
    for (answers, calls, delivered) in [
        (vec![down, down], 3, true),
        (vec![down, down, down], 3, false),
        (vec![StatusCode::UNAUTHORIZED], 1, false),
    ] {
        let webhook = Webhook::answering(answers.clone()).await;
        let sent = sender()
            .send_status_update(&webhook.config(), &working())
            .await;
        assert_eq!(webhook.received().len(), calls, "{answers:?}");
        assert_eq!(sent.is_ok(), delivered, "{answers:?}");
        if let Err(e) = sent {
            let why = e.to_string();
            let status = answers.last().unwrap().as_str();
            assert!(
                why.contains(status) && why.contains("said the webhook"),
                "{why}"
            );
        }
    }
}

/// A webhook that sends the call on has not taken it. A 301 made a GET without a
/// body of the call, which some page answered with a 200, and a 307 took the
/// client's token to an address that nobody had checked.
#[tokio::test]
async fn a_webhook_that_has_moved_is_not_followed() {
    let called = Arc::new(Mutex::new(Vec::new()));
    let calls = called.clone();
    let server = Router::new().fallback(async move |request: Request<Body>| {
        let path = request.uri().path().to_string();
        calls
            .lock()
            .unwrap()
            .push(format!("{} {path}", request.method()));
        let status = path[1..].parse().unwrap_or(StatusCode::OK);
        (status, [(LOCATION, "/elsewhere")])
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, server).await });

    for status in ["301", "307"] {
        let config = TaskPushNotificationConfig {
            task_id: "t".to_string(),
            url: format!("http://{address}/{status}"),
            token: "mine".to_string(),
            ..Default::default()
        };
        let sent = sender().send_status_update(&config, &working()).await;
        let called = std::mem::take(&mut *called.lock().unwrap());
        assert_eq!(called, [format!("POST /{status}")]);
        let why = sent.unwrap_err().to_string();
        assert!(why.contains(status) && why.contains("redirect"), "{why}");
    }
}

/// An echo agent behind the REST binding, with everything wired to `storage`.
fn rest_agent<S>(storage: S, notifier: Arc<dyn AsyncPushNotifier>) -> Router
where
    S: AsyncTaskLifecycle + AsyncTaskQuery + AsyncNotificationManager + Clone + 'static,
{
    let streaming = InMemoryStreamingHandler::new();
    let handler =
        ResponderMessageHandler::echo(storage.clone(), streaming.clone(), notifier.clone());
    let info = SimpleAgentInfo::new("push".to_string(), "http://localhost".to_string());
    rest_router(Arc::new(
        JsonRpcAdapter::new(handler, storage.clone(), storage, info)
            .with_streaming_handler(streaming)
            .with_push_notifier(notifier),
    ))
}

async fn call(agent: &Router, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header(CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let answer = agent.clone().oneshot(request).await.unwrap();
    let status = answer.status();
    let body = axum::body::to_bytes(answer.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

fn message_with_webhook(url: &str) -> Value {
    json!({
        "message": {
            "messageId": "m1",
            "role": "ROLE_USER",
            "parts": [{ "text": "hello" }],
        },
        "configuration": { "taskPushNotificationConfig": { "url": url } },
    })
}

/// A message can name the webhook for the task it starts, and the webhook is
/// told of that task from its first update on. Over SQL storage the whole
/// message failed: there was no task yet for the webhook to belong to.
async fn a_message_brings_the_webhook_of_the_task_it_starts<S>(
    storage: S,
    notifier: Arc<dyn AsyncPushNotifier>,
) where
    S: AsyncTaskLifecycle + AsyncTaskQuery + AsyncNotificationManager + Clone + 'static,
{
    let webhook = Webhook::answering([]).await;
    let agent = rest_agent(storage.clone(), notifier);

    for path in ["/message:send", "/message:stream"] {
        webhook.received.lock().unwrap().clear();
        let (status, body) = call(&agent, "POST", path, message_with_webhook(&webhook.url)).await;
        assert_eq!(status, StatusCode::OK, "{path}: {body}");
        assert_eq!(
            webhook.states_until("TASK_STATE_COMPLETED").await,
            ["TASK_STATE_WORKING", "TASK_STATE_COMPLETED"],
            "{path}"
        );
    }

    // A webhook that is refused takes the message with it, and starts no task.
    let tasks = async || {
        let listed = storage
            .list(&ListTasksParams::default(), Caller::Agent)
            .await
            .unwrap();
        listed.total_size
    };
    let before = tasks().await;
    let refused = message_with_webhook("http://example.com/not-https");
    let (status, _) = call(&agent, "POST", "/message:send", refused).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(tasks().await, before);
}

#[tokio::test]
async fn a_message_brings_its_webhook_to_the_in_memory_store() {
    let storage = InMemoryTaskStorage::with_push_sender(sender());
    let notifier = storage.push_notifier();
    a_message_brings_the_webhook_of_the_task_it_starts(storage, notifier).await;
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn a_message_brings_its_webhook_to_sql_storage() {
    let storage = a2a_rs::adapter::storage::SqlxTaskStorage::builder("sqlite::memory:")
        .push_sender(sender())
        .connect()
        .await
        .unwrap();
    let notifier = storage.push_notifier();
    a_message_brings_the_webhook_of_the_task_it_starts(storage, notifier).await;
}

/// A cancel goes through the adapter, not the handler, so the adapter needs the
/// notifier too.
#[tokio::test]
async fn a_canceled_task_reaches_its_webhook() {
    let webhook = Webhook::answering([]).await;
    let storage = InMemoryTaskStorage::with_push_sender(sender());
    let (task, context) = ("t".parse().unwrap(), "c".parse().unwrap());
    storage.create(&task, &context).await.unwrap();
    storage.set_config(&webhook.config()).await.unwrap();

    let agent = rest_agent(storage.clone(), storage.push_notifier());
    let (status, body) = call(&agent, "POST", "/tasks/t:cancel", json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(webhook.states(), ["TASK_STATE_CANCELED"]);
}

/// The webhooks of a task nobody has heard of are not an empty list, and one of
/// them is not deleted: the task is not found. A task that is there may be
/// asked to delete one it does not have.
#[tokio::test]
async fn an_unknown_task_has_no_webhooks_to_speak_of() {
    let storage = InMemoryTaskStorage::new();
    let (task, context) = ("t".parse().unwrap(), "c".parse().unwrap());
    storage.create(&task, &context).await.unwrap();
    let agent = rest_agent(storage.clone(), storage.push_notifier());

    let hook = json!({ "url": "https://example.com/hook" });
    for (method, path, body) in [
        ("GET", "pushNotificationConfigs", Value::Null),
        ("POST", "pushNotificationConfigs", hook),
        ("GET", "pushNotificationConfigs/main", Value::Null),
        ("DELETE", "pushNotificationConfigs/main", Value::Null),
    ] {
        let path = format!("/tasks/nobody/{path}");
        let (status, _) = call(&agent, method, &path, body).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {path}");
    }

    let (status, configs) = call(
        &agent,
        "GET",
        "/tasks/t/pushNotificationConfigs",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{configs}");
    let path = "/tasks/t/pushNotificationConfigs/main";
    let (status, answer) = call(&agent, "DELETE", path, Value::Null).await;
    assert!(status.is_success(), "{status}: {answer}");
}

/// Whoever may talk to an agent may name it a webhook, and the call comes from the
/// agent's own machine. Unless it is told otherwise, it refuses to call what only
/// that machine or its network can reach.
async fn an_agent_calls_nothing_behind_it<S>(storage: S, notifier: Arc<dyn AsyncPushNotifier>)
where
    S: AsyncTaskLifecycle + AsyncTaskQuery + AsyncNotificationManager + Clone + 'static,
{
    let agent = rest_agent(storage.clone(), notifier);
    for url in [
        "http://localhost:15020/quitquitquit",
        "https://admin.localhost/hook",
        "http://127.0.0.1:15020/quitquitquit",
        "http://[::1]/hook",
        "https://10.0.0.7/hook",
        "https://[::ffff:10.0.0.7]/hook",
        "https://192.168.1.1/hook",
        "https://169.254.169.254/latest/meta-data",
        "https://0x0a000007/hook",
    ] {
        let (status, body) = call(&agent, "POST", "/message:send", message_with_webhook(url)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{url}: {body}");
    }
    // Being refused, none of them left a task behind.
    let listed = storage
        .list(&ListTasksParams::default(), Caller::Agent)
        .await
        .unwrap();
    assert_eq!(listed.total_size, 0);

    let (task, context) = ("t".parse().unwrap(), "c".parse().unwrap());
    storage.create(&task, &context).await.unwrap();
    let hook = json!({ "url": "https://example.com/hook" });
    let path = "/tasks/t/pushNotificationConfigs";
    let (status, body) = call(&agent, "POST", path, hook).await;
    assert!(status.is_success(), "{status}: {body}");
}

#[tokio::test]
async fn an_agent_calls_nothing_behind_it_in_memory() {
    let storage = InMemoryTaskStorage::new();
    let notifier = storage.push_notifier();
    an_agent_calls_nothing_behind_it(storage, notifier).await;
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn an_agent_calls_nothing_behind_it_with_sql() {
    let storage = a2a_rs::adapter::storage::SqlxTaskStorage::new("sqlite::memory:")
        .await
        .unwrap();
    let notifier = storage.push_notifier();
    an_agent_calls_nothing_behind_it(storage, notifier).await;
}

/// What a name leads to can change after the webhook is set, so it is looked at when
/// the webhook is called.
#[tokio::test]
async fn a_name_that_leads_behind_the_agent_is_not_called() {
    let webhook = Webhook::answering([]).await;
    let config = TaskPushNotificationConfig {
        url: webhook.url.replace("127.0.0.1", "localhost"),
        ..webhook.config()
    };
    for config in [&config, &webhook.config()] {
        let sent = HttpPushNotificationSender::new()
            .with_max_retries(0)
            .send_status_update(config, &working())
            .await;
        let why = sent.unwrap_err().to_string();
        assert!(why.contains("public address"), "{why}");
    }
    assert_eq!(webhook.states(), [""; 0]);

    sender()
        .send_status_update(&config, &working())
        .await
        .unwrap();
    assert_eq!(webhook.states(), ["TASK_STATE_WORKING"]);
}
