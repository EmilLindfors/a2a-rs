//! The task application service: use-case orchestration over the port traits.
//!
//! `TaskService` is the **inner** half of the service/transport split: it owns
//! the ports (`Arc<dyn …>`), orchestrates them, and speaks only the domain
//! vocabulary (`Task`, `Message`, `TaskId`, `A2AError`). It knows nothing about
//! ConnectRPC, `buffa` views, or wire error codes — that glue lives in the
//! transport adapter ([`ConnectRpcAdapter`](crate::adapter::ConnectRpcAdapter)),
//! which decodes wire requests into these domain calls and re-encodes the
//! results.
//!
//! Because the service holds both the lifecycle and streaming ports it exposes
//! them as mixin ingredients ([`HasTaskLifecycle`], [`HasStreaming`]) and so
//! gains [`TaskStatusBroadcast::update_and_broadcast`] for free
//! (`.claude/rules/hexagonal_architecture.md` §9). The accessors return `&dyn`
//! **ports**, never the concrete adapters behind them, so the dependency arrow
//! still points inward.
//!
//! [`TaskStatusBroadcast::update_and_broadcast`]: crate::application::TaskStatusBroadcast::update_and_broadcast

use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use futures::{Stream, StreamExt};
use tokio::time::{Instant, timeout_at};

use crate::application::{HasPushNotifier, HasStreaming, HasTaskLifecycle, TaskStatusBroadcast};
use crate::domain::SendCompletion;
use crate::domain::core::task::TaskStateExt;
use crate::domain::{
    A2AError, AgentCard, Caller, ContextId, DeleteTaskPushNotificationConfigParams,
    GetTaskPushNotificationConfigParams, ListTaskPushNotificationConfigsParams, ListTasksParams,
    ListTasksResult, Message, Task, TaskId, TaskPushNotificationConfig,
};
use crate::port::{
    AsyncMessageHandler, AsyncNotificationManager, AsyncNotificationManagerExt, AsyncPushNotifier,
    AsyncStreamingHandler, AsyncTaskLifecycle, AsyncTaskQuery, RequestContext, SeqEvent,
};
use crate::services::server::AgentInfoProvider;

/// The id a client actually sent, or `None` when the field was omitted.
///
/// proto3 delivers an omitted string as `""`, and `TaskId`/`ContextId` reject
/// blank input, so those are one test. The value passes through untrimmed: an
/// id normalized here would key the task differently from a `GetTask` asking
/// for the same string.
fn supplied(id: &str) -> Option<&str> {
    (!id.trim().is_empty()).then_some(id)
}

/// A stream of sequenced update events for a task. Each [`SeqEvent`] carries a
/// per-task monotonic id (surfaced as the SSE `id:` field); the transport
/// adapter maps the inner update onto its wire representation.
pub type UpdateStream = Pin<Box<dyn Stream<Item = Result<SeqEvent, A2AError>> + Send>>;

/// The optional knobs on a `SendMessage` request, decoded once from the wire
/// `SendMessageConfiguration` and shared by both transports.
///
/// Grouped into a struct rather than threaded as three more positional
/// parameters: the call already carried five, and a bare `Option<u32>` next to
/// a bare `bool` is exactly the signature where an argument gets passed in the
/// wrong slot.
#[derive(Debug, Clone, Default)]
pub struct SendOptions {
    /// Push-notification config to register for the task before processing.
    pub push_config: Option<TaskPushNotificationConfig>,
    /// Truncate the returned task's history to this many messages.
    pub history_limit: Option<u32>,
    /// Whether to hold the response until the task settles.
    pub completion: SendCompletion,
}

