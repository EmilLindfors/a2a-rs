//! One signed-in user cannot reach another's tasks.
//!
//! The transports used to authenticate a caller and then drop who it was before
//! every operation but `SendMessage`, so any valid credential read, canceled
//! and redirected everybody's tasks. Alice and Bob are both signed in here, and
//! each test is something Bob must not be able to do.
//!
//! Where Bob names a task, what he is told is compared with what he is told
//! about an id that does not exist. An error that differed would confirm that a
//! guessed id is somebody's.
//!
//! Every case runs against every store, because each decides visibility in its
//! own way: a map lookup in one, a `WHERE` clause in the other.

#![cfg(all(feature = "jsonrpc-server", feature = "http-server", feature = "auth"))]

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request};
use futures::StreamExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

use a2a_rs::adapter::business::{Responder, ResponderMessageHandler};
use a2a_rs::adapter::streaming::InMemoryStreamingHandler;
use a2a_rs::adapter::{
    BearerTokenAuthenticator, Credential, JsonRpcAdapter, SimpleAgentInfo, jsonrpc_router,
    rest_router, with_auth,
};
use a2a_rs::domain::{
    A2AError, Caller, ContextId, ListTasksParams, Message, Part, Role, Task, TaskId, TaskState,
};
use a2a_rs::port::{
    AsyncContextOwnership, AsyncConversationStore, AsyncNotificationManager, AsyncTaskLifecycle,
    AsyncTaskQuery, NoopPushNotifier,
};

/// Everything a store has to be for these tests.
trait Store:
    AsyncTaskLifecycle
    + AsyncTaskQuery
    + AsyncNotificationManager
    + AsyncConversationStore
    + AsyncContextOwnership
    + Clone
    + 'static
{
}
impl<S> Store for S where
    S: AsyncTaskLifecycle
        + AsyncTaskQuery
        + AsyncNotificationManager
        + AsyncConversationStore
        + AsyncContextOwnership
        + Clone
        + 'static
{
}

/// Answers with a question, so the task stays open: a finished one could not be
/// canceled or subscribed to by anybody, and those refusals would prove nothing.
struct Asks;

#[async_trait]
impl Responder for Asks {
    async fn respond(&self, _: &Message, task: &Task) -> Result<(Message, TaskState), A2AError> {
        let reply = Message::builder()
            .role(Role::Agent)
            .parts(vec![Part::text("which one?".to_string())])
            .message_id(Uuid::new_v4().to_string())
            .task_id(task.id.clone())
            .build();
        Ok((reply, TaskState::InputRequired))
    }
}

fn users() -> BearerTokenAuthenticator {
    BearerTokenAuthenticator::new(vec![
        Credential::new("alice", "alice-token").unwrap(),
        Credential::new("bob", "bob-token").unwrap(),
    ])
}

/// Every operation but sending, by task id, as JSON-RPC spells it.
fn operations(task: &str) -> Vec<(&'static str, Value)> {
    vec![
        ("GetTask", json!({"id": task, "historyLength": 10})),
        ("SubscribeToTask", json!({"id": task})),
        ("ListTaskPushNotificationConfigs", json!({"taskId": task})),
        (
            "GetTaskPushNotificationConfig",
            json!({"taskId": task, "id": "hook"}),
        ),
        (
            "CreateTaskPushNotificationConfig",
            json!({"taskId": task, "id": "hook", "url": "https://bob.example/hook"}),
        ),
        (
            "DeleteTaskPushNotificationConfig",
            json!({"taskId": task, "id": "hook"}),
        ),
        ("CancelTask", json!({"id": task})),
    ]
}

/// A server two users are signed in to, and a task of Alice's on it.
struct Scene<S> {
    store: S,
    app: Router,
    task: String,
    context: String,
}

