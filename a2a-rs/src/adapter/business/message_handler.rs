//! Default message handler implementation.
//!
//! `ResponderMessageHandler` owns the *plumbing* of turning an incoming message
//! into a task — parse the id, create the task if absent, append the message to
//! history, broadcast each transition — and delegates the *business decision*
//! (what to reply, and what state the task should end in) to an injected
//! [`Responder`]. The built-in [`EchoResponder`] echoes the message back; a
//! caller that wants AI behaviour implements `Responder` and keeps all of the
//! lifecycle + streaming wiring for free.
//!
//! This split keeps the broadcasting in one place: because the handler holds
//! both the lifecycle and streaming ports it hosts the [`TaskStatusBroadcast`]
//! mixin, so every transition it drives — the incoming-message append *and* the
//! responder's reply — goes through [`update_and_broadcast`], announcing to
//! streaming subscribers. Storage mutators are persistence-only and do not
//! self-broadcast, so a `Responder` author never has to think about streaming
//! at all.
//!
//! A `Responder` may take its time. It is not part of the request that brought
//! the message, so a client that hangs up or does not wait finds the reply on the
//! task. One call makes one reply, though: agents that say more on the way, or
//! finish when something else happens, implement [`AsyncMessageHandler`] directly
//! and host the mixin themselves (the reimbursement agent does this).
//!
//! [`update_and_broadcast`]: TaskStatusBroadcast::update_and_broadcast

use std::panic::AssertUnwindSafe;
use std::sync::Arc;

use async_trait::async_trait;
use futures::{FutureExt, StreamExt};

use crate::{
    application::{
        HasPushNotifier, HasStreaming, HasTaskLifecycle, TaskStatusBroadcast, UpdateStream,
        task_service::{hide_denied, refuse_finished},
    },
    domain::{A2AError, Caller, ContextId, Message, Task, TaskId, TaskState},
    port::{
        AsyncMessageHandler, AsyncPushNotifier, AsyncStreamingHandler, AsyncTaskLifecycle,
        RequestContext, UpdateEvent,
    },
};

/// The business decision behind a message handler: given the incoming `message`
/// and the `task` as it now stands (already in `Working` with the message
/// appended to history), produce the agent's reply and the state the task
/// should transition to.
///
/// Implement this to plug custom logic (an LLM call, a rules engine, …) into
/// [`ResponderMessageHandler`] without re-implementing task lifecycle or
/// streaming. Implementations must be cheap to share (`Send + Sync`): the
/// handler holds the responder behind an `Arc`.
#[async_trait]
pub trait Responder: Send + Sync {
    /// Produce the reply message and the resulting task state.
    ///
    /// [`Message::agent_text`] makes a reply of a text. The reply becomes part of
    /// the task: the task and context it names are set to this task's.
    ///
    /// An error ends the task as `Failed`, with the error's text for a message, and
    /// goes to the client if that is still waiting. To refuse a message and keep the
    /// task, return a reply that says so and the state it is left in.
    ///
    /// The call is dropped when the task is cancelled.
    async fn respond(
        &self,
        message: &Message,
        task: &Task,
    ) -> Result<(Message, TaskState), A2AError>;
}

/// The reference [`Responder`]: echoes the incoming text back and completes the
/// task. Useful for smoke tests, examples, and as the default for
/// [`ResponderMessageHandler::echo`].
#[derive(Clone, Debug, Default)]
pub struct EchoResponder;

#[async_trait]
impl Responder for EchoResponder {
    async fn respond(
        &self,
        message: &Message,
        _task: &Task,
    ) -> Result<(Message, TaskState), A2AError> {
        let echoed = message
            .parts
            .iter()
            .filter_map(|p| p.get_text())
            .collect::<Vec<_>>()
            .join(" ");

        let message_id = uuid::Uuid::new_v4().to_string();
        let reply = Message::agent_text(format!("Echo: {echoed}"), message_id);

        // An echo has fully processed the message the moment it has the reply,
        // so `Completed` is the only honest state. `Working` with the answer
        // already attached is a wire-level lie: a conformant client that waits
        // for a terminal state waits forever, which is what every A2A client
        // pointed at `examples/jsonrpc_server` did. Agents that genuinely
        // acknowledge now and finish later implement `AsyncMessageHandler`.
        Ok((reply, TaskState::Completed))
    }
}

/// A message handler that owns task-lifecycle plumbing and streaming
/// announcements, delegating the reply to an injected [`Responder`].
///
/// Holds its ports as `Arc<dyn …>` trait objects (injected at the composition
/// edge), so the handler carries no generic parameter. Because it holds both the
/// lifecycle and streaming ports it is a host for the [`TaskStatusBroadcast`]
/// capability mixin.
#[derive(Clone)]
pub struct ResponderMessageHandler {
    /// Task lifecycle port for handling task operations
    task_lifecycle: Arc<dyn AsyncTaskLifecycle>,
    /// Streaming port for announcing status transitions to subscribers
    streaming: Arc<dyn AsyncStreamingHandler>,
    /// Push-notifier port for out-of-band webhook delivery on each transition
    push_notifier: Arc<dyn AsyncPushNotifier>,
    /// The business decision: what to reply and which state to end in
    responder: Arc<dyn Responder>,
}

