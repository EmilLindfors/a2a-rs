//! Task management port definitions

use async_trait::async_trait;

use crate::{
    Message,
    domain::{
        A2AError, Artifact, Caller, ContextId, ListTasksParams, ListTasksResult, Task, TaskId,
        TaskIdParams, TaskQueryParams, TaskState, VersionedTask,
    },
};

/// Async task lifecycle management: the core CRUD capability over individual tasks.
///
/// A handler implements this trait if it can create, read, mutate, and cancel
/// tasks. Listing/querying across tasks is a separate capability — see
/// [`AsyncTaskQuery`]. Convenience wrappers that validate request parameters
/// live on [`AsyncTaskLifecycleExt`], which is blanket-implemented for every
/// `AsyncTaskLifecycle`.
///
/// ## Who may use a task
///
/// A task belongs to whoever owns its context. The methods that act on a task
/// take no caller and check nothing: the agent's own code uses them, and it may
/// use every task. A request is checked first, by
/// [`TaskService`](crate::application::TaskService), through
/// [`authorize_context`](Self::authorize_context) and
/// [`enter_context`](Self::enter_context). Those two have no default, because a
/// store that wraps another and forgot to forward them would let every
/// signed-in user read every task.
#[async_trait]
pub trait AsyncTaskLifecycle: Send + Sync {
    /// Create a new task in the given context.
    async fn create(&self, id: &TaskId, context_id: &ContextId) -> Result<Task, A2AError>;

    /// Get a task by ID with optional history length limit.
    async fn get(&self, id: &TaskId, history_length: Option<u32>) -> Result<Task, A2AError>;

    /// Update task status, optionally appending a message to history.
    async fn update_status(
        &self,
        id: &TaskId,
        state: TaskState,
        message: Option<Message>,
    ) -> Result<Task, A2AError>;

    /// Cancel a task.
    async fn cancel(&self, id: &TaskId) -> Result<Task, A2AError>;

    /// Check whether a task exists.
    async fn exists(&self, id: &TaskId) -> Result<bool, A2AError>;

    /// Refuse a caller that may not see what is in `context_id`, with
    /// [`A2AError::ContextAccessDenied`].
    ///
    /// Reads only: it never claims the context. A context with no recorded
    /// owner is refused to every [`Caller::Principal`], because nothing says
    /// whose tasks are in it. The agent gives such a context an owner with
    /// [`AsyncContextOwnership::claim_context`](crate::port::AsyncContextOwnership::claim_context).
    async fn authorize_context(
        &self,
        context_id: &ContextId,
        caller: Caller<'_>,
    ) -> Result<(), A2AError>;

    /// Let `caller` send a message in `context_id`, making a
    /// [`Caller::Principal`] its owner if nobody is.
    ///
    /// Refuses with [`A2AError::ContextAccessDenied`] when the context is
    /// somebody else's, and when it has no record of an owner but already holds
    /// tasks: those may be another user's, from before owners were recorded.
    async fn enter_context(
        &self,
        context_id: &ContextId,
        caller: Caller<'_>,
    ) -> Result<(), A2AError>;
}

/// Async task querying: listing tasks with filtering and pagination.
///
/// Kept distinct from [`AsyncTaskLifecycle`] so a handler that only stores and
/// mutates individual tasks is not forced to implement cross-task search.
#[async_trait]
pub trait AsyncTaskQuery: Send + Sync {
    /// List the tasks `caller` may see a page at a time (A2A v1.0.0
    /// `ListTasks`), the one whose status was set last first.
    ///
    /// The caller is a filter like the others: `total_size` and the page tokens
    /// tell only of what it may see. What that is follows
    /// [`AsyncTaskLifecycle::authorize_context`]; [`Caller::Agent`] sees every
    /// task.
    ///
    /// A page token marks a place in that order rather than a number of tasks to
    /// skip, so a client that pages through sees every task whose status does
    /// not change meanwhile exactly once. The last page has an empty one.
    ///
    /// A parameter that cannot be read is refused with
    /// [`A2AError::ValidationError`], a page token this store did not write
    /// among them: ignoring it would answer a question nobody asked.
    async fn list(
        &self,
        params: &ListTasksParams,
        caller: Caller<'_>,
    ) -> Result<ListTasksResult, A2AError>;
}

