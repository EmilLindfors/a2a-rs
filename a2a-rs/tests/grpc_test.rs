//! gRPC, the specification's third binding, over a real socket.
//!
//! [`HttpServer`] answers it at the address where it answers ConnectRPC, and
//! [`HttpClient::grpc`] speaks it. What goes over the wire is the same service in
//! the same messages, so what is left to prove is that every operation gets
//! through, that a stream does, and that an error arrives as the error it was.

#![cfg(all(feature = "http-client", feature = "http-server"))]

mod common;

use std::time::Duration;

use common::TestBusinessHandler;
use futures::StreamExt;

use a2a_rs::adapter::{
    BearerTokenAuthenticator, ConnectRpcAdapter, Credential, HttpClient, HttpServer,
    SimpleAgentInfo,
};
use a2a_rs::domain::generated::{A2aServiceClient, GetTaskRequest};
use a2a_rs::domain::{
    A2AError, AgentCard, AgentInterface, ListTasksParams, Message, PROTOCOL_BINDING_GRPC,
    SendCompletion, TaskPushNotificationConfig, TaskState, TaskStatus, TaskStatusUpdateEvent,
};
use a2a_rs::port::{AsyncStreamingHandler, AsyncTaskLifecycle};
use a2a_rs::{StreamItem, Transport};

const TASK: &str = "task-grpc";

/// Serve `handler` on a free port, and say where as an agent card's gRPC
/// interface often does: without a scheme.
async fn serve(handler: &TestBusinessHandler) -> String {
    let card = SimpleAgentInfo::new("grpc".to_string(), "http://localhost".to_string());
    let adapter = ConnectRpcAdapter::with_handler(handler.clone(), card.clone())
        .with_streaming_handler(handler.clone());
    let server = HttpServer::new(adapter, card, String::new());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move { server.serve_on(listener).await.unwrap() });
    address
}

async fn finished_task(client: &dyn Transport) {
    let message = Message::user_text("hello".to_string(), "m1".to_string());
    let task = client
        .send_task_message(
            Some(TASK),
            &message,
            None,
            None,
            SendCompletion::WhenSettled,
        )
        .await
        .unwrap();
    assert_eq!(task.id, TASK);
    assert_eq!(task.status.state, TaskState::Completed);
    let answer = task.history.last().unwrap().parts[0].get_text().unwrap();
    assert!(answer.contains("hello"), "{answer}");
}

#[tokio::test]
async fn every_operation_gets_through() {
    let client = HttpClient::grpc(serve(&TestBusinessHandler::new()).await, None).unwrap();
    assert_eq!(client.protocol(), PROTOCOL_BINDING_GRPC);

    finished_task(&client).await;
    assert_eq!(client.get_task(TASK, None).await.unwrap().id, TASK);
    let listed = client
        .list_tasks(&ListTasksParams::default())
        .await
        .unwrap();
    assert_eq!(listed.tasks.len(), 1);

    let config = TaskPushNotificationConfig {
        task_id: TASK.to_string(),
        id: "hook".to_string(),
        url: "https://example.com/hook".to_string(),
        ..Default::default()
    };
    client.set_task_push_notification(&config).await.unwrap();
    let got = client.get_push_notification_config(TASK, "hook").await;
    assert_eq!(got.unwrap().url, config.url);
    let all = client.list_push_notification_configs(TASK).await.unwrap();
    assert_eq!(all.len(), 1);
    client
        .delete_push_notification_config(TASK, "hook")
        .await
        .unwrap();
    let all = client.list_push_notification_configs(TASK).await.unwrap();
    assert!(all.is_empty());
}

#[tokio::test]
async fn a_subscription_carries_the_updates_and_ends_with_the_task() {
    let handler = TestBusinessHandler::new();
    let client = HttpClient::grpc(serve(&handler).await, None).unwrap();
    let id = TASK.parse().unwrap();
    let storage = handler.storage();
    storage.create(&id, &"ctx".parse().unwrap()).await.unwrap();
    storage
        .update_status(&id, TaskState::Working, None)
        .await
        .unwrap();

    let mut stream = client.subscribe_to_task(TASK, None, None).await.unwrap();
    let first = stream.next().await.unwrap().unwrap();
    assert!(matches!(first.item, StreamItem::Task(task) if task.id == TASK));

    let done = TaskStatusUpdateEvent {
        task_id: TASK.to_string(),
        context_id: "ctx".to_string(),
        kind: "status-update".to_string(),
        status: TaskStatus::new(TaskState::Completed, None),
        metadata: None,
    };
    handler.broadcast_status_update(TASK, done).await.unwrap();
    let rest = tokio::time::timeout(Duration::from_secs(5), stream.collect::<Vec<_>>());
    let rest = rest.await.expect("the stream ends with the task");
    let [Ok(last)] = &rest[..] else {
        panic!("expected the one update, got {rest:?}");
    };
    assert!(matches!(
        &last.item,
        StreamItem::StatusUpdate(update) if update.status.state == TaskState::Completed
    ));
}

