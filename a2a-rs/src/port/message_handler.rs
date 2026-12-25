//! Message handling port definitions

use async_trait::async_trait;

use crate::{
    domain::{A2AError, Message, Task},
    port::RequestContext,
};

#[async_trait]
/// An async trait for handling message processing operations
///
/// What a client sends goes through [`validate_message`], then
/// [`transform_message`], then [`process_message`]. The first two have defaults
/// that suit an agent with nothing to add, and run before anything is stored, so
/// a message either of them refuses leaves no task behind.
///
/// A handler that wraps another passes all three on. Left out, the first two are
/// the defaults, and what the wrapped handler does in them is not done.
///
/// [`validate_message`]: Self::validate_message
/// [`transform_message`]: Self::transform_message
/// [`process_message`]: Self::process_message
pub trait AsyncMessageHandler: Send + Sync {
    /// Process a message for a specific task.
    ///
    /// The handler creates the task if [`exists`] says there is none. That is
    /// not the same as asking whether this is the first message: a message that
    /// names a webhook for the task it starts has the task created before it
    /// gets here, for the webhook to be set on.
    ///
    /// [`exists`]: crate::port::AsyncTaskLifecycle::exists
    ///
    /// `ctx` is what the transport knows about the request — the context id the
    /// caller supplied and the principal it authenticated. A handler that keeps
    /// per-caller state reads [`RequestContext::caller`]; one that does not can
    /// ignore it.
    ///
    /// The call is part of the request. A client that hangs up drops it, and work
    /// that is done in it ends there. Until it returns that client hears nothing,
    /// not even when it streams. So an agent that takes its time does the work in a
    /// tokio task of its own, and returns the A2A task as `Working`. A handler that
    /// does so may also say that its work [`outlives_request`].
    ///
    /// [`outlives_request`]: Self::outlives_request
    async fn process_message(
        &self,
        task_id: &str,
        message: &Message,
        ctx: &RequestContext,
    ) -> Result<Task, A2AError>;

    /// Refuse a message this agent will not take, such as one that is too long.
    ///
    /// The message is as the client sent it: it may name no task and no context.
    ///
    /// The default is [`Message::validate`], which refuses a message that says
    /// nothing. An override replaces it, so one that wants both calls it too.
    async fn validate_message(&self, message: &Message) -> Result<(), A2AError> {
        message.validate()
    }

    /// Change a message before it is processed, to take out what the agent must
    /// not see or store.
    ///
    /// The ids the server resolved for the message are on it by now. What this
    /// returns is what [`process_message`](Self::process_message) is given, and
    /// so what a handler puts in the task's history.
    async fn transform_message(&self, message: Message) -> Result<Message, A2AError> {
        Ok(message)
    }

    /// Whether the work goes on when [`process_message`](Self::process_message)
    /// is dropped.
    ///
    /// A server that cannot tell waits for the call to return, however long that
    /// takes. A handler that answers `true` promises two things: that dropping the
    /// call does not stop the work, and that whatever comes of it, a failure too, is
    /// written to the task and announced. The server is then free to answer with the
    /// task as it stands, when the client does not want to wait or has waited for
    /// long enough.
    ///
    /// A handler that wraps another passes this on only if it holds for what it
    /// does itself.
    fn outlives_request(&self) -> bool {
        false
    }

    /// Validate, transform and process a message.
    ///
    /// For a caller that hands messages to a handler itself. A server's requests
    /// go through [`TaskService`](crate::application::TaskService), which takes
    /// the same steps around the ones that are its own.
    async fn handle_message_flow(
        &self,
        task_id: &str,
        message: Message,
        ctx: &RequestContext,
    ) -> Result<Task, A2AError> {
        self.validate_message(&message).await?;
        let message = self.transform_message(message).await?;
        self.process_message(task_id, &message, ctx).await
    }
}
