//! One bridge serves several users, and each reaches only their own tasks.
//!
//! A bridge used to keep one set of tasks for everybody, and to call the agent as
//! nobody. Any user of a shared one could list what the others' calls made, read
//! it, answer the questions their tasks asked and go on in their conversations.
//!
//! Alice and Bob are both signed in here, to an MCP server over HTTP, because it
//! is the HTTP request that says who they are. What Bob is told about a task of
//! Alice's is compared with what he is told about one that does not exist.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use a2a_mcp::AgentToMcpBridge;
use a2a_mcp::bridge::agent_to_mcp::{BridgeBackend, HttpBackend, PerCallerBackend};
use a2a_rs::HttpClient;
use a2a_rs::adapter::business::ResponderMessageHandler;
use a2a_rs::adapter::{
    BearerTokenAuthenticator, ConnectRpcAdapter, Credential, HttpServer, InMemoryStreamingHandler,
    InMemoryTaskStorage, SimpleAgentInfo, with_auth,
};
use a2a_rs::domain::core::agent::{AgentCapabilities, AgentCard, AgentSkill};
use a2a_rs::domain::{A2AError, Artifact, Message, Part, Task, TaskState, TaskStatus};
use a2a_rs::port::{AsyncMessageHandler, AuthPrincipal, RequestContext};
use async_trait::async_trait;
use axum::Router;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CancelTaskParams, ClientCapabilities, ClientConfig,
    GetPromptRequestParams, GetTaskParams, Implementation, InputResponses, ProtocolVersion,
    ReadResourceRequestParams, TaskPayload, UpdateTaskParams,
};
use rmcp::service::{
    ClientLifecycleMode, RunningService, ServiceError, serve_client_with_lifecycle,
};
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::transport::streamable_http_server::{
    StreamableHttpService, session::local::LocalSessionManager,
};
use rmcp::{RoleClient, ServiceExt};
use serde_json::json;

type Client = RunningService<RoleClient, ClientConfig>;

/// Writes a report for whoever asks, or asks back when it is to pay.
#[derive(Clone, Default)]
struct Office {
    /// Who each message was from, as the agent is told.
    callers: Arc<Mutex<Vec<Option<String>>>>,
}

#[async_trait]
impl AsyncMessageHandler for Office {
    async fn process_message(
        &self,
        task_id: &str,
        message: &Message,
        ctx: &RequestContext,
    ) -> Result<Task, A2AError> {
        let caller = ctx.principal().map(|principal| principal.id.clone());
        self.callers.lock().unwrap().push(caller);
        let text = message.parts[0].get_text().unwrap().to_string();
        let says = |text: String| Some(Message::agent_text(text, format!("asks in {task_id}")));
        let task = Task::builder()
            .id(task_id.to_string())
            .context_id("ctx-1".to_string())
            .history(vec![message.clone()]);
        if text == "pay" {
            let asks = TaskStatus::new(TaskState::InputRequired, says("From where?".to_string()));
            return Ok(task.status(asks).build());
        }
        let report = Artifact {
            artifact_id: "report".to_string(),
            name: "Report".to_string(),
            parts: vec![Part::text(format!("about {text}"))],
            ..Default::default()
        };
        let done = TaskStatus::new(TaskState::Completed, says(format!("done: {text}")));
        Ok(task.status(done).artifacts(vec![report]).build())
    }
}

fn card() -> AgentCard {
    AgentCard::builder()
        .name("Office".to_string())
        .description("Writes reports".to_string())
        .url("http://nonroutable.invalid".to_string())
        .version("1.0.0".to_string())
        .capabilities(AgentCapabilities::default())
        .default_input_modes(vec!["text".to_string()])
        .default_output_modes(vec!["text".to_string()])
        .skills(vec![AgentSkill::new(
            "ask".to_string(),
            "Ask".to_string(),
            "Ask the office".to_string(),
            vec![],
        )])
        .build()
}

fn tokens(prefix: &str) -> BearerTokenAuthenticator {
    let of = |who: &str| Credential::new(who, format!("{prefix}{who}")).unwrap();
    BearerTokenAuthenticator::new(vec![of("alice"), of("bob")])
}

