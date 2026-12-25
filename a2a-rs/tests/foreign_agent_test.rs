//! Our clients against an agent that is not ours.
//!
//! `jsonrpc_client_interop_test` crosses the client with this crate's own
//! server, which cannot tell whether the two merely agree with each other. The
//! agent here is a hand-written one that does what the official Python SDK
//! (1.4) does and ours does not: it refuses a request that names no protocol
//! version, frames its event streams with `\r\n`, and answers whatever tenant
//! it was asked for.

#![cfg(all(
    feature = "jsonrpc-client",
    feature = "http-client",
    feature = "jsonrpc-server"
))]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::{
    Json, Router,
    body::{Body, Bytes},
    http::{HeaderMap, StatusCode, header::CONTENT_TYPE},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use futures::{StreamExt, stream};
use serde_json::{Value, json};

use a2a_rs::domain::{A2AError, ListTasksParams, Message, SendCompletion, TaskState};
use a2a_rs::{HttpClient, JsonRpcClient, StreamItem, Transport, auto_connect};

/// Serve `app` on a free port and return its base URL.
async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    base
}

/// The JSON-RPC answer to `request` with this result.
fn result(request: &Value, result: Value) -> Response {
    Json(json!({ "jsonrpc": "2.0", "id": request["id"], "result": result })).into_response()
}

fn task(state: &str) -> Value {
    json!({ "id": "t1", "contextId": "c1", "status": { "state": state } })
}

fn hello() -> Message {
    Message::user_text("hello".to_string(), "m1".to_string())
}

/// An agent speaking 1.0 and nothing else: a request that does not say so is
/// read as 0.3, as the specification has it (§3.6.2), and refused.
fn strict_agent() -> Router {
    Router::new().route(
        "/",
        post(|headers: HeaderMap, body: Bytes| async move {
            let request: Value = serde_json::from_slice(&body).unwrap();
            let version = headers
                .get("a2a-version")
                .and_then(|value| value.to_str().ok())
                .unwrap_or("0.3");
            if version != "1.0" {
                return Json(json!({
                    "jsonrpc": "2.0",
                    "id": request["id"],
                    "error": {
                        "code": -32009,
                        "message": format!("A2A version '{version}' is not supported by this handler."),
                    },
                }))
                .into_response();
            }
            match request["method"].as_str().unwrap() {
                "SendMessage" => result(&request, json!({ "task": task("TASK_STATE_COMPLETED") })),
                "SubscribeToTask" => (
                    [(CONTENT_TYPE, "text/event-stream")],
                    format!(
                        "data: {}\n\n",
                        json!({ "jsonrpc": "2.0", "id": 1, "result": { "task": task("TASK_STATE_WORKING") } })
                    ),
                )
                    .into_response(),
                _ => result(&request, task("TASK_STATE_COMPLETED")),
            }
        }),
    )
}

#[tokio::test]
async fn an_agent_that_checks_the_protocol_version_accepts_our_requests() {
    let client = JsonRpcClient::new(serve(strict_agent()).await);

    let sent = client
        .send_task_message(None, &hello(), None, None, SendCompletion::WhenSettled)
        .await
        .expect("the request says it is 1.0");
    assert_eq!(sent.id, "t1");
    client
        .get_task("t1", None)
        .await
        .expect("and so does the next");
    let mut updates = client
        .subscribe_to_task("t1", None, None)
        .await
        .expect("and a subscription");
    assert!(matches!(
        updates.next().await.unwrap().unwrap().item,
        StreamItem::Task(_)
    ));
}

