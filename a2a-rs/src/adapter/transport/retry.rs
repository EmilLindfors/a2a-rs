//! Resilient streaming over the [`Transport`] port: reconnect with exponential
//! backoff and resume via `Last-Event-ID`.
//!
//! This is the one place backoff lives. [`subscribe_resilient`] is the reusable
//! core — a free function that owns an `Arc<dyn Transport>` so the stream it
//! returns is `'static` and can re-subscribe after a disconnect, threading the
//! last observed event id back as `Last-Event-ID` so the server replays the gap.
//! [`RetryingTransport`] is a thin decorator that *is* a [`Transport`]: it passes
//! unary calls straight through and only wraps `subscribe_to_task`, so wrapping a
//! negotiated transport at the composition edge makes every existing call site
//! resilient with no signature change.
//!
//! # Spec note (A2A v1.0): this is an opt-in enhancement, not a spec feature
//!
//! The A2A protocol defines reconnection by re-issuing the subscribe call
//! (`SubscribeToTask`), which re-attaches from the task's *current* state; it
//! does **not** define `Last-Event-ID` gap-replay, and `SubscribeToTaskRequest`
//! has no resume field. The gap-free resumption here is an a2a-rs enhancement
//! built on the **W3C SSE-standard** `id:` field and `Last-Event-ID` header
//! (ConnectRPC, which has no `id:` field, carries the id in the update's
//! metadata for a client that asks — see the `resume` module):
//!
//! - **Interop is preserved.** Against a spec-compliant server that ignores
//!   `Last-Event-ID`, [`subscribe_resilient`] still reconnects via the spec's
//!   subscribe call and resumes from current state — it simply can't replay the
//!   gap. Against our own server it replays the missed tail.
//! - **It is not cross-SDK guaranteed.** Only an a2a-rs server honors our
//!   `Last-Event-ID`; do not assume gap-free resume against third-party agents.
//!
//! For a strictly spec-shaped single subscribe (no reconnection, no
//! `Last-Event-ID`), call [`Transport::subscribe_to_task`] directly with
//! `last_event_id = None` instead of using this module.

use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use futures::{Stream, StreamExt};

use crate::domain::core::task::TaskStateExt;
use crate::domain::error::{INVALID_PARAMS, INVALID_REQUEST, METHOD_NOT_FOUND};
use crate::domain::{
    A2AError, ListTasksParams, ListTasksResult, Message, RetryPolicy, SendCompletion, Task,
    TaskPushNotificationConfig,
};
use crate::port::{StreamEvent, StreamItem, Transport};

type EventStream = Pin<Box<dyn Stream<Item = Result<StreamEvent, A2AError>> + Send>>;

/// How long to wait for the next missed update of a task that has finished.
/// They follow the task at once, so this is only ever spent on an agent that has
/// none and leaves the stream open.
const REPLAY_WAIT: Duration = Duration::from_secs(5);

/// How long an agent may say nothing before it is asked again.
///
/// A connection that died without a word, as when a computer slept or a router
/// forgot it, looks the same as an agent that has no news, and the ConnectRPC
/// client has no way to tell. Asking again costs one request and is right for both.
const SILENCE: Duration = Duration::from_secs(5 * 60);

/// Subscribe to a task's updates with automatic reconnect + backoff.
///
/// The returned stream forwards [`StreamEvent`]s until the task reaches a
/// terminal state, recording each event id along the way. On a disconnect (the
/// inner stream errors or ends without a terminal status) it sleeps per `policy`
/// and re-subscribes, passing the last seen id as `Last-Event-ID` so a resumable
/// server replays the missed tail. After `policy.max_retries` consecutive failed
/// reconnects it yields a final error, which says why the last one failed, and
/// ends.
///
/// It re-subscribes as well when it has heard nothing for five minutes, since the
/// connection may have died without a word. That does not count as a failure. The
/// agent's answer to it opens with the task as it is, so a task that is quiet for
/// long is seen unchanged now and then.
///
/// An agent that turns the subscription down is not asked again: its answer,
/// such as [`A2AError::TaskNotFound`], is the one error the stream yields.
///
/// If the task finished during a disconnect, the stream still ends with it. A
/// resumable server sends the finished task and then the updates that were
/// missed. Any other refuses to subscribe anyone to a finished task, and the
/// task is then fetched with [`Transport::get_task`].
pub fn subscribe_resilient(
    transport: Arc<dyn Transport>,
    task_id: impl Into<String>,
    history_length: Option<u32>,
    last_event_id: Option<u64>,
    policy: RetryPolicy,
) -> EventStream {
    let task_id = task_id.into();
    let subscription = Subscription {
        transport,
        seed: seed_for(&task_id),
        task_id,
        history_length,
        policy,
        last_event_id,
        started: last_event_id.is_some(),
        attempt: 0,
        failure: None,
        inner: None,
        finished: false,
        done: false,
    };
    Box::pin(futures::stream::unfold(
        subscription,
        |mut subscription| async move {
            let item = subscription.next().await?;
            Some((item, subscription))
        },
    ))
}

