//! Bridge that exposes A2A agents as MCP tools

use crate::{
    converters::{
        CONTEXT_ID_PROPERTY, SkillSchemas, SkillToolConverter, TASK_ID_PROPERTY,
        TaskResultConverter,
    },
    error::{A2aMcpError, Result},
};
use a2a_rs::{
    adapter::transport::http::HttpClient,
    domain::{
        AgentCard, Message, Part, Role, SendCompletion, Task, TaskArtifactUpdateEvent, TaskState,
        TaskStateExt, error::A2AError,
    },
    port::client::Transport,
    port::{AsyncMessageHandler, AuthPrincipal},
};
use async_trait::async_trait;
use futures::{Stream, StreamExt};
use rmcp::{ErrorData as McpError, RoleServer, ServerHandler, model::*, service::RequestContext};
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::Arc;
use tokio::sync::Mutex;
use tracing::{debug, error, info, warn};

/// Metadata key under which [`AgentToMcpBridge`] records the id of the skill
/// a call is for.
///
/// Every message the bridge sends to the agent — a `tools/call`, a
/// `prompts/get`, and the answer to a question a task stopped on, whether the
/// answer came from an elicitation or from `tasks/update` — carries the skill's
/// id from the agent's card in [`Message::metadata`] at this key, as a JSON
/// string. An agent whose card serves several skills reads it to tell which of
/// them was called when the message itself does not say.
///
/// It is a key of its own rather than
/// [`MCP_TOOL_CALL_METADATA_KEY`](crate::MCP_TOOL_CALL_METADATA_KEY): a message
/// carrying that key is an MCP tool call to
/// [`McpToA2ABridge`](crate::McpToA2ABridge), which would run it instead of
/// handing it to the agent's handler.
///
/// The key rides in [`Message::metadata`], so it reaches the agent through
/// every [`BridgeBackend`], the HTTP one included.
///
/// Message metadata is set by the sender and is not authenticated: an agent
/// reachable directly over A2A can be sent any value under this key. Treat
/// the id as advisory — which tool the bridge handled the call for — not as
/// an authorization check.
pub const SKILL_ID_METADATA_KEY: &str = "a2a_rs_skill_id";

/// The metadata key of the message with which the bridge itself says, in its copy
/// of a task, that the call to the agent failed.
const CALL_ERROR_METADATA_KEY: &str = "a2a_rs_call_error";

/// Makes a task's id from the id of the skill the call is for.
type MakeTaskId = dyn Fn(&str) -> String + Send + Sync;

/// What an agent says about a task while it works on it.
pub type TaskUpdates =
    Pin<Box<dyn Stream<Item = std::result::Result<a2a_rs::StreamItem, A2AError>> + Send>>;

/// The updates a subscription gives, with its failure in place of the first of
/// them. It matters only once there is something to wait for.
fn updates_from(
    subscribed: std::result::Result<Option<TaskUpdates>, A2AError>,
) -> Option<TaskUpdates> {
    subscribed.unwrap_or_else(|e| Some(futures::stream::iter([Err(e)]).boxed()))
}

/// Backend abstraction the bridge uses to reach the wrapped A2A agent.
///
/// Implementations of this trait are responsible for invoking skill messages,
/// subscribing to progress streams, and fetching task states.
#[async_trait]
pub trait BridgeBackend: Send + Sync {
    /// Send a message to invoke or continue an A2A task.
    async fn invoke(
        &self,
        task_id: &str,
        message: &Message,
        context_id: Option<&str>,
    ) -> std::result::Result<Task, A2AError>;

    /// Subscribe to real-time status and artifact updates for a running task.
    ///
    /// Returns `Ok(Some(stream))` if streaming is supported, or `Ok(None)` otherwise.
    async fn subscribe(
        &self,
        _task_id: &str,
    ) -> std::result::Result<Option<TaskUpdates>, A2AError> {
        Ok(None)
    }

    /// Send a message as [`invoke`](Self::invoke) does, and listen to what the
    /// agent says from then on.
    ///
    /// An agent may say all it has to, and end the task, before it has answered
    /// the message, so the updates have to begin with the message. The default
    /// subscribes once it is answered, which will do for a subscription that
    /// opens with the task as it stands. A backend whose subscription gives only
    /// what is new has to open it first, as [`HandlerBackend`] does.
    ///
    /// Returns no updates for a task that has ended, and where
    /// [`subscribe`](Self::subscribe) has none to give.
    async fn invoke_and_listen(
        &self,
        task_id: &str,
        message: &Message,
        context_id: Option<&str>,
    ) -> std::result::Result<(Task, Option<TaskUpdates>), A2AError> {
        let task = self.invoke(task_id, message, context_id).await?;
        let updates = if TaskResultConverter::is_task_final(&task) {
            None
        } else {
            updates_from(self.subscribe(&task.id).await)
        };
        Ok((task, updates))
    }

    /// Fetch the current state of a task by ID.
    ///
    /// Returns `Ok(Some(task))` if task retrieval is supported, or `Ok(None)` otherwise.
    ///
    /// `tasks/update` uses this to take up a task the bridge did not start,
    /// such as one after a restart: it needs the task's state and its history
    /// to find the skill that asked. A backend that cannot read tasks returns
    /// `Ok(None)`, and the bridge then refuses the update. The in-process
    /// [`HandlerBackend`] does not implement this method.
    async fn get_task(&self, _task_id: &str) -> std::result::Result<Option<Task>, A2AError> {
        Ok(None)
    }

    /// Fetch list of tasks (optional fallback).
    async fn list_tasks(
        &self,
        _params: &a2a_rs::domain::core::task::ListTasksParams,
    ) -> std::result::Result<Option<Vec<Task>>, A2AError> {
        Ok(None)
    }

    /// Cancel a running task.
    async fn cancel_task(&self, _task_id: &str) -> std::result::Result<Task, A2AError> {
        Err(A2AError::InvalidParams(
            "Cancellation not supported by this backend".to_string(),
        ))
    }

    /// This backend acting for `caller`, one of several that the bridge serves.
    ///
    /// What the backend returned reaches the agent as `caller`, so the agent can
    /// decide which tasks and conversations are theirs. The bridge decides
    /// nothing about that: it asks for this backend anew with every request, and
    /// uses no other for it.
    ///
    /// `None`, which is the default, says that the agent cannot tell the callers
    /// of this backend apart. The bridge then refuses to serve a caller it has a
    /// name for, because the agent would show each of them everybody's tasks.
    fn for_caller(self: Arc<Self>, _caller: &AuthPrincipal) -> Option<Arc<dyn BridgeBackend>> {
        None
    }
}

/// A backend for each caller, for an agent that tells its callers apart by the
/// credentials they come with.
///
/// ```
/// use std::sync::Arc;
/// use a2a_mcp::bridge::agent_to_mcp::{BridgeBackend, HttpBackend, PerCallerBackend};
/// use a2a_rs::HttpClient;
/// # fn agent_token_of(caller: &str) -> String { caller.to_string() }
///
/// let backend = PerCallerBackend::new(|caller| {
///     let token = agent_token_of(&caller.id);
///     let client = HttpClient::with_auth("https://agent.example.com".to_string(), token);
///     Arc::new(HttpBackend { client }) as Arc<dyn BridgeBackend>
/// });
/// ```
///
/// It is called with every request. A caller's own token for the MCP server is
/// not one for the agent, and MCP forbids passing it on.
///
/// Returning the same credentials for two callers makes them one to the agent:
/// each then reaches the other's tasks.
pub struct PerCallerBackend<F>(F);

impl<F> PerCallerBackend<F>
where
    F: Fn(&AuthPrincipal) -> Arc<dyn BridgeBackend> + Send + Sync + 'static,
{
    /// Reach the agent for each caller through the backend `make` returns.
    pub fn new(make: F) -> Self {
        Self(make)
    }
}

#[async_trait]
impl<F> BridgeBackend for PerCallerBackend<F>
where
    F: Fn(&AuthPrincipal) -> Arc<dyn BridgeBackend> + Send + Sync + 'static,
{
    async fn invoke(
        &self,
        _task_id: &str,
        _message: &Message,
        _context_id: Option<&str>,
    ) -> std::result::Result<Task, A2AError> {
        Err(A2AError::InvalidRequest(
            "The agent is reached for a caller, and this request has none".to_string(),
        ))
    }

    fn for_caller(self: Arc<Self>, caller: &AuthPrincipal) -> Option<Arc<dyn BridgeBackend>> {
        Some((self.0)(caller))
    }
}

/// HTTP backend for the bridge, which reaches the agent over ConnectRPC.
///
/// The agent sees one caller, whoever `client` signs in as. A bridge that serves
/// several gets one of these for each from a [`PerCallerBackend`].
pub struct HttpBackend {
    pub client: HttpClient,
}

#[async_trait]
impl BridgeBackend for HttpBackend {
    async fn invoke(
        &self,
        task_id: &str,
        message: &Message,
        context_id: Option<&str>,
    ) -> std::result::Result<Task, A2AError> {
        // An MCP tool call is request/response: the caller wants the agent's
        // answer, not an acknowledgement, and has no poll loop of its own.
        self.client
            .send_task_message(
                Some(task_id),
                message,
                context_id,
                None,
                SendCompletion::WhenSettled,
            )
            .await
    }

    async fn get_task(&self, task_id: &str) -> std::result::Result<Option<Task>, A2AError> {
        self.client.get_task(task_id, None::<u32>).await.map(Some)
    }

    async fn list_tasks(
        &self,
        params: &a2a_rs::domain::core::task::ListTasksParams,
    ) -> std::result::Result<Option<Vec<Task>>, A2AError> {
        self.client
            .list_tasks(params)
            .await
            .map(|res| Some(res.tasks))
    }

    async fn cancel_task(&self, task_id: &str) -> std::result::Result<Task, A2AError> {
        self.client.cancel_task(task_id).await
    }
}

/// In-process backend for the bridge, dispatching calls directly to local handlers.
pub struct HandlerBackend<H: AsyncMessageHandler + Send + Sync + 'static> {
    pub handler: H,
    pub streaming_handler: Option<Arc<dyn a2a_rs::port::AsyncStreamingHandler>>,
}

impl<H> HandlerBackend<H>
where
    H: AsyncMessageHandler + Send + Sync + 'static,
{
    /// Create a new in-process handler backend without streaming.
    pub fn new(handler: H) -> Self {
        Self {
            handler,
            streaming_handler: None,
        }
    }

    /// Create a new in-process handler backend with a streaming handler.
    pub fn with_streaming(
        handler: H,
        streaming_handler: Arc<dyn a2a_rs::port::AsyncStreamingHandler>,
    ) -> Self {
        Self {
            handler,
            streaming_handler: Some(streaming_handler),
        }
    }

    /// Hand the message to the agent for `caller`, or for nobody in particular.
    async fn invoke_as(
        &self,
        caller: Option<&AuthPrincipal>,
        task_id: &str,
        message: &Message,
        context_id: Option<&str>,
    ) -> std::result::Result<Task, A2AError> {
        let ctx = a2a_rs::port::RequestContext::anonymous()
            .with_context(context_id.unwrap_or_default())
            .with_principal(caller.cloned());
        self.handler
            .handle_message_flow(task_id, message.clone(), &ctx)
            .await
    }

    async fn invoke_and_listen_as(
        &self,
        caller: Option<&AuthPrincipal>,
        task_id: &str,
        message: &Message,
        context_id: Option<&str>,
    ) -> std::result::Result<(Task, Option<TaskUpdates>), A2AError> {
        let mut updates = updates_from(self.subscribe(task_id).await);
        let task = self.invoke_as(caller, task_id, message, context_id).await?;
        if task.id != task_id {
            updates = updates_from(self.subscribe(&task.id).await);
        }
        Ok((task, updates))
    }
}