/// Optimistic-concurrency control over task mutations.
///
/// A distinct capability from [`AsyncTaskLifecycle`] (hex rule 2 — narrow ports):
/// a store that needs lost-update protection implements this, while the plain
/// lifecycle path stays version-free for callers that don't. The version is a
/// monotonic counter the store bumps on **every** successful mutation, including
/// the unversioned [`AsyncTaskLifecycle`] writes — so the two views never drift.
///
/// The classic read-modify-write loop:
///
/// ```
/// # use a2a_rs::{AsyncTaskVersioning, VersionedTask};
/// # use a2a_rs::domain::{A2AError, Message, TaskId, TaskState};
/// # async fn read_modify_write(
/// #     store: &impl AsyncTaskVersioning,
/// #     id: TaskId,
/// #     next_state: TaskState,
/// #     msg: Option<Message>,
/// # ) -> Result<(), A2AError> {
/// let VersionedTask { task, version } = store.get_versioned(&id, None).await?;
/// // … decide the next state from `task` …
/// let _ = &task;
/// match store.update_status_checked(&id, version, next_state, msg).await {
///     Ok(updated) => { /* committed at updated.version */ }
///     Err(A2AError::VersionConflict { .. }) => { /* re-read and retry */ }
///     Err(e) => return Err(e),
/// }
/// # Ok(())
/// # }
/// ```
#[async_trait]
pub trait AsyncTaskVersioning: Send + Sync {
    /// Current stored version of a task. Bumped on every successful mutation.
    async fn version(&self, id: &TaskId) -> Result<u64, A2AError>;

    /// Fetch a task together with its current version (history-limited as in
    /// [`AsyncTaskLifecycle::get`]).
    async fn get_versioned(
        &self,
        id: &TaskId,
        history_length: Option<u32>,
    ) -> Result<VersionedTask, A2AError>;

    /// Update status only if the stored version equals `expected`.
    ///
    /// On success returns the mutated task and its newly bumped version. If the
    /// stored version has advanced past `expected`, fails with
    /// [`A2AError::VersionConflict`] and leaves the task untouched.
    async fn update_status_checked(
        &self,
        id: &TaskId,
        expected: u64,
        state: TaskState,
        message: Option<Message>,
    ) -> Result<VersionedTask, A2AError>;
}

/// Keeping what a task produced on the task.
///
/// Streaming hands an artifact to whoever is listening, and nothing else keeps
/// it. A store that implements this lets the handler write each artifact once
/// it is finished, so `GetTask` and `ListTasks` with `includeArtifacts` return
/// it to a client that was not listening. A separate capability from
/// [`AsyncTaskLifecycle`] (hex rule 2), so a store that keeps no artifacts is
/// not made to claim it does.
///
/// A write is a mutation, so it bumps the version [`AsyncTaskVersioning`]
/// reads.
#[async_trait]
pub trait AsyncTaskArtifacts: Send + Sync {
    /// Keep `artifact` on the task, in place of the one with the same
    /// `artifact_id` if there is one, and after the others if not.
    ///
    /// Whole artifacts only: the store does not join streamed chunks.
    async fn put_artifact(&self, id: &TaskId, artifact: Artifact) -> Result<(), A2AError>;
}

/// Validation conveniences over [`AsyncTaskLifecycle`].
///
/// Blanket-implemented for every `AsyncTaskLifecycle`, so implementors get these
/// for free and only ever stub the core primitives. Constructing a [`TaskId`]
/// from request parameters performs the empty-string validation, so these
/// wrappers parse the wire parameters once at the boundary.
#[async_trait]
pub trait AsyncTaskLifecycleExt: AsyncTaskLifecycle {
    /// Validate query parameters, then fetch the task.
    async fn get_validated(&self, params: &TaskQueryParams) -> Result<Task, A2AError> {
        let id: TaskId = params.id.parse()?;
        if let Some(history_length) = params.history_length
            && history_length > 1000
        {
            return Err(A2AError::ValidationError {
                field: "history_length".to_string(),
                message: "History length cannot exceed 1000".to_string(),
            });
        }
        self.get(&id, params.history_length).await
    }

    /// Validate ID parameters, then cancel the task.
    async fn cancel_validated(&self, params: &TaskIdParams) -> Result<Task, A2AError> {
        let id: TaskId = params.id.parse()?;
        self.cancel(&id).await
    }
}

impl<T: AsyncTaskLifecycle + ?Sized> AsyncTaskLifecycleExt for T {}
