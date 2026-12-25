//! A tool call goes on or returns when its agent has stopped, whichever way the
//! agent said so: by the task it returns, by an update, or by both.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use a2a_mcp::AgentToMcpBridge;
use a2a_mcp::bridge::agent_to_mcp::{BridgeBackend, HandlerBackend};
use a2a_rs::adapter::{InMemoryStreamingHandler, NoopStreamingHandler};
use a2a_rs::domain::core::agent::{AgentCapabilities, AgentCard, AgentSkill};
use a2a_rs::domain::{
    A2AError, Message, Part, Role, Task, TaskState, TaskStatus, TaskStatusUpdateEvent,
};
use a2a_rs::port::{AsyncMessageHandler, AsyncStreamingHandler, RequestContext};
use async_trait::async_trait;
use futures::StreamExt;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, ClientCapabilities, ClientConfig, ElicitRequestParams,
    ElicitResult, ElicitationAction, ElicitationCapability, GetPromptRequestParams, GetTaskParams,
    Implementation, InputRequest, InputResponses, ProgressNotificationParam, ProtocolVersion,
    TaskPayload, UpdateTaskParams, UrlElicitationCapability,
};
use rmcp::service::{
    ClientLifecycleMode, NotificationContext, RunningService, ServiceError,
    serve_client_with_lifecycle,
};
use rmcp::{ClientHandler, ErrorData, RoleClient, ServiceExt};
use serde_json::{Value, to_value};

const WORKS: TaskState = TaskState::Working;
const ASKS: TaskState = TaskState::InputRequired;
const AUTH: TaskState = TaskState::AuthRequired;
const DONE: TaskState = TaskState::Completed;
const FAILS: TaskState = TaskState::Failed;
const REJECTS: TaskState = TaskState::Rejected;