/// What one [`subscribe_resilient`] stream carries from item to item.
struct Subscription {
    transport: Arc<dyn Transport>,
    task_id: String,
    history_length: Option<u32>,
    policy: RetryPolicy,
    seed: u64,
    last_event_id: Option<u64>,
    /// Whether the agent has sent the caller anything about this task yet.
    started: bool,
    /// Failed attempts since it last did.
    attempt: u32,
    /// Why the last attempt failed.
    failure: Option<A2AError>,
    /// The connection, while there is one.
    inner: Option<EventStream>,
    /// The task is over, and all that is still to come is what was missed.
    finished: bool,
    done: bool,
}

impl Subscription {
    async fn next(&mut self) -> Option<Result<StreamEvent, A2AError>> {
        while !self.done {
            if self.attempt > self.policy.max_retries {
                return self.end(Err(self.gave_up()));
            }
            let failure = match self.receive().await {
                Ok(Some(event)) => return Some(Ok(event)),
                Ok(None) => {
                    self.inner = None;
                    continue;
                }
                Err(_) if self.finished => break,
                Err(failure) => failure,
            };
            self.inner = None;

            // Refused because the task has finished, which is news to a caller
            // that has been following it.
            let refused_as_finished = matches!(failure, A2AError::UnsupportedOperation(_))
                && (self.started || self.attempt > 0);
            let failure = if refused_as_finished {
                match self.fetch().await {
                    Ok(task) if is_terminal(&task.item) => return self.end(Ok(task)),
                    // It has not, so the refusal is about something else.
                    Ok(_) => failure,
                    Err(e) => e,
                }
            } else {
                failure
            };

            if is_refusal(&failure) {
                return self.end(Err(failure));
            }
            self.attempt += 1;
            self.failure = Some(failure);
        }
        None
    }

    /// The next event off the connection, opening one first if there is none.
    /// `None` is a connection that has been silent for too long to trust it.
    async fn receive(&mut self) -> Result<Option<StreamEvent>, A2AError> {
        let inner = match &mut self.inner {
            Some(inner) => inner,
            None => {
                if self.attempt > 0 {
                    let delay = self.policy.backoff(self.attempt, self.seed);
                    tokio::time::sleep(delay).await;
                }
                let resume = self.last_event_id.map(|n| n.to_string());
                let stream = self
                    .transport
                    .subscribe_to_task(&self.task_id, self.history_length, resume.as_deref())
                    .await?;
                self.inner.insert(stream)
            }
        };

        let wait = if self.finished { REPLAY_WAIT } else { SILENCE };
        let next = match tokio::time::timeout(wait, inner.next()).await {
            Ok(next) => next,
            Err(_) if self.finished => None,
            Err(_) => return Ok(None),
        };
        let event = next.unwrap_or_else(|| {
            Err(A2AError::Internal(
                "the stream ended before the task did".to_string(),
            ))
        })?;

        // Any progress resets the backoff counter.
        self.attempt = 0;
        self.started = true;
        self.last_event_id = event.event_id.or(self.last_event_id);
        if is_terminal(&event.item) {
            // A resumed stream opens with the task as it is now, and the updates
            // that led there come after it.
            let resumed = self.last_event_id.is_some();
            if resumed && matches!(event.item, StreamItem::Task(_)) {
                self.finished = true;
            } else {
                self.done = true;
            }
        }
        Ok(Some(event))
    }

    /// The task as the agent has it now.
    async fn fetch(&mut self) -> Result<StreamEvent, A2AError> {
        let task = self
            .transport
            .get_task(&self.task_id, self.history_length)
            .await?;
        Ok(StreamEvent::untagged(StreamItem::Task(task)))
    }

    /// Make `item` the last thing the caller hears.
    fn end(
        &mut self,
        item: Result<StreamEvent, A2AError>,
    ) -> Option<Result<StreamEvent, A2AError>> {
        self.done = true;
        Some(item)
    }

    fn gave_up(&self) -> A2AError {
        let retries = self.policy.max_retries;
        let cause = self.failure.as_ref().map(|e| format!(": {e}"));
        A2AError::Internal(format!(
            "subscription to '{}' failed after {retries} retries{}",
            self.task_id,
            cause.unwrap_or_default()
        ))
    }
}

/// Whether the agent turned the request down, in which case it would do so again.
///
/// Anything else is worth another try. A dropped connection, a timeout and a
/// proxy's 502 are all `Internal` by the time they get here, and so is a failure
/// inside the agent.
fn is_refusal(error: &A2AError) -> bool {
    match error {
        A2AError::Internal(_)
        | A2AError::Io(_)
        | A2AError::DatabaseError(_)
        | A2AError::JsonParse(_)
        | A2AError::InvalidAgentResponse(_) => false,
        // A code without a variant of its own. A2A keeps -32001 to -32099 for
        // its errors; -32000 is any server's, for anything.
        A2AError::JsonRpc { code, .. } => {
            matches!(
                *code,
                -32099..=-32001 | INVALID_REQUEST | INVALID_PARAMS | METHOD_NOT_FOUND
            )
        }
        _ => true,
    }
}