/// The version travels on every request this crate makes to an agent, over
/// ConnectRPC and for the card as much as over JSON-RPC, once each.
#[tokio::test]
async fn every_request_names_the_protocol_version() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = seen.clone();
    let base = serve(
        Router::new().fallback(move |request: axum::extract::Request| {
            let versions: Vec<String> = request
                .headers()
                .get_all("a2a-version")
                .iter()
                .map(|value| value.to_str().unwrap().to_string())
                .collect();
            let path = request.uri().path().to_string();
            record.lock().unwrap().push((path, versions));
            async { StatusCode::NOT_FOUND }
        }),
    )
    .await;

    let _ = HttpClient::new(base.clone()).get_task("t1", None).await;
    let _ = HttpClient::with_auth(base.clone(), "token".to_string())
        .with_timeout(5)
        .cancel_task("t1")
        .await;
    let _ = HttpClient::new(base.clone()).get_agent_card().await;
    let _ = JsonRpcClient::new(base.clone()).get_task("t1", None).await;
    let _ = JsonRpcClient::new(base.clone()).get_agent_card().await;
    let _ = a2a_rs::fetch_agent_card(&base).await;

    let seen = seen.lock().unwrap();
    assert!(seen.len() >= 6, "{seen:?}");
    for (path, versions) in seen.iter() {
        assert_eq!(versions, &["1.0"], "{path} in {seen:?}");
    }
}

/// An agent whose stream arrives as these chunks. HTTP keeps them apart, so the
/// client reads each on its own.
async fn streaming(chunks: Vec<Vec<u8>>) -> JsonRpcClient {
    let app = Router::new().route(
        "/",
        post(move || {
            let chunks = chunks.clone().into_iter();
            let body =
                stream::iter(chunks.map(|chunk| Ok::<_, std::io::Error>(Bytes::from(chunk))));
            async move {
                (
                    [(CONTENT_TYPE, "text/event-stream; charset=utf-8")],
                    Body::from_stream(body),
                )
            }
        }),
    );
    JsonRpcClient::new(serve(app).await)
}

/// The frame of a status update that says `text`.
fn status(state: &str, text: &str) -> String {
    let update = json!({
        "taskId": "t1",
        "contextId": "c1",
        "status": {
            "state": state,
            "message": { "messageId": "m", "role": "ROLE_AGENT", "parts": [{ "text": text }] },
        },
    });
    json!({ "jsonrpc": "2.0", "id": 1, "result": { "statusUpdate": update } }).to_string()
}

/// Everything the subscription says, as `(event id, text)`.
async fn said(client: &JsonRpcClient) -> Vec<(Option<u64>, String)> {
    let mut updates = client.subscribe_to_task("t1", None, None).await.unwrap();
    let mut said = Vec::new();
    while let Some(event) = updates.next().await {
        let event = event.expect("every frame is readable");
        let StreamItem::StatusUpdate(update) = event.item else {
            panic!("only status updates are sent");
        };
        let message = update.status.message.into_option().unwrap();
        let text = message.parts[0].get_text().unwrap().to_string();
        said.push((event.event_id, text));
    }
    said
}

/// The three line endings an event stream may use. The official Python server
/// writes `\r\n`, and none of its frames were delivered until the connection
/// closed, when all of them were read as one and could not be parsed.
#[tokio::test]
async fn a_stream_is_read_whichever_line_ending_frames_it() {
    for ending in ["\n", "\r\n", "\r"] {
        let frames = format!(
            ": ping{ending}{ending}\
             data: {}{ending}{ending}\
             event: message{ending}id: 7{ending}data:{}{ending}{ending}",
            status("TASK_STATE_WORKING", "one"),
            status("TASK_STATE_COMPLETED", "two"),
        );
        // Whole, and a byte at a time: an ending may be split like anything else.
        for size in [frames.len(), 1] {
            let chunks = frames.as_bytes().chunks(size).map(<[u8]>::to_vec).collect();
            assert_eq!(
                said(&streaming(chunks).await).await,
                [(None, "one".to_string()), (Some(7), "two".to_string())],
                "{ending:?} in chunks of {size}"
            );
        }
    }
}

/// An update is delivered when its frame ends, not when the next one starts or
/// the stream closes.
#[tokio::test]
async fn an_update_is_delivered_as_soon_as_its_frame_is_complete() {
    let frame = format!("data: {}\r\n\r\n", status("TASK_STATE_WORKING", "thinking"));
    let app = Router::new().route(
        "/",
        post(move || {
            let first = stream::once(async move { Ok::<_, std::io::Error>(Bytes::from(frame)) });
            async move {
                (
                    [(CONTENT_TYPE, "text/event-stream")],
                    Body::from_stream(first.chain(stream::pending())),
                )
            }
        }),
    );
    let client = JsonRpcClient::new(serve(app).await);
    let mut updates = client.subscribe_to_task("t1", None, None).await.unwrap();
    let event = tokio::time::timeout(Duration::from_secs(5), updates.next())
        .await
        .expect("the frame is complete, so the update is due")
        .unwrap()
        .unwrap();
    assert!(matches!(event.item, StreamItem::StatusUpdate(_)));
}