impl<S: Store> Scene<S> {
    async fn new(store: S) -> Self {
        let streaming = InMemoryStreamingHandler::new();
        let handler =
            ResponderMessageHandler::new(store.clone(), streaming.clone(), NoopPushNotifier, Asks);
        let info = SimpleAgentInfo::new("authz".to_string(), "http://localhost".to_string());
        let adapter = Arc::new(
            JsonRpcAdapter::new(handler, store.clone(), store.clone(), info)
                .with_streaming_handler(streaming),
        );
        let app = with_auth(
            jsonrpc_router(adapter.clone()).merge(rest_router(adapter)),
            users(),
        );

        let scene = Self {
            store,
            app,
            task: format!("task-{}", Uuid::new_v4()),
            context: format!("ctx-{}", Uuid::new_v4()),
        };
        let sent = scene
            .send("alice", &scene.task, &scene.context, "alice's prompt")
            .await;
        assert!(sent.contains("alice's prompt"), "{sent}");
        let hooked = scene
            .rpc(
                "alice",
                "CreateTaskPushNotificationConfig",
                json!({"taskId": scene.task, "id": "hook",
                       "url": "https://alice.example/hook", "token": "alice's token"}),
            )
            .await;
        assert!(hooked.contains("alice's token"), "{hooked}");
        scene
    }

    /// The response as text: status, then whatever the body has said by the time
    /// it goes quiet, since a stream that was let through does not end.
    async fn http(&self, user: &str, method: Method, path: &str, body: Value) -> String {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {user}-token"))
            .body(Body::from(body.to_string()))
            .unwrap();
        let response = self.app.clone().oneshot(request).await.unwrap();
        let mut text = format!("{} ", response.status().as_u16());
        let mut body = response.into_body().into_data_stream();
        while let Ok(Some(Ok(chunk))) =
            tokio::time::timeout(Duration::from_millis(100), body.next()).await
        {
            text.push_str(&String::from_utf8_lossy(&chunk));
        }
        text
    }

    async fn rpc(&self, user: &str, method: &str, params: Value) -> String {
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        self.http(user, Method::POST, "/", body).await
    }

    async fn send(&self, user: &str, task: &str, context: &str, text: &str) -> String {
        self.rpc(
            user,
            "SendMessage",
            json!({"message": {
                "messageId": Uuid::new_v4().to_string(), "taskId": task, "contextId": context,
                "role": "ROLE_USER", "parts": [{"text": text}],
            }}),
        )
        .await
    }

    /// Alice's task and her webhook are as she left them.
    async fn assert_untouched(&self) {
        let task = self
            .store
            .get(&self.task.parse().unwrap(), None)
            .await
            .unwrap();
        assert_eq!(task.status.state, TaskState::InputRequired);
        assert_eq!(
            task.history.iter().filter(|m| m.role == Role::User).count(),
            1,
            "nobody else's message is in it"
        );
        let hooks = self
            .rpc(
                "alice",
                "ListTaskPushNotificationConfigs",
                json!({"taskId": self.task}),
            )
            .await;
        assert!(
            hooks.contains("https://alice.example/hook") && !hooks.contains("bob.example"),
            "{hooks}"
        );
    }
}

/// `answer` to a request about `task`, with the id taken out, so that answers
/// about two ids can be compared.
fn without_id(answer: &str, task: &str) -> String {
    answer.replace(task, "<id>")
}

async fn another_users_task_does_not_exist(store: impl Store) {
    let scene = Scene::new(store).await;
    let missing = format!("task-{}", Uuid::new_v4());

    for ((method, hers), (_, nobodys)) in operations(&scene.task)
        .into_iter()
        .zip(operations(&missing))
    {
        let hers = scene.rpc("bob", method, hers).await;
        let nobodys = scene.rpc("bob", method, nobodys).await;
        assert!(hers.contains("-32001"), "{method}: {hers}");
        assert_eq!(
            without_id(&hers, &scene.task),
            without_id(&nobodys, &missing),
            "{method} tells the two apart"
        );
    }
    scene.assert_untouched().await;
}