/// The bridge as an MCP endpoint, one for everybody. Nobody signs in yet.
fn endpoint(bridge: AgentToMcpBridge) -> Router {
    let mcp = StreamableHttpService::new(
        move || Ok(bridge.clone()),
        Arc::new(LocalSessionManager::default()),
        Default::default(),
    );
    Router::new().nest_service("/mcp", mcp)
}

async fn listen(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    url
}

/// Both ways a client opens: a session of its own, which keeps its connection's
/// bridge, and 2026-07-28, where every request may be served by another clone.
#[derive(Clone, Copy, Debug)]
enum Opens {
    Session,
    Stateless,
}
const BOTH: [Opens; 2] = [Opens::Session, Opens::Stateless];

async fn connect(url: &str, token: &str, opens: Opens) -> Client {
    let config = StreamableHttpClientTransportConfig::with_uri(url.to_string()).auth_header(token);
    let transport = StreamableHttpClientTransport::from_config(config);
    let info = ClientConfig::new(
        ClientCapabilities::builder().enable_tasks().build(),
        Implementation::new("test", "1.0.0"),
    );
    match opens {
        Opens::Session => info.serve(transport).await.unwrap(),
        Opens::Stateless => {
            let preferred_versions = vec![ProtocolVersion::V_2026_07_28];
            let mode = ClientLifecycleMode::Discover { preferred_versions };
            serve_client_with_lifecycle(info, transport, mode)
                .await
                .unwrap()
        }
    }
}

async fn call(client: &Client, message: &str, task_id: &str) -> Result<(), ServiceError> {
    let arguments = json!({ "message": message, "task_id": task_id });
    let params = CallToolRequestParams::new("office_ask")
        .with_arguments(arguments.as_object().unwrap().clone());
    let called = tokio::time::timeout(Duration::from_secs(10), client.call_tool_once(params));
    called.await.expect("the call returns").map(|response| {
        let asks = matches!(response, CallToolResponse::Task(_));
        assert_eq!(asks, message == "pay", "a question is a task");
    })
}

async fn reports(client: &Client) -> Vec<String> {
    let listed = client.list_resources(None).await.unwrap().resources;
    listed.into_iter().map(|report| report.uri).collect()
}

fn report_of(task_id: &str) -> String {
    format!("a2a-artifact://office/{task_id}/report")
}

/// Everything a client can do to a task by its id, and what it is told.
async fn try_all(client: &Client, task_id: &str) -> Vec<String> {
    let answer = json!({ "action": "accept", "content": { "answer": "mine" } });
    let answers = InputResponses::from([(format!("asks in {task_id}"), answer)]);
    let read = ReadResourceRequestParams::new(report_of(task_id));
    let get = GetTaskParams::new(task_id.to_string());
    let update = UpdateTaskParams::new(task_id.to_string(), answers);
    let cancel = CancelTaskParams::new(task_id.to_string());
    [
        client.read_resource(read).await.map(|_| ()),
        client.get_task(get).await.map(|_| ()),
        client.update_task(update).await,
        client.cancel_task(cancel).await,
    ]
    .into_iter()
    .map(|told| told.expect_err("it is not theirs").to_string())
    .map(|told| told.replace(task_id, "<id>"))
    .collect()
}