/// End `stream` after — and including — the event that settles the task.
///
/// The rule lives here rather than in each transport adapter because every
/// transport gets its stream from this service, and "the subscription outlives
/// the task" is the same bug in each of them. A check that runs in one entry
/// point and not the other is not a check (`NOTES.md`).
///
/// Implemented with `unfold` rather than `take_while`/`scan` for a reason that
/// is easy to get wrong: those combinators only decide to stop when the *next*
/// item arrives, and after a terminal state no next item ever arrives — the
/// underlying broadcast receiver simply parks. The stream would hang open on
/// exactly the events it is supposed to close on. Carrying the inner stream in
/// an `Option` and dropping it on settle terminates without polling again, and
/// dropping it is also what releases the subscription.
fn until_settled(stream: UpdateStream) -> UpdateStream {
    Box::pin(futures::stream::unfold(Some(stream), |state| async move {
        let mut stream = state?;
        let item = stream.next().await?;
        let settled = matches!(&item, Ok(seq) if seq.event.settles_task());
        Some((item, (!settled).then_some(stream)))
    }))
}

/// Deliver what the stream already holds, then end.
///
/// The companion to [`until_settled`] for a task that was **already settled**
/// when its stream was handed over. No settling event can arrive to close that
/// stream — whatever would have sent one has finished — so `until_settled`
/// waits forever on it. That is not hypothetical: a handler that answers
/// synchronously, which is what the echo handlers and every quick agent do,
/// returns a `COMPLETED` task having broadcast nothing, and the SSE response
/// then never ended. The official `a2acli` hung on it until its timeout.
///
/// Whatever the handler *did* broadcast on the way is queued and still worth
/// delivering — an artifact chunk it streamed without attaching to the task
/// exists nowhere else — so this drains the queue rather than dropping the
/// stream outright. `poll_immediate` never parks, so the `take_while` here has
/// none of the "decides one item late" problem described on [`until_settled`].
fn ready_queued(stream: UpdateStream) -> UpdateStream {
    Box::pin(
        futures::stream::poll_immediate(stream)
            .take_while(|item| futures::future::ready(item.is_ready()))
            .filter_map(|item| {
                futures::future::ready(match item {
                    std::task::Poll::Ready(item) => Some(item),
                    std::task::Poll::Pending => None,
                })
            }),
    )
}

/// The next of `updates`, which never comes where there are none.
async fn next_of(updates: &mut Option<UpdateStream>) -> Option<Result<SeqEvent, A2AError>> {
    match updates {
        Some(updates) => updates.next().await,
        None => std::future::pending().await,
    }
}

/// What a caller is told about a task that is not its own: that there is no such
/// task.
///
/// The spec asks for exactly that (A2A v1.0 §3.3.2). A refusal naming the
/// context's owner would confirm that a guessed id exists, so the two answers
/// are made the same one here, where every transport gets them.
pub(crate) fn hide_denied(task_id: &TaskId, e: A2AError) -> A2AError {
    match e {
        A2AError::ContextAccessDenied { .. } | A2AError::TaskNotFound(_) => {
            A2AError::TaskNotFound(task_id.to_string())
        }
        other => other,
    }
}

/// Refuse a message to a task that has finished.
///
/// A finished task stays as it is: its answer may have been read and acted on,
/// and the specification says it accepts no further messages (§3.1.1). What
/// follows on from it is a new task in the same context.
pub(crate) fn refuse_finished(task: &Task) -> Result<(), A2AError> {
    if task.status.state.is_terminal() {
        return Err(A2AError::UnsupportedOperation(format!(
            "Task {} has already finished in state {:?} and takes no more messages; \
             start a new task in the same context",
            task.id, task.status.state
        )));
    }
    Ok(())
}