/// A state, and what the agent says with it.
type Says = (TaskState, &'static str);

/// What the agent does with one message: the updates it sends while it handles
/// it, and the task it returns.
type Turn = (&'static [Says], Says);

#[derive(Clone)]
struct Scripted {
    turns: &'static [Turn],
    streaming: InMemoryStreamingHandler,
    /// Every message it got: the conversation it was sent in, and its text.
    heard: Arc<Mutex<Vec<(String, String)>>>,
    /// Held while the agent is not to answer.
    busy: Arc<tokio::sync::Mutex<()>>,
}

impl Scripted {
    fn new(turns: &'static [Turn]) -> Self {
        Self {
            turns,
            streaming: InMemoryStreamingHandler::new(),
            heard: Arc::default(),
            busy: Arc::default(),
        }
    }
}

/// What the agent says in a turn. Said twice in one turn it is one message.
fn status(turn: usize, (state, text): Says) -> TaskStatus {
    let message = Message::builder()
        .role(Role::Agent)
        .parts(vec![Part::text(text.to_string())])
        .message_id(format!("{turn}: {text}"))
        .build();
    TaskStatus::new(state, (!text.is_empty()).then_some(message))
}

async fn update(streaming: &InMemoryStreamingHandler, task_id: &str, turn: usize, says: Says) {
    let update = TaskStatusUpdateEvent {
        task_id: task_id.to_string(),
        context_id: "ctx-1".to_string(),
        kind: "status-update".to_string(),
        status: status(turn, says),
        metadata: None,
    };
    let sent = streaming.broadcast_status_update(task_id, update).await;
    sent.unwrap();
}

#[async_trait]
impl AsyncMessageHandler for Scripted {
    async fn process_message(
        &self,
        task_id: &str,
        message: &Message,
        ctx: &RequestContext,
    ) -> Result<Task, A2AError> {
        assert_eq!(task_id, "task-1");
        let text = message.parts[0].get_text().unwrap().to_string();
        let turn = {
            let mut heard = self.heard.lock().unwrap();
            heard.push((ctx.context_id().unwrap_or_default().to_string(), text));
            heard.len() - 1
        };
        drop(self.busy.lock().await);
        let Some(&(updates, returned)) = self.turns.get(turn) else {
            return Err(A2AError::Internal("nobody is there".to_string()));
        };
        for says in updates {
            update(&self.streaming, task_id, turn, *says).await;
        }
        Ok(Task::builder()
            .id(task_id.to_string())
            .context_id("ctx-1".to_string())
            .status(status(turn, returned))
            .history(vec![message.clone()])
            .build())
    }
}

/// An MCP client whose user answers "Sognefjord" to whatever is asked.
#[derive(Clone)]
struct Client {
    capabilities: ClientCapabilities,
    asked: Arc<Mutex<Vec<String>>>,
    told: Arc<Mutex<Vec<String>>>,
}

impl ClientHandler for Client {
    fn get_info(&self) -> ClientConfig {
        let name = Implementation::new("test", "1.0.0");
        ClientConfig::new(self.capabilities.clone(), name)
    }

    async fn create_elicitation(
        &self,
        request: ElicitRequestParams,
        _context: rmcp::service::RequestContext<RoleClient>,
    ) -> Result<ElicitResult, ErrorData> {
        let ElicitRequestParams::FormElicitationParams { message, .. } = request else {
            panic!("the bridge asks with a form");
        };
        self.asked.lock().unwrap().push(message);
        let answer = serde_json::json!({ "answer": "Sognefjord" });
        Ok(ElicitResult::new(ElicitationAction::Accept).with_content(answer))
    }

    async fn on_progress(
        &self,
        progress: ProgressNotificationParam,
        _context: NotificationContext<RoleClient>,
    ) {
        let told = progress.message.unwrap_or_default();
        self.told.lock().unwrap().push(told);
    }
}

/// How a client opens its session: with a handshake, which is for the revisions
/// of MCP before 2026-07-28, or without one, which is for that.
#[derive(Clone, Copy, PartialEq)]
enum Opens {
    WithInitialize,
    WithDiscover,
}
use Opens::{WithDiscover, WithInitialize};

/// Connect a client to a bridge.
async fn open(
    bridge: AgentToMcpBridge,
    opens: Opens,
    capabilities: ClientCapabilities,
) -> RunningService<RoleClient, Client> {
    let bridge = bridge
        .with_task_ids(|_| "task-1".to_string())
        .with_task_grace_period(Duration::from_millis(20));
    let (server_io, client_io) = tokio::io::duplex(8192);
    tokio::spawn(async move {
        let running = bridge.serve(server_io).await.unwrap();
        running.waiting().await.unwrap();
    });
    let client = Client {
        capabilities,
        asked: Arc::default(),
        told: Arc::default(),
    };
    let client = match opens {
        WithInitialize => client.serve(client_io).await,
        WithDiscover => {
            let preferred_versions = vec![ProtocolVersion::V_2026_07_28];
            let mode = ClientLifecycleMode::Discover { preferred_versions };
            serve_client_with_lifecycle(client, client_io, mode).await
        }
    };
    client.unwrap()
}

/// Connect a client to an agent in the same process.
async fn connect(
    turns: &'static [Turn],
    streams: bool,
    opens: Opens,
    capabilities: ClientCapabilities,
) -> (RunningService<RoleClient, Client>, Scripted) {
    let agent = Scripted::new(turns);
    let bridge = if streams {
        AgentToMcpBridge::with_handler_and_streaming(agent.clone(), agent.streaming.clone(), card())
    } else {
        AgentToMcpBridge::with_handler(agent.clone(), card())
    };
    (open(bridge, opens, capabilities).await, agent)
}

fn card() -> AgentCard {
    let skill = |id: &str| {
        AgentSkill::new(
            id.to_string(),
            id.to_string(),
            "Measures it".to_string(),
            vec![],
        )
    };
    AgentCard::builder()
        .name("Fjord".to_string())
        .description("Measures".to_string())
        .url("http://nonroutable.invalid".to_string())
        .version("1.0.0".to_string())
        .capabilities(AgentCapabilities::default())
        .default_input_modes(vec!["text".to_string()])
        .default_output_modes(vec!["text".to_string()])
        .skills(vec![skill("depth"), skill("width")])
        .build()
}

fn elicits() -> ClientCapabilities {
    ClientCapabilities::builder().enable_elicitation().build()
}

fn how_deep() -> CallToolRequestParams {
    let arguments = serde_json::json!({ "message": "How deep is it?" });
    CallToolRequestParams::new("fjord_depth").with_arguments(arguments.as_object().unwrap().clone())
}

/// Call the tool and return the texts of its result.
async fn call(client: &RunningService<RoleClient, Client>) -> Vec<String> {
    let answered = tokio::time::timeout(Duration::from_secs(5), client.call_tool(how_deep()));
    let result = answered.await.expect("the call returns").unwrap();
    let texts = result.content.iter().filter_map(|c| c.as_text());
    texts.map(|c| c.text.trim().to_string()).collect()
}

/// The question reaches the client's user in the way the client's revision of MCP
/// has for it, and each answer is the next message in the conversation.
#[tokio::test]
async fn an_agent_asks_by_the_task_it_returns() {
    const TURNS: &[Turn] = &[
        (&[], (ASKS, "Which fjord?")),
        (&[], (ASKS, "Which end of it?")),
        (&[], (DONE, "1308 metres")),
    ];
    for (streams, opens) in [
        (true, WithInitialize),
        (false, WithInitialize),
        (true, WithDiscover),
        (false, WithDiscover),
    ] {
        let (client, agent) = connect(TURNS, streams, opens, elicits()).await;
        assert_eq!(call(&client).await[0], "1308 metres");
        let asked = client.service().asked.lock().unwrap().clone();
        assert_eq!(asked, ["Which fjord?", "Which end of it?"]);
        let heard = agent.heard.lock().unwrap().clone();
        let expected = [
            ("", "How deep is it?"),
            ("ctx-1", "Sognefjord"),
            ("ctx-1", "Sognefjord"),
        ];
        let expected = expected.map(|(context, text)| (context.to_string(), text.to_string()));
        assert_eq!(heard, expected);

        // Where the user cannot be asked, the call says what the agent asks and
        // how to answer it. The bridge asks with a form, which is not for a
        // client that takes only links.
        let links = ElicitationCapability::new().with_url(UrlElicitationCapability::default());
        let mut only_links = ClientCapabilities::default();
        only_links.elicitation = Some(links);
        for capabilities in [ClientCapabilities::default(), only_links] {
            let (client, _agent) = connect(TURNS, streams, opens, capabilities).await;
            let texts = call(&client).await;
            assert_eq!(texts[0], "Which fjord?");
            assert!(texts[1].contains("`task_id`: 'task-1'"), "{texts:?}");
        }
    }
}

#[tokio::test]
async fn a_question_said_twice_is_asked_once() {
    const TURNS: &[Turn] = &[
        (&[(ASKS, "Which fjord?")], (ASKS, "Which fjord?")),
        (&[(WORKS, "Diving")], (DONE, "1308 metres")),
    ];
    for opens in [WithInitialize, WithDiscover] {
        let (client, _agent) = connect(TURNS, true, opens, elicits()).await;
        assert_eq!(call(&client).await[0], "1308 metres");
        let asked = client.service().asked.lock().unwrap().clone();
        assert_eq!(asked, ["Which fjord?"]);
    }
}

/// At MCP 2026-07-28 the call is answered with the question, and made again with
/// what the user said to it.
#[tokio::test]
async fn a_question_is_answered_by_making_the_call_again() {
    const TURNS: &[Turn] = &[
        (&[], (ASKS, "Which fjord?")),
        (&[], (DONE, "1308 metres")),
        (&[], (FAILS, "The task had ended.")),
    ];
    let (client, agent) = connect(TURNS, true, WithDiscover, elicits()).await;
    let again = |state: &str, key: &str, answer: serde_json::Value| {
        how_deep()
            .with_request_state(state)
            .with_input_responses(InputResponses::from([(key.to_string(), answer)]))
    };
    let answer = serde_json::json!({ "action": "accept", "content": { "answer": "Lyse" } });

    let mut key = String::new();
    // A call made again without an answer to the question leaves it open.
    for call in [
        how_deep(),
        how_deep().with_request_state("task-1"),
        again("task-1", "another question", answer.clone()),
    ] {
        let answer = client.call_tool_once(call).await.unwrap();
        let CallToolResponse::InputRequired(question) = answer else {
            panic!("the agent asks: {answer:?}");
        };
        let requests = question.input_requests.unwrap();
        let [(asks, InputRequest::Elicitation(asked))] = requests.iter().collect::<Vec<_>>()[..]
        else {
            panic!("one question for the user: {requests:?}");
        };
        let asked = to_value(&asked.params).unwrap();
        assert_eq!(asked["message"], "Which fjord?");
        assert_eq!(asked["requestedSchema"]["required"][0], "answer");
        assert_eq!(question.request_state.as_deref(), Some("task-1"));
        key = asks.clone();
    }

    // A user who does not say leaves the task waiting, as at every revision.
    for action in ["decline", "cancel"] {
        let refusal = again("task-1", &key, serde_json::json!({ "action": action }));
        let result = client.call_tool(refusal).await.unwrap();
        let texts = result.content.iter().filter_map(|c| c.as_text());
        let texts: Vec<_> = texts.map(|c| c.text.as_str()).collect();
        assert_eq!(texts[0], "Which fjord?");
        assert!(texts[1].contains("`task_id`: 'task-1'"), "{texts:?}");
    }

    // The state is the client's to send, and is not taken for more than it is.
    let elsewhere = client.call_tool_once(again("task-2", &key, answer.clone()));
    let error = elsewhere.await.unwrap_err().to_string();
    assert!(error.contains("task-2 is not waiting"), "{error}");
    let mut width = again("task-1", &key, answer.clone());
    width.name = "fjord_width".into();
    let error = client.call_tool_once(width).await.unwrap_err().to_string();
    assert!(error.contains("belongs to skill 'depth'"), "{error}");
    assert_eq!(agent.heard.lock().unwrap().len(), 1, "nothing was answered");

    let result = client.call_tool(again("task-1", &key, answer.clone()));
    let result = result.await.unwrap();
    assert_eq!(result.content[0].as_text().unwrap().text, "1308 metres");
    let heard = agent.heard.lock().unwrap().clone();
    assert_eq!(heard[1], ("ctx-1".to_string(), "Lyse".to_string()));

    // Sent twice, the same answer is not a message to the task that has ended.
    let late = client.call_tool_once(again("task-1", &key, answer));
    let error = late.await.unwrap_err().to_string();
    assert!(error.contains("task-1 is not waiting"), "{error}");
}

/// An agent that no longer has the task, or will not give it to this caller.
struct Forgetful(HandlerBackend<Scripted>);

#[async_trait]
impl BridgeBackend for Forgetful {
    async fn invoke(
        &self,
        task_id: &str,
        message: &Message,
        context_id: Option<&str>,
    ) -> Result<Task, A2AError> {
        self.0.invoke(task_id, message, context_id).await
    }

    async fn get_task(&self, task_id: &str) -> Result<Option<Task>, A2AError> {
        Err(A2AError::TaskNotFound(task_id.to_string()))
    }
}

/// The bridge remembers the question, but an answer to a task the agent does not
/// have would be the first message of a new one.
#[tokio::test]
async fn an_answer_does_not_start_a_task() {
    const TURNS: &[Turn] = &[
        (&[], (ASKS, "Which fjord?")),
        (&[], (DONE, "Sognefjord is a fjord.")),
    ];
    let agent = Scripted::new(TURNS);
    let backend = Forgetful(HandlerBackend::new(agent.clone()));
    let bridge = AgentToMcpBridge::from_backend(Arc::new(backend), card(), "fjord".to_string());
    let client = open(bridge, WithDiscover, elicits()).await;

    let error = client.call_tool(how_deep()).await.unwrap_err().to_string();
    assert!(error.contains("is not waiting for input"), "{error}");
    let asked = client.service().asked.lock().unwrap().clone();
    assert_eq!(asked, ["Which fjord?"]);
    assert_eq!(agent.heard.lock().unwrap().len(), 1);
}

/// A bridge may serve several clients. A backend that returns no task has not
/// said that this one may answer it, and `tasks/update` is refused though the
/// bridge has seen the task wait.
#[tokio::test]
async fn an_update_does_not_answer_another_clients_task() {
    const TURNS: &[Turn] = &[(&[], (ASKS, "Which fjord?")), (&[], (DONE, "1308 metres"))];
    let agent = Scripted::new(TURNS);
    let bridge = AgentToMcpBridge::with_handler(agent.clone(), card());
    let caller = open(
        bridge.clone(),
        WithInitialize,
        ClientCapabilities::default(),
    );
    assert_eq!(call(&caller.await).await[0], "Which fjord?");

    let tasks = ClientCapabilities::builder().enable_tasks().build();
    let other = open(bridge, WithInitialize, tasks).await;
    let answer = serde_json::json!({ "action": "accept", "content": { "answer": "Lyse" } });
    let answer = InputResponses::from_iter([("input".to_string(), answer)]);
    let update = other.update_task(UpdateTaskParams::new("task-1", answer));
    let error = update.await.unwrap_err().to_string();
    assert!(error.contains("is not waiting for input"), "{error}");
    assert_eq!(agent.heard.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_prompt_asks_as_a_tool_does() {
    const TURNS: &[Turn] = &[(&[], (ASKS, "Which fjord?")), (&[], (DONE, "1308 metres"))];
    for opens in [WithInitialize, WithDiscover] {
        let (client, agent) = connect(TURNS, true, opens, elicits()).await;
        let arguments = serde_json::json!({ "message": "How deep is it?" });
        let prompt = GetPromptRequestParams::new("fjord_depth")
            .with_arguments(arguments.as_object().unwrap().clone());
        let prompt = client.get_prompt(prompt).await.unwrap();
        let said = to_value(&prompt.messages[1].content).unwrap();
        assert_eq!(said["text"], "1308 metres");
        let asked = client.service().asked.lock().unwrap().clone();
        assert_eq!(asked, ["Which fjord?"]);
        let heard = agent.heard.lock().unwrap().clone();
        assert_eq!(heard[1], ("ctx-1".to_string(), "Sognefjord".to_string()));
    }
}

#[tokio::test]
async fn a_task_may_end_before_its_message_is_answered() {
    const TURNS: &[Turn] = &[(&[(WORKS, "Diving"), (DONE, "1308 metres")], (WORKS, ""))];
    let (client, _agent) =
        connect(TURNS, true, WithInitialize, ClientCapabilities::default()).await;
    assert_eq!(call(&client).await[0], "1308 metres");
    let told = client.service().told.lock().unwrap().clone();
    assert_eq!(told, ["Diving", "1308 metres"]);
}

/// An agent that has answered needs no updates, so it is no error not to have
/// them until there is something to wait for.
#[tokio::test]
async fn an_agent_that_cannot_stream_may_answer() {
    const TURNS: &[Turn] = &[(&[], (DONE, "1308 metres")), (&[], (WORKS, "Diving"))];
    let noop = Arc::new(NoopStreamingHandler);
    let backend = HandlerBackend::with_streaming(Scripted::new(TURNS), noop);
    let message = Message::user_text("How deep is it?".to_string(), "m-1".to_string());

    for state in [DONE, WORKS] {
        let sent = backend.invoke_and_listen("task-1", &message, None).await;
        let (task, updates) = sent.unwrap();
        assert_eq!(task.status.state, state);
        let first = updates.expect("a stream").next().await;
        assert!(matches!(first, Some(Err(_))), "{first:?}");
    }
}

/// The user has to do something, and only the client can tell them.
#[tokio::test]
async fn a_call_returns_when_the_agent_needs_authorization() {
    const RETURNED: &[Turn] = &[(&[], (AUTH, "Sign in first"))];
    const UPDATED: &[Turn] = &[(&[(AUTH, "Sign in first")], (WORKS, ""))];
    for (turns, streams) in [(RETURNED, true), (RETURNED, false), (UPDATED, true)] {
        for opens in [WithInitialize, WithDiscover] {
            let (client, _agent) = connect(turns, streams, opens, elicits()).await;
            let texts = call(&client).await;
            assert_eq!(texts[0], "Sign in first");
            assert!(texts[1].contains("`task_id`: 'task-1'"), "{texts:?}");
        }
    }
}

/// A client that holds the task sees what it waits for, and need not come back
/// for an agent that goes on when the user has signed in.
#[tokio::test]
async fn a_task_goes_on_listening_for_an_authorization() {
    const TURNS: &[Turn] = &[(&[], (AUTH, "Sign in first"))];
    let tasks = ClientCapabilities::builder().enable_tasks().build();
    let (client, agent) = connect(TURNS, true, WithInitialize, tasks).await;
    let answer = client.call_tool_once(how_deep()).await.unwrap();
    assert!(matches!(answer, CallToolResponse::Task(_)), "{answer:?}");

    update(&agent.streaming, "task-1", 1, (DONE, "1308 metres")).await;
    let payload = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let task = client.get_task(GetTaskParams::new("task-1")).await.unwrap();
            match task.task.payload {
                TaskPayload::InputRequired { .. } => tokio::task::yield_now().await,
                payload => break payload,
            }
        }
    });
    let TaskPayload::Completed { result } = payload.await.expect("the task ends") else {
        panic!("the task completes");
    };
    assert_eq!(result["content"][0]["text"], "1308 metres");
}

/// Poll a task until it waits for something else than `answered`, and return what
/// it asks and the key to answer under.
async fn asked(client: &RunningService<RoleClient, Client>, answered: &[&str]) -> (String, String) {
    let question = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let task = client.get_task(GetTaskParams::new("task-1")).await.unwrap();
            if let TaskPayload::InputRequired { input_requests } = task.task.payload
                && let Some((key, request)) = input_requests
                    .into_iter()
                    .find(|(key, _)| !answered.contains(&key.as_str()))
            {
                let request = to_value(&request).unwrap();
                break (key, request["params"]["message"].as_str().unwrap().into());
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    });
    question.await.expect("a question")
}