#[async_trait]
impl<H> BridgeBackend for HandlerBackend<H>
where
    H: AsyncMessageHandler + Send + Sync + 'static,
{
    async fn invoke(
        &self,
        task_id: &str,
        message: &Message,
        context_id: Option<&str>,
    ) -> std::result::Result<Task, A2AError> {
        self.invoke_as(None, task_id, message, context_id).await
    }

    async fn invoke_and_listen(
        &self,
        task_id: &str,
        message: &Message,
        context_id: Option<&str>,
    ) -> std::result::Result<(Task, Option<TaskUpdates>), A2AError> {
        self.invoke_and_listen_as(None, task_id, message, context_id)
            .await
    }

    async fn subscribe(&self, task_id: &str) -> std::result::Result<Option<TaskUpdates>, A2AError> {
        if let Some(ref sh) = self.streaming_handler {
            let stream = sh.combined_update_stream(task_id, None).await?;
            let mapped = stream.map(|res| {
                res.map(|seq| match seq.event {
                    a2a_rs::port::UpdateEvent::StatusUpdate(status) => {
                        a2a_rs::StreamItem::StatusUpdate(status)
                    }
                    a2a_rs::port::UpdateEvent::ArtifactUpdate(artifact) => {
                        a2a_rs::StreamItem::ArtifactUpdate(artifact)
                    }
                })
            });
            Ok(Some(Box::pin(mapped)))
        } else {
            Ok(None)
        }
    }

    fn for_caller(self: Arc<Self>, caller: &AuthPrincipal) -> Option<Arc<dyn BridgeBackend>> {
        Some(Arc::new(HandlerForCaller {
            backend: self,
            caller: caller.clone(),
        }))
    }
}

/// A [`HandlerBackend`] acting for one caller, whom the handler finds in its
/// request context as it does behind an A2A server.
struct HandlerForCaller<H: AsyncMessageHandler + Send + Sync + 'static> {
    backend: Arc<HandlerBackend<H>>,
    caller: AuthPrincipal,
}

#[async_trait]
impl<H> BridgeBackend for HandlerForCaller<H>
where
    H: AsyncMessageHandler + Send + Sync + 'static,
{
    async fn invoke(
        &self,
        task_id: &str,
        message: &Message,
        context_id: Option<&str>,
    ) -> std::result::Result<Task, A2AError> {
        self.backend
            .invoke_as(Some(&self.caller), task_id, message, context_id)
            .await
    }

    async fn invoke_and_listen(
        &self,
        task_id: &str,
        message: &Message,
        context_id: Option<&str>,
    ) -> std::result::Result<(Task, Option<TaskUpdates>), A2AError> {
        self.backend
            .invoke_and_listen_as(Some(&self.caller), task_id, message, context_id)
            .await
    }

    async fn subscribe(&self, task_id: &str) -> std::result::Result<Option<TaskUpdates>, A2AError> {
        self.backend.subscribe(task_id).await
    }
}

/// Says who makes a request, `None` when it cannot tell.
type NameCaller = dyn Fn(&RequestContext<RoleServer>) -> Option<AuthPrincipal> + Send + Sync;

/// How the bridge knows who makes a request.
#[derive(Clone)]
enum Callers {
    /// By what the sign-in layer of the HTTP server left on the request. A
    /// request that comes any other way is from the one client of its transport.
    SignedIn,
    /// It does not have to: there is one, or they may see each other's tasks.
    One,
    /// The host says.
    Named(Arc<NameCaller>),
}

/// What the bridge remembers of one caller's tasks.
#[derive(Clone, Default)]
struct Kept {
    tasks_cache: Arc<Mutex<HashMap<String, Task>>>,
    task_skills: Arc<Mutex<HashMap<String, String>>>,
}

/// Bridge that exposes A2A agent skills as MCP tools
///
/// This allows MCP clients to invoke A2A agent capabilities through the MCP protocol.
/// Each skill from the A2A agent becomes a callable MCP tool.
///
/// The bridge can reach the agent in two ways:
///
/// * **HTTP** — [`AgentToMcpBridge::new`] takes an [`HttpClient`] and speaks
///   ConnectRPC. Use this when the agent lives in another process or on another
///   host.
/// * **In-process** — [`AgentToMcpBridge::with_handler`] takes an
///   [`AsyncMessageHandler`] directly and calls it without going through the
///   network. Use this when the bridge and the agent live in the same process
///   to avoid a loopback HTTP server.
///
/// Every message sent to the agent names the skill the call is for in its
/// metadata under [`SKILL_ID_METADATA_KEY`].
///
/// [`AgentToMcpBridge::with_task_ids`] makes the ids of the tasks calls start.
///
/// # Who is calling
///
/// A bridge remembers the tasks of its calls, and its clones share what it
/// remembers. Each caller is served from their own part of that, and the agent is
/// told who they are.
///
/// Over HTTP the caller is the [`AuthPrincipal`] in the request's extensions,
/// where [`a2a_rs::adapter::with_auth`] puts it. For another way to sign in, say
/// who calls with [`AgentToMcpBridge::with_callers`]. An HTTP request from nobody
/// the bridge can name is refused, unless [`AgentToMcpBridge::with_one_caller`]
/// says that there is nobody to tell apart.
///
/// Over any other transport, such as stdio, everybody a bridge and its clones
/// serve is one caller.
#[derive(Clone)]
pub struct AgentToMcpBridge {
    /// Backend used to dispatch tool calls to the wrapped agent
    backend: Arc<dyn BridgeBackend>,
    /// Agent card containing skills and metadata
    agent_card: Arc<AgentCard>,
    /// Cached list of MCP tools generated from agent skills
    tools: Arc<Vec<Tool>>,
    /// The typed skills' schemas, read once from the card's extension. A
    /// skill with an entry here is called with a data part; one without, with
    /// a `message` string.
    schemas: Arc<SkillSchemas>,
    /// Namespace prefix used for tools/prompts/resources
    namespace: String,
    /// How to tell who makes a request
    callers: Callers,
    /// What is kept for each caller with a name, by principal id. The two fields
    /// after this are those of the caller being served, see [`Self::for_request`].
    kept: Arc<std::sync::Mutex<HashMap<String, Kept>>>,
    /// Cache of tasks processed by this bridge (useful for in-process backends)
    tasks_cache: Arc<Mutex<HashMap<String, Task>>>,
    /// The skill each task in flight belongs to, so `tasks/update` can send
    /// the next message on it. Dropped when the task settles. A call that
    /// names a task in flight on another skill is refused, so the entry does
    /// not change while the task is in flight.
    task_skills: Arc<Mutex<HashMap<String, String>>>,
    /// Makes the id of the task a call starts, from the id of its skill.
    /// `None` makes a random UUID.
    task_ids: Option<Arc<MakeTaskId>>,
    /// How long a `tools/call` blocks before answering with a task id, for a
    /// client that declared the tasks extension. `None` never makes a task,
    /// so every call blocks to the end.
    task_grace: Option<std::time::Duration>,
    /// Optional custom name for the MCP server
    mcp_server_name: Option<String>,
    /// Optional custom version for the MCP server
    mcp_server_version: Option<String>,
}

impl AgentToMcpBridge {
    /// Create a new bridge from an A2A agent reached over HTTP.
    ///
    /// The agent's **name** — [`AgentCard::name`] — is the namespace of the
    /// resulting MCP tool names, so several agents can coexist on one MCP
    /// server. It used to be the agent's URL, which changes when the
    /// deployment does and gave a loopback agent a tool name starting with a
    /// digit; the name is what a tool name should follow. Gemini caps a
    /// function name at 64 characters, so a long agent name with a long skill
    /// id is the caller's to shorten through [`Self::with_namespace`].
    ///
    /// When the agent lives in the same process as the bridge, prefer
    /// [`Self::with_handler`] to skip the loopback HTTP hop.
    ///
    /// # Arguments
    ///
    /// * `client` - A2A client configured to communicate with the agent
    /// * `agent_card` - The agent's capabilities card (its `name` is used for namespacing)
    pub fn new(client: HttpClient, agent_card: AgentCard) -> Self {
        let namespace = agent_card.name.clone();
        Self::with_namespace(client, agent_card, namespace)
    }

    /// Create a new HTTP-backed bridge with an explicit tool-name namespace.
    ///
    /// Prefer [`Self::new`] unless you need the MCP tool names to be namespaced
    /// by something other than the agent's `name` (a short alias for a long
    /// name, or one that stays put across a rename).
    pub fn with_namespace(client: HttpClient, agent_card: AgentCard, namespace: String) -> Self {
        Self::from_backend(Arc::new(HttpBackend { client }), agent_card, namespace)
    }

    /// Create a new bridge that calls an in-process A2A handler directly.
    ///
    /// Use this when the bridge and the A2A agent live in the same process —
    /// it avoids spawning a loopback HTTP server and threads the call straight
    /// through [`AsyncMessageHandler::process_message`]. The namespace defaults
    /// to [`AgentCard::name`]; override with [`Self::with_handler_and_namespace`].
    ///
    /// The handler backend cannot read tasks, so a bridge built this way cannot
    /// take up a task it did not start, such as one after a restart; use
    /// [`Self::from_backend`] with a backend whose
    /// [`BridgeBackend::get_task`] returns the task for that.
    ///
    /// # Arguments
    ///
    /// * `handler` - The A2A message handler to dispatch tool calls to
    /// * `agent_card` - The agent's capabilities card (its `name` is used for namespacing)
    pub fn with_handler<H>(handler: H, agent_card: AgentCard) -> Self
    where
        H: AsyncMessageHandler + Send + Sync + 'static,
    {
        let namespace = agent_card.name.clone();
        Self::with_handler_and_namespace(handler, agent_card, namespace)
    }

    /// Create a new in-process bridge with an explicit tool-name namespace.
    ///
    /// See [`Self::with_handler`] for when to prefer the in-process backend
    /// over the HTTP one, and [`Self::with_namespace`] for when an explicit
    /// namespace is useful.
    pub fn with_handler_and_namespace<H>(
        handler: H,
        agent_card: AgentCard,
        namespace: String,
    ) -> Self
    where
        H: AsyncMessageHandler + Send + Sync + 'static,
    {
        Self::from_backend(
            Arc::new(HandlerBackend::new(handler)),
            agent_card,
            namespace,
        )
    }