/// gRPC has one status for most of the protocol's errors, so what is told apart
/// here is told apart by the reason that comes with it.
#[tokio::test]
async fn a_refusal_is_the_error_the_agent_made() {
    let client = HttpClient::grpc(serve(&TestBusinessHandler::new()).await, None).unwrap();
    finished_task(&client).await;

    let missing = client.get_task("nowhere", None).await;
    assert!(
        matches!(missing, Err(A2AError::TaskNotFound(_))),
        "{missing:?}"
    );
    let canceled = client.cancel_task(TASK).await;
    assert!(
        matches!(canceled, Err(A2AError::TaskNotCancelable(_))),
        "{canceled:?}"
    );

    // In a stream there is no answer to put it in. It comes at the end instead.
    let refusal = match client.subscribe_to_task(TASK, None, None).await {
        Ok(mut stream) => stream.next().await.expect("an empty stream").unwrap_err(),
        Err(refusal) => refusal,
    };
    assert!(
        matches!(refusal, A2AError::UnsupportedOperation(_)),
        "{refusal:?}"
    );
}

/// The specification (§10.6) has every A2A error name itself in an `ErrorInfo`,
/// and a client of another SDK goes by nothing else.
#[tokio::test]
async fn an_error_names_itself_the_way_the_specification_says() {
    let address = serve(&TestBusinessHandler::new()).await;
    let config =
        connectrpc::client::ClientConfig::new(format!("http://{address}").parse().unwrap())
            .with_protocol(connectrpc::Protocol::Grpc);
    let transport = connectrpc::client::HttpClient::plaintext_http2_only();
    let request = GetTaskRequest {
        id: "nowhere".to_string(),
        ..Default::default()
    };

    let error = A2aServiceClient::new(transport, config)
        .get_task(request)
        .await
        .expect_err("there is no such task");
    assert_eq!(error.code, connectrpc::ErrorCode::NotFound);
    let info = error
        .details
        .iter()
        .find(|detail| detail.type_url.ends_with("google.rpc.ErrorInfo"))
        .and_then(|detail| detail.value.as_deref())
        .expect("an ErrorInfo");
    let info = base64::Engine::decode(&base64::engine::general_purpose::STANDARD_NO_PAD, info);
    // `reason` is the message's field 1 and `domain` its field 2, each with its
    // length in front.
    assert_eq!(
        info.unwrap(),
        b"\x0a\x0eTASK_NOT_FOUND\x12\x10a2a-protocol.org"
    );
}

/// An agent of another SDK may have gRPC and nothing else we speak.
#[tokio::test]
async fn a_card_that_offers_only_grpc_is_enough() {
    let handler = TestBusinessHandler::new();
    let card = AgentCard {
        supported_interfaces: vec![AgentInterface {
            url: serve(&handler).await,
            protocol_binding: "GRPC".to_string(),
            protocol_version: "1.0".to_string(),
            ..Default::default()
        }],
        ..Default::default()
    };
    let client = a2a_rs::default_registry().negotiate(&card).await.unwrap();
    assert_eq!(client.protocol(), "GRPC");
    finished_task(client.as_ref()).await;
}

#[tokio::test]
async fn a_token_goes_along() {
    let card = SimpleAgentInfo::new("guarded".to_string(), "http://localhost".to_string());
    let adapter = ConnectRpcAdapter::with_handler(TestBusinessHandler::new(), card.clone());
    let auth = BearerTokenAuthenticator::new(vec![Credential::new("alice", "secret").unwrap()]);
    let server = HttpServer::with_auth(adapter, card, String::new(), auth);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move { server.serve_on(listener).await.unwrap() });

    let known = HttpClient::grpc(address.clone(), Some("secret".to_string())).unwrap();
    finished_task(&known).await;
    let stranger = HttpClient::grpc(address, None).unwrap();
    let refused = stranger.get_task(TASK, None).await.unwrap_err();
    assert!(refused.to_string().contains("401"), "{refused}");
}
