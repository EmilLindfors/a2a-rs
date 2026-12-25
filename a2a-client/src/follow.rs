//! Following a task, whether or not the agent lets anyone subscribe to it.

use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use a2a_rs::domain::{A2AError, Task, TaskStateExt};
use a2a_rs::{RetryPolicy, StreamEvent, StreamItem, Transport, subscribe_resilient};
use futures::{Stream, StreamExt, stream};

pub(crate) type Updates = Pin<Box<dyn Stream<Item = Result<StreamEvent, A2AError>> + Send>>;

/// How long to wait before the task is read again.
const READ_AGAIN: Duration = Duration::from_secs(2);

/// See [`WebA2AClient::follow`](crate::WebA2AClient::follow).
pub(crate) fn follow(
    transport: Arc<dyn Transport>,
    task_id: String,
    last_event_id: Option<u64>,
    policy: RetryPolicy,
) -> Updates {
    let (agent, id) = (transport.clone(), task_id.clone());
    let follower = Follower {
        subscription: Some(subscribe_resilient(agent, id, None, last_event_id, policy)),
        transport,
        task_id,
        max_retries: policy.max_retries,
        seen: None,
        over: false,
    };
    Box::pin(stream::unfold(follower, |mut follower| async move {
        let update = follower.next().await?;
        Some((update, follower))
    }))
}

struct Follower {
    /// The subscription, until the agent turns it down.
    subscription: Option<Updates>,
    transport: Arc<dyn Transport>,
    task_id: String,
    max_retries: u32,
    /// The task as it was when it was last read.
    seen: Option<Task>,
    over: bool,
}

impl Follower {
    async fn next(&mut self) -> Option<Result<StreamEvent, A2AError>> {
        if let Some(subscription) = &mut self.subscription {
            let refusal = match subscription.next().await {
                Some(Err(refusal)) => refusal,
                update => return update,
            };
            // An agent without streaming refuses, and every agent does for a task that
            // has finished. Either can still say how the task stands.
            self.subscription = None;
            let task = self.read().await;
            self.over |= task.is_err();
            return Some(task.map(|task| self.saw(task)).map_err(|_| refusal));
        }

        let mut failures = 0;
        while !self.over {
            tokio::time::sleep(READ_AGAIN).await;
            match self.read().await {
                Ok(task) if self.seen.as_ref() == Some(&task) => failures = 0,
                Ok(task) => return Some(Ok(self.saw(task))),
                Err(_) if failures < self.max_retries => failures += 1,
                Err(e) => {
                    self.over = true;
                    return Some(Err(e));
                }
            }
        }
        None
    }

    async fn read(&mut self) -> Result<Task, A2AError> {
        self.transport.get_task(&self.task_id, None).await
    }

    /// `task` is news, and the last there is if it has finished.
    fn saw(&mut self, task: Task) -> StreamEvent {
        let status = task.status.as_option();
        self.over = status.is_some_and(|status| status.state.is_terminal());
        self.seen = Some(task.clone());
        StreamEvent::untagged(StreamItem::Task(task))
    }
}