async fn another_users_task_does_not_exist_over_rest(store: impl Store) {
    let scene = Scene::new(store).await;
    let hook = json!({"id": "hook", "url": "https://bob.example/hook"});
    let missing = format!("task-{}", Uuid::new_v4());

    for (method, path, body) in [
        (Method::GET, "", Value::Null),
        (Method::GET, ":subscribe", Value::Null),
        (Method::POST, ":cancel", Value::Null),
        (Method::GET, "/pushNotificationConfigs", Value::Null),
        (Method::POST, "/pushNotificationConfigs", hook),
        (Method::GET, "/pushNotificationConfigs/hook", Value::Null),
        (Method::DELETE, "/pushNotificationConfigs/hook", Value::Null),
    ] {
        let ask = |id: &str| {
            let path = format!("/tasks/{id}{path}");
            scene.http_owned("bob", method.clone(), path, body.clone())
        };
        let hers = ask(&scene.task).await;
        let nobodys = ask(&missing).await;
        assert!(hers.starts_with("404 {"), "{method} {path}: {hers}");
        assert_eq!(
            without_id(&hers, &scene.task),
            without_id(&nobodys, &missing),
            "{method} {path} tells the two apart"
        );
    }
    scene.assert_untouched().await;
}

impl<S: Store> Scene<S> {
    async fn http_owned(&self, user: &str, method: Method, path: String, body: Value) -> String {
        self.http(user, method, &path, body).await
    }
}

/// The refusal has to come before anything is written: the inline webhook used
/// to be stored first, so Bob's replaced Alice's even on a handler that then
/// turned him away.
async fn a_message_cannot_enter_another_users_task(store: impl Store) {
    let scene = Scene::new(store).await;

    for context in ["", scene.context.as_str(), "some-other-context"] {
        for method in ["SendMessage", "SendStreamingMessage"] {
            let answer = scene
                .rpc(
                    "bob",
                    method,
                    json!({
                        "message": {
                            "messageId": "m", "taskId": scene.task, "contextId": context,
                            "role": "ROLE_USER", "parts": [{"text": "from bob"}],
                        },
                        "configuration": {"taskPushNotificationConfig": {
                            "id": "hook", "url": "https://bob.example/hook",
                        }},
                    }),
                )
                .await;
            assert!(answer.contains("-32001"), "{method} {context:?}: {answer}");
            assert!(
                context == scene.context || !answer.contains(&scene.context),
                "{method} {context:?} gives away the context: {answer}"
            );
        }
    }
    scene.assert_untouched().await;

    // A new task in her context is the same conversation by another door.
    let answer = scene.send("bob", "", &scene.context, "from bob").await;
    assert!(answer.contains("another principal"), "{answer}");
    scene.assert_untouched().await;
}

async fn a_listing_holds_only_the_callers_tasks(store: impl Store) {
    let scene = Scene::new(store).await;
    let bobs = format!("task-{}", Uuid::new_v4());
    scene.send("bob", &bobs, "", "bob's prompt").await;

    let list = |context: Option<&str>| {
        let mut params = json!({"historyLength": 10, "pageSize": 100});
        if let Some(context) = context {
            params["contextId"] = context.into();
        }
        params
    };
    let his = scene.rpc("bob", "ListTasks", list(None)).await;
    assert!(his.contains(&bobs), "{his}");
    assert!(
        !his.contains(&scene.task) && !his.contains("alice's prompt"),
        "{his}"
    );
    let hers = scene
        .rpc("bob", "ListTasks", list(Some(&scene.context)))
        .await;
    assert!(!hers.contains(&scene.task), "naming the context: {hers}");
    let rest = scene
        .http("bob", Method::GET, "/tasks?historyLength=10", Value::Null)
        .await;
    assert!(
        rest.contains(&bobs) && !rest.contains(&scene.task),
        "{rest}"
    );

    // The count is a disclosure too, and a page token past the end of what he
    // can see would be another.
    let params = ListTasksParams {
        context_id: Some(scene.context.clone()),
        page_size: Some(1),
        ..Default::default()
    };
    let his = scene
        .store
        .list(&params, Caller::Principal("bob"))
        .await
        .unwrap();
    assert_eq!((his.total_size, his.next_page_token.as_str()), (0, ""));
}