/// A key is one question's for as long as the task lives. A client skips the
/// questions it has answered, and an answer that arrives twice is not taken for
/// the answer to the next one.
#[tokio::test]
async fn each_question_of_a_task_has_its_own_key() {
    const TURNS: &[Turn] = &[
        (&[], (ASKS, "Which fjord?")),
        (&[], (ASKS, "Which fjord?")),
        (&[], (DONE, "1308 metres")),
    ];
    let tasks = ClientCapabilities::builder().enable_tasks().build();
    let (client, agent) = connect(TURNS, true, WithDiscover, tasks).await;
    let answer = client.call_tool_once(how_deep()).await.unwrap();
    assert!(matches!(answer, CallToolResponse::Task(_)), "{answer:?}");
    let say = |key: &str, answer: &str| {
        let answer = serde_json::json!({ "action": "accept", "content": { "answer": answer } });
        let answers = InputResponses::from_iter([(key.to_string(), answer)]);
        client.update_task(UpdateTaskParams::new("task-1", answers))
    };

    let (first, _) = asked(&client, &[]).await;
    let busy = agent.busy.lock().await;
    say(&first, "The deep one").await.unwrap();
    let task = client.get_task(GetTaskParams::new("task-1")).await.unwrap();
    assert_eq!(task.task.payload, TaskPayload::Working, "it is answered");
    drop(busy);

    let (second, question) = asked(&client, &[&first]).await;
    assert_eq!(question, "Which fjord?");
    say(&first, "The deep one").await.unwrap();
    say(&second, "Sognefjord").await.unwrap();
    let done = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let task = client.get_task(GetTaskParams::new("task-1")).await.unwrap();
            if let TaskPayload::Completed { result } = task.task.payload {
                break result;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    });
    let result = done.await.expect("the task ends");
    assert_eq!(result["content"][0]["text"], "1308 metres");
    let heard = agent.heard.lock().unwrap().clone();
    let heard: Vec<_> = heard.iter().map(|(_, text)| text.as_str()).collect();
    assert_eq!(heard, ["How deep is it?", "The deep one", "Sognefjord"]);
}