    /// Create a new in-process bridge that supports streaming updates.
    ///
    /// Like [`Self::with_handler`], the handler backend cannot read tasks, so
    /// a task it did not start cannot be taken up after a restart; use
    /// [`Self::from_backend`] with a backend whose
    /// [`BridgeBackend::get_task`] returns the task for that.
    pub fn with_handler_and_streaming<H, S>(
        handler: H,
        streaming_handler: S,
        agent_card: AgentCard,
    ) -> Self
    where
        H: AsyncMessageHandler + Send + Sync + 'static,
        S: a2a_rs::port::AsyncStreamingHandler + 'static,
    {
        let namespace = agent_card.name.clone();
        Self::with_handler_streaming_and_namespace(
            handler,
            streaming_handler,
            agent_card,
            namespace,
        )
    }

    /// Create a new in-process bridge that supports streaming updates with an explicit namespace.
    pub fn with_handler_streaming_and_namespace<H, S>(
        handler: H,
        streaming_handler: S,
        agent_card: AgentCard,
        namespace: String,
    ) -> Self
    where
        H: AsyncMessageHandler + Send + Sync + 'static,
        S: a2a_rs::port::AsyncStreamingHandler + 'static,
    {
        Self::from_backend(
            Arc::new(HandlerBackend::with_streaming(
                handler,
                Arc::new(streaming_handler),
            )),
            agent_card,
            namespace,
        )
    }

    /// Create a bridge from a custom backend implementation.
    pub fn from_backend(
        backend: Arc<dyn BridgeBackend>,
        agent_card: AgentCard,
        namespace: String,
    ) -> Self {
        let schemas = SkillSchemas::from_card(&agent_card);
        let tools: Vec<Tool> = agent_card
            .skills
            .iter()
            .map(|skill| {
                SkillToolConverter::skill_to_tool(skill, &namespace, schemas.get(&skill.id))
            })
            .collect();

        info!(
            "Created AgentToMcpBridge for agent '{}' with {} tools ({} typed)",
            agent_card.name,
            tools.len(),
            schemas.0.len()
        );

        Self {
            backend,
            agent_card: Arc::new(agent_card),
            tools: Arc::new(tools),
            schemas: Arc::new(schemas),
            namespace,
            callers: Callers::SignedIn,
            kept: Arc::default(),
            tasks_cache: Arc::new(Mutex::new(HashMap::new())),
            task_skills: Arc::new(Mutex::new(HashMap::new())),
            task_ids: None,
            task_grace: Some(DEFAULT_TASK_GRACE),
            mcp_server_name: None,
            mcp_server_version: None,
        }
    }

    /// Set custom MCP server metadata (name and version) to be advertised as
    /// the `serverInfo` implementation identity.
    pub fn with_mcp_metadata(mut self, name: Option<String>, version: Option<String>) -> Self {
        self.mcp_server_name = name;
        self.mcp_server_version = version;
        self
    }

    /// Say who makes each request, for a host whose users sign in some other way
    /// than through [`a2a_rs::adapter::with_auth`].
    ///
    /// `name` is given the request as rmcp has it. Over HTTP the headers, and what
    /// a layer in front left in the extensions, are in the
    /// [`http::request::Parts`] in `ctx.extensions`. A request `name` returns
    /// `None` for is refused.
    ///
    /// The principal's `id` is what tells callers apart. It must come from
    /// something the host has checked, and not from what a client says of itself.
    pub fn with_callers(
        mut self,
        name: impl Fn(&RequestContext<RoleServer>) -> Option<AuthPrincipal> + Send + Sync + 'static,
    ) -> Self {
        self.callers = Callers::Named(Arc::new(name));
        self
    }

    /// Serve everybody who reaches this bridge as one caller, over HTTP too.
    ///
    /// For a server that one person uses, or whose users may see each other's
    /// tasks: everybody can list and read them all, answer what they ask, and go
    /// on in their conversations. The agent is told of no caller.
    pub fn with_one_caller(mut self) -> Self {
        self.callers = Callers::One;
        self
    }

    /// Who makes a request, or `None` for a bridge with nobody to tell apart.
    fn caller_of(
        &self,
        ctx: &RequestContext<RoleServer>,
    ) -> std::result::Result<Option<AuthPrincipal>, McpError> {
        let named = match &self.callers {
            Callers::One => return Ok(None),
            Callers::Named(name) => name(ctx),
            Callers::SignedIn => match ctx.extensions.get::<http::request::Parts>() {
                None => return Ok(None),
                Some(request) => request.extensions.get::<AuthPrincipal>().cloned(),
            },
        };
        named.map(Some).ok_or_else(|| {
            error!(
                "Refused an MCP request because nothing says who makes it. Sign callers in with \
                 `a2a_rs::adapter::with_auth`, or name them with \
                 `AgentToMcpBridge::with_callers`. If there is nobody to tell apart, say so with \
                 `AgentToMcpBridge::with_one_caller`"
            );
            McpError::invalid_request("This server cannot tell who is calling", None)
        })
    }

    /// The bridge as whoever makes this request may use it: with their tasks and
    /// no others, and a backend that acts for them.
    ///
    /// Everything that touches a task starts here.
    fn for_request(&self, ctx: &RequestContext<RoleServer>) -> std::result::Result<Self, McpError> {
        let Some(caller) = self.caller_of(ctx)? else {
            return Ok(self.clone());
        };
        let Some(backend) = self.backend.clone().for_caller(&caller) else {
            error!(
                "Refused an MCP request because the agent cannot be told who makes it, and would \
                 show every caller everybody's tasks. Give the bridge a `PerCallerBackend`, or a \
                 backend that implements `BridgeBackend::for_caller`"
            );
            return Err(McpError::internal_error(
                "This server cannot tell the agent who is calling",
                None,
            ));
        };
        let kept = {
            let mut kept = self.kept.lock().unwrap_or_else(|e| e.into_inner());
            kept.entry(caller.id).or_default().clone()
        };
        Ok(Self {
            backend,
            tasks_cache: kept.tasks_cache,
            task_skills: kept.task_skills,
            ..self.clone()
        })
    }

    /// Make the id of each task a call starts with `make`, which is given the
    /// id of the skill the call is for. Without it an id is a random UUID.
    ///
    /// The client, the backend and every later request about the task use the
    /// id `make` returns. `tasks/get`, `tasks/cancel`, `tasks/update` and
    /// `resources/read` carry a task's id and nothing else about it, so a host
    /// in front of several agents can put in the id which of them has the
    /// task.
    ///
    /// Each id must be new and non-empty, and hard to guess where the id
    /// alone lets a caller read or answer the task. A blank id from `make`
    /// is replaced by a random UUID. A client can still name an id of its own
    /// in `task_id`, which `make` does not see: the backend decides whether
    /// to take it.
    pub fn with_task_ids(mut self, make: impl Fn(&str) -> String + Send + Sync + 'static) -> Self {
        self.task_ids = Some(Arc::new(make));
        self
    }

    /// The id of the task a call to `skill_id` is for: the one the client
    /// names, or a new one.
    fn task_id_for(&self, skill_id: &str, named: Option<&serde_json::Value>) -> String {
        if let Some(id) = Self::named(named) {
            return id;
        }
        if let Some(make) = &self.task_ids {
            let id = make(skill_id);
            if !id.trim().is_empty() {
                return id;
            }
            debug!(
                "The task-id hook returned an empty id for skill '{skill_id}'; using a random UUID"
            );
        }
        uuid::Uuid::new_v4().to_string()
    }

    /// How long a `tools/call` waits before answering with a task id instead
    /// of a result. Defaults to [`DEFAULT_TASK_GRACE`].
    ///
    /// Only a client that declared the `io.modelcontextprotocol/tasks`
    /// extension is answered this way; every other client blocks to the end
    /// whatever this says.
    pub fn with_task_grace_period(mut self, grace: std::time::Duration) -> Self {
        self.task_grace = Some(grace);
        self
    }

    /// Never answer a `tools/call` with a task: every call blocks until the
    /// agent is done, as it did before the tasks extension.
    ///
    /// For a deployment whose agents are all quick, where a task id is one
    /// more round trip for nothing.
    pub fn without_task_results(mut self) -> Self {
        self.task_grace = None;
        self
    }

    fn create_artifact_uri(&self, task_id: &str, artifact_id: &str) -> String {
        let sanitized_ns = SkillToolConverter::sanitize_namespace(&self.namespace);
        format!(
            "a2a-artifact://{}/{}/{}",
            sanitized_ns, task_id, artifact_id
        )
    }

    fn parse_artifact_uri(uri: &str) -> std::result::Result<(String, String), McpError> {
        let prefix = "a2a-artifact://";
        if !uri.starts_with(prefix) {
            return Err(McpError::invalid_params(
                format!("Invalid URI scheme (expected a2a-artifact://): {}", uri),
                None,
            ));
        }
        let path = &uri[prefix.len()..];
        let parts: Vec<&str> = path.split('/').collect();
        if parts.len() != 3 {
            return Err(McpError::invalid_params(
                format!("Invalid URI format: {}", uri),
                None,
            ));
        }
        Ok((parts[1].to_string(), parts[2].to_string()))
    }
}

/// Cancels a call's A2A task when the call is dropped before it has ended.
///
/// It is set before the message is sent: an agent reached over HTTP does its
/// work before it answers that.
struct TaskCancelGuard {
    backend: Arc<dyn BridgeBackend>,
    task_id: Option<String>,
}

impl Drop for TaskCancelGuard {
    fn drop(&mut self) {
        if let Some(ref id) = self.task_id {
            let backend = self.backend.clone();
            let id = id.clone();
            debug!("TaskCancelGuard dropping, canceling A2A task {}", id);
            tokio::spawn(async move {
                let _ = backend.cancel_task(&id).await;
            });
        }
    }
}

/// How often the polling fallback asks the agent for a task's state, and the
/// interval a task handed back to an MCP client is told to poll at.
const POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(500);

/// How long a `tools/call` waits for the agent before answering with a task
/// id instead of a result, for a client that declared the tasks extension.
///
/// SEP-2663 has no per-call opt-in and no `tasks/result`, so when to stop
/// blocking is the server's policy. Five seconds is under every MCP client
/// timeout seen so far and over the length of an ordinary agent turn, so a
/// tool that answers promptly still answers in the call.
pub const DEFAULT_TASK_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

/// How a client's user is asked something while the client waits for a call.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Elicit {
    /// By a request to the client, which the call waits for.
    Request,
    /// By answering the call with the question. The client makes the call again
    /// with its user's answer. MCP 2026-07-28 has no requests from a server to a
    /// client, and this in their place.
    Result,
}

/// What a call to a skill came to, for the client that waits for it.
enum Outcome {
    /// The tool's result. For a task that has only stopped it says how to go on
    /// with it.
    Result(CallToolResult),
    /// The agent's question, see [`Elicit::Result`].
    Question(InputRequiredResult),
}

impl From<Outcome> for CallToolResponse {
    fn from(outcome: Outcome) -> Self {
        match outcome {
            Outcome::Result(result) => result.into(),
            Outcome::Question(question) => question.into(),
        }
    }
}

