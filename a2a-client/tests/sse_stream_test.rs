//! What a browser gets from an SSE stream, and what the agent is asked for it.

#![cfg(feature = "axum-components")]

use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use a2a_client::WebA2AClient;
use a2a_client::components::{create_sse_stream, resume_sse_stream};
use a2a_rs::domain::{
    A2AError, ListTasksParams, ListTasksResult, Message, SendCompletion, Task,
    TaskPushNotificationConfig, TaskState, TaskStatus, TaskStatusUpdateEvent,
};
use a2a_rs::{StreamEvent, StreamItem, Transport};
use async_trait::async_trait;
use axum::http::{HeaderMap, HeaderValue};
use axum::response::IntoResponse;
use futures_util::{Stream, stream};

type Updates = Vec<Result<StreamEvent, A2AError>>;

/// An agent that answers a subscription with `updates`, once.
#[derive(Default)]
struct Agent {
    updates: Mutex<Updates>,
    /// The `Last-Event-ID` of each subscription.
    asked: Mutex<Vec<Option<String>>>,
    /// What it answers when it is asked for the task, one after the other.
    tasks: Mutex<VecDeque<Result<Task, A2AError>>>,
}

#[async_trait]
impl Transport for Agent {
    fn protocol(&self) -> &str {
        "TEST"
    }

    async fn subscribe_to_task(
        &self,
        _task_id: &str,
        _history_length: Option<u32>,
        last_event_id: Option<&str>,
    ) -> Result<Pin<Box<dyn Stream<Item = Result<StreamEvent, A2AError>> + Send>>, A2AError> {
        self.asked
            .lock()
            .unwrap()
            .push(last_event_id.map(str::to_owned));
        let updates = std::mem::take(&mut *self.updates.lock().unwrap());
        Ok(Box::pin(stream::iter(updates)))
    }

    async fn send_task_message(
        &self,
        _: Option<&str>,
        _: &Message,
        _: Option<&str>,
        _: Option<u32>,
        _: SendCompletion,
    ) -> Result<Task, A2AError> {
        unimplemented!()
    }

    async fn get_task(&self, _: &str, _: Option<u32>) -> Result<Task, A2AError> {
        let next = self.tasks.lock().unwrap().pop_front();
        next.expect("nobody asks for the task again")
    }

    async fn cancel_task(&self, _: &str) -> Result<Task, A2AError> {
        unimplemented!()
    }

    async fn set_task_push_notification(
        &self,
        _: &TaskPushNotificationConfig,
    ) -> Result<TaskPushNotificationConfig, A2AError> {
        unimplemented!()
    }

    async fn get_task_push_notification(
        &self,
        _: &str,
    ) -> Result<TaskPushNotificationConfig, A2AError> {
        unimplemented!()
    }

    async fn list_tasks(&self, _: &ListTasksParams) -> Result<ListTasksResult, A2AError> {
        unimplemented!()
    }

    async fn list_push_notification_configs(
        &self,
        _: &str,
    ) -> Result<Vec<TaskPushNotificationConfig>, A2AError> {
        unimplemented!()
    }

    async fn get_push_notification_config(
        &self,
        _: &str,
        _: &str,
    ) -> Result<TaskPushNotificationConfig, A2AError> {
        unimplemented!()
    }

    async fn delete_push_notification_config(&self, _: &str, _: &str) -> Result<(), A2AError> {
        unimplemented!()
    }
}

fn agent(updates: Updates) -> (Arc<Agent>, Arc<WebA2AClient>) {
    let agent = Arc::new(Agent {
        updates: Mutex::new(updates),
        ..Agent::default()
    });
    let transport = agent.clone();
    (agent, Arc::new(WebA2AClient { transport }))
}

/// An agent that lets nobody subscribe.
fn agent_without_updates<const N: usize>(
    refusal: A2AError,
    tasks: [Result<Task, A2AError>; N],
) -> Arc<WebA2AClient> {
    let (agent, client) = agent(vec![Err(refusal)]);
    *agent.tasks.lock().unwrap() = tasks.into();
    client
}

fn task(state: TaskState) -> Task {
    let mut task = Task::new("t1".to_string(), "c1".to_string());
    task.status = TaskStatus::new(state, None).into();
    task
}

/// A task that is at work, and then done.
fn a_task() -> Updates {
    let done = TaskStatusUpdateEvent {
        task_id: "t1".to_string(),
        context_id: "c1".to_string(),
        status: TaskStatus::new(TaskState::Completed, None),
        kind: "status-update".to_string(),
        metadata: None,
    };
    vec![
        Ok(StreamEvent::new(
            None,
            StreamItem::Task(task(TaskState::Working)),
        )),
        Ok(StreamEvent::new(Some(8), StreamItem::StatusUpdate(done))),
    ]
}

/// The whole of what the browser receives: `(event, id, data)` for each event.
async fn received(response: impl IntoResponse) -> Vec<(String, String, serde_json::Value)> {
    let body = response.into_response().into_body();
    let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    let events = std::str::from_utf8(&body).unwrap().split_terminator("\n\n");
    // Comments are there to keep the connection open.
    let events = events.filter(|event| !event.starts_with(':'));
    let field = |event: &str, name: &str| {
        let line = event.lines().find_map(|line| line.strip_prefix(name));
        line.unwrap_or_default().trim().to_string()
    };
    let parsed = events.map(|event| {
        let data = serde_json::from_str(&field(event, "data:")).unwrap();
        (field(event, "event:"), field(event, "id:"), data)
    });
    parsed.collect()
}

