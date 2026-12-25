//! What an MCP client is told a tool said is what the agent said, and never
//! what the client said itself.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use a2a_mcp::{AgentToMcpBridge, SkillSchema, SkillSchemas};
use a2a_rs::adapter::InMemoryStreamingHandler;
use a2a_rs::domain::core::agent::{AgentCapabilities, AgentCard, AgentSkill};
use a2a_rs::domain::{
    A2AError, Message, Part, Role, Task, TaskState, TaskStatus, TaskStatusUpdateEvent,
};
use a2a_rs::port::{AsyncMessageHandler, AsyncStreamingHandler, RequestContext};
use async_trait::async_trait;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, ClientCapabilities, ClientConfig, GetTaskParams,
    Implementation, ProgressNotificationParam, ProgressToken, TaskPayload,
};
use rmcp::service::NotificationContext;
use rmcp::{ClientHandler, RoleClient, ServiceExt};

const QUESTION: &str = "How deep is the fjord?";

/// An agent that answers after `process_message` has returned. It takes a
/// message up by setting the task `Working` with it, which A2A allows.
#[derive(Clone)]
struct Diver {
    streaming: InMemoryStreamingHandler,
}

#[async_trait]
impl AsyncMessageHandler for Diver {
    async fn process_message(
        &self,
        task_id: &str,
        message: &Message,
        _ctx: &RequestContext,
    ) -> Result<Task, A2AError> {
        let steps = [
            (TaskState::Working, message.clone()),
            (TaskState::Working, said("Diving")),
            (TaskState::Completed, said("1308 metres")),
        ];
        let (streaming, task_id) = (self.streaming.clone(), task_id.to_string());
        let task = Task::builder()
            .id(task_id.clone())
            .context_id("ctx-1".to_string())
            .status(TaskStatus::new(TaskState::Submitted, None))
            .history(vec![message.clone()])
            .build();
        tokio::spawn(async move {
            // The bridge listens for updates once it has the task.
            while !streaming.has_subscribers(&task_id).await.unwrap() {
                tokio::task::yield_now().await;
            }
            for (state, message) in steps {
                let update = TaskStatusUpdateEvent {
                    task_id: task_id.clone(),
                    context_id: "ctx-1".to_string(),
                    kind: "status-update".to_string(),
                    status: TaskStatus::new(state, Some(message)),
                    metadata: None,
                };
                streaming
                    .broadcast_status_update(&task_id, update)
                    .await
                    .unwrap();
            }
        });
        Ok(task)
    }
}

/// The card of an agent with one skill.
fn card() -> AgentCard {
    AgentCard::builder()
        .name("Diver".to_string())
        .description("Measures depths".to_string())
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
        .build()
}

/// The client's question to a tool.
fn ask(tool: impl Into<std::borrow::Cow<'static, str>>) -> CallToolRequestParams {
    let arguments = serde_json::json!({ "message": QUESTION });
    CallToolRequestParams::new(tool).with_arguments(arguments.as_object().unwrap().clone())
}

fn said(text: &str) -> Message {
    Message::builder()
        .role(Role::Agent)
        .parts(vec![Part::text(text.to_string())])
        .message_id(text.to_string())
        .build()
}

/// An MCP client that keeps what it is told while it waits.
#[derive(Clone, Default)]
struct Waiting {
    told: Arc<Mutex<Vec<Option<String>>>>,
}

impl ClientHandler for Waiting {
    async fn on_progress(
        &self,
        progress: ProgressNotificationParam,
        _context: NotificationContext<RoleClient>,
    ) {
        self.told.lock().unwrap().push(progress.message);
    }
}