/// Use-case orchestration over the A2A ports.
///
/// Every method that serves a request takes the [`Caller`] it is for, and a
/// task whose context the caller may not use is reported as not found. The
/// check is made here, not in the transports or the message handler: every
/// transport reaches tasks through this service, and most of these calls never
/// reach a handler. Code acting for the agent itself passes [`Caller::Agent`],
/// which may use every task.
///
/// Constructed at the composition edge with concrete adapters injected; the
/// fields are `Arc<dyn …>` so the service type carries no generic parameters.
/// All methods return domain types and [`A2AError`] — there is no transport
/// vocabulary in this layer.
#[derive(Clone)]
pub struct TaskService {
    message_handler: Arc<dyn AsyncMessageHandler>,
    task_lifecycle: Arc<dyn AsyncTaskLifecycle>,
    task_query: Arc<dyn AsyncTaskQuery>,
    notification_manager: Arc<dyn AsyncNotificationManager>,
    agent_info: Arc<dyn AgentInfoProvider>,
    streaming_handler: Arc<dyn AsyncStreamingHandler>,
    push_notifier: Arc<dyn AsyncPushNotifier>,
    send_wait: Duration,
}

/// How long a blocking `SendMessage` waits before returning the task unsettled.
///
/// **Must stay below the client's per-request timeout**, which is 30s for both
/// `JsonRpcClient` and `HttpClient` (and for `a2acli`, whose `--timeout`
/// defaults to theirs). If the server waited the full 30s the two would race,
/// and the client would report a transport timeout instead of receiving the
/// unsettled task the wait is supposed to hand back — turning a slow agent into
/// a connection error. The 5s of headroom is for the response itself.
///
/// Raising this without raising the client timeout re-creates that race.
const DEFAULT_SEND_WAIT: Duration = Duration::from_secs(25);

impl TaskService {
    /// Assemble a service from separate handlers.
    ///
    /// `tasks` supplies both the lifecycle and query capabilities; it is
    /// stored once and shared between the two `Arc<dyn …>` fields.
    pub fn new(
        message_handler: impl AsyncMessageHandler + 'static,
        tasks: impl AsyncTaskLifecycle + AsyncTaskQuery + 'static,
        notification_manager: impl AsyncNotificationManager + 'static,
        agent_info: impl AgentInfoProvider + 'static,
        streaming_handler: impl AsyncStreamingHandler + 'static,
        push_notifier: impl AsyncPushNotifier + 'static,
    ) -> Self {
        let tasks = Arc::new(tasks);
        Self {
            message_handler: Arc::new(message_handler),
            task_lifecycle: tasks.clone(),
            task_query: tasks,
            notification_manager: Arc::new(notification_manager),
            agent_info: Arc::new(agent_info),
            streaming_handler: Arc::new(streaming_handler),
            push_notifier: Arc::new(push_notifier),
            send_wait: DEFAULT_SEND_WAIT,
        }
    }

    /// Assemble a service from a single handler that implements every port.
    pub fn with_handler(
        handler: impl AsyncMessageHandler
        + AsyncTaskLifecycle
        + AsyncTaskQuery
        + AsyncNotificationManager
        + 'static,
        agent_info: impl AgentInfoProvider + 'static,
        streaming_handler: impl AsyncStreamingHandler + 'static,
        push_notifier: impl AsyncPushNotifier + 'static,
    ) -> Self {
        let handler = Arc::new(handler);
        Self {
            message_handler: handler.clone(),
            task_lifecycle: handler.clone(),
            task_query: handler.clone(),
            notification_manager: handler,
            agent_info: Arc::new(agent_info),
            streaming_handler: Arc::new(streaming_handler),
            push_notifier: Arc::new(push_notifier),
            send_wait: DEFAULT_SEND_WAIT,
        }
    }

    /// Replace the streaming handler, returning the updated service.
    pub fn with_streaming_handler(
        mut self,
        streaming_handler: impl AsyncStreamingHandler + 'static,
    ) -> Self {
        self.streaming_handler = Arc::new(streaming_handler);
        self
    }

    /// Replace the push notifier, returning the updated service.
    pub fn with_push_notifier(mut self, push_notifier: impl AsyncPushNotifier + 'static) -> Self {
        self.push_notifier = Arc::new(push_notifier);
        self
    }