#[tokio::test]
async fn each_update_is_an_event_of_its_kind() {
    let (agent, client) = agent(a_task());
    let events = received(create_sse_stream(client, "t1".to_string())).await;

    let [(first, no_id, task), (second, id, status)] = &events[..] else {
        panic!("{events:?}");
    };
    assert_eq!((first.as_str(), no_id.as_str()), ("task-update", ""));
    assert_eq!(task["status"]["state"], "TASK_STATE_WORKING");
    assert_eq!((second.as_str(), id.as_str()), ("task-status", "8"));
    assert_eq!(status["status"]["state"], "TASK_STATE_COMPLETED");
    assert_eq!(*agent.asked.lock().unwrap(), [None]);
}

/// An `EventSource` that has lost its connection says what it has got when it comes
/// back, and is not told that again.
#[tokio::test]
async fn a_browser_that_comes_back_goes_on_where_it_was() {
    for (header, asked) in [
        (Some("7"), Some("7")),
        // The first time there is nothing to say.
        (None, None),
        (Some("not one of ours"), None),
    ] {
        let (agent, client) = agent(a_task());
        let mut headers = HeaderMap::new();
        if let Some(id) = header {
            headers.insert("last-event-id", HeaderValue::from_static(id));
        }
        let events = received(resume_sse_stream(client, "t1".to_string(), &headers)).await;

        assert_eq!(events.len(), 2, "{events:?}");
        let asked = [asked.map(str::to_owned)];
        assert_eq!(*agent.asked.lock().unwrap(), asked, "{header:?}");
    }
}

/// A page cannot tell a stream that ended from one that was cut, and an `EventSource`
/// opens either again, for good if nobody tells it that there is no such task. The
/// page is somebody else's browser, so it is not told what the error says.
#[tokio::test]
async fn a_page_is_told_why_there_is_nothing_more() {
    let refusal = A2AError::TaskNotFound("t1 at http://10.0.0.7".to_string());
    let unread = A2AError::Internal("connection reset".to_string());
    let client = agent_without_updates(refusal, [Err(unread)]);
    let events = received(create_sse_stream(client, "t1".to_string())).await;

    let expected = serde_json::json!({"code": -32001, "message": "Task not found"});
    let expected = ("task-error".to_string(), String::new(), expected);
    assert_eq!(events, [expected]);
}

/// The task is often over by the time the page asks for it, and no agent lets anyone
/// subscribe to a finished task. The page gets the task all the same.
#[tokio::test]
async fn a_task_that_has_finished_is_shown() {
    for refusal in [
        A2AError::UnsupportedOperation("the task is finished".to_string()),
        // The Python SDK says so of a task that nobody is at work on.
        A2AError::TaskNotFound("t1".to_string()),
    ] {
        let client = agent_without_updates(refusal, [Ok(task(TaskState::Completed))]);
        let events = received(create_sse_stream(client, "t1".to_string())).await;

        let [(name, _, shown)] = &events[..] else {
            panic!("{events:?}");
        };
        assert_eq!(name, "task-update");
        assert_eq!(shown["status"]["state"], "TASK_STATE_COMPLETED");
    }
}

/// Streaming is something an agent may have. One without it is asked how the task
/// stands, and the page hears of it when that has changed.
#[tokio::test(start_paused = true)]
async fn an_agent_without_streaming_is_asked_again() {
    let no_streaming = A2AError::UnsupportedOperation("no streaming".to_string());
    let working = task(TaskState::Working);
    let tasks = [
        Ok(task(TaskState::Submitted)),
        Ok(working.clone()),
        Ok(working),
        Err(A2AError::Internal("connection reset".to_string())),
        Ok(task(TaskState::Completed)),
    ];
    let client = agent_without_updates(no_streaming, tasks);
    let start = tokio::time::Instant::now();
    let events = received(create_sse_stream(client, "t1".to_string())).await;

    let states: Vec<_> = events
        .iter()
        .map(|(name, _, task)| (name.as_str(), task["status"]["state"].as_str().unwrap()))
        .collect();
    let expected = ["SUBMITTED", "WORKING", "COMPLETED"].map(|state| format!("TASK_STATE_{state}"));
    let expected = expected
        .each_ref()
        .map(|state| ("task-update", state.as_str()));
    assert_eq!(states, expected);
    assert_eq!(start.elapsed(), Duration::from_secs(8));
}

/// An agent that has gone away is not asked for ever.
#[tokio::test(start_paused = true)]
async fn an_agent_that_is_gone_is_given_up_on() {
    let (agent, client) = agent(vec![Err(A2AError::UnsupportedOperation("no".to_string()))]);
    let gone = || Err(A2AError::Internal("connection refused".to_string()));
    let there = std::iter::once(Ok(task(TaskState::Working)));
    let tasks = there.chain(std::iter::repeat_with(gone).take(100));
    *agent.tasks.lock().unwrap() = tasks.collect();
    let events = received(create_sse_stream(client, "t1".to_string())).await;

    let names: Vec<_> = events.iter().map(|(name, _, _)| name.as_str()).collect();
    assert_eq!(names, ["task-update", "task-error"]);
    // The first failure, and the 15 retries of the default policy.
    assert_eq!(agent.tasks.lock().unwrap().len(), 100 - 16);
}
