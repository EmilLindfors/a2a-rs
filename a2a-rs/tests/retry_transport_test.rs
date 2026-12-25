//! Unit tests for the resilient streaming core (`subscribe_resilient` /
//! `RetryingTransport`) against a scripted fake [`Transport`].

#![cfg(feature = "client")]

use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use futures::{Stream, StreamExt};

use a2a_rs::domain::{
    A2AError, ListTasksParams, ListTasksResult, Message, RetryPolicy, SendCompletion, Task,
    TaskPushNotificationConfig, TaskState, TaskStatus, TaskStatusUpdateEvent,
};
use a2a_rs::port::{StreamEvent, StreamItem, Transport};
use a2a_rs::subscribe_resilient;

type EventStream = Pin<Box<dyn Stream<Item = Result<StreamEvent, A2AError>> + Send>>;
/// One successful subscribe yields these events; a `None` script entry makes the
/// subscribe call itself fail (a connection error).
type Script = Vec<Result<StreamEvent, A2AError>>;

#[derive(Default)]
struct FakeInner {
    scripts: Mutex<VecDeque<Option<Script>>>,
    calls: Mutex<u32>,
    seen_resume: Mutex<Vec<Option<String>>>,
    /// What the agent says to a subscription there is no script for.
    refusal: Option<fn() -> A2AError>,
    /// What `get_task` finds.
    task: Option<Task>,
    /// Leave a stream open once its script has run, as an agent does that is
    /// still waiting for something to say.
    hold_open: bool,
}

#[derive(Clone, Default)]
struct FakeTransport {
    inner: Arc<FakeInner>,
}

impl FakeTransport {
    fn with_scripts(scripts: Vec<Option<Script>>) -> Self {
        Self {
            inner: Arc::new(FakeInner {
                scripts: Mutex::new(scripts.into()),
                ..Default::default()
            }),
        }
    }
    /// An agent that turns every subscription down with `refusal`, once it has
    /// run `scripts`.
    fn refusing(scripts: Vec<Option<Script>>, refusal: fn() -> A2AError) -> Self {
        Self {
            inner: Arc::new(FakeInner {
                scripts: Mutex::new(scripts.into()),
                refusal: Some(refusal),
                ..Default::default()
            }),
        }
    }
    fn calls(&self) -> u32 {
        *self.inner.calls.lock().unwrap()
    }
    fn seen_resume(&self) -> Vec<Option<String>> {
        self.inner.seen_resume.lock().unwrap().clone()
    }
}

fn fast_policy(max_retries: u32) -> RetryPolicy {
    RetryPolicy {
        base_delay: Duration::from_millis(1),
        max_delay: Duration::from_millis(2),
        max_retries,
        jitter_ms: 0,
    }
}

fn working(id: u64) -> StreamEvent {
    StreamEvent::new(
        Some(id),
        StreamItem::StatusUpdate(TaskStatusUpdateEvent {
            task_id: "t".to_string(),
            context_id: "c".to_string(),
            kind: "status-update".to_string(),
            status: TaskStatus::new(TaskState::Working, None),
            metadata: None,
        }),
    )
}

fn terminal_task() -> StreamEvent {
    let task = Task::builder()
        .id("t".to_string())
        .status(TaskStatus::new(TaskState::Completed, None))
        .build();
    StreamEvent::untagged(StreamItem::Task(task))
}