    /// How long a blocking `SendMessage` waits for the task to settle before
    /// returning it unsettled. Defaults to 25s.
    ///
    /// Raise it for agents that legitimately take minutes — but raise the
    /// calling client's request timeout with it. The two are a pair: whichever
    /// is shorter decides what the caller sees, and if the client gives up
    /// first it gets a transport error instead of the task.
    pub fn with_send_wait(mut self, send_wait: Duration) -> Self {
        self.send_wait = send_wait;
        self
    }

    /// Resolve the task and context ids for an incoming client message.
    ///
    /// Both are optional on the wire (`a2a.proto`'s `Message`), and proto3 has
    /// no "absent" for a scalar string, so an omitted id arrives as `""`. The
    /// rules, from the same paragraph of the spec:
    ///
    /// - No task id: the server assigns one, and a context id with it unless the
    ///   caller supplied one.
    /// - A task id naming a task we hold: that task's context wins. A caller
    ///   that supplied a *different* context is rejected rather than silently
    ///   re-homed — the spec requires the two to match.
    /// - A task id we have never seen: the client picked the id; treat it as new.
    ///
    /// The caller has entered the context by the time this returns, so nothing
    /// that follows — storing a push config, running the handler — happens for
    /// a caller the context refuses.
    async fn resolve_ids(
        &self,
        message: &Message,
        caller: Caller<'_>,
    ) -> Result<(TaskId, ContextId), A2AError> {
        let supplied_context = supplied(&message.context_id)
            .map(str::parse::<ContextId>)
            .transpose()?;

        let Some(task_id) = supplied(&message.task_id) else {
            let context_id = supplied_context.unwrap_or_else(ContextId::generate);
            self.task_lifecycle
                .enter_context(&context_id, caller)
                .await?;
            return Ok((TaskId::generate(), context_id));
        };
        let task_id = task_id.parse::<TaskId>()?;

        // `Some(0)` asks for no history: this read exists to learn the context,
        // not to fetch the conversation.
        let stored = match self.task_lifecycle.get(&task_id, Some(0)).await {
            Ok(task) => Some(task),
            Err(A2AError::TaskNotFound(_)) => None,
            Err(e) => return Err(e),
        };

        let Some(task) = stored else {
            let context_id = supplied_context.unwrap_or_else(ContextId::generate);
            self.task_lifecycle
                .enter_context(&context_id, caller)
                .await?;
            return Ok((task_id, context_id));
        };

        let stored: ContextId = task.context_id.parse()?;
        if let Some(supplied) = supplied_context
            && supplied != stored
        {
            // This error names the stored context, so it is only for a caller
            // that may see the task.
            self.task_lifecycle
                .authorize_context(&stored, caller)
                .await
                .map_err(|e| hide_denied(&task_id, e))?;
            return Err(A2AError::ValidationError {
                field: "context_id".to_string(),
                message: format!(
                    "context_id {supplied} does not match task {task_id}'s context {stored}"
                ),
            });
        }

        self.task_lifecycle
            .enter_context(&stored, caller)
            .await
            .map_err(|e| hide_denied(&task_id, e))?;
        // Said last, since it tells that the task exists.
        refuse_finished(&task)?;
        Ok((task_id, stored))
    }

    /// [`resolve_ids`], then write the resolved ids back onto the message.
    ///
    /// The stamp matters because this message is what lands in task history: a
    /// client that sent no ids reads them back off `history[i]`, and a handler
    /// that forwards the message elsewhere carries them along.
    ///
    /// [`resolve_ids`]: TaskService::resolve_ids
    async fn stamp_ids(
        &self,
        mut message: Message,
        caller: Caller<'_>,
    ) -> Result<(TaskId, ContextId, Message), A2AError> {
        let (task_id, context_id) = self.resolve_ids(&message, caller).await?;
        message.task_id = task_id.to_string();
        message.context_id = context_id.to_string();
        Ok((task_id, context_id, message))
    }

