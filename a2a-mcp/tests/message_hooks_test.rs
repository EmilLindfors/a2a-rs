//! A message that reaches a handler through a bridge goes through the handler's
//! own checks and changes, as one that reaches it through a server does.

use std::sync::{Arc, Mutex};

use a2a_mcp::bridge::agent_to_mcp::{BridgeBackend, HandlerBackend};
use a2a_mcp::bridge::mcp_to_a2a::{McpToA2ABridge, create_tool_call_message};
use a2a_rs::domain::{A2AError, Message, Part, Task, TaskState, TaskStatus};
use a2a_rs::port::{AsyncMessageHandler, RequestContext};
use async_trait::async_trait;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ListToolsResult,
    PaginatedRequestParams, Tool,
};
use rmcp::{ErrorData, RoleServer, ServerHandler, ServiceExt};

/// Takes no question, sees no digits, and records what it is given.
#[derive(Clone, Default)]
struct Careful {
    seen: Arc<Mutex<Vec<String>>>,
}

fn text(message: &Message) -> &str {
    message.parts[0].get_text().unwrap()
}

#[async_trait]
impl AsyncMessageHandler for Careful {
    async fn validate_message(&self, message: &Message) -> Result<(), A2AError> {
        message.validate()?;
        match text(message).ends_with('?') {
            true => Err(A2AError::InvalidParams("no questions".to_string())),
            false => Ok(()),
        }
    }

    async fn transform_message(&self, mut message: Message) -> Result<Message, A2AError> {
        let hidden = text(&message).replace(|c: char| c.is_ascii_digit(), "#");
        message.parts = vec![Part::text(hidden)];
        Ok(message)
    }

    async fn process_message(
        &self,
        task_id: &str,
        message: &Message,
        _ctx: &RequestContext,
    ) -> Result<Task, A2AError> {
        self.seen.lock().unwrap().push(text(message).to_string());
        Ok(Task::builder()
            .id(task_id.to_string())
            .context_id("ctx".to_string())
            .status(TaskStatus::new(TaskState::Completed, None))
            .build())
    }
}

fn message(text: &str) -> Message {
    Message::user_text(text.to_string(), "m1".to_string())
}

/// An MCP client's call, answered by an agent in the same process.
#[tokio::test]
async fn an_agent_behind_the_bridge_checks_and_changes_a_call() {
    let handler = Careful::default();
    let backend = HandlerBackend::new(handler.clone());

    backend
        .invoke("t1", &message("pin 1234"), None)
        .await
        .unwrap();
    let refused = backend.invoke("t2", &message("pin?"), None).await;

    assert!(matches!(refused, Err(A2AError::InvalidParams(why)) if why == "no questions"));
    assert_eq!(*handler.seen.lock().unwrap(), ["pin ####"]);
}

/// An MCP server with one tool, which has one answer.
struct Calculator;

impl ServerHandler for Calculator {
    async fn list_tools(
        &self,
        _params: Option<PaginatedRequestParams>,
        _context: rmcp::service::RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let add = Tool::new("add", "Adds two numbers", Arc::default());
        Ok(ListToolsResult::with_all_items(vec![add]))
    }

    async fn call_tool(
        &self,
        _params: CallToolRequestParams,
        _context: rmcp::service::RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        Ok(CallToolResult::success(vec![ContentBlock::text("42")]).into())
    }
}

/// The bridge in front of an agent leaves the agent's checks and changes in
/// place, for what goes on to the agent and for what is stored of a tool call.
/// The tool call itself is in the metadata, and is the one kind of message that
/// may come without parts.
#[tokio::test]
async fn an_agent_with_mcp_tools_still_checks_and_changes_its_messages() {
    let (server_io, client_io) = tokio::io::duplex(8192);
    let server = tokio::spawn(async move {
        let running = Calculator.serve(server_io).await.unwrap();
        running.waiting().await.unwrap();
    });
    let client = ().serve(client_io).await.unwrap();
    let handler = Careful::default();
    let bridge = McpToA2ABridge::new(client.peer().clone(), handler.clone())
        .await
        .unwrap();
    let send = async |message: Message| {
        let ctx = RequestContext::anonymous();
        bridge.handle_message_flow("t1", message, &ctx).await
    };

    send(message("pin 1234")).await.unwrap();
    let refused = send(message("pin?")).await;
    assert!(matches!(refused, Err(A2AError::InvalidParams(why)) if why == "no questions"));
    assert_eq!(*handler.seen.lock().unwrap(), ["pin ####"]);

    let bare = create_tool_call_message("add", serde_json::json!({ "a": 40, "b": 2 }));
    assert!(bare.parts.is_empty());
    let task = send(bare.clone()).await.unwrap();
    assert_eq!(text(task.history.last().unwrap()), "42");
    let mut captioned = message("add 40 and 2");
    captioned.metadata = bare.metadata;
    let task = send(captioned).await.unwrap();
    assert_eq!(text(&task.history[0]), "add ## and #");
    assert_eq!(text(task.history.last().unwrap()), "42");

    let empty = send(Message {
        parts: Vec::new(),
        ..message("")
    })
    .await;
    assert!(
        matches!(empty, Err(A2AError::ValidationError { field, .. }) if field == "message.parts")
    );

    client.cancel().await.unwrap();
    server.await.unwrap();
}