/// Where a call in flight reports, and what it does when the agent asks a
/// question.
///
/// The difference is whether the `tools/call` that started it is still open.
/// It is not a property of the bridge: the same tool, on the same bridge, is
/// a blocking call for a client that did not declare the tasks extension and
/// a task for one that did.
#[derive(Clone)]
enum Drive {
    /// The request is open and this call is its answer. Progress goes on the
    /// request's token, and `InputRequired` is a question for the client's
    /// user.
    InRequest {
        peer: rmcp::service::Peer<RoleServer>,
        progress: Option<ProgressToken>,
        /// How to ask the client's user, `None` when the client declared no
        /// elicitation. Read from the request rather than the handshake, which
        /// the discover lifecycle does not fill.
        elicit: Option<Elicit>,
    },
    /// The request has been answered with a task id and the call is still
    /// running. Every change is a `notifications/tasks`, and `InputRequired`
    /// parks the task for `tasks/update` to answer.
    AsTask {
        peer: rmcp::service::Peer<RoleServer>,
    },
}

impl Drive {
    /// Whether the client is still waiting for the answer to its request.
    fn is_in_request(&self) -> bool {
        matches!(self, Self::InRequest { .. })
    }

    /// A call whose length nobody can predict has no measurable progress, so
    /// the state stands in for one.
    fn progress_for(state: &buffa::enumeration::EnumValue<a2a_rs::domain::TaskState>) -> f64 {
        use a2a_rs::domain::TaskState;
        use buffa::enumeration::EnumValue::Known;
        match state {
            Known(TaskState::Submitted) => 10.0,
            Known(TaskState::Working) => 50.0,
            Known(TaskState::InputRequired) => 75.0,
            Known(
                TaskState::Completed
                | TaskState::Failed
                | TaskState::Rejected
                | TaskState::Canceled,
            ) => 100.0,
            _ => 30.0,
        }
    }

    /// The task moved. Reported on the request's progress token, and never
    /// backwards — `floor` is the highest reported so far, because a stream
    /// that revisits `Working` after `InputRequired` would otherwise walk a
    /// progress bar back.
    async fn progress(&self, task: &Task, floor: &mut f64) {
        let Self::InRequest {
            peer,
            progress: Some(token),
            ..
        } = self
        else {
            return;
        };
        *floor = floor.max(Self::progress_for(&task.status.state));
        let mut param = ProgressNotificationParam::new(token.clone(), *floor).with_total(100.0);
        if let Some(message) = AgentToMcpBridge::status_text(task) {
            param = param.with_message(message);
        }
        let _ = peer.notify_progress(param).await;
    }

    /// A poll went round. Only a request in flight has anywhere to put that;
    /// a client holding a task is told about changes, not about attempts.
    async fn polled(&self, attempt: u32) {
        let Self::InRequest {
            peer,
            progress: Some(token),
            ..
        } = self
        else {
            return;
        };
        let param =
            ProgressNotificationParam::new(token.clone(), (f64::from(attempt) * 5.0).min(95.0))
                .with_total(100.0)
                .with_message(format!("Polling task status (attempt {attempt})"));
        let _ = peer.notify_progress(param).await;
    }

    /// The task changed, announced to a client holding it as a task.
    ///
    /// rmcp has no `notify_*` helper for `notifications/tasks`, so the
    /// notification is built and sent by hand. The body is the same
    /// `DetailedTask` `tasks/get` would return at this moment, which is what
    /// the extension specifies.
    async fn task_changed(&self, bridge: &AgentToMcpBridge, task: &Task) {
        let Self::AsTask { peer } = self else {
            return;
        };
        let detailed = match bridge.convert_to_mcp_task(task) {
            Ok(detailed) => detailed,
            Err(e) => {
                debug!("Task {} could not be described to the client: {e}", task.id);
                return;
            }
        };
        let notification = TaskStatusNotification::new(TaskStatusNotificationParams::new(detailed));
        if let Err(e) = peer
            .send_notification(ServerNotification::TaskStatusNotification(notification))
            .await
        {
            debug!("notifications/tasks for {} was not delivered: {e}", task.id);
        }
    }
}

impl AgentToMcpBridge {
    /// The conversation `task` is in, if the agent named one.
    fn context_of(task: &Task) -> Option<&str> {
        Some(task.context_id.as_str()).filter(|id| !id.is_empty())
    }

    /// The id a client named in an argument: a string with something in it.
    fn named(value: Option<&serde_json::Value>) -> Option<String> {
        value
            .and_then(|v| v.as_str())
            .filter(|id| !id.trim().is_empty())
            .map(str::to_string)
    }

    /// The refusal for a task that is not waiting for the caller's answer.
    fn task_not_waiting(task_id: &str) -> McpError {
        McpError::invalid_params(format!("Task {task_id} is not waiting for input"), None)
    }

    /// The refusal for a call that names a task id held for another skill.
    fn task_held_by(task_id: &str, held: &str, skill_id: &str) -> McpError {
        McpError::invalid_params(
            format!("Task {task_id} belongs to skill '{held}', not '{skill_id}'"),
            None,
        )
    }

    /// A task the caller asks for: as the backend has it, or else the copy the
    /// bridge kept when it ran the call for them.
    ///
    /// The copy also answers for a task the backend says is not there. An agent
    /// need not store its tasks, and may not have taken up the message yet. A
    /// refusal is another thing, and the copy does not go around it.
    async fn find_task(&self, task_id: &str) -> Option<Task> {
        match self.backend.get_task(task_id).await {
            Ok(Some(task)) => Some(task),
            Err(A2AError::ContextAccessDenied { .. }) => None,
            _ => self.tasks_cache.lock().await.get(task_id).cloned(),
        }
    }

    /// The skill of a task that waits for input and that this bridge did not
    /// start: one from before a restart, or from another session. It is read
    /// from the task the backend returns, whose messages carry it, and the
    /// task is then this bridge's as one it started is.
    ///
    /// Whether the caller may answer the task is the backend's to say, by not
    /// returning it.
    async fn take_up(&self, task_id: &str) -> std::result::Result<String, McpError> {
        let not_waiting = || Self::task_not_waiting(task_id);
        let task = self
            .read_task(task_id)
            .await?
            .filter(|task| task.status.state.is_interrupted())
            .ok_or_else(not_waiting)?;
        let skill_id = Self::skill_of(&task)
            .filter(|id| self.agent_card.skills.iter().any(|skill| &skill.id == id))
            .ok_or_else(not_waiting)?;
        self.tasks_cache
            .lock()
            .await
            .insert(task_id.to_string(), task);
        self.task_skills
            .lock()
            .await
            .insert(task_id.to_string(), skill_id.clone());
        Ok(skill_id)
    }

    /// A task to answer, as the backend has it. `None` when it returns none, and
    /// the refusal for a task it says is not there, or not the caller's.
    async fn read_task(&self, task_id: &str) -> std::result::Result<Option<Task>, McpError> {
        match self.backend.get_task(task_id).await {
            Ok(task) => Ok(task),
            Err(A2AError::TaskNotFound(_) | A2AError::ContextAccessDenied { .. }) => {
                Err(Self::task_not_waiting(task_id))
            }
            Err(e) => {
                debug!("Task {task_id} could not be read to answer it: {e}");
                Err(McpError::internal_error(
                    format!("Failed to read task {task_id}: {e}"),
                    None,
                ))
            }
        }
    }

    /// The skill a task is for, as the last message in it that a bridge sent says.
    fn skill_of(task: &Task) -> Option<String> {
        task.history.iter().rev().find_map(Self::skill_id_of)
    }

    /// The skill `message` is for, when a bridge sent it.
    fn skill_id_of(message: &Message) -> Option<String> {
        let metadata = serde_json::to_value(message.metadata.as_option()?).ok()?;
        Self::named(metadata.get(SKILL_ID_METADATA_KEY))
    }

    /// The metadata every message this bridge sends to the agent carries: the
    /// skill the call is for, under [`SKILL_ID_METADATA_KEY`].
    fn skill_metadata(skill_id: &str) -> ::buffa_types::google::protobuf::Struct {
        let mut map = serde_json::Map::new();
        map.insert(
            SKILL_ID_METADATA_KEY.to_string(),
            serde_json::Value::String(skill_id.to_string()),
        );
        serde_json::from_value::<::buffa_types::google::protobuf::Struct>(
            serde_json::Value::Object(map),
        )
        .expect("a string value is a valid Struct")
    }

