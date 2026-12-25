//! `TaskService::subscribe` when there is nothing left to wait for.
//!
//! A subscription holds a live broadcast receiver, which parks for as long as
//! the server runs. Whatever does not end it on purpose leaves the caller
//! connected to a task that will never speak again, so every test here is about
//! an answer arriving at all.

#![cfg(feature = "server")]

use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;

use a2a_rs::adapter::business::ResponderMessageHandler;
use a2a_rs::adapter::streaming::InMemoryStreamingHandler;
use a2a_rs::adapter::{InMemoryTaskStorage, SimpleAgentInfo};
use a2a_rs::application::{TaskService, UpdateStream};
use a2a_rs::domain::{
    A2AError, Caller, ContextId, ListTasksParams, ListTasksResult, Message, Task, TaskId,
    TaskState, TaskStatus, TaskStatusUpdateEvent,
};
use a2a_rs::port::{AsyncStreamingHandler, AsyncTaskLifecycle, AsyncTaskQuery};

/// A store and a streaming backend that go with it.
#[derive(Clone)]
struct Agent {
    storage: InMemoryTaskStorage,
    streaming: InMemoryStreamingHandler,
    /// Finish a task as soon as it has been read.
    finishes_on_read: bool,
}

impl Agent {
    fn new() -> Self {
        Self {
            storage: InMemoryTaskStorage::new(),
            streaming: InMemoryStreamingHandler::new(),
            finishes_on_read: false,
        }
    }

    fn service(&self) -> TaskService {
        let push = self.storage.push_notifier();
        TaskService::new(
            ResponderMessageHandler::echo(
                self.storage.clone(),
                self.streaming.clone(),
                push.clone(),
            ),
            self.clone(),
            self.storage.clone(),
            SimpleAgentInfo::new("subscribe".to_string(), "http://localhost".to_string()),
            self.streaming.clone(),
            push,
        )
    }

    /// A task that is being worked on, and nothing said about it yet.
    async fn working_task(&self, id: &str) {
        let id = id.parse().unwrap();
        self.storage
            .create(&id, &"ctx".parse().unwrap())
            .await
            .unwrap();
        self.set(&id, TaskState::Working).await;
    }

    async fn set(&self, id: &TaskId, state: TaskState) {
        self.storage.update_status(id, state, None).await.unwrap();
    }

    async fn announce(&self, id: &TaskId, state: TaskState) {
        let update = TaskStatusUpdateEvent {
            task_id: id.to_string(),
            context_id: "ctx".to_string(),
            kind: "status-update".to_string(),
            status: TaskStatus::new(state, None),
            metadata: None,
        };
        self.streaming
            .broadcast_status_update(id.as_str(), update)
            .await
            .unwrap();
    }
}

#[async_trait]
impl AsyncTaskLifecycle for Agent {
    async fn create(&self, id: &TaskId, context_id: &ContextId) -> Result<Task, A2AError> {
        self.storage.create(id, context_id).await
    }

    async fn get(&self, id: &TaskId, history_length: Option<u32>) -> Result<Task, A2AError> {
        let task = self.storage.get(id, history_length).await?;
        if self.finishes_on_read {
            self.set(id, TaskState::Completed).await;
            self.announce(id, TaskState::Completed).await;
        }
        Ok(task)
    }

    async fn update_status(
        &self,
        id: &TaskId,
        state: TaskState,
        message: Option<Message>,
    ) -> Result<Task, A2AError> {
        self.storage.update_status(id, state, message).await
    }

    async fn cancel(&self, id: &TaskId) -> Result<Task, A2AError> {
        self.storage.cancel(id).await
    }

    async fn exists(&self, id: &TaskId) -> Result<bool, A2AError> {
        self.storage.exists(id).await
    }

    async fn authorize_context(
        &self,
        context_id: &ContextId,
        caller: Caller<'_>,
    ) -> Result<(), A2AError> {
        self.storage.authorize_context(context_id, caller).await
    }

    async fn enter_context(
        &self,
        context_id: &ContextId,
        caller: Caller<'_>,
    ) -> Result<(), A2AError> {
        self.storage.enter_context(context_id, caller).await
    }
}

#[async_trait]
impl AsyncTaskQuery for Agent {
    async fn list(
        &self,
        params: &ListTasksParams,
        caller: Caller<'_>,
    ) -> Result<ListTasksResult, A2AError> {
        self.storage.list(params, caller).await
    }
}

/// The ids of everything `updates` has to say, which it has to finish saying.
async fn to_the_end(updates: UpdateStream) -> Vec<u64> {
    let ids = updates.map(|event| event.unwrap().id).collect();
    tokio::time::timeout(Duration::from_secs(2), ids)
        .await
        .expect("the stream has to end")
}

/// The specification's answer is `TaskNotFoundError`. The subscription opened
/// instead and said nothing for as long as the client cared to wait, so a wrong
/// id looked like a slow agent.
#[tokio::test]
async fn an_unknown_task_is_not_found() {
    for from in [None, Some(3)] {
        let result = Agent::new()
            .service()
            .subscribe("nobody", from, Caller::Anonymous)
            .await;
        assert!(
            matches!(result, Err(A2AError::TaskNotFound(_))),
            "resuming from {from:?} gave {:?}",
            result.map(|(task, _)| task)
        );
    }
}

/// A client resumes on a task that finished while it was away, and gets what it
/// missed.
#[tokio::test]
async fn resuming_on_a_finished_task_replays_and_ends() {
    let agent = Agent::new();
    agent.working_task("t1").await;
    let id = "t1".parse().unwrap();
    agent.announce(&id, TaskState::Working).await;
    agent.set(&id, TaskState::Completed).await;
    agent.announce(&id, TaskState::Completed).await;

    let (_, updates) = agent
        .service()
        .subscribe("t1", Some(1), Caller::Anonymous)
        .await
        .unwrap();
    assert_eq!(to_the_end(updates).await, [2]);
}

/// After a restart without a durable log there is nothing to replay, and so
/// nothing that would have ended the stream.
#[tokio::test]
async fn resuming_on_a_finished_task_without_a_log_ends() {
    let agent = Agent::new();
    agent.working_task("t1").await;
    agent
        .set(&"t1".parse().unwrap(), TaskState::Completed)
        .await;

    let (_, updates) = agent
        .service()
        .subscribe("t1", Some(7), Caller::Anonymous)
        .await
        .unwrap();
    assert!(to_the_end(updates).await.is_empty());
}

/// The task is read and the stream opened in two steps, and an agent at work
/// can finish between them. Reading first meant that nobody heard: the task was
/// seen working, and its end was announced before anyone was listening.
#[tokio::test]
async fn a_task_that_finishes_while_the_subscription_opens_ends_it() {
    let mut agent = Agent::new();
    agent.working_task("t1").await;
    agent.finishes_on_read = true;

    let (_, updates) = agent
        .service()
        .subscribe("t1", None, Caller::Anonymous)
        .await
        .unwrap();
    assert_eq!(to_the_end(updates).await.len(), 1);
}