/// The other half: what is refused to Bob still works for Alice, over a second
/// turn as well as a first.
async fn an_owner_keeps_the_use_of_a_task(store: impl Store) {
    let scene = Scene::new(store).await;

    let again = scene.send("alice", &scene.task, "", "a second turn").await;
    assert!(again.contains("a second turn"), "{again}");
    let wrong = scene.send("alice", &scene.task, "elsewhere", "hm").await;
    assert!(
        wrong.contains("does not match") && wrong.contains(&scene.context),
        "her own mistake is explained to her: {wrong}"
    );
    let listed = scene
        .rpc("alice", "ListTasks", json!({"pageSize": 100}))
        .await;
    assert!(listed.contains(&scene.task), "{listed}");
    for (method, params) in operations(&scene.task) {
        let answer = scene.rpc("alice", method, params).await;
        assert!(!answer.contains("\"error\""), "{method}: {answer}");
    }
}

/// That a task has finished is told to a caller who may see it. To the others it
/// would tell that there is one.
async fn a_finished_task_is_as_absent_as_an_open_one(store: impl Store) {
    let scene = Scene::new(store).await;
    let id = scene.task.parse().unwrap();
    scene
        .store
        .update_status(&id, TaskState::Completed, None)
        .await
        .unwrap();

    let hers = scene.send("alice", &scene.task, "", "one more").await;
    assert!(hers.contains("-32004"), "{hers}");
    let his = scene.send("bob", &scene.task, "", "one more").await;
    assert!(his.contains("-32001"), "{his}");
}

/// A config's id is the client's to pick too, and the SQL stores once kept one
/// config per id across every task: registering `hook` on his own task was
/// enough for Bob to delete Alice's.
async fn a_webhook_id_belongs_to_its_task(store: impl Store) {
    let scene = Scene::new(store).await;
    let bobs = format!("task-{}", Uuid::new_v4());
    scene.send("bob", &bobs, "", "hello").await;

    let set = json!({"taskId": bobs, "id": "hook", "url": "https://bob.example/hook"});
    let answer = scene
        .rpc("bob", "CreateTaskPushNotificationConfig", set)
        .await;
    assert!(answer.contains("https://bob.example/hook"), "{answer}");
    scene.assert_untouched().await;
}

/// A client may pick its own task id, so attaching to one before it is used
/// would be waiting for whoever uses it next.
async fn nobody_can_wait_for_a_task_to_appear(store: impl Store) {
    let scene = Scene::new(store).await;
    let early = format!("task-{}", Uuid::new_v4());

    for (method, params) in operations(&early) {
        let answer = scene.rpc("bob", method, params).await;
        assert!(answer.contains("-32001"), "{method}: {answer}");
    }
    scene.send("alice", &early, "", "hello").await;
    let hooks = scene
        .rpc(
            "alice",
            "ListTaskPushNotificationConfigs",
            json!({"taskId": early}),
        )
        .await;
    assert!(!hooks.contains("bob.example"), "{hooks}");
}

/// Tasks from before owners were recorded. Nothing says whose they are, so no
/// principal sees them, and none can take them by sending a message to their
/// context — until the agent says whose they are.
async fn a_task_with_no_recorded_owner_is_hidden_until_it_has_one(store: impl Store) {
    let scene = Scene::new(store).await;
    let old: TaskId = format!("task-{}", Uuid::new_v4()).parse().unwrap();
    let context: ContextId = format!("ctx-{}", Uuid::new_v4()).parse().unwrap();
    scene.store.create(&old, &context).await.unwrap();

    let get = json!({"id": old.as_str()});
    for user in ["alice", "bob"] {
        let got = scene.rpc(user, "GetTask", get.clone()).await;
        assert!(got.contains("-32001"), "{user}: {got}");
        let sent = scene.send(user, "", context.as_str(), "mine now").await;
        assert!(sent.contains("\"error\""), "{user}: {sent}");
        let sent = scene.send(user, old.as_str(), "", "mine now").await;
        assert!(sent.contains("-32001"), "{user}: {sent}");
        let listed = scene.rpc(user, "ListTasks", json!({"pageSize": 100})).await;
        assert!(!listed.contains(old.as_str()), "{user}: {listed}");
    }

    scene.store.claim_context(&context, "alice").await.unwrap();
    let hers = scene.rpc("alice", "GetTask", get.clone()).await;
    assert!(hers.contains("\"result\""), "{hers}");
    let his = scene.rpc("bob", "GetTask", get).await;
    assert!(his.contains("-32001"), "{his}");
}