#[tokio::test]
async fn each_user_reaches_only_their_own_tasks() {
    for opens in BOTH {
        let office = Office::default();
        let bridge = AgentToMcpBridge::with_handler(office.clone(), card());
        let url = listen(with_auth(endpoint(bridge), tokens("mcp-"))).await;
        let alice = connect(&url, "mcp-alice", opens).await;
        let bob = connect(&url, "mcp-bob", opens).await;

        call(&alice, "salaries", "done").await.unwrap();
        call(&alice, "pay", "asking").await.unwrap();

        assert_eq!(reports(&bob).await, Vec::<String>::new(), "{opens:?}");
        let unknown = try_all(&bob, "no-such-task").await;
        assert_eq!(try_all(&bob, "done").await, unknown, "{opens:?}");
        assert_eq!(try_all(&bob, "asking").await, unknown, "{opens:?}");

        // Nothing of Bob's reached Alice's tasks, and she has them still.
        assert_eq!(reports(&alice).await, [report_of("done")], "{opens:?}");
        let get = || alice.get_task(GetTaskParams::new("asking"));
        let TaskPayload::InputRequired { input_requests } = get().await.unwrap().task.payload
        else {
            panic!("Alice is still asked");
        };
        let key = input_requests.into_keys().next().unwrap();
        let answers = InputResponses::from([(key, json!("the bank"))]);
        let update = UpdateTaskParams::new("asking", answers);
        alice.update_task(update).await.unwrap();
        let paid = tokio::time::timeout(Duration::from_secs(5), async {
            while !matches!(
                get().await.unwrap().task.payload,
                TaskPayload::Completed { .. }
            ) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        });
        paid.await.expect("her answer is taken");

        // What the agent decides by: it is told who each message is from.
        call(&bob, "holidays", "bobs").await.unwrap();
        let callers = office.callers.lock().unwrap().clone();
        let callers: Vec<_> = callers.iter().map(Option::as_deref).collect();
        let (a, b) = (Some("alice"), Some("bob"));
        assert_eq!(callers, [a, a, a, b], "{opens:?}");
    }
}

/// The bridge cannot see that a host signs its users in some way of its own. It
/// refuses, or it would serve them all as one and nobody would notice.
#[tokio::test]
async fn an_http_request_from_nobody_reaches_no_task() {
    for opens in BOTH {
        let office = Office::default();
        let bridge = AgentToMcpBridge::with_handler(office.clone(), card());
        let url = listen(endpoint(bridge)).await;
        let client = connect(&url, "a-token-the-bridge-was-not-told-of", opens).await;

        assert_eq!(client.list_tools(None).await.unwrap().tools.len(), 1);
        let arguments = json!({ "message": "salaries" });
        let prompt = GetPromptRequestParams::new("office_ask")
            .with_arguments(arguments.as_object().unwrap().clone());
        let mut told = try_all(&client, "any").await;
        told.push(
            call(&client, "salaries", "any")
                .await
                .unwrap_err()
                .to_string(),
        );
        told.push(client.list_resources(None).await.unwrap_err().to_string());
        told.push(client.get_prompt(prompt).await.unwrap_err().to_string());
        for told in told {
            assert!(told.contains("cannot tell who is calling"), "{told}");
        }
        assert!(office.callers.lock().unwrap().is_empty(), "{opens:?}");
    }
}

#[tokio::test]
async fn a_host_names_its_callers_itself() {
    let bridge = AgentToMcpBridge::with_handler(Office::default(), card()).with_callers(|ctx| {
        let request = ctx.extensions.get::<http::request::Parts>()?;
        let token = request.headers.get("authorization")?.to_str().ok()?;
        let id = token.strip_prefix("Bearer own-")?;
        Some(AuthPrincipal::new(id.to_string(), "own".to_string()))
    });
    let url = listen(endpoint(bridge)).await;
    let alice = connect(&url, "own-alice", Opens::Session).await;
    let bob = connect(&url, "own-bob", Opens::Session).await;
    let stranger = connect(&url, "else", Opens::Session).await;

    call(&alice, "salaries", "hers").await.unwrap();
    assert_eq!(reports(&alice).await, [report_of("hers")]);
    assert_eq!(reports(&bob).await, Vec::<String>::new());
    assert!(stranger.list_resources(None).await.is_err());
}

#[tokio::test]
async fn one_caller_is_whoever_comes() {
    let office = Office::default();
    let bridge = AgentToMcpBridge::with_handler(office.clone(), card()).with_one_caller();
    let url = listen(with_auth(endpoint(bridge), tokens("mcp-"))).await;
    let alice = connect(&url, "mcp-alice", Opens::Session).await;
    let bob = connect(&url, "mcp-bob", Opens::Session).await;

    call(&alice, "salaries", "ours").await.unwrap();
    assert_eq!(reports(&bob).await, [report_of("ours")]);
    assert_eq!(*office.callers.lock().unwrap(), [None]);
}