impl ResponderMessageHandler {
    /// Create a handler with a custom [`Responder`].
    ///
    /// The lifecycle, streaming, and push-notifier ports are accepted separately
    /// so the handler depends only on the capabilities it uses; at the
    /// composition edge the streaming and push ports typically come from a
    /// dedicated streaming adapter and the store's `push_notifier()`.
    pub fn new(
        task_lifecycle: impl AsyncTaskLifecycle + 'static,
        streaming: impl AsyncStreamingHandler + 'static,
        push_notifier: impl AsyncPushNotifier + 'static,
        responder: impl Responder + 'static,
    ) -> Self {
        Self {
            task_lifecycle: Arc::new(task_lifecycle),
            streaming: Arc::new(streaming),
            push_notifier: Arc::new(push_notifier),
            responder: Arc::new(responder),
        }
    }

    /// Create the reference echo handler ([`EchoResponder`]).
    pub fn echo(
        task_lifecycle: impl AsyncTaskLifecycle + 'static,
        streaming: impl AsyncStreamingHandler + 'static,
        push_notifier: impl AsyncPushNotifier + 'static,
    ) -> Self {
        Self::new(task_lifecycle, streaming, push_notifier, EchoResponder)
    }
}

impl HasTaskLifecycle for ResponderMessageHandler {
    fn lifecycle(&self) -> &dyn AsyncTaskLifecycle {
        self.task_lifecycle.as_ref()
    }
}

impl HasStreaming for ResponderMessageHandler {
    fn streaming(&self) -> &dyn AsyncStreamingHandler {
        self.streaming.as_ref()
    }
}

impl HasPushNotifier for ResponderMessageHandler {
    fn push_notifier(&self) -> &dyn AsyncPushNotifier {
        self.push_notifier.as_ref()
    }
}

impl ResponderMessageHandler {
    /// Refuse a message to a task that is another caller's or has finished.
    ///
    /// `TaskService` has made both checks. They are made again for a caller that
    /// comes here directly, and because the task may have been created or have
    /// finished since.
    async fn admit(
        &self,
        id: &TaskId,
        context_id: &ContextId,
        caller: Caller<'_>,
    ) -> Result<(), A2AError> {
        let task = match self.task_lifecycle.get(id, Some(0)).await {
            Ok(task) => task,
            Err(A2AError::TaskNotFound(_)) => {
                return self.task_lifecycle.enter_context(context_id, caller).await;
            }
            Err(e) => return Err(e),
        };
        self.task_lifecycle
            .enter_context(&task.context_id.parse()?, caller)
            .await
            .map_err(|e| hide_denied(id, e))?;
        refuse_finished(&task)
    }

    /// Take the message in, have the responder answer it, and write down what came
    /// of it.
    async fn answer(
        &self,
        id: &TaskId,
        context_id: &ContextId,
        message: &Message,
    ) -> Result<Task, A2AError> {
        if !self.task_lifecycle.exists(id).await? {
            self.task_lifecycle.create(id, context_id).await?;
        }

        // From before the task is announced, so that no cancellation is missed. A
        // backend that streams nothing has none to tell of.
        let updates = self.streaming.start_task_streaming(id.as_str(), None);
        let updates = updates.await.ok();

        // Append the incoming message to history (Working), announcing the
        // transition to any streaming subscribers.
        let task = self
            .update_and_broadcast(id, TaskState::Working, Some(message.clone()))
            .await?;

        // Delegate the business decision to the responder, then commit and
        // announce its reply.
        let answer = AssertUnwindSafe(self.responder.respond(message, &task)).catch_unwind();
        let answer = tokio::select! {
            answer = answer => answer.unwrap_or_else(|_panic| {
                Err(A2AError::Internal(AGENT_STOPPED.to_string()))
            }),
            () = cancelled(updates) => return self.task_lifecycle.get(id, None).await,
        };

        // The streaming backend need not be the one a cancellation is announced on.
        let task = self.task_lifecycle.get(id, Some(0)).await?;
        if task.status.state == TaskState::Canceled {
            return self.task_lifecycle.get(id, None).await;
        }
        let (mut said, state, answered) = match answer {
            Ok((reply, state)) => (reply, state, Ok(())),
            Err(error) => {
                let message_id = uuid::Uuid::new_v4().to_string();
                let reason = Message::agent_text(error.to_string(), message_id);
                (reason, TaskState::Failed, Err(error))
            }
        };
        // What is said on a task is part of it, whoever said it first.
        said.task_id = task.id;
        said.context_id = task.context_id;
        let task = self.update_and_broadcast(id, state, Some(said)).await?;
        answered.map(|()| task)
    }
}