/// How long an agent takes to fail does not change what its failure is. What it
/// says is the tool's result, and an error is for a call that got no answer.
#[tokio::test]
async fn a_task_fails_as_a_call_does() {
    const FAILS_IT: &[Turn] = &[(&[], (FAILS, "No boat"))];
    const REFUSES: &[Turn] = &[(&[], (REJECTS, "Not at night"))];
    const SILENT: &[Turn] = &[];
    for turns in [FAILS_IT, REFUSES, SILENT] {
        let (client, _agent) =
            connect(turns, true, WithDiscover, ClientCapabilities::default()).await;
        let in_a_call = client.call_tool_once(how_deep()).await;

        let tasks = ClientCapabilities::builder().enable_tasks().build();
        let (client, agent) = connect(turns, true, WithDiscover, tasks).await;
        let busy = agent.busy.lock().await;
        let answer = client.call_tool_once(how_deep()).await.unwrap();
        assert!(matches!(answer, CallToolResponse::Task(_)), "{answer:?}");
        drop(busy);
        let ended = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let task = client.get_task(GetTaskParams::new("task-1")).await.unwrap();
                match task.task.payload {
                    TaskPayload::Working => tokio::time::sleep(Duration::from_millis(5)).await,
                    ended => break ended,
                }
            }
        });

        match (in_a_call, ended.await.expect("the task ends")) {
            (Ok(CallToolResponse::Complete(expected)), TaskPayload::Completed { result }) => {
                assert_eq!(expected.is_error, Some(true));
                assert_eq!(to_value(expected).unwrap(), Value::Object(result));
            }
            (Err(ServiceError::McpError(expected)), TaskPayload::Failed { error }) => {
                assert_eq!(to_value(expected).unwrap(), Value::Object(error));
            }
            other => panic!("{other:?}"),
        }
    }
}