/// A chunk ends where the network says, which is as likely inside a character
/// as between two. Decoding each chunk on its own turned both halves into
/// replacement characters.
#[tokio::test]
async fn a_character_split_between_two_chunks_is_read_whole() {
    let text = "blåbærsyltetøy 🫐";
    let frame = format!("data: {}\n\n", status("TASK_STATE_COMPLETED", text));
    let bytes = frame.as_bytes();
    for at in 1..bytes.len() {
        if frame.is_char_boundary(at) {
            continue;
        }
        let chunks = vec![bytes[..at].to_vec(), bytes[at..].to_vec()];
        assert_eq!(
            said(&streaming(chunks).await).await,
            [(None, text.to_string())],
            "split at byte {at}"
        );
    }
}

/// A card's interface can name a tenant, and every request to that interface
/// has to carry it: it is how one endpoint serves several agents (§8.3.2).
#[tokio::test]
async fn a_tenant_the_card_names_is_sent_with_every_request() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = seen.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let card = json!({
        "name": "one of several",
        "supportedInterfaces": [{
            "url": format!("{base}/"),
            "protocolBinding": "JSONRPC",
            "protocolVersion": "1.0",
            "tenant": "acme",
        }],
    });
    let app = Router::new()
        .route(
            "/.well-known/agent-card.json",
            get(move || async move { Json(card) }),
        )
        .route(
            "/",
            post(move |body: Bytes| {
                let request: Value = serde_json::from_slice(&body).unwrap();
                let method = request["method"].as_str().unwrap().to_string();
                record
                    .lock()
                    .unwrap()
                    .push((method.clone(), request["params"]["tenant"].clone()));
                async move {
                    result(
                        &request,
                        match method.as_str() {
                            "SendMessage" => json!({ "task": task("TASK_STATE_COMPLETED") }),
                            "ListTasks" => json!({ "tasks": [] }),
                            _ => task("TASK_STATE_COMPLETED"),
                        },
                    )
                }
            }),
        );
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = auto_connect(&base).await.unwrap();
    client
        .send_task_message(None, &hello(), None, None, SendCompletion::WhenSettled)
        .await
        .unwrap();
    client.get_task("t1", None).await.unwrap();
    client
        .list_tasks(&ListTasksParams::default())
        .await
        .unwrap();
    client.cancel_task("t1").await.unwrap();
    let _ = client.subscribe_to_task("t1", None, None).await;

    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 5, "{seen:?}");
    for (method, tenant) in seen.iter() {
        assert_eq!(tenant, "acme", "{method}");
    }
}

/// An agent may answer a message with a message and make no task (§3.1.1).
/// That is a finished exchange, and the answer is what the caller asked for;
/// it used to be thrown away and reported as an internal error.
#[tokio::test]
async fn an_answer_that_is_a_message_reaches_the_caller() {
    let app = Router::new().route(
        "/",
        post(|body: Bytes| async move {
            let request: Value = serde_json::from_slice(&body).unwrap();
            result(
                &request,
                json!({ "message": {
                    "messageId": "r1",
                    "contextId": "c1",
                    "role": "ROLE_AGENT",
                    "parts": [{ "text": "hello yourself" }],
                }}),
            )
        }),
    );
    let client = JsonRpcClient::new(serve(app).await);
    let answer = client
        .send_task_message(None, &hello(), None, None, SendCompletion::WhenSettled)
        .await
        .unwrap();

    assert_eq!(answer.status.state, TaskState::Completed);
    let message = answer.status.message.as_option().unwrap();
    assert_eq!(message.parts[0].get_text(), Some("hello yourself"));
    assert_eq!(answer.context_id, "c1", "the conversation can go on");
    assert_eq!(answer.id, "", "the agent has no task to ask about");
}