/// `list` decides visibility in its own code — SQL, in one store — so it is held
/// to `authorize_context` for every kind of claim and every kind of caller.
async fn a_listing_agrees_with_the_check(store: impl Store) {
    let principals = ["alice", "bob"];
    let callers = [
        Caller::Agent,
        Caller::Anonymous,
        Caller::Principal("alice"),
        Caller::Principal("bob"),
    ];
    // What each caller may see, in the order above.
    let claims = [
        ("unrecorded", [true, true, false, false]),
        ("agent's", [true, true, false, false]),
        ("open", [true, true, true, true]),
        ("alice's", [true, false, true, false]),
        ("assigned to bob", [true, false, false, true]),
        ("reserved", [true, false, false, false]),
    ];
    for (claim, expected) in claims {
        let context: ContextId = format!("ctx-{}", Uuid::new_v4()).parse().unwrap();
        match claim {
            "unrecorded" => {}
            "agent's" => drop(store.load(&context, Caller::Agent, None).await.unwrap()),
            "open" => drop(store.load(&context, Caller::Anonymous, None).await.unwrap()),
            "alice's" => store
                .enter_context(&context, Caller::Principal(principals[0]))
                .await
                .unwrap(),
            "assigned to bob" => store.claim_context(&context, principals[1]).await.unwrap(),
            _ => store.reserve_context(&context).await.unwrap(),
        }
        let task: TaskId = format!("task-{}", Uuid::new_v4()).parse().unwrap();
        store.create(&task, &context).await.unwrap();

        for (caller, expected) in callers.into_iter().zip(expected) {
            let checked = store.authorize_context(&context, caller).await;
            assert_eq!(
                checked.is_ok(),
                expected,
                "{claim}, {caller:?}: {checked:?}"
            );
            let params = ListTasksParams {
                context_id: Some(context.to_string()),
                ..Default::default()
            };
            let listed = store.list(&params, caller).await.unwrap();
            assert_eq!(
                listed.tasks.len(),
                usize::from(expected),
                "{claim}, {caller:?}"
            );
            assert_eq!(
                listed.total_size,
                i32::from(expected),
                "{claim}, {caller:?}"
            );
        }
    }
}