    /// The text of what the agent says in a task's status, if there is any.
    fn status_text(task: &a2a_rs::domain::Task) -> Option<String> {
        TaskResultConverter::status_message(task)
            .map(|msg| {
                msg.parts
                    .iter()
                    .filter_map(|part| part.get_text())
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .filter(|text| !text.is_empty())
    }

    /// Bring the bridge's copy of a task up to date with a status the agent
    /// sent, as [`Task::update_status`] does: what is said in a status is part of
    /// the conversation, and the next status does not repeat it.
    fn apply_status(task: &mut Task, status: a2a_rs::domain::TaskStatus) {
        if let Some(message) = status.message.as_option()
            && !task
                .history
                .iter()
                .any(|m| m.message_id == message.message_id)
        {
            task.history.push(message.clone());
        }
        task.status = ::buffa::MessageField::some(status);
    }

    /// Bring the bridge's copy of a task up to date with an artifact, or with
    /// the next part of one.
    fn apply_artifact(task: &mut Task, event: TaskArtifactUpdateEvent) {
        if event.append.unwrap_or(false)
            && let Some(kept) = task
                .artifacts
                .iter_mut()
                .find(|kept| kept.artifact_id == event.artifact.artifact_id)
        {
            kept.parts.extend(event.artifact.parts);
        } else {
            task.put_artifact(event.artifact);
        }
    }

    /// The elicitation that asks the MCP client's user what an
    /// `InputRequired` task is waiting for: the status message as the
    /// question, one required string as the answer.
    fn elicitation_for(task: &a2a_rs::domain::Task) -> ElicitRequestParams {
        let question = Self::status_text(task)
            .unwrap_or_else(|| "The agent needs more input to continue.".to_string());
        let requested_schema = ElicitationSchema::builder()
            .required_string("answer")
            .build()
            .expect("one required string is a valid elicitation schema");
        ElicitRequestParams::FormElicitationParams {
            meta: None,
            message: question,
            requested_schema,
        }
    }

    /// The task's question as input requests, for a client that answers them with
    /// its next request. There is one, under [`Self::question_key`].
    fn input_requests_for(task: &Task) -> InputRequests {
        let question = ElicitRequest::new(Self::elicitation_for(task));
        InputRequests::from([(
            Self::question_key(task),
            InputRequest::Elicitation(question),
        )])
    }

    /// The key of the question a task waits on: the id of the message that asks
    /// it, or that came last.
    ///
    /// A key means one question for as long as the task lives. A client does not
    /// show its user a question under a key it has answered, and a response that
    /// arrives twice is not the answer to the next question.
    fn question_key(task: &Task) -> String {
        let asks = task.status.message.as_option().or(task.history.last());
        asks.map(|message| message.message_id.clone())
            .filter(|id| !id.is_empty())
            .unwrap_or_else(|| "input".to_string())
    }

    /// The text of the user's answer, out of the response to a question.
    ///
    /// An elicitation result answers with `{action, content}`; a client that
    /// sends the bare string it would have typed is taken at its word rather
    /// than refused, since the A2A task receives text either way.
    ///
    /// `None` is a refusal: the elicitation was declined or cancelled, or the
    /// response carries nothing.
    fn answer_from(response: &serde_json::Value) -> Option<String> {
        if let Some(text) = response.as_str() {
            return Some(text.to_string());
        }
        let object = response.as_object()?;
        match object.get("action").and_then(serde_json::Value::as_str) {
            Some("accept") | None => {}
            Some(_) => return None,
        }
        let content = object.get("content")?;
        content
            .get("answer")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
            .or_else(|| Some(content.to_string()))
    }

    /// The output schema of the skill a task is for, if it declares one. The
    /// messages in the task's history name the skill.
    fn output_schema_of(&self, task: &Task) -> Option<&serde_json::Value> {
        self.schemas
            .get(&Self::skill_of(task)?)?
            .output_schema
            .as_ref()
    }

    /// The A2A task as the tasks extension's `DetailedTask`: the state
    /// mapped, and what the state implies carried with it — the tool result
    /// for a task that has ended, the question for one waiting on input.
    ///
    /// A tool that failed has a result that says so, as it has in a call that
    /// waits. The extension keeps `failed` for a request that ended in a JSON-RPC
    /// error, which is a call the agent did not answer.
    fn convert_to_mcp_task(
        &self,
        task: &a2a_rs::domain::Task,
    ) -> std::result::Result<DetailedTask, McpError> {
        use a2a_rs::domain::TaskState;
        use buffa::enumeration::EnumValue::Known;

        fn object(value: impl serde::Serialize) -> JsonObject {
            serde_json::to_value(value)
                .ok()
                .and_then(|value| value.as_object().cloned())
                .unwrap_or_default()
        }

        let payload = match task.status.state {
            Known(TaskState::Failed) if Self::is_call_error(task) => {
                let message = Self::status_text(task).unwrap_or_default();
                TaskPayload::Failed {
                    error: object(McpError::internal_error(message, None)),
                }
            }
            Known(TaskState::Completed | TaskState::Failed | TaskState::Rejected) => {
                let result = TaskResultConverter::task_to_result(task, self.output_schema_of(task))
                    .map_err(|e| e.to_mcp_error())?;
                TaskPayload::Completed {
                    result: object(result),
                }
            }
            Known(TaskState::Canceled) => TaskPayload::Cancelled,
            Known(TaskState::InputRequired | TaskState::AuthRequired) => {
                TaskPayload::InputRequired {
                    input_requests: Self::input_requests_for(task),
                }
            }
            _ => TaskPayload::Working,
        };

        let updated_at_dt = task.status.timestamp_utc().unwrap_or_else(chrono::Utc::now);
        let updated_at = updated_at_dt.to_rfc3339();
        let status = payload.status();
        let mut mcp_task =
            rmcp::model::Task::new(task.id.clone(), status, updated_at.clone(), updated_at);
        if let Some(text) = Self::status_text(task) {
            mcp_task = mcp_task.with_status_message(text);
        }
        Ok(DetailedTask::new(mcp_task, payload))
    }

    /// Whether [`Self::fail_task`] ended a task, and not the agent.
    fn is_call_error(task: &Task) -> bool {
        let says = task.status.message.as_option();
        says.and_then(|message| message.metadata.as_option())
            .is_some_and(|metadata| metadata.fields.contains_key(CALL_ERROR_METADATA_KEY))
    }

    /// The answer to a task's `InputRequired`, asked of the MCP client's user
    /// through elicitation — which is what `InputRequired` means: the agent
    /// has a question only the person can answer.
    ///
    /// `None` for a client that is asked by [`Elicit::Result`], which answers
    /// with its next request, and when there is nobody to ask: the client did
    /// not declare elicitation, the request failed, or the user declined or
    /// cancelled. The caller then suspends the task and returns it with its
    /// id, which is what the bridge always did when sampling was unavailable
    /// and is now the only fallback. Sampling — asking the client's *model*
    /// to answer on the user's behalf — is deprecated by SEP-2577 with no
    /// replacement, and it was the wrong party to ask.
    async fn ask_for_input(&self, task: &Task, drive: &Drive) -> Option<String> {
        let Drive::InRequest {
            peer,
            elicit: Some(Elicit::Request),
            ..
        } = drive
        else {
            debug!("Task {} requires input this call cannot wait for", task.id);
            return None;
        };

        let params = Self::elicitation_for(task);

        let result = match peer.create_elicitation(params).await {
            Ok(result) => result,
            Err(e) => {
                debug!("Elicitation for task {} failed: {e}", task.id);
                return None;
            }
        };
        match result.action {
            ElicitationAction::Accept => result
                .content
                .as_ref()
                .and_then(|content| content.get("answer"))
                .and_then(|answer| answer.as_str())
                .map(str::to_string),
            ElicitationAction::Decline | ElicitationAction::Cancel => {
                debug!("User declined to answer task {}", task.id);
                None
            }
            _ => None,
        }
    }

    /// Helper to call an A2A agent skill with support for streaming, progress
    /// notifications, and elicitation. `parts` is the request as the agent
    /// receives it: one text part for an untyped skill, one data part holding
    /// the typed arguments for a skill with an input schema.
    ///
    /// `context_id` is the conversation the call goes on in, `None` for a
    /// new one, which the agent names.
    ///
    /// `drive` says who is listening and what to do with a question; it is
    /// owned rather than borrowed from the request so this can be spawned and
    /// outlive the `tools/call` that started it.
    ///
    /// Where a task stands is looked at in one place, however it was heard of:
    /// in the answer to a message, from an update, or by asking. An agent is
    /// free to say it in any of them, and only in one.
    async fn call_skill(
        &self,
        skill_id: &str,
        task_id: &str,
        context_id: Option<&str>,
        parts: Vec<Part>,
        drive: Drive,
    ) -> Result<Outcome> {
        debug!(
            "Calling A2A skill '{}' with {} part(s)",
            skill_id,
            parts.len()
        );

        let mut cancel_guard = TaskCancelGuard {
            backend: self.backend.clone(),
            task_id: Some(task_id.to_string()),
        };

        let (mut task, mut updates) = match self.send(skill_id, task_id, context_id, parts).await {
            Ok(sent) => sent,
            Err(e) => {
                // A message the agent refused started nothing, and the task it
                // was for may be waiting for another.
                cancel_guard.task_id = None;
                return Err(e);
            }
        };

        debug!("A2A agent returned task: {}", task.id);
        cancel_guard.task_id = Some(task.id.clone());
        self.record(&task, &drive).await;

        let answered = TaskResultConverter::is_task_final(&task);
        let mut last_progress: f64 = 0.0;
        let mut poll_count = 0;
        while !TaskResultConverter::is_task_final(&task) {
            if task.status.state == TaskState::InputRequired {
                let Some(answer) = self.ask_for_input(&task, &drive).await else {
                    debug!(
                        "No input obtainable for task {}; leaving it for the caller",
                        task.id
                    );
                    break;
                };
                let context_id = Self::context_of(&task);
                let parts = vec![Part::text(answer)];
                (task, updates) = self.send(skill_id, task_id, context_id, parts).await?;
                self.record(&task, &drive).await;
                continue;
            }
            // The agent may go on by itself once the user has signed in, and a
            // task goes on listening for that. A call has to return: until it
            // does, nobody has told the user to.
            if task.status.state == TaskState::AuthRequired && drive.is_in_request() {
                break;
            }

            if let Some(updates) = &mut updates {
                let Some(update) = updates.next().await else {
                    break;
                };
                match update.map_err(|e| A2aMcpError::AgentCommunication(e.to_string()))? {
                    a2a_rs::StreamItem::Task(now) => {
                        task = now;
                        drive.progress(&task, &mut last_progress).await;
                    }
                    a2a_rs::StreamItem::StatusUpdate(event) => {
                        Self::apply_status(&mut task, event.status);
                        drive.progress(&task, &mut last_progress).await;
                    }
                    a2a_rs::StreamItem::ArtifactUpdate(event) => {
                        Self::apply_artifact(&mut task, event);
                    }
                }
            } else {
                tokio::time::sleep(POLL_INTERVAL).await;
                poll_count += 1;
                drive.polled(poll_count).await;
                let Ok(Some(now)) = self.backend.get_task(&task.id).await else {
                    break;
                };
                task = now;
            }
            debug!("Task {} is now {:?}", task.id, task.status.state);
            self.record(&task, &drive).await;
        }

        // Do a final query to fetch the full task history and final state if supported
        if !answered && let Ok(Some(final_task)) = self.backend.get_task(&task.id).await {
            task = final_task;
        }

        self.record(&task, &drive).await;

        // Defuse the cancel guard as the task has successfully completed/finished in this request
        cancel_guard.task_id = None;

        info!(
            "A2A skill '{}' completed with state: {:?}",
            skill_id, task.status.state
        );

        self.outcome(skill_id, &task, &drive)
    }

    /// What a call is answered with, now that its task has ended or stopped.
    fn outcome(&self, skill_id: &str, task: &Task, drive: &Drive) -> Result<Outcome> {
        if task.status.state == TaskState::InputRequired
            && let Drive::InRequest {
                elicit: Some(Elicit::Result),
                ..
            } = drive
        {
            return Ok(Outcome::Question(InputRequiredResult::new(
                Some(Self::input_requests_for(task)),
                Some(task.id.clone()),
            )));
        }
        self.result_of(skill_id, task).map(Outcome::Result)
    }

    /// A task as the result of the tool that `skill_id` is served as.
    fn result_of(&self, skill_id: &str, task: &Task) -> Result<CallToolResult> {
        let output_schema = self
            .schemas
            .get(skill_id)
            .and_then(|schema| schema.output_schema.as_ref());
        TaskResultConverter::task_to_result(task, output_schema)
    }

    /// Go on with a call that was answered with the agent's question, now that
    /// the client makes it again.
    ///
    /// `task_id` is the `requestState` the question went out with. It has been
    /// through the client, and says which task is meant and nothing more. A
    /// client may name any task in a call's `task_id` argument, and this gives
    /// it no more than that does. So where the backend cannot read tasks the
    /// bridge goes by its own copy, and the agent decides whether it takes the
    /// answer. An agent that says it has no such task would take the answer for
    /// the first message of a new one.
    async fn answer_question(
        &self,
        skill_id: &str,
        task_id: &str,
        responses: &InputResponses,
        drive: Drive,
    ) -> std::result::Result<Outcome, McpError> {
        let task = match self.read_task(task_id).await? {
            Some(task) => Some(task),
            None => self.tasks_cache.lock().await.get(task_id).cloned(),
        };
        let task = task
            .filter(|task| task.status.state.is_interrupted())
            .ok_or_else(|| Self::task_not_waiting(task_id))?;
        if let Some(asked) = Self::skill_of(&task)
            && asked != skill_id
        {
            return Err(Self::task_held_by(task_id, &asked, skill_id));
        }

        let outcome = if let Some(response) = responses.get(&Self::question_key(&task)) {
            if let Some(answer) = Self::answer_from(response) {
                let context_id = Self::context_of(&task);
                let parts = vec![Part::text(answer)];
                self.call_skill(skill_id, task_id, context_id, parts, drive)
                    .await
            } else {
                debug!("User declined to answer task {task_id}");
                self.result_of(skill_id, &task).map(Outcome::Result)
            }
        } else {
            debug!("No response to the question of task {task_id}; asking it again");
            self.outcome(skill_id, &task, &drive)
        };
        outcome.map_err(|e| e.to_mcp_error())
    }

    /// Send the agent the user's next message on a task, naming the skill it is
    /// for, and listen to what comes of it.
    async fn send(
        &self,
        skill_id: &str,
        task_id: &str,
        context_id: Option<&str>,
        parts: Vec<Part>,
    ) -> Result<(Task, Option<TaskUpdates>)> {
        let message = Message::builder()
            .role(Role::User)
            .parts(parts)
            .metadata(Self::skill_metadata(skill_id))
            .message_id(uuid::Uuid::new_v4().to_string())
            .build();
        self.backend
            .invoke_and_listen(task_id, &message, context_id)
            .await
            .map_err(|e| A2aMcpError::AgentCommunication(e.to_string()))
    }

    /// The drive for a call the request is waiting on.
    ///
    /// Under the discover lifecycle (2026-07-28) the client's capabilities
    /// ride on each request rather than the handshake; `client_capabilities`
    /// reads either.
    fn in_request(ctx: &RequestContext<RoleServer>) -> Drive {
        // The bridge asks with a form. A client that names no mode takes one,
        // and a client that takes only links does not.
        let takes_a_form = ctx
            .client_capabilities()
            .and_then(|capabilities| capabilities.elicitation)
            .is_some_and(|modes| modes.form.is_some() || modes.url.is_none());
        let by_result = ctx
            .protocol_version()
            .is_some_and(|version| version >= ProtocolVersion::V_2026_07_28);
        Drive::InRequest {
            peer: ctx.peer.clone(),
            progress: ctx.meta.get_progress_token(),
            elicit: takes_a_form.then_some(if by_result {
                Elicit::Result
            } else {
                Elicit::Request
            }),
        }
    }

    /// Wait for `call` as long as the client waits for the answer to the
    /// request it is for.
    ///
    /// rmcp leaves a handler running when its request is cancelled or its
    /// connection ends, and says so on the request's token. Dropping the call
    /// here is what cancels the A2A task.
    async fn while_wanted<T>(
        ctx: &RequestContext<RoleServer>,
        call: impl Future<Output = T>,
    ) -> std::result::Result<T, McpError> {
        ctx.ct
            .run_until_cancelled(call)
            .await
            .ok_or_else(|| McpError::internal_error("The request was cancelled", None))
    }

    /// Run the call, and answer either with its result or with the task it
    /// became.
    ///
    /// A client that did not declare the tasks extension has nowhere to put a
    /// task id, so its call blocks to the end as it always did — including
    /// the cancel-on-drop, which only works while the call is the request.
    ///
    /// A client that did gets whichever comes first: the result, or the grace
    /// period. On the grace period the call keeps running detached, the cache
    /// keeps up with it, and `notifications/tasks` says so. A call that
    /// *finished* inside the grace without settling — an agent that stopped
    /// to ask something — is a task too, because the answer comes through
    /// `tasks/update` and there is no result to return yet.
    async fn dispatch(
        &self,
        skill_id: String,
        task_id: String,
        context_id: Option<String>,
        parts: Vec<Part>,
        ctx: &RequestContext<RoleServer>,
    ) -> std::result::Result<CallToolResponse, McpError> {
        let grace = match (self.task_grace, ctx.client_capabilities()) {
            (Some(grace), Some(caps)) if caps.supports_tasks() => grace,
            _ => {
                {
                    let task_skills = self.task_skills.lock().await;
                    if let Some(held) = task_skills.get(&task_id)
                        && held != &skill_id
                    {
                        return Err(Self::task_held_by(&task_id, held, &skill_id));
                    }
                }
                let call = self.call_skill(
                    &skill_id,
                    &task_id,
                    context_id.as_deref(),
                    parts,
                    Self::in_request(ctx),
                );
                return match Self::while_wanted(ctx, call).await? {
                    Ok(result) => Ok(result.into()),
                    Err(e) => Err(e.to_mcp_error()),
                };
            }
        };

        // Which skill this task belongs to, so `tasks/update` can send the
        // next message on it without the client naming the skill again. A
        // task in flight keeps the skill it started on: taking it over from
        // another tool would change the skill its answer carries.
        {
            let mut task_skills = self.task_skills.lock().await;
            if let Some(held) = task_skills.get(&task_id)
                && held != &skill_id
            {
                return Err(Self::task_held_by(&task_id, held, &skill_id));
            }
            task_skills.insert(task_id.clone(), skill_id.clone());
        }

        // `tasks/get` has to answer for this id from the moment the client is
        // told it, and the agent has not replied yet — a slow agent is the
        // whole reason this path exists. The seed is replaced by the agent's
        // own task on the first reply.
        self.tasks_cache
            .lock()
            .await
            .entry(task_id.clone())
            .or_insert_with(|| {
                Task::builder()
                    .id(task_id.clone())
                    .context_id(context_id.clone().unwrap_or_default())
                    .status(a2a_rs::domain::TaskStatus::new(
                        a2a_rs::domain::TaskState::Submitted,
                        None,
                    ))
                    .build()
            });

        // Not aborted on timeout: dropping a `JoinHandle` detaches the task,
        // which is the whole point — the call outlives the request.
        let mut handle = self.spawn_driver(
            skill_id.clone(),
            task_id.clone(),
            context_id,
            parts,
            &ctx.peer,
        );

        let waited = match Self::while_wanted(ctx, tokio::time::timeout(grace, &mut handle)).await {
            Ok(waited) => waited,
            Err(cancelled) => {
                // The client was not told the id it could cancel the task by.
                handle.abort();
                self.task_skills.lock().await.remove(&task_id);
                return Err(cancelled);
            }
        };
        match waited {
            Ok(Ok(Ok(result))) if self.has_settled(&task_id).await => Ok(result.into()),
            Ok(Ok(Ok(_))) => {
                debug!("Task {task_id} stopped short of an answer; handing it to the client");
                Ok(self.as_task(&task_id).await.into())
            }
            Ok(Ok(Err(e))) => Err(e.to_mcp_error()),
            Ok(Err(join)) => {
                self.task_skills.lock().await.remove(&task_id);
                Err(McpError::internal_error(
                    format!("The call to skill '{skill_id}' did not finish: {join}"),
                    None,
                ))
            }
            Err(_elapsed) => {
                info!("Skill '{skill_id}' is still running after the grace period; task {task_id}");
                Ok(self.as_task(&task_id).await.into())
            }
        }
    }

    /// Drive a call in the background, as a task the client polls.
    ///
    /// Used both for the call that outran its grace period and for the answer
    /// a `tasks/update` carries; `call_skill` starts by sending its parts, so
    /// resuming a parked task is the same code as starting one.
    fn spawn_driver(
        &self,
        skill_id: String,
        task_id: String,
        context_id: Option<String>,
        parts: Vec<Part>,
        peer: &rmcp::service::Peer<RoleServer>,
    ) -> tokio::task::JoinHandle<Result<Outcome>> {
        let driver = self.clone();
        let drive = Drive::AsTask { peer: peer.clone() };
        tokio::spawn(async move {
            let outcome = driver
                .call_skill(
                    &skill_id,
                    &task_id,
                    context_id.as_deref(),
                    parts,
                    drive.clone(),
                )
                .await;
            if let Err(ref e) = outcome {
                // Nobody is waiting on this call's return value, so a failure
                // that only came back here would leave the task reading
                // `Working` for as long as the client cared to poll it.
                error!("Task {task_id} failed after it left the request: {e}");
                driver.fail_task(&task_id, &e.to_string(), &drive).await;
            }
            // The skill is only wanted while the task can still take another
            // message. A settled task cannot, and neither can a failed one.
            if outcome.is_err() || driver.has_settled(&task_id).await {
                driver.task_skills.lock().await.remove(&task_id);
            }
            outcome
        })
    }

    /// Mark a task failed in the cache, with the reason, so a client polling
    /// it is told rather than left waiting.
    async fn fail_task(&self, task_id: &str, reason: &str, drive: &Drive) {
        let mut task = match self.tasks_cache.lock().await.get(task_id).cloned() {
            Some(task) => task,
            None => return,
        };
        if TaskResultConverter::is_task_final(&task) {
            return;
        }
        let mut message = Message::builder()
            .role(Role::Agent)
            .parts(vec![Part::text(reason.to_string())])
            .message_id(uuid::Uuid::new_v4().to_string())
            .build();
        message.metadata = serde_json::from_value(serde_json::json!({
            CALL_ERROR_METADATA_KEY: true,
        }))
        .map(::buffa::MessageField::some)
        .expect("a boolean is a valid Struct member");
        task.status = ::buffa::MessageField::some(a2a_rs::domain::TaskStatus::new(
            a2a_rs::domain::TaskState::Failed,
            Some(message),
        ));
        self.record(&task, drive).await;
    }

    /// Whether the cached task has reached a state nothing follows.
    async fn has_settled(&self, task_id: &str) -> bool {
        self.tasks_cache
            .lock()
            .await
            .get(task_id)
            .is_some_and(TaskResultConverter::is_task_final)
    }

    /// The task handle a `tools/call` is answered with: the A2A task id as
    /// the MCP task id, its state as the cache last saw it, and the interval
    /// the bridge itself polls at as the one to poll it at.
    async fn as_task(&self, task_id: &str) -> CreateTaskResult {
        let cached = self.tasks_cache.lock().await.get(task_id).cloned();
        let task = cached
            .and_then(|task| self.convert_to_mcp_task(&task).ok())
            .map(|detailed| detailed.task)
            .unwrap_or_else(|| {
                let now = chrono::Utc::now().to_rfc3339();
                let status = rmcp::model::TaskStatus::Working;
                rmcp::model::Task::new(task_id.to_string(), status, now.clone(), now)
            });
        CreateTaskResult::new(
            task.with_poll_interval_ms(
                u64::try_from(POLL_INTERVAL.as_millis()).unwrap_or(u64::MAX),
            ),
        )
    }

    /// The task as it now stands: cached, so `tasks/get` answers from it, and
    /// announced to a client that is holding it as a task.
    async fn record(&self, task: &Task, drive: &Drive) {
        self.tasks_cache
            .lock()
            .await
            .insert(task.id.clone(), task.clone());
        drive.task_changed(self, task).await;
    }
}

#[async_trait]
#[allow(clippy::manual_async_fn)]
impl ServerHandler for AgentToMcpBridge {
    fn get_info(&self) -> ServerConfig {
        let server_name = self
            .mcp_server_name
            .as_deref()
            .unwrap_or(&self.agent_card.name);
        // Fall back to agent_card.version, then to "0.1.0"
        let server_version =
            self.mcp_server_version
                .as_deref()
                .unwrap_or(if self.agent_card.version.is_empty() {
                    "0.1.0"
                } else {
                    &self.agent_card.version
                });

        let implementation =
            Implementation::new(format!("a2a-mcp-bridge:{}", server_name), server_version)
                .with_title(format!("A2A Agent: {}", server_name))
                .with_website_url(self.agent_card.url().to_string());

        let instructions = format!(
            "A2A Agent '{}' exposed as MCP tools. Available tools: {}",
            server_name,
            self.tools
                .iter()
                .map(|t| t.name.as_ref())
                .collect::<Vec<_>>()
                .join(", ")
        );

        let mut extensions = ExtensionCapabilities::new();
        for scheme in self.agent_card.security_schemes.values() {
            if let Some(a2a_rs::domain::generated::security_scheme::Scheme::Oauth2SecurityScheme(
                oauth2_scheme,
            )) = &scheme.scheme
                && let Some(flows) = oauth2_scheme.flows.as_option()
                && let Some(a2a_rs::domain::generated::o_auth_flows::Flow::ClientCredentials(cc)) =
                    &flows.flow
            {
                let mut cc_settings = serde_json::Map::new();
                cc_settings.insert(
                    "tokenUrl".to_string(),
                    serde_json::Value::String(cc.token_url.clone()),
                );
                if !oauth2_scheme.oauth2_metadata_url.is_empty() {
                    cc_settings.insert(
                        "metadataUrl".to_string(),
                        serde_json::Value::String(oauth2_scheme.oauth2_metadata_url.clone()),
                    );
                }
                extensions.insert(
                    "io.modelcontextprotocol/oauth-client-credentials".to_string(),
                    cc_settings,
                );
            }
        }

        let caps = if !extensions.is_empty() {
            ServerCapabilities::builder()
                .enable_tools()
                .enable_prompts()
                .enable_resources()
                .enable_extensions_with(extensions)
                .enable_tasks()
                .build()
        } else {
            ServerCapabilities::builder()
                .enable_tools()
                .enable_prompts()
                .enable_resources()
                .enable_tasks()
                .build()
        };

        ServerConfig::new(caps)
            .with_server_info(implementation)
            .with_instructions(instructions)
    }

    fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _ctx: RequestContext<RoleServer>,
    ) -> impl std::future::Future<Output = std::result::Result<ListToolsResult, McpError>> + Send + '_
    {
        async move {
            debug!("MCP client requested tool list");

            Ok(ListToolsResult::with_all_items((*self.tools).clone()))
        }
    }

    fn call_tool(
        &self,
        params: CallToolRequestParams,
        ctx: RequestContext<RoleServer>,
    ) -> impl std::future::Future<Output = std::result::Result<CallToolResponse, McpError>> + Send + '_
    {
        async move {
            let bridge = self.for_request(&ctx)?;
            let name = &params.name;
            info!("MCP client calling tool: {}", name);

            // The skill whose generated name this is — matched, not parsed,
            // so a skill id with an underscore in it resolves too.
            let skill_id = match SkillToolConverter::resolve_skill(
                &self.agent_card.skills,
                &self.namespace,
                name,
            ) {
                Some(skill) => skill.id.clone(),
                None => {
                    error!("No skill is served as tool '{}'", name);
                    return Err(McpError::internal_error(
                        format!("No skill is served as tool '{}'", name),
                        None,
                    ));
                }
            };

            if let Some(task_id) = &params.request_state {
                let responses = params.input_responses.unwrap_or_default();
                let drive = Self::in_request(&ctx);
                let call = bridge.answer_question(&skill_id, task_id, &responses, drive);
                return Self::while_wanted(&ctx, call).await?.map(Into::into);
            }

            let mut arguments = params.arguments.unwrap_or_default();

            let task_id = self.task_id_for(&skill_id, arguments.remove(TASK_ID_PROPERTY).as_ref());
            let context_id = Self::named(arguments.remove(CONTEXT_ID_PROPERTY).as_ref());

            // A typed skill gets its arguments as they came, in one data part;
            // an untyped one gets the `message` string as text.
            let typed = self
                .schemas
                .get(&skill_id)
                .is_some_and(|schema| schema.input_schema.is_some());
            let parts = if typed {
                let value: ::buffa_types::google::protobuf::Value =
                    serde_json::from_value(serde_json::Value::Object(arguments)).map_err(|e| {
                        McpError::invalid_params(
                            format!("Arguments are not a JSON value: {e}"),
                            None,
                        )
                    })?;
                vec![Part::data(value)]
            } else {
                let message_text = arguments
                    .get("message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                if message_text.is_empty() {
                    return Err(McpError::invalid_params(
                        "Missing required parameter 'message'",
                        None,
                    ));
                }
                vec![Part::text(message_text)]
            };

            bridge
                .dispatch(skill_id, task_id, context_id, parts, &ctx)
                .await
        }
    }

    fn list_prompts(
        &self,
        _request: Option<PaginatedRequestParams>,
        _ctx: RequestContext<RoleServer>,
    ) -> impl std::future::Future<Output = std::result::Result<ListPromptsResult, McpError>> + Send + '_
    {
        async move {
            debug!("MCP client requested prompt list");

            let prompts = self
                .agent_card
                .skills
                .iter()
                .map(|skill| {
                    let prompt_name =
                        SkillToolConverter::create_tool_name(&self.namespace, &skill.id);
                    let arg = PromptArgument::new("message")
                        .with_description("The message or query to send to the agent skill")
                        .with_required(true);

                    Prompt::new(
                        prompt_name,
                        Some(skill.description.clone()),
                        Some(vec![arg]),
                    )
                    .with_title(skill.name.clone())
                })
                .collect();

            Ok(ListPromptsResult::with_all_items(prompts))
        }
    }

    fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        ctx: RequestContext<RoleServer>,
    ) -> impl std::future::Future<Output = std::result::Result<GetPromptResponse, McpError>> + Send + '_
    {
        async move {
            let bridge = self.for_request(&ctx)?;
            let name = &request.name;
            info!("MCP client getting prompt: {}", name);

            // The skill whose generated name this is — matched, not parsed,
            // so a skill id with an underscore in it resolves too.
            let skill_id = match SkillToolConverter::resolve_skill(
                &self.agent_card.skills,
                &self.namespace,
                name,
            ) {
                Some(skill) => skill.id.clone(),
                None => {
                    error!("No skill is served as prompt '{}'", name);
                    return Err(McpError::internal_error(
                        format!("No skill is served as prompt '{}'", name),
                        None,
                    ));
                }
            };

            // Extract the message parameter from arguments
            let arguments = request.arguments.unwrap_or_default();
            let message_text = arguments
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();

            if message_text.is_empty() {
                return Err(McpError::invalid_params(
                    "Missing required parameter 'message'",
                    None,
                ));
            }

            let drive = Self::in_request(&ctx);
            let call = async {
                if let Some(task_id) = &request.request_state {
                    let responses = request.input_responses.unwrap_or_default();
                    return bridge
                        .answer_question(&skill_id, task_id, &responses, drive)
                        .await;
                }
                // Call the A2A agent skill
                let task_id = self.task_id_for(&skill_id, arguments.get(TASK_ID_PROPERTY));
                let context_id = Self::named(arguments.get(CONTEXT_ID_PROPERTY));
                let parts = vec![Part::text(message_text.clone())];
                bridge
                    .call_skill(&skill_id, &task_id, context_id.as_deref(), parts, drive)
                    .await
                    .map_err(|e| e.to_mcp_error())
            };
            let tool_result = match Self::while_wanted(&ctx, call).await?? {
                Outcome::Result(result) => result,
                Outcome::Question(question) => return Ok(question.into()),
            };

            // Convert tool result content to prompt messages
            let mut prompt_messages = vec![PromptMessage::new(
                rmcp::model::Role::User,
                ContentBlock::text(message_text),
            )];
            for c in tool_result.content {
                prompt_messages.push(PromptMessage::new(rmcp::model::Role::Assistant, c));
            }

            Ok(GetPromptResult::new(prompt_messages).into())
        }
    }

    fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        ctx: RequestContext<RoleServer>,
    ) -> impl std::future::Future<Output = std::result::Result<ListResourcesResult, McpError>> + Send + '_
    {
        async move {
            let bridge = self.for_request(&ctx)?;
            debug!("MCP client requested resource list");

            // 1. Attempt to get tasks from the backend.
            let list_params = a2a_rs::domain::core::task::ListTasksParams {
                include_artifacts: Some(true),
                page_size: Some(100),
                ..Default::default()
            };

            let mut tasks = match bridge.backend.list_tasks(&list_params).await {
                Ok(Some(tasks)) => tasks,
                _ => {
                    // Fall back to tasks cache
                    let cache = bridge.tasks_cache.lock().await;
                    cache.values().cloned().collect()
                }
            };

            // Also merge any unique tasks from cache that might not be returned by backend
            {
                let cache = bridge.tasks_cache.lock().await;
                for (id, cached_task) in cache.iter() {
                    if !tasks.iter().any(|t| t.id == *id) {
                        tasks.push(cached_task.clone());
                    }
                }
            }

            let mut resources = Vec::new();
            for task in tasks {
                for artifact in &task.artifacts {
                    let uri = self.create_artifact_uri(&task.id, &artifact.artifact_id);
                    let name = if artifact.name.is_empty() {
                        artifact.artifact_id.clone()
                    } else {
                        artifact.name.clone()
                    };

                    // Try to determine mime type from parts
                    let mime_type = artifact
                        .parts
                        .iter()
                        .find_map(|p| match &p.content {
                            Some(a2a_rs::domain::generated::part::Content::Url(_))
                            | Some(a2a_rs::domain::generated::part::Content::Raw(_)) => {
                                if p.media_type.is_empty() {
                                    None
                                } else {
                                    Some(p.media_type.clone())
                                }
                            }
                            Some(a2a_rs::domain::generated::part::Content::Data(_)) => {
                                Some("application/json".to_string())
                            }
                            _ => None,
                        })
                        .unwrap_or_else(|| "text/plain".to_string());

                    resources.push(
                        Resource::new(uri, name)
                            .with_title(artifact.name.clone())
                            .with_description(artifact.description.clone())
                            .with_mime_type(mime_type),
                    );
                }
            }

            Ok(ListResourcesResult::with_all_items(resources))
        }
    }

    fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        ctx: RequestContext<RoleServer>,
    ) -> impl std::future::Future<Output = std::result::Result<ReadResourceResponse, McpError>> + Send + '_
    {
        async move {
            let bridge = self.for_request(&ctx)?;
            info!("MCP client reading resource: {}", request.uri);

            let (task_id, artifact_id) = Self::parse_artifact_uri(&request.uri)?;

            let task = match bridge.find_task(&task_id).await {
                Some(t) => t,
                None => {
                    return Err(McpError::invalid_params(
                        format!("Task not found: {}", task_id),
                        None,
                    ));
                }
            };

            // Find the artifact
            let artifact = task
                .artifacts
                .into_iter()
                .find(|a| a.artifact_id == artifact_id)
                .ok_or_else(|| {
                    McpError::invalid_params(
                        format!("Artifact {} not found in task {}", artifact_id, task_id),
                        None,
                    )
                })?;

            let mut contents = Vec::new();
            for part in artifact.parts {
                match part.content {
                    Some(a2a_rs::domain::generated::part::Content::Text(text)) => {
                        contents.push(ResourceContents::text(text, request.uri.clone()));
                    }
                    Some(a2a_rs::domain::generated::part::Content::Raw(bytes)) => {
                        use base64::Engine as _;
                        let blob = base64::engine::general_purpose::STANDARD.encode(&bytes);
                        contents.push(
                            ResourceContents::blob(blob, request.uri.clone()).with_mime_type(
                                if part.media_type.is_empty() {
                                    "application/octet-stream".to_string()
                                } else {
                                    part.media_type.clone()
                                },
                            ),
                        );
                    }
                    Some(a2a_rs::domain::generated::part::Content::Url(uri)) => {
                        contents.push(ResourceContents::text(
                            format!("File URI: {}", uri),
                            request.uri.clone(),
                        ));
                    }
                    Some(a2a_rs::domain::generated::part::Content::Data(data)) => {
                        let data_json = match serde_json::to_string_pretty(&data) {
                            Ok(json) => json,
                            Err(e) => {
                                return Err(McpError::internal_error(
                                    format!("Failed to serialize data: {}", e),
                                    None,
                                ));
                            }
                        };
                        contents.push(
                            ResourceContents::text(data_json, request.uri.clone())
                                .with_mime_type("application/json"),
                        );
                    }
                    None => {
                        contents.push(ResourceContents::text(
                            format!("File: {}", part.filename),
                            request.uri.clone(),
                        ));
                    }
                }
            }

            Ok(ReadResourceResult::new(contents).into())
        }
    }

    /// `tasks/get` of the tasks extension: the A2A task as a detailed MCP
    /// task, its final result inlined when it has one.
    fn get_task(
        &self,
        request: GetTaskParams,
        context: RequestContext<RoleServer>,
    ) -> impl std::future::Future<Output = std::result::Result<GetTaskResult, McpError>> + Send + '_
    {
        async move {
            let bridge = self.for_request(&context)?;
            info!("MCP client getting task: {}", request.task_id);
            let a2a_task = bridge.find_task(&request.task_id).await.ok_or_else(|| {
                McpError::invalid_params(format!("Task {} not found", request.task_id), None)
            })?;

            Ok(GetTaskResult::new(bridge.convert_to_mcp_task(&a2a_task)?))
        }
    }

    /// `tasks/update` of the tasks extension: the client's answer to a task
    /// that stopped to ask something.
    ///
    /// The answer becomes the next A2A message on that task, which is what
    /// `InputRequired` is waiting for, and driving resumes in the background
    /// — so this acknowledges immediately, as the extension requires, and the
    /// result arrives through `tasks/get` or `notifications/tasks`.
    ///
    /// A declined or cancelled answer cancels the A2A task. The agent asked a
    /// question it cannot continue without, so leaving the task parked would
    /// leave it parked forever.
    ///
    /// A response to any other question than the one the task waits on is
    /// acknowledged and ignored, as the extension has it: a client may send an
    /// answer twice, and the agent may have asked something else since.
    fn update_task(
        &self,
        request: UpdateTaskParams,
        context: RequestContext<RoleServer>,
    ) -> impl std::future::Future<Output = std::result::Result<(), McpError>> + Send + '_ {
        async move {
            let bridge = self.for_request(&context)?;
            info!("MCP client updating task: {}", request.task_id);

            let held = bridge
                .task_skills
                .lock()
                .await
                .get(&request.task_id)
                .cloned();
            let skill_id = match held {
                Some(skill_id) => skill_id,
                None => bridge.take_up(&request.task_id).await?,
            };

            let (answer, context_id) = {
                let mut tasks_cache = bridge.tasks_cache.lock().await;
                let task = tasks_cache
                    .get_mut(&request.task_id)
                    .filter(|task| task.status.state.is_interrupted())
                    .ok_or_else(|| Self::task_not_waiting(&request.task_id))?;
                let key = Self::question_key(task);
                let Some(response) = request.input_responses.get(&key) else {
                    warn!(
                        "Task {} waits for an answer to '{key}', and is sent one to {:?}",
                        request.task_id,
                        request.input_responses.keys()
                    );
                    return Ok(());
                };
                let answer = Self::answer_from(response);
                if answer.is_some() {
                    // The question is answered now, however long the agent takes
                    // to say what it makes of it.
                    task.status = ::buffa::MessageField::some(a2a_rs::domain::TaskStatus::new(
                        TaskState::Working,
                        None,
                    ));
                }
                (answer, Self::context_of(task).map(str::to_string))
            };

            match answer {
                Some(answer) => {
                    // The answer goes on in the conversation the question
                    // was asked in.
                    bridge.spawn_driver(
                        skill_id,
                        request.task_id.clone(),
                        context_id,
                        vec![Part::text(answer)],
                        &context.peer,
                    );
                }
                None => {
                    debug!(
                        "The answer to task {} declines; cancelling it",
                        request.task_id
                    );
                    let cancelled =
                        bridge
                            .backend
                            .cancel_task(&request.task_id)
                            .await
                            .map_err(|e| {
                                McpError::internal_error(
                                    format!("Failed to cancel A2A task {}: {}", request.task_id, e),
                                    None,
                                )
                            })?;
                    bridge.task_skills.lock().await.remove(&request.task_id);
                    bridge
                        .record(
                            &cancelled,
                            &Drive::AsTask {
                                peer: context.peer.clone(),
                            },
                        )
                        .await;
                }
            }

            Ok(())
        }
    }

    /// `tasks/cancel`: cooperative, acknowledged with nothing — the state
    /// change shows on the next `tasks/get`.
    fn cancel_task(
        &self,
        request: CancelTaskParams,
        context: RequestContext<RoleServer>,
    ) -> impl std::future::Future<Output = std::result::Result<(), McpError>> + Send + '_ {
        async move {
            let bridge = self.for_request(&context)?;
            info!("MCP client canceling task: {}", request.task_id);
            let a2a_task = bridge
                .backend
                .cancel_task(&request.task_id)
                .await
                .map_err(|e| {
                    McpError::internal_error(
                        format!("Failed to cancel A2A task {}: {}", request.task_id, e),
                        None,
                    )
                })?;
            bridge
                .tasks_cache
                .lock()
                .await
                .insert(a2a_task.id.clone(), a2a_task);
            bridge.task_skills.lock().await.remove(&request.task_id);
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a2a_rs::domain::core::agent::AgentSkill;

    #[test]
    fn test_bridge_creation() {
        let agent_card = AgentCard::builder()
            .name("Test Agent".to_string())
            .description("A test agent".to_string())
            .url("https://example.com".to_string())
            .version("1.0.0".to_string())
            .capabilities(Default::default())
            .default_input_modes(vec!["text".to_string()])
            .default_output_modes(vec!["text".to_string()])
            .skills(vec![AgentSkill::new(
                "test_skill".to_string(),
                "Test Skill".to_string(),
                "A test skill".to_string(),
                vec![],
            )])
            .build();

        let client = HttpClient::new("https://example.com".to_string());
        let bridge = AgentToMcpBridge::new(client, agent_card);

        assert_eq!(bridge.tools.len(), 1);
        assert!(bridge.tools[0].name.contains("test_skill"));
    }

    #[test]
    fn test_bridge_uses_card_name_for_namespacing() {
        // new() derives the tool namespace from agent_card.name with no need
        // for a caller to pass it separately — and not from the url, which
        // changes with the deployment.
        let agent_card = AgentCard::builder()
            .name("Test Agent".to_string())
            .description("A test agent".to_string())
            .url("https://card-url.example.com".to_string())
            .version("1.0.0".to_string())
            .capabilities(Default::default())
            .default_input_modes(vec!["text".to_string()])
            .default_output_modes(vec!["text".to_string()])
            .skills(vec![AgentSkill::new(
                "do_thing".to_string(),
                "Do Thing".to_string(),
                "Does a thing".to_string(),
                vec![],
            )])
            .build();

        let client = HttpClient::new("https://card-url.example.com".to_string());
        let bridge = AgentToMcpBridge::new(client, agent_card);

        assert_eq!(bridge.tools[0].name.as_ref(), "test_agent_do_thing");
    }

    #[test]
    fn test_with_namespace_overrides_card_name() {
        let agent_card = AgentCard::builder()
            .name("Test Agent".to_string())
            .description("A test agent".to_string())
            .url("https://public.example.com".to_string())
            .version("1.0.0".to_string())
            .capabilities(Default::default())
            .default_input_modes(vec!["text".to_string()])
            .default_output_modes(vec!["text".to_string()])
            .skills(vec![AgentSkill::new(
                "do_thing".to_string(),
                "Do Thing".to_string(),
                "Does a thing".to_string(),
                vec![],
            )])
            .build();

        let client = HttpClient::new("https://public.example.com".to_string());
        let bridge =
            AgentToMcpBridge::with_namespace(client, agent_card, "internal-alias".to_string());

        assert_eq!(bridge.tools[0].name.as_ref(), "internal_alias_do_thing");
    }

    #[test]
    fn the_skill_id_rides_under_a_key_of_its_own() {
        // A key that is any of McpToA2ABridge's envelopes would route the
        // message instead of handing it to the agent inside.
        let metadata = AgentToMcpBridge::skill_metadata("refund");
        let value = serde_json::to_value(&metadata).unwrap();
        for envelope_key in [
            crate::MCP_TOOL_CALL_METADATA_KEY,
            crate::MCP_PROMPT_CALL_METADATA_KEY,
            crate::MCP_RESOURCE_READ_METADATA_KEY,
        ] {
            assert_ne!(SKILL_ID_METADATA_KEY, envelope_key);
            assert!(value.get(envelope_key).is_none());
        }
        assert_eq!(value[SKILL_ID_METADATA_KEY], "refund");
    }

    /// A question is told from the one before it by the message that asks it, or
    /// by the answer in between when the agent only sets the state.
    #[test]
    fn a_question_is_named_by_the_last_message() {
        let message = |id: &str| Message::user_text("text".to_string(), id.to_string());
        let key = |status: Option<Message>, history: &[&str]| {
            let task = Task::builder()
                .id("task".to_string())
                .context_id("ctx".to_string())
                .status(a2a_rs::domain::TaskStatus::new(
                    TaskState::InputRequired,
                    status,
                ))
                .history(history.iter().map(|id| message(id)).collect())
                .build();
            AgentToMcpBridge::question_key(&task)
        };
        assert_eq!(key(Some(message("asks")), &["call"]), "asks");
        assert_eq!(key(None, &["call"]), "call");
        assert_eq!(key(None, &["call", "answer"]), "answer");
        assert_eq!(key(Some(message("")), &[]), "input");
    }
}