    /// Take in a client's message: the handler's own checks and changes, with
    /// the ids written onto it in between.
    ///
    /// This comes before anything is stored, so a message that is refused leaves
    /// no task and no webhook behind.
    async fn take_in(
        &self,
        message: Message,
        caller: Caller<'_>,
    ) -> Result<(TaskId, ContextId, Message), A2AError> {
        self.message_handler.validate_message(&message).await?;
        let (task_id, context_id, message) = self.stamp_ids(message, caller).await?;
        let message = self.message_handler.transform_message(message).await?;
        Ok((task_id, context_id, message))
    }

    /// Set the push config a message brought for its task.
    ///
    /// It has to be in place before the handler runs, or the first updates
    /// reach nobody, and a store takes one only for a task it holds. The handler
    /// is what creates a task, so for a new one that is done here instead. It is
    /// done only once the store has asked for it: a config that is refused, or a
    /// server that does no push notifications, leaves no task behind.
    async fn set_push_config_for(
        &self,
        id: &TaskId,
        context_id: &ContextId,
        mut config: TaskPushNotificationConfig,
    ) -> Result<(), A2AError> {
        config.task_id = id.to_string();
        let mut set = self.notification_manager.set_validated(&config).await;
        if let Err(A2AError::TaskNotFound(_)) = set {
            self.task_lifecycle.create(id, context_id).await?;
            set = self.notification_manager.set_validated(&config).await;
        }
        set.map(drop)
    }

    /// Process a message for a task, optionally configuring push notifications
    /// and limiting the returned history.
    ///
    /// With [`SendCompletion::WhenSettled`] — the spec default — the response is
    /// held until the task reaches a terminal or interrupted state, bounded by
    /// [`with_send_wait`]. The wait is driven by the streaming handler rather
    /// than a poll loop: it already broadcasts every transition, so a subscriber
    /// *is* the wait. With [`SendCompletion::WhenCreated`] the response is the
    /// task as soon as the agent has said something about it.
    ///
    /// Neither holds for a handler that does its work inside the call, since
    /// leaving that would stop it. It is waited for until it returns, unless it
    /// says that it [`outlives_request`].
    ///
    /// Two ordering details are load-bearing. The subscription is opened
    /// **before** `process_message`, because a handler that finishes
    /// synchronously (the echo responder does) broadcasts its terminal event
    /// during that call — subscribing afterwards would miss it and then wait
    /// for a transition that has already happened. And the task is re-fetched
    /// after the wait rather than assembled from the event, because the event
    /// carries a status, not the artifacts and history the caller asked for.
    ///
    /// [`with_send_wait`]: TaskService::with_send_wait
    /// [`outlives_request`]: AsyncMessageHandler::outlives_request
    pub async fn send_message(
        &self,
        message: Message,
        ctx: &RequestContext,
        opts: SendOptions,
    ) -> Result<Task, A2AError> {
        let deadline = Instant::now() + self.send_wait;
        let (id, context_id, message) = self.take_in(message, ctx.caller()).await?;
        let ctx = ctx.clone().with_context(context_id.as_str());
        let task_id = id.as_str();

        if let Some(push_config) = opts.push_config {
            self.set_push_config_for(&id, &context_id, push_config)
                .await?;
        }

        // A handler with no streaming backend (`NoopStreamingHandler`) reports
        // `UnsupportedOperation` here. That is not a reason to fail the send: it
        // means this server cannot observe transitions, so the most it can
        // honestly do is return what it has.
        let mut updates = self
            .streaming_handler
            .start_task_streaming(task_id, None)
            .await
            .ok();

        let mut work = self
            .message_handler
            .process_message(task_id, &message, &ctx);
        let mut task = if !self.message_handler.outlives_request() {
            work.await?
        } else if opts.completion == SendCompletion::WhenCreated {
            tokio::select! {
                biased;
                returned = &mut work => returned?,
                _ = next_of(&mut updates) => self.task_lifecycle.get(&id, None).await?,
            }
        } else {
            match timeout_at(deadline, &mut work).await {
                Ok(returned) => returned?,
                Err(_) => match self.task_lifecycle.get(&id, None).await {
                    Ok(task) if !task.status.state.is_settled() => task,
                    // The agent has yet to take the message up.
                    _ => work.await?,
                },
            }
        };

        if let Some(updates) = updates
            && opts.completion == SendCompletion::WhenSettled
            && !task.status.state.is_settled()
        {
            task = self.wait_for_settled(task_id, updates, deadline).await?;
        }

        if let Some(limit) = opts.history_limit {
            task = task.with_limited_history(Some(limit));
        }

        Ok(task)
    }