/// An agent reached over HTTP knows its callers by their credentials, so a bridge
/// with one login makes them one. With a login for each the agent decides, and it
/// does so for tasks the bridge has never seen.
#[tokio::test]
async fn an_agent_over_http_is_reached_as_each_caller() {
    let storage = InMemoryTaskStorage::new();
    let info = SimpleAgentInfo::new("Office".to_string(), "http://127.0.0.1".to_string());
    let echo = ResponderMessageHandler::echo(
        storage.clone(),
        InMemoryStreamingHandler::new(),
        storage.push_notifier(),
    );
    let agent = ConnectRpcAdapter::new(echo, storage.clone(), storage, info.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let agent_url = format!("http://{}", listener.local_addr().unwrap());
    let server = HttpServer::with_auth(agent, info, agent_url.clone(), tokens("a2a-"));
    tokio::spawn(async move { server.serve_on(listener).await });

    let one_login = HttpClient::with_auth(agent_url.clone(), "a2a-alice".to_string());
    let bridge = AgentToMcpBridge::new(one_login, card());
    let url = listen(with_auth(endpoint(bridge), tokens("mcp-"))).await;
    let bob = connect(&url, "mcp-bob", Opens::Session).await;
    let told = call(&bob, "salaries", "any").await.unwrap_err().to_string();
    assert!(told.contains("cannot tell the agent who"), "{told}");

    let serve = async || {
        let agent_url = agent_url.clone();
        let backend = PerCallerBackend::new(move |caller| {
            let token = format!("a2a-{}", caller.id);
            let client = HttpClient::with_auth(agent_url.clone(), token);
            Arc::new(HttpBackend { client }) as Arc<dyn BridgeBackend>
        });
        let bridge =
            AgentToMcpBridge::from_backend(Arc::new(backend), card(), "office".to_string());
        listen(with_auth(endpoint(bridge), tokens("mcp-"))).await
    };
    let alice = connect(&serve().await, "mcp-alice", Opens::Session).await;
    call(&alice, "salaries", "hers").await.unwrap();

    // Another bridge, such as this one after a restart.
    let url = serve().await;
    let alice = connect(&url, "mcp-alice", Opens::Session).await;
    let bob = connect(&url, "mcp-bob", Opens::Session).await;
    let get = || GetTaskParams::new("hers");
    alice.get_task(get()).await.expect("the agent has her task");
    let named = bob.get_task(get()).await.unwrap_err().to_string();
    let unknown = bob.get_task(GetTaskParams::new("none")).await;
    let unknown = unknown.unwrap_err().to_string();
    assert_eq!(named.replace("hers", "none"), unknown);
    assert!(call(&bob, "and mine?", "hers").await.is_err());
}

/// The bridge's own copy of a task does not go around an agent that refuses it.
#[tokio::test]
async fn a_refused_task_is_not_shown_from_the_copy() {
    /// Runs a call, and then has nothing more to say to its caller.
    struct Refuses;

    #[async_trait]
    impl BridgeBackend for Refuses {
        async fn invoke(
            &self,
            task_id: &str,
            message: &Message,
            _context_id: Option<&str>,
        ) -> Result<Task, A2AError> {
            let ctx = RequestContext::anonymous();
            Office::default()
                .process_message(task_id, message, &ctx)
                .await
        }

        async fn get_task(&self, _task_id: &str) -> Result<Option<Task>, A2AError> {
            let context_id = "ctx-1".to_string();
            Err(A2AError::ContextAccessDenied { context_id })
        }
    }

    let bridge = AgentToMcpBridge::from_backend(Arc::new(Refuses), card(), "office".to_string());
    let url = listen(endpoint(bridge.with_one_caller())).await;
    let client = connect(&url, "any", Opens::Session).await;
    call(&client, "salaries", "refused").await.unwrap();
    let get = client.get_task(GetTaskParams::new("refused")).await;
    let read = ReadResourceRequestParams::new(report_of("refused"));
    let read = client.read_resource(read).await;
    assert!(get.is_err() && read.is_err());
}
