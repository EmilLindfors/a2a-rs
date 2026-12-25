//! A tool call its client no longer waits for cancels the A2A task, and a task
//! the client holds by its id goes on without it.

use std::sync::Arc;
use std::time::Duration;

use a2a_mcp::AgentToMcpBridge;
use a2a_mcp::bridge::agent_to_mcp::BridgeBackend;
use a2a_rs::domain::core::agent::{AgentCapabilities, AgentCard, AgentSkill};
use a2a_rs::domain::{A2AError, Message, Task, TaskState, TaskStatus};
use async_trait::async_trait;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, ClientCapabilities, ClientConfig, Implementation,
};
use rmcp::service::RunningService;
use rmcp::{RoleClient, ServiceExt};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

/// What an agent does with a message.
#[derive(Clone, Copy)]
enum Agent {
    /// Works on it for good and answers when done, as one behind HTTP does.
    Answers,
    /// Says that it works on it, for good, each time it is asked.
    Reports,
    /// Refuses it.
    Refuses,
}

struct Backend {
    agent: Agent,
    /// Every call the agent gets, by name.
    calls: UnboundedSender<&'static str>,
}

#[async_trait]
impl BridgeBackend for Backend {
    async fn invoke(
        &self,
        task_id: &str,
        _message: &Message,
        _context_id: Option<&str>,
    ) -> Result<Task, A2AError> {
        self.calls.send("message").unwrap();
        match self.agent {
            Agent::Answers => std::future::pending().await,
            Agent::Reports => Ok(working(task_id)),
            Agent::Refuses => Err(A2AError::InvalidParams("not now".to_string())),
        }
    }

    async fn get_task(&self, task_id: &str) -> Result<Option<Task>, A2AError> {
        Ok(Some(working(task_id)))
    }

    async fn cancel_task(&self, task_id: &str) -> Result<Task, A2AError> {
        self.calls.send("cancel").unwrap();
        Ok(working(task_id))
    }
}

fn working(task_id: &str) -> Task {
    Task::builder()
        .id(task_id.to_string())
        .context_id("ctx-1".to_string())
        .status(TaskStatus::new(TaskState::Working, None))
        .build()
}

/// A client of a bridge to `agent`, and the calls the agent gets.
async fn client_of(
    agent: Agent,
    capabilities: ClientCapabilities,
) -> (
    RunningService<RoleClient, ClientConfig>,
    UnboundedReceiver<&'static str>,
) {
    let card = AgentCard::builder()
        .name("Digger".to_string())
        .description("Digs".to_string())
        .url("http://nonroutable.invalid".to_string())
        .version("1.0.0".to_string())
        .capabilities(AgentCapabilities::default())
        .default_input_modes(vec!["text".to_string()])
        .default_output_modes(vec!["text".to_string()])
        .skills(vec![AgentSkill::new(
            "dig".to_string(),
            "Dig".to_string(),
            "Digs a hole".to_string(),
            vec![],
        )])
        .build();
    let (calls, called) = unbounded_channel();
    let bridge =
        AgentToMcpBridge::from_backend(Arc::new(Backend { agent, calls }), card, "a".to_string());
    let (server_io, client_io) = tokio::io::duplex(8192);
    tokio::spawn(async move {
        let running = bridge.serve(server_io).await.unwrap();
        running.waiting().await.unwrap();
    });
    let config = ClientConfig::new(capabilities, Implementation::new("test", "1.0.0"));
    (config.serve(client_io).await.unwrap(), called)
}

fn dig() -> CallToolRequestParams {
    let arguments = serde_json::json!({ "message": "dig" });
    CallToolRequestParams::new("a_dig").with_arguments(arguments.as_object().unwrap().clone())
}

/// The next call the agent gets, `None` when an hour brings none.
async fn next(called: &mut UnboundedReceiver<&'static str>) -> Option<&'static str> {
    let hour = Duration::from_secs(3600);
    tokio::time::timeout(hour, called.recv()).await.ok()?
}

#[tokio::test(start_paused = true)]
async fn a_call_the_client_gives_up_cancels_its_task() {
    let blocking = ClientCapabilities::default();
    let tasks = ClientCapabilities::builder().enable_tasks().build();
    for capabilities in [blocking, tasks] {
        for agent in [Agent::Answers, Agent::Reports] {
            let (client, mut called) = client_of(agent, capabilities.clone()).await;
            tokio::select! {
                answer = client.call_tool_once(dig()) => panic!("the agent never ends: {answer:?}"),
                call = called.recv() => assert_eq!(call, Some("message")),
            }
            assert_eq!(next(&mut called).await, Some("cancel"));
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_client_that_leaves_cancels_the_task_of_its_call() {
    let (client, mut called) = client_of(Agent::Reports, ClientCapabilities::default()).await;
    let caller = client.peer().clone();
    let call = tokio::spawn(async move { caller.call_tool_once(dig()).await });
    assert_eq!(called.recv().await, Some("message"));
    client.cancel().await.unwrap();
    assert!(call.await.unwrap().is_err());
    assert_eq!(next(&mut called).await, Some("cancel"));
}

/// The client was given the id, so when to stop is said with `tasks/cancel`.
#[tokio::test(start_paused = true)]
async fn a_task_the_client_holds_goes_on_when_it_leaves() {
    let tasks = ClientCapabilities::builder().enable_tasks().build();
    let (client, mut called) = client_of(Agent::Reports, tasks).await;
    let response = client.call_tool_once(dig()).await.unwrap();
    assert!(matches!(response, CallToolResponse::Task(_)));
    assert_eq!(called.recv().await, Some("message"));
    client.cancel().await.unwrap();
    assert_eq!(next(&mut called).await, None);
}

/// The task a refused message was for may be waiting for another.
#[tokio::test(start_paused = true)]
async fn a_refused_message_cancels_nothing() {
    let (client, mut called) = client_of(Agent::Refuses, ClientCapabilities::default()).await;
    assert!(client.call_tool_once(dig()).await.is_err());
    assert_eq!(called.recv().await, Some("message"));
    assert_eq!(next(&mut called).await, None);
}