    /// Block on `updates` until the task settles or `deadline` comes, then return
    /// the task as stored.
    ///
    /// On expiry the *current* task is returned rather than an error. The state
    /// it carries is true — `WORKING` says exactly that the agent has not
    /// finished — so the caller gets a usable task id and can follow it, which
    /// an error would deny them. The bound exists because the spec's "MUST
    /// wait" has no escape clause, and an agent that never finishes would
    /// otherwise pin the connection for as long as the client tolerates it.
    async fn wait_for_settled(
        &self,
        task_id: &str,
        updates: UpdateStream,
        deadline: Instant,
    ) -> Result<Task, A2AError> {
        let id: TaskId = task_id.parse()?;

        // `until_settled` ends the stream on the settling event, so draining it
        // to completion *is* the wait — no per-item inspection needed.
        let drained = timeout_at(deadline, async {
            let mut updates = until_settled(updates);
            while updates.next().await.is_some() {}
        })
        .await;

        if drained.is_err() {
            #[cfg(feature = "tracing")]
            tracing::debug!(
                task_id,
                timeout_secs = self.send_wait.as_secs(),
                "send_message gave up waiting for the task to settle; returning it unsettled"
            );
        }

        self.task_lifecycle.get(&id, None).await
    }

    /// Process a message and subscribe to its update stream.
    ///
    /// The update stream is started **before** the message is processed so no
    /// early updates are missed. Returns the initial task and the stream; the
    /// caller is responsible for emitting the initial task ahead of stream
    /// items. That is as soon as there is an update, for an agent whose work goes
    /// on without the call, and when the call returns for any other.
    ///
    /// The stream ends once the task settles (see `until_settled`), so a
    /// caller that reads to completion is not left holding an open connection
    /// to a finished task. A handler that settles the task before returning
    /// never broadcasts such an event, so that case drains what is queued and
    /// ends instead (see `ready_queued`).
    pub async fn send_streaming_message(
        &self,
        message: Message,
        ctx: &RequestContext,
        push_config: Option<TaskPushNotificationConfig>,
        history_limit: Option<u32>,
    ) -> Result<(Task, UpdateStream), A2AError> {
        let (id, context_id, message) = self.take_in(message, ctx.caller()).await?;
        let ctx = ctx.clone().with_context(context_id.as_str());
        let task_id = id.as_str();

        if let Some(push_config) = push_config {
            self.set_push_config_for(&id, &context_id, push_config)
                .await?;
        }

        // Start updates stream first so we don't miss early updates.
        let mut update_stream = self
            .streaming_handler
            .start_task_streaming(task_id, None)
            .await?;

        let mut work = self
            .message_handler
            .process_message(task_id, &message, &ctx);
        let mut first = None;
        let returned = if self.message_handler.outlives_request() {
            tokio::select! {
                biased;
                returned = &mut work => Some(returned?),
                update = update_stream.next() => {
                    first = update;
                    None
                }
            }
        } else {
            Some(work.await?)
        };

        let (mut task, updates) = match returned {
            // A handler that answered synchronously has already settled the task,
            // and nothing will broadcast for it again until someone sends another
            // message. Waiting for a settling event here hangs the response.
            Some(task) if task.status.state.is_settled() => (task, ready_queued(update_stream)),
            Some(task) => (task, until_settled(update_stream)),
            // The agent is still at it, so the update that settles the task is on
            // its way, whatever the task says by now.
            None => {
                let task = self.task_lifecycle.get(&id, None).await?;
                let updates = futures::stream::iter(first).chain(update_stream);
                (task, until_settled(Box::pin(updates)))
            }
        };

        if let Some(limit) = history_limit {
            task = task.with_limited_history(Some(limit));
        }

        Ok((task, updates))
    }