/// Deleting a webhook has nothing to answer with, and the official server says
/// so with `null`. That was read as a response without a result, so a delete
/// that worked was reported as one that had not.
#[tokio::test]
async fn a_null_result_is_success_where_there_is_nothing_to_return() {
    let app = Router::new().route(
        "/",
        post(|body: Bytes| async move {
            let request: Value = serde_json::from_slice(&body).unwrap();
            result(&request, Value::Null)
        }),
    );
    let client = JsonRpcClient::new(serve(app).await);
    client
        .delete_push_notification_config("t1", "main")
        .await
        .expect("null is the answer of a delete that worked");
    // And is still no task.
    let error = client.get_task("t1", None).await.unwrap_err();
    assert!(matches!(error, A2AError::Internal(_)), "{error:?}");
}

/// A refusal from something in front of the agent is not JSON-RPC. The status
/// is the part that says what to do about it.
#[tokio::test]
async fn a_refusal_that_is_not_json_rpc_keeps_its_status() {
    let app = Router::new().route(
        "/",
        post(|| async { (StatusCode::UNAUTHORIZED, "no token, no service") }),
    );
    let client = JsonRpcClient::new(serve(app).await);
    let error = client.get_task("t1", None).await.unwrap_err();
    assert!(matches!(error, A2AError::Internal(_)), "{error:?}");
    let said = error.to_string();
    assert!(
        said.contains("401") && said.contains("no token, no service"),
        "{said}"
    );
}

/// An agent that takes the connection and never answers does not hold a client
/// for good. A JSON-RPC subscription waited as long as the agent did.
#[tokio::test]
async fn an_agent_that_does_not_answer_is_given_up() {
    // The system takes connections for a listener that never does.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let clients: [Box<dyn Transport>; 2] = [
        Box::new(HttpClient::new(base.clone()).with_timeout(1)),
        Box::new(JsonRpcClient::new(base).with_timeout(1)),
    ];
    for client in clients {
        let protocol = client.protocol();
        let asking = client.get_task("t1", None);
        let answer = tokio::time::timeout(Duration::from_secs(5), asking).await;
        assert!(matches!(answer, Ok(Err(_))), "{protocol}: {answer:?}");

        let opening = client.subscribe_to_task("t1", None, None);
        let opened = tokio::time::timeout(Duration::from_secs(5), opening).await;
        let why = match opened {
            Ok(Err(error)) => error.to_string(),
            Ok(Ok(_)) => panic!("{protocol} opened a stream"),
            Err(_) => panic!("{protocol} is still waiting"),
        };
        assert!(why.contains("timeout"), "{protocol}: {why}");
    }
}

/// Answered in time, a subscription lasts as long as its task.
#[tokio::test]
async fn a_subscription_outlasts_the_request_timeout() {
    let agent = Router::new().route(
        "/",
        post(|body: Bytes| async move {
            let request: Value = serde_json::from_slice(&body).unwrap();
            let frame = move |payload: Value| {
                let response = json!({ "jsonrpc": "2.0", "id": request["id"], "result": payload });
                Ok::<_, std::io::Error>(format!("data: {response}\r\n\r\n"))
            };
            let working = frame(json!({ "task": task("TASK_STATE_WORKING") }));
            let completed = frame(json!({ "task": task("TASK_STATE_COMPLETED") }));
            let late = stream::once(async {
                tokio::time::sleep(Duration::from_millis(1500)).await;
                completed
            });
            let events = stream::iter([working]).chain(late);
            (
                [(CONTENT_TYPE, "text/event-stream")],
                Body::from_stream(events),
            )
        }),
    );
    let client = JsonRpcClient::new(serve(agent).await).with_timeout(1);
    let events = client.subscribe_to_task("t1", None, None).await.unwrap();
    let states: Vec<_> = events
        .map(|event| match event.unwrap().item {
            StreamItem::Task(task) => task.status.state,
            other => panic!("{other:?}"),
        })
        .collect()
        .await;
    assert_eq!(states, [TaskState::Working, TaskState::Completed]);
}