/// Whether a stream item represents a terminal task state (ends the stream).
fn is_terminal(item: &StreamItem) -> bool {
    match item {
        StreamItem::Task(task) => task
            .status
            .as_option()
            .map(|s| s.state.is_terminal())
            .unwrap_or(false),
        StreamItem::StatusUpdate(event) => event.status.state.is_terminal(),
        StreamItem::ArtifactUpdate(_) => false,
    }
}

/// Derive a per-task jitter seed from the task id and a coarse time sample. The
/// time sample (the only impure input) lives here in the adapter, keeping
/// [`RetryPolicy::backoff`] pure.
fn seed_for(task_id: &str) -> u64 {
    let mut state = 0u64;
    for &b in task_id.as_bytes() {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(b as u64);
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    state.wrapping_mul(6364136223846793005).wrapping_add(now)
}

/// A [`Transport`] decorator that adds reconnect + backoff to `subscribe_to_task`
/// and passes every unary method straight through to the inner transport.
///
/// Wrap a negotiated transport once at the composition edge —
/// `RetryingTransport::wrap(connect(...).await?, policy)` — and all callers gain
/// resilient streaming transparently.
pub struct RetryingTransport {
    inner: Arc<dyn Transport>,
    policy: RetryPolicy,
}

impl RetryingTransport {
    /// Decorate a shared transport with a retry policy.
    pub fn new(inner: Arc<dyn Transport>, policy: RetryPolicy) -> Self {
        Self { inner, policy }
    }

    /// Decorate an owned (e.g. negotiated `Box<dyn Transport>`) transport.
    pub fn wrap(inner: Box<dyn Transport>, policy: RetryPolicy) -> Self {
        Self {
            inner: Arc::from(inner),
            policy,
        }
    }
}

#[async_trait]
impl Transport for RetryingTransport {
    fn protocol(&self) -> &str {
        self.inner.protocol()
    }

    /// Forwarded, not retried. Retrying a `None`-id send would create a second
    /// task on the server rather than reattempting the first.
    async fn send_task_message(
        &self,
        task_id: Option<&str>,
        message: &Message,
        context_id: Option<&str>,
        history_length: Option<u32>,
        completion: SendCompletion,
    ) -> Result<Task, A2AError> {
        self.inner
            .send_task_message(task_id, message, context_id, history_length, completion)
            .await
    }

    async fn get_task(&self, task_id: &str, history_length: Option<u32>) -> Result<Task, A2AError> {
        self.inner.get_task(task_id, history_length).await
    }

    async fn cancel_task(&self, task_id: &str) -> Result<Task, A2AError> {
        self.inner.cancel_task(task_id).await
    }

    async fn set_task_push_notification(
        &self,
        config: &TaskPushNotificationConfig,
    ) -> Result<TaskPushNotificationConfig, A2AError> {
        self.inner.set_task_push_notification(config).await
    }

    async fn get_task_push_notification(
        &self,
        task_id: &str,
    ) -> Result<TaskPushNotificationConfig, A2AError> {
        self.inner.get_task_push_notification(task_id).await
    }

    async fn list_tasks(&self, params: &ListTasksParams) -> Result<ListTasksResult, A2AError> {
        self.inner.list_tasks(params).await
    }

    async fn list_push_notification_configs(
        &self,
        task_id: &str,
    ) -> Result<Vec<TaskPushNotificationConfig>, A2AError> {
        self.inner.list_push_notification_configs(task_id).await
    }

    async fn get_push_notification_config(
        &self,
        task_id: &str,
        config_id: &str,
    ) -> Result<TaskPushNotificationConfig, A2AError> {
        self.inner
            .get_push_notification_config(task_id, config_id)
            .await
    }

    async fn delete_push_notification_config(
        &self,
        task_id: &str,
        config_id: &str,
    ) -> Result<(), A2AError> {
        self.inner
            .delete_push_notification_config(task_id, config_id)
            .await
    }

    async fn subscribe_to_task(
        &self,
        task_id: &str,
        history_length: Option<u32>,
        last_event_id: Option<&str>,
    ) -> Result<Pin<Box<dyn Stream<Item = Result<StreamEvent, A2AError>> + Send>>, A2AError> {
        let resume = last_event_id.and_then(|s| s.trim().parse::<u64>().ok());
        Ok(subscribe_resilient(
            self.inner.clone(),
            task_id.to_string(),
            history_length,
            resume,
            self.policy,
        ))
    }
}