/// What is said of a responder that panicked. What it panicked with is for the
/// server's own log, where the panic hook has put it.
const AGENT_STOPPED: &str = "the agent stopped unexpectedly";

/// Resolves when `updates` tell that their task is cancelled, and never if they do
/// not.
async fn cancelled(updates: Option<UpdateStream>) {
    if let Some(mut updates) = updates {
        while let Some(update) = updates.next().await {
            if let Ok(update) = update
                && let UpdateEvent::StatusUpdate(update) = update.event
                && update.status.state == TaskState::Canceled
            {
                return;
            }
        }
    }
    std::future::pending().await
}

#[async_trait]
impl AsyncMessageHandler for ResponderMessageHandler {
    async fn process_message(
        &self,
        task_id: &str,
        message: &Message,
        ctx: &RequestContext,
    ) -> Result<Task, A2AError> {
        let id: TaskId = task_id.parse()?;

        // `TaskService` resolves the context before it calls here, so the generated
        // id is for a direct caller that brought no context — one context each,
        // rather than the shared `"default"` this used to file them all under.
        let context_id = match ctx.context_id() {
            Some(context) => context.parse::<ContextId>()?,
            None => ContextId::generate(),
        };
        self.admit(&id, &context_id, ctx.caller()).await?;

        let handler = self.clone();
        let message = message.clone();
        let work = async move {
            let answered = handler.answer(&id, &context_id, &message).await;
            // There may be nobody left to return it to.
            #[cfg(feature = "tracing")]
            if let Err(error) = &answered {
                tracing::warn!(task_id = %id.as_str(), %error, "the agent did not answer");
            }
            answered
        };
        #[cfg(feature = "tracing")]
        let work = tracing::Instrument::in_current_span(work);
        tokio::spawn(work)
            .await
            .unwrap_or_else(|_stopped| Err(A2AError::Internal(AGENT_STOPPED.to_string())))
    }

    /// The work is spawned, and its end is on the task.
    fn outlives_request(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapter::storage::InMemoryTaskStorage;
    use crate::adapter::streaming::InMemoryStreamingHandler;
    use crate::domain::TaskStateExt;

    /// A responder that ignores the input and drives the task to a terminal
    /// state with a fixed reply — proof that the injected responder, not the
    /// handler, owns the reply text and the final state.
    struct FixedResponder;

    #[async_trait]
    impl Responder for FixedResponder {
        async fn respond(
            &self,
            _message: &Message,
            _task: &Task,
        ) -> Result<(Message, TaskState), A2AError> {
            // As another agent gave it, on a task of its own.
            let mut reply = Message::agent_text("done".to_string(), "fixed-1".to_string());
            reply.task_id = "another".to_string();
            Ok((reply, TaskState::Completed))
        }
    }

    #[tokio::test]
    async fn injected_responder_controls_reply_and_state() {
        let storage = InMemoryTaskStorage::new();
        let streaming = InMemoryStreamingHandler::new();
        let push = storage.push_notifier();
        let handler = ResponderMessageHandler::new(storage, streaming, push, FixedResponder);

        let message = Message::user_text("anything".to_string(), "m1".to_string());
        let task = handler
            .process_message("t1", &message, &RequestContext::anonymous())
            .await
            .unwrap();

        // The responder chose the terminal state...
        assert_eq!(task.status.state, TaskState::Completed);
        // ...and its reply landed in history (after the appended user message), as
        // part of this task.
        let reply = task.history.last().unwrap();
        assert_eq!(reply.parts[0].get_text(), Some("done"));
        assert_eq!(
            (&reply.task_id, &reply.context_id),
            (&task.id, &task.context_id)
        );
    }

    /// The reference responder has to reach a terminal state. A client that
    /// waits for one — which is every conformant A2A client, and `a2acli send`
    /// by default — hangs against an agent that attaches its answer and keeps
    /// saying `Working`.
    #[tokio::test]
    async fn the_echo_responder_completes_the_task() {
        let storage = InMemoryTaskStorage::new();
        let streaming = InMemoryStreamingHandler::new();
        let push = storage.push_notifier();
        let handler = ResponderMessageHandler::echo(storage, streaming, push);

        let message = Message::user_text("ping".to_string(), "m1".to_string());
        let task = handler
            .process_message("t1", &message, &RequestContext::anonymous())
            .await
            .unwrap();

        assert_eq!(task.status.state, TaskState::Completed);
        assert!(task.status.state.is_terminal());
        assert_eq!(
            task.status
                .message
                .parts
                .iter()
                .filter_map(|p| p.get_text())
                .collect::<Vec<_>>(),
            ["Echo: ping"],
            "the reply travels with the terminal status, not just in history"
        );
    }
}