#[tokio::test]
async fn a_client_hears_the_agent_and_not_itself() {
    let agent = Diver {
        streaming: InMemoryStreamingHandler::new(),
    };
    let bridge = AgentToMcpBridge::with_handler_and_streaming(
        agent.clone(),
        agent.streaming.clone(),
        card(),
    );
    let (server_io, client_io) = tokio::io::duplex(8192);
    let server = tokio::spawn(async move {
        let running = bridge.serve(server_io).await.unwrap();
        running.waiting().await.unwrap();
    });
    let waiting = Waiting::default();
    let client = waiting.clone().serve(client_io).await.unwrap();

    let depth = client.list_all_tools().await.unwrap().remove(0);
    let mut call = ask(depth.name);
    let token = ProgressToken(rmcp::model::NumberOrString::Number(1));
    call.meta = Some(rmcp::model::RequestMetaObject::with_progress_token(token));
    let result = client.call_tool(call).await.unwrap();

    let told = waiting.told.lock().unwrap().clone();
    assert_eq!(
        told,
        [
            None,
            Some("Diving".to_string()),
            Some("1308 metres".to_string())
        ]
    );
    let said: Vec<_> = result.content.iter().filter_map(|c| c.as_text()).collect();
    assert_eq!(said[0].text, "1308 metres", "{said:?}");
    assert!(said.iter().all(|c| !c.text.contains(QUESTION)), "{said:?}");

    client.cancel().await.unwrap();
    server.await.unwrap();
}

/// Answers with a number, after longer than the bridge waits in the call.
struct Sounder;

#[async_trait]
impl AsyncMessageHandler for Sounder {
    async fn process_message(
        &self,
        task_id: &str,
        message: &Message,
        _ctx: &RequestContext,
    ) -> Result<Task, A2AError> {
        tokio::time::sleep(Duration::from_millis(200)).await;
        let mut answer = said("1308 metres");
        let depth = serde_json::from_value(serde_json::json!({ "metres": 1308 })).unwrap();
        answer.parts.push(Part::data(depth));
        Ok(Task::builder()
            .id(task_id.to_string())
            .context_id("ctx-1".to_string())
            .status(TaskStatus::new(TaskState::Completed, None))
            .history(vec![message.clone(), answer])
            .build())
    }
}

/// A tool that declares what its result looks like has to return that, whether
/// the answer comes in the call or, being slow, as the result of a task.
#[tokio::test]
async fn a_typed_tool_keeps_its_structured_result_as_a_task() {
    let mut schemas = SkillSchemas::new();
    let output = serde_json::json!({ "type": "object", "required": ["metres"] });
    schemas.insert("depth", SkillSchema::new().with_output_schema(output));
    let mut card = card();
    card.capabilities
        .get_or_insert_default()
        .extensions
        .push(schemas.to_extension());
    let bridge = AgentToMcpBridge::with_handler(Sounder, card)
        .with_task_grace_period(Duration::from_millis(20));
    let (server_io, client_io) = tokio::io::duplex(8192);
    let server = tokio::spawn(async move {
        let running = bridge.serve(server_io).await.unwrap();
        running.waiting().await.unwrap();
    });
    let config = ClientConfig::new(
        ClientCapabilities::builder().enable_tasks().build(),
        Implementation::new("waiting", "1.0.0"),
    );
    let client = config.serve(client_io).await.unwrap();

    let depth = client.list_all_tools().await.unwrap().remove(0);
    assert!(depth.output_schema.is_some());
    let CallToolResponse::Task(created) = client.call_tool_once(ask(depth.name)).await.unwrap()
    else {
        panic!("the call outlasts the grace period");
    };
    let result = loop {
        let id = created.task.task_id.clone();
        let task = client.get_task(GetTaskParams::new(id)).await.unwrap().task;
        match task.payload {
            TaskPayload::Completed { result } => break serde_json::Value::Object(result),
            TaskPayload::Working => tokio::time::sleep(Duration::from_millis(20)).await,
            other => panic!("the task ends with an answer, not {other:?}"),
        }
    };
    assert_eq!(result["structuredContent"]["metres"], 1308.0, "{result}");

    client.cancel().await.unwrap();
    server.await.unwrap();
}