/// ConnectRPC and gRPC find the principal by another route, over a real socket.
#[cfg(feature = "http-client")]
async fn another_users_task_does_not_exist_over_a_socket(store: impl Store) {
    use a2a_rs::adapter::transport::http::HttpClient;
    use a2a_rs::adapter::{ConnectRpcAdapter, HttpServer};
    use a2a_rs::domain::{SendCompletion, TaskPushNotificationConfig};
    use a2a_rs::port::Transport;

    let scene = Scene::new(store.clone()).await;
    let id = scene.task.as_str();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let info = SimpleAgentInfo::new("authz".to_string(), format!("http://{addr}"));
    let streaming = InMemoryStreamingHandler::new();
    let handler =
        ResponderMessageHandler::new(store.clone(), streaming.clone(), NoopPushNotifier, Asks);
    let adapter = ConnectRpcAdapter::new(handler, store.clone(), store, info.clone())
        .with_streaming_handler(streaming);
    let server = HttpServer::with_auth(adapter, info, addr.to_string(), users());
    let serving = tokio::spawn(async move { server.serve_on(listener).await });

    let base = format!("http://{addr}");
    let connect = |token: &str| HttpClient::with_auth(base.clone(), token.to_string());
    let grpc = |token: &str| HttpClient::grpc(base.clone(), Some(token.to_string())).unwrap();
    for client in [&connect as &dyn Fn(&str) -> HttpClient, &grpc] {
        let alice = client("alice-token");
        assert_eq!(alice.get_task(id, None).await.unwrap().id, id);

        let bob = client("bob-token");
        let hook = TaskPushNotificationConfig {
            task_id: id.to_string(),
            id: "hook".to_string(),
            url: "https://bob.example/hook".to_string(),
            ..Default::default()
        };
        let message = Message::user_text("from bob".to_string(), "m".to_string());
        let subscribed = match bob.subscribe_to_task(id, None, None).await {
            Ok(mut stream) => match stream.next().await {
                Some(Err(e)) => Err(e),
                other => Ok(other.is_some()),
            },
            Err(e) => Err(e),
        };
        for (call, refused) in [
            ("get", bob.get_task(id, None).await.map(drop)),
            ("cancel", bob.cancel_task(id).await.map(drop)),
            ("subscribe", subscribed.map(drop)),
            (
                "set push",
                bob.set_task_push_notification(&hook).await.map(drop),
            ),
            (
                "get push",
                bob.get_task_push_notification(id).await.map(drop),
            ),
            (
                "list push",
                bob.list_push_notification_configs(id).await.map(drop),
            ),
            (
                "get push by id",
                bob.get_push_notification_config(id, "hook").await.map(drop),
            ),
            (
                "delete push",
                bob.delete_push_notification_config(id, "hook").await,
            ),
            (
                "send",
                bob.send_task_message(Some(id), &message, None, None, SendCompletion::WhenCreated)
                    .await
                    .map(drop),
            ),
        ] {
            assert!(
                matches!(refused, Err(A2AError::TaskNotFound(_))),
                "{call}: {refused:?}"
            );
        }
        let listed = bob.list_tasks(&ListTasksParams::default()).await.unwrap();
        assert!(listed.tasks.iter().all(|task| task.id != id));
    }
    scene.assert_untouched().await;
    serving.abort();
}

/// Every case, against one store. `$store` is an expression giving a fresh one,
/// or `None` where this run has no server for it.
macro_rules! suite {
    ($name:ident, $store:expr) => {
        mod $name {
            suite!(@ $store;
                another_users_task_does_not_exist,
                another_users_task_does_not_exist_over_rest,
                a_message_cannot_enter_another_users_task,
                a_listing_holds_only_the_callers_tasks,
                an_owner_keeps_the_use_of_a_task,
                a_finished_task_is_as_absent_as_an_open_one,
                a_webhook_id_belongs_to_its_task,
                nobody_can_wait_for_a_task_to_appear,
                a_task_with_no_recorded_owner_is_hidden_until_it_has_one,
                a_listing_agrees_with_the_check
            );
            #[cfg(feature = "http-client")]
            suite!(@ $store; another_users_task_does_not_exist_over_a_socket);
        }
    };
    (@ $store:expr; $($case:ident),*) => {$(
        #[tokio::test]
        async fn $case() {
            if let Some(store) = $store.await {
                super::$case(store).await;
            }
        }
    )*};
}

suite!(in_memory, async {
    Some(a2a_rs::InMemoryTaskStorage::new())
});

#[cfg(feature = "sqlite")]
suite!(sqlite, async {
    use a2a_rs::adapter::storage::{DatabaseConfig, SqlxStorageBuilder};
    let config = DatabaseConfig::builder()
        .url("sqlite::memory:".to_string())
        .max_connections(1)
        .build();
    let store = SqlxStorageBuilder::from_config(&config).connect().await;
    Some(store.expect("sqlite in-memory storage"))
});

#[cfg(feature = "postgres")]
suite!(postgres, async {
    match std::env::var("A2A_TEST_POSTGRES_URL") {
        Ok(url) if !url.is_empty() => Some(
            a2a_rs::adapter::storage::SqlxTaskStorage::new(&url)
                .await
                .expect("A2A_TEST_POSTGRES_URL is set but unusable"),
        ),
        _ => {
            eprintln!("skipped: set A2A_TEST_POSTGRES_URL to run this against PostgreSQL");
            None
        }
    }
});