    /// Get a task by ID with optional history length limit.
    ///
    /// A task `caller` may not see is [`A2AError::TaskNotFound`], as one that
    /// does not exist is.
    pub async fn get(
        &self,
        id: &TaskId,
        history_length: Option<u32>,
        caller: Caller<'_>,
    ) -> Result<Task, A2AError> {
        let task = self
            .task_lifecycle
            .get(id, history_length)
            .await
            .map_err(|e| hide_denied(id, e))?;
        self.task_lifecycle
            .authorize_context(&task.context_id.parse()?, caller)
            .await
            .map_err(|e| hide_denied(id, e))?;
        Ok(task)
    }

    /// [`get`](Self::get) for a call that needs the check and not the task.
    async fn authorize_task(&self, task_id: &str, caller: Caller<'_>) -> Result<(), A2AError> {
        self.get(&task_id.parse()?, Some(0), caller).await?;
        Ok(())
    }

    /// List the tasks `caller` may see, with filtering and pagination.
    pub async fn list(
        &self,
        params: &ListTasksParams,
        caller: Caller<'_>,
    ) -> Result<ListTasksResult, A2AError> {
        self.task_query.list(params, caller).await
    }

    /// Cancel a task, then announce the terminal status to streaming
    /// subscribers.
    ///
    /// Storage no longer self-broadcasts on cancellation (§4.0.2), so the
    /// service owns the "commit then announce" step via the
    /// [`TaskStatusBroadcast`] mixin it hosts.
    pub async fn cancel(&self, id: &TaskId, caller: Caller<'_>) -> Result<Task, A2AError> {
        self.authorize_task(id.as_str(), caller).await?;
        self.cancel_and_broadcast(id).await
    }

    /// Subscribe to a task's update stream, returning the current task and the
    /// stream of subsequent updates.
    ///
    /// `from_event_id` carries a client's `Last-Event-ID` for resumption: when
    /// set, the handler replays buffered events with a greater id before
    /// streaming live updates.
    ///
    /// The stream ends once the task settles (see `until_settled`). A task
    /// that is already terminal gets the replay it was resumed for and ends
    /// there (see `ready_queued`), since nothing further is coming.
    ///
    /// Subscribing to a task that does not exist, or that `caller` may not see,
    /// is an [`A2AError::TaskNotFound`].
    ///
    /// Subscribing to a task that is *already* terminal is an
    /// [`A2AError::UnsupportedOperation`], which is what `a2a.proto` specifies
    /// for this call. An earlier version answered with the task's snapshot and
    /// an empty stream; that reads on the wire as a subscription that opened
    /// and closed with nothing to say, and a client cannot tell it apart from
    /// an agent that has yet to speak. The error names the state instead.
    ///
    /// The check is conditional on `from_event_id` being unset, and that
    /// condition is load-bearing: resuming after a disconnect on a task that
    /// has since finished is precisely when the replay buffer matters — the
    /// events the client missed are the ones it reconnected for. Refusing
    /// because the task looks finished would turn resumption into an error on
    /// exactly the call that exists to recover from one.
    ///
    /// A task already sitting in an interrupted state (`INPUT_REQUIRED`,
    /// `AUTH_REQUIRED`) deliberately does **not** short-circuit: it resumes
    /// under the same id once the caller supplies what it asked for, and a
    /// subscriber that attached first is entitled to watch that happen. The
    /// asymmetry with [`UpdateEvent::settles_task`] is the point — arriving at
    /// an interrupted state ends a stream, finding one already there does not.
    ///
    /// [`UpdateEvent::settles_task`]: crate::port::UpdateEvent::settles_task
    pub async fn subscribe(
        &self,
        task_id: &str,
        from_event_id: Option<u64>,
        caller: Caller<'_>,
    ) -> Result<(Task, UpdateStream), A2AError> {
        let id: TaskId = task_id.parse()?;

        // Listen first and read the task second. The other way round, a task
        // that finishes in between is seen working by a caller that then waits
        // for an end that has already been announced.
        let update_stream = self
            .streaming_handler
            .start_task_streaming(task_id, from_event_id)
            .await?;
        let task = self.get(&id, None, caller).await?;

        if !task.status.state.is_terminal() {
            return Ok((task, until_settled(update_stream)));
        }
        if from_event_id.is_none() {
            return Err(A2AError::UnsupportedOperation(format!(
                "Task {} has already finished in state {:?}; subscribe is for tasks still running, use GetTask for its result",
                task_id, task.status.state
            )));
        }
        Ok((task, ready_queued(update_stream)))
    }