#[async_trait]
impl Transport for FakeTransport {
    fn protocol(&self) -> &str {
        "FAKE"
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
        self.inner
            .task
            .clone()
            .ok_or_else(|| A2AError::Internal("connect failed".to_string()))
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
    async fn subscribe_to_task(
        &self,
        _task_id: &str,
        _history_length: Option<u32>,
        last_event_id: Option<&str>,
    ) -> Result<EventStream, A2AError> {
        *self.inner.calls.lock().unwrap() += 1;
        self.inner
            .seen_resume
            .lock()
            .unwrap()
            .push(last_event_id.map(|s| s.to_string()));
        let script = self.inner.scripts.lock().unwrap().pop_front();
        match (script, self.inner.refusal) {
            (Some(Some(script)), _) if self.inner.hold_open => Ok(Box::pin(
                futures::stream::iter(script).chain(futures::stream::pending()),
            )),
            (Some(Some(script)), _) => Ok(Box::pin(futures::stream::iter(script))),
            (None, Some(refusal)) => Err(refusal()),
            _ => Err(A2AError::Internal("connect failed".to_string())),
        }
    }
}

/// The core retries failed connects with backoff, then forwards events from the
/// first successful connect and ends on the terminal task.
#[tokio::test]
async fn retries_then_succeeds() {
    let fake = FakeTransport::with_scripts(vec![None, None, Some(vec![Ok(terminal_task())])]);
    let mut stream = subscribe_resilient(Arc::new(fake.clone()), "t", None, None, fast_policy(5));

    let items: Vec<_> = collect(&mut stream).await;
    assert_eq!(items.len(), 1, "one terminal event");
    assert!(matches!(items[0], StreamItem::Task(_)));
    assert_eq!(fake.calls(), 3, "two failures + one success");
}

/// After `max_retries` consecutive failed connects the stream yields a final
/// error and ends.
#[tokio::test]
async fn gives_up_after_max_retries() {
    let fake = FakeTransport::with_scripts(vec![None, None, None, None, None]);
    let mut stream = subscribe_resilient(Arc::new(fake.clone()), "t", None, None, fast_policy(2));

    let mut last = None;
    while let Some(item) = stream.next().await {
        last = Some(item);
    }
    assert!(matches!(last, Some(Err(_))), "ends with an error item");
    // attempt 0 (initial) + retries 1,2 = 3 connects, then attempt 3 > 2 gives up.
    assert_eq!(fake.calls(), 3);
}

/// On reconnect the core echoes the last observed event id as `Last-Event-ID`.
#[tokio::test]
async fn reconnect_threads_last_event_id() {
    let fake = FakeTransport::with_scripts(vec![
        Some(vec![Ok(working(5))]), // first connect: one event id 5, then ends
        Some(vec![Ok(terminal_task())]), // reconnect: terminal
    ]);
    let mut stream = subscribe_resilient(Arc::new(fake.clone()), "t", None, None, fast_policy(5));

    let items = collect(&mut stream).await;
    assert_eq!(items.len(), 2);
    assert!(matches!(items[0], StreamItem::StatusUpdate(_)));
    assert!(matches!(items[1], StreamItem::Task(_)));
    // First connect carries no resume id; the reconnect echoes id 5.
    assert_eq!(fake.seen_resume(), vec![None, Some("5".to_string())]);
}

fn not_found() -> A2AError {
    A2AError::TaskNotFound("t".to_string())
}

fn already_finished() -> A2AError {
    A2AError::UnsupportedOperation("t has already finished".to_string())
}

fn completed(id: u64) -> StreamEvent {
    let StreamItem::StatusUpdate(mut update) = working(id).item else {
        unreachable!()
    };
    update.status = TaskStatus::new(TaskState::Completed, None);
    StreamEvent::new(Some(id), StreamItem::StatusUpdate(update))
}

/// An agent that turns a subscription down would do so again. Asking fifteen
/// more times took two minutes, and what came back at the end was not the
/// agent's answer.
#[tokio::test]
async fn a_refusal_is_passed_on_and_not_retried() {
    let fake = FakeTransport::refusing(vec![], not_found);
    let items: Vec<_> =
        subscribe_resilient(Arc::new(fake.clone()), "t", None, None, fast_policy(5))
            .collect()
            .await;

    assert!(
        matches!(items[..], [Err(A2AError::TaskNotFound(_))]),
        "{items:?}"
    );
    assert_eq!(fake.calls(), 1);
}

/// ConnectRPC opens the stream first and refuses inside it.
#[tokio::test]
async fn a_refusal_inside_the_stream_is_passed_on_too() {
    let fake = FakeTransport::with_scripts(vec![Some(vec![Err(not_found())])]);
    let items: Vec<_> =
        subscribe_resilient(Arc::new(fake.clone()), "t", None, None, fast_policy(5))
            .collect()
            .await;

    assert!(
        matches!(items[..], [Err(A2AError::TaskNotFound(_))]),
        "{items:?}"
    );
    assert_eq!(fake.calls(), 1);
}

#[tokio::test]
async fn giving_up_says_what_went_wrong() {
    let fake = FakeTransport::with_scripts(vec![]);
    let items: Vec<_> = subscribe_resilient(Arc::new(fake), "t", None, None, fast_policy(2))
        .collect()
        .await;

    let [Err(error)] = &items[..] else {
        panic!("{items:?}")
    };
    assert!(error.to_string().contains("connect failed"), "{error}");
}

/// The specification has an agent refuse a subscription to a task that has
/// finished, so a task that does while the client is reconnecting ends with a
/// refusal. The client asked to hear how it ends.
#[tokio::test]
async fn a_task_that_finished_during_the_gap_is_fetched() {
    let StreamItem::Task(task) = terminal_task().item else {
        unreachable!()
    };
    let mut fake = FakeTransport::refusing(vec![Some(vec![Ok(working(5))])], already_finished);
    Arc::get_mut(&mut fake.inner).unwrap().task = Some(task);

    let items: Vec<_> =
        subscribe_resilient(Arc::new(fake.clone()), "t", None, None, fast_policy(5))
            .collect()
            .await;
    let [Ok(first), Ok(last)] = &items[..] else {
        panic!("{items:?}")
    };
    assert_eq!(first.event_id, Some(5));
    assert!(matches!(last.item, StreamItem::Task(_)));
    assert_eq!(fake.calls(), 2);
}

/// A task that had finished before anyone subscribed is a caller's mistake, not
/// a gap, and is refused as it is without a retry policy.
#[tokio::test]
async fn a_task_that_had_already_finished_is_a_refusal() {
    let fake = FakeTransport::refusing(vec![], already_finished);
    let items: Vec<_> = subscribe_resilient(Arc::new(fake), "t", None, None, fast_policy(5))
        .collect()
        .await;
    assert!(
        matches!(items[..], [Err(A2AError::UnsupportedOperation(_))]),
        "{items:?}"
    );
}

/// A resumed stream opens with the task as it is now and goes on with what the
/// client missed. When the task had finished meanwhile the snapshot was taken
/// for the end, and everything after it was lost.
#[tokio::test]
async fn what_a_finished_task_sent_during_the_gap_is_delivered() {
    let fake = FakeTransport::with_scripts(vec![
        Some(vec![Ok(working(5))]),
        Some(vec![Ok(terminal_task()), Ok(working(6)), Ok(completed(7))]),
    ]);
    let ids: Vec<_> = subscribe_resilient(Arc::new(fake.clone()), "t", None, None, fast_policy(5))
        .map(|event| event.unwrap().event_id)
        .collect()
        .await;
    assert_eq!(ids, [Some(5), None, Some(6), Some(7)]);
    assert_eq!(fake.calls(), 2, "the task is over, so nothing reconnects");
}

/// An agent with nothing to replay may leave the stream open. The task is over
/// all the same.
#[tokio::test(start_paused = true)]
async fn a_finished_task_ends_the_stream_even_if_the_agent_does_not() {
    let mut fake = FakeTransport::with_scripts(vec![Some(vec![Ok(terminal_task())])]);
    Arc::get_mut(&mut fake.inner).unwrap().hold_open = true;

    let events = subscribe_resilient(Arc::new(fake), "t", None, Some(5), fast_policy(5)).count();
    let count = tokio::time::timeout(Duration::from_secs(60), events)
        .await
        .expect("the stream ends");
    assert_eq!(count, 1);
}

/// A connection that has died without a word looks like an agent that has
/// nothing to say. Asking again is right for both, and is not a failure: this
/// policy allows none.
#[tokio::test(start_paused = true)]
async fn a_connection_that_has_gone_quiet_is_opened_again() {
    let transport = FakeTransport {
        inner: Arc::new(FakeInner {
            scripts: Mutex::new(
                vec![
                    Some(vec![Ok(working(1))]),
                    Some(vec![]),
                    Some(vec![]),
                    Some(vec![Ok(terminal_task())]),
                ]
                .into(),
            ),
            hold_open: true,
            ..Default::default()
        }),
    };
    let mut stream =
        subscribe_resilient(Arc::new(transport.clone()), "t", None, None, fast_policy(0));

    let hour = Duration::from_secs(60 * 60);
    let items = tokio::time::timeout(hour, collect(&mut stream))
        .await
        .expect("the subscription went on listening to a dead connection");

    assert_eq!(items.len(), 2);
    let resumed_from = Some("1".to_string());
    assert_eq!(
        transport.seen_resume(),
        [
            None,
            resumed_from.clone(),
            resumed_from.clone(),
            resumed_from
        ]
    );
}

async fn collect(stream: &mut EventStream) -> Vec<StreamItem> {
    let mut out = Vec::new();
    while let Some(item) = stream.next().await {
        match item {
            Ok(ev) => out.push(ev.item),
            Err(_) => break,
        }
    }
    out
}
