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
    ElicitResult, ElicitationAction, GetTaskParams, Implementation, ProgressNotificationParam,
    TaskPayload,
};
use rmcp::service::{NotificationContext, RunningService};
use rmcp::{ClientHandler, ErrorData, RoleClient, ServiceExt};

const WORKS: TaskState = TaskState::Working;
const ASKS: TaskState = TaskState::InputRequired;
const AUTH: TaskState = TaskState::AuthRequired;
const DONE: TaskState = TaskState::Completed;

/// A state, and what the agent says with it.
type Says = (TaskState, &'static str);

/// What the agent does with one message: the updates it sends while it handles
/// it, and the task it returns.
type Turn = (&'static [Says], Says);

#[derive(Clone)]
struct Scripted {
    turns: &'static [Turn],
    streaming: InMemoryStreamingHandler,
    /// The text of every message it got.
    heard: Arc<Mutex<Vec<String>>>,
}

fn status((state, text): Says) -> TaskStatus {
    let message = Message::builder()
        .role(Role::Agent)
        .parts(vec![Part::text(text.to_string())])
        .message_id(text.to_string())
        .build();
    TaskStatus::new(state, (!text.is_empty()).then_some(message))
}

async fn update(streaming: &InMemoryStreamingHandler, task_id: &str, says: Says) {
    let update = TaskStatusUpdateEvent {
        task_id: task_id.to_string(),
        context_id: "ctx-1".to_string(),
        kind: "status-update".to_string(),
        status: status(says),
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
        _ctx: &RequestContext,
    ) -> Result<Task, A2AError> {
        let text = message.parts[0].get_text().unwrap().to_string();
        let turn = {
            let mut heard = self.heard.lock().unwrap();
            heard.push(text);
            heard.len() - 1
        };
        let (updates, returned) = self.turns[turn];
        for says in updates {
            update(&self.streaming, task_id, *says).await;
        }
        Ok(Task::builder()
            .id(task_id.to_string())
            .context_id("ctx-1".to_string())
            .status(status(returned))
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

async fn connect(
    turns: &'static [Turn],
    streams: bool,
    capabilities: ClientCapabilities,
) -> (RunningService<RoleClient, Client>, Scripted) {
    let agent = Scripted {
        turns,
        streaming: InMemoryStreamingHandler::new(),
        heard: Arc::default(),
    };
    let card = AgentCard::builder()
        .name("Fjord".to_string())
        .description("Measures".to_string())
        .url("http://nonroutable.invalid".to_string())
        .version("1.0.0".to_string())
        .capabilities(AgentCapabilities::default())
        .default_input_modes(vec!["text".to_string()])
        .default_output_modes(vec!["text".to_string()])
        .skills(vec![AgentSkill::new(
            "depth".to_string(),
            "Depth".to_string(),
            "How deep it is".to_string(),
            vec![],
        )])
        .build();
    let bridge = if streams {
        AgentToMcpBridge::with_handler_and_streaming(agent.clone(), agent.streaming.clone(), card)
    } else {
        AgentToMcpBridge::with_handler(agent.clone(), card)
    }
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
    (client.serve(client_io).await.unwrap(), agent)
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

#[tokio::test]
async fn an_agent_asks_by_the_task_it_returns() {
    const TURNS: &[Turn] = &[
        (&[], (ASKS, "Which fjord?")),
        (&[], (ASKS, "Which end of it?")),
        (&[], (DONE, "1308 metres")),
    ];
    for streams in [true, false] {
        let elicits = ClientCapabilities::builder().enable_elicitation().build();
        let (client, agent) = connect(TURNS, streams, elicits).await;
        assert_eq!(call(&client).await[0], "1308 metres");
        let asked = client.service().asked.lock().unwrap().clone();
        assert_eq!(asked, ["Which fjord?", "Which end of it?"]);
        let heard = agent.heard.lock().unwrap().clone();
        assert_eq!(heard, ["How deep is it?", "Sognefjord", "Sognefjord"]);

        // A user who cannot be asked is told, with how to answer.
        let (client, _agent) = connect(TURNS, streams, ClientCapabilities::default()).await;
        let texts = call(&client).await;
        assert_eq!(texts[0], "Which fjord?");
        assert!(texts[1].contains("`task_id`: 'task-1'"), "{texts:?}");
    }
}

#[tokio::test]
async fn a_question_said_twice_is_asked_once() {
    const TURNS: &[Turn] = &[
        (&[(ASKS, "Which fjord?")], (ASKS, "Which fjord?")),
        (&[(WORKS, "Diving")], (DONE, "1308 metres")),
    ];
    let elicits = ClientCapabilities::builder().enable_elicitation().build();
    let (client, _agent) = connect(TURNS, true, elicits).await;
    assert_eq!(call(&client).await[0], "1308 metres");
    let asked = client.service().asked.lock().unwrap().clone();
    assert_eq!(asked, ["Which fjord?"]);
}

#[tokio::test]
async fn a_task_may_end_before_its_message_is_answered() {
    const TURNS: &[Turn] = &[(&[(WORKS, "Diving"), (DONE, "1308 metres")], (WORKS, ""))];
    let (client, _agent) = connect(TURNS, true, ClientCapabilities::default()).await;
    assert_eq!(call(&client).await[0], "1308 metres");
    let told = client.service().told.lock().unwrap().clone();
    assert_eq!(told, ["Diving", "1308 metres"]);
}

/// An agent that has answered needs no updates, so it is no error not to have
/// them until there is something to wait for.
#[tokio::test]
async fn an_agent_that_cannot_stream_may_answer() {
    const TURNS: &[Turn] = &[(&[], (DONE, "1308 metres")), (&[], (WORKS, "Diving"))];
    let agent = Scripted {
        turns: TURNS,
        streaming: InMemoryStreamingHandler::new(),
        heard: Arc::default(),
    };
    let backend = HandlerBackend::with_streaming(agent, Arc::new(NoopStreamingHandler));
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
    let elicits = ClientCapabilities::builder().enable_elicitation().build();
    for (turns, streams) in [(RETURNED, true), (RETURNED, false), (UPDATED, true)] {
        let (client, _agent) = connect(turns, streams, elicits.clone()).await;
        let texts = call(&client).await;
        assert_eq!(texts[0], "Sign in first");
        assert!(texts[1].contains("`task_id`: 'task-1'"), "{texts:?}");
    }
}

/// A client that holds the task sees what it waits for, and need not come back
/// for an agent that goes on when the user has signed in.
#[tokio::test]
async fn a_task_goes_on_listening_for_an_authorization() {
    const TURNS: &[Turn] = &[(&[], (AUTH, "Sign in first"))];
    let tasks = ClientCapabilities::builder().enable_tasks().build();
    let (client, agent) = connect(TURNS, true, tasks).await;
    let answer = client.call_tool_once(how_deep()).await.unwrap();
    assert!(matches!(answer, CallToolResponse::Task(_)), "{answer:?}");

    update(&agent.streaming, "task-1", (DONE, "1308 metres")).await;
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