    /// Create or replace a push-notification config (validated).
    pub async fn set_push_config(
        &self,
        config: &TaskPushNotificationConfig,
        caller: Caller<'_>,
    ) -> Result<TaskPushNotificationConfig, A2AError> {
        self.authorize_task(&config.task_id, caller).await?;
        self.notification_manager.set_validated(config).await
    }

    /// Get a push-notification config for a task.
    pub async fn get_push_config(
        &self,
        params: &GetTaskPushNotificationConfigParams,
        caller: Caller<'_>,
    ) -> Result<TaskPushNotificationConfig, A2AError> {
        self.authorize_task(&params.id, caller).await?;
        self.notification_manager.get_config(params).await
    }

    /// List push-notification configs for a task.
    pub async fn list_push_configs(
        &self,
        params: &ListTaskPushNotificationConfigsParams,
        caller: Caller<'_>,
    ) -> Result<Vec<TaskPushNotificationConfig>, A2AError> {
        self.authorize_task(&params.id, caller).await?;
        self.notification_manager.list_configs(params).await
    }

    /// Delete a push-notification config.
    pub async fn delete_push_config(
        &self,
        params: &DeleteTaskPushNotificationConfigParams,
        caller: Caller<'_>,
    ) -> Result<(), A2AError> {
        self.authorize_task(&params.id, caller).await?;
        self.notification_manager.delete_config(params).await
    }

    /// Fetch the authenticated extended agent card.
    pub async fn extended_agent_card(&self) -> Result<AgentCard, A2AError> {
        self.agent_info.get_authenticated_extended_card().await
    }
}

// The service is the composed assembly holding both the lifecycle and streaming
// ports, so it exposes them as mixin ingredients (see
// `.claude/rules/hexagonal_architecture.md` §9). This grants it the
// `TaskStatusBroadcast::update_and_broadcast` "commit then announce" capability
// for free, without coupling either port to the other. The accessors return
// `&dyn` **ports**, never the concrete adapters behind them.
impl HasTaskLifecycle for TaskService {
    fn lifecycle(&self) -> &dyn AsyncTaskLifecycle {
        self.task_lifecycle.as_ref()
    }
}

impl HasStreaming for TaskService {
    fn streaming(&self) -> &dyn AsyncStreamingHandler {
        self.streaming_handler.as_ref()
    }
}

impl HasPushNotifier for TaskService {
    fn push_notifier(&self) -> &dyn AsyncPushNotifier {
        self.push_notifier.as_ref()
    }
}
