//! Integration test for A2A to MCP bridge
//!
//! This test verifies that A2A agent skills can be successfully exposed as MCP tools

use std::pin::Pin;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

use a2a_mcp::bridge::agent_to_mcp::AgentToMcpBridge;
use a2a_mcp::converters::skill_tool::SkillToolConverter;
use a2a_mcp::{SKILL_ID_METADATA_KEY, SkillSchema, SkillSchemas};
use a2a_rs::adapter::transport::http::HttpClient;
use a2a_rs::domain::core::agent::{AgentCapabilities, AgentCard, AgentSkill};
use a2a_rs::domain::{
    Message, Part, Role, Task, TaskArtifactUpdateEvent, TaskState, TaskStatus,
    TaskStatusUpdateEvent, error::A2AError,
};
use a2a_rs::port::streaming_handler::Subscriber;
use a2a_rs::port::{AsyncMessageHandler, AsyncStreamingHandler, SeqEvent, UpdateEvent};
use async_trait::async_trait;
use rmcp::service::{NotificationContext, RequestContext};
use rmcp::{ClientHandler, ErrorData as McpError, RoleClient, ServerHandler, ServiceExt, model::*};

#[tokio::test]
async fn test_agent_skills_as_mcp_tools() {
    // Create an agent card with multiple skills
    let agent_card = AgentCard::builder()
        .name("Test Agent".to_string())
        .description("A test agent with multiple skills".to_string())
        .url("https://example.com/agent".to_string())
        .version("1.0.0".to_string())
        .capabilities(AgentCapabilities::default())
        .default_input_modes(vec!["text".to_string()])
        .default_output_modes(vec!["text".to_string()])
        .skills(vec![
            AgentSkill::new(
                "calculator".to_string(),
                "Calculator".to_string(),
                "Performs mathematical calculations".to_string(),
                vec!["math".to_string(), "calculator".to_string()],
            ),
            AgentSkill::new(
                "translator".to_string(),
                "Translator".to_string(),
                "Translates text between languages".to_string(),
                vec!["translation".to_string(), "language".to_string()],
            ),
        ])
        .build();

    // Create HTTP client (won't be used in this test, but needed for bridge construction)
    let client = HttpClient::new("https://example.com/agent".to_string());

    // Create the bridge
    let bridge = AgentToMcpBridge::new(client, agent_card.clone());

    // Get the server info
    let info = bridge.get_info();

    // Verify server info
    assert_eq!(
        info.server_info.name,
        "a2a-mcp-bridge:Test Agent".to_string()
    );
    assert_eq!(
        info.server_info.title,
        Some("A2A Agent: Test Agent".to_string())
    );
    assert!(info.capabilities.tools.is_some());

    // Note: We can't easily test list_tools without a full MCP setup since RequestContext
    // doesn't implement Default. In practice, this would be tested with a real MCP client.
    // The bridge creation and tool conversion is verified through unit tests.
}

#[tokio::test]
async fn test_tool_name_namespacing() {
    // Test that tool names are properly namespaced to avoid collisions

    let agent_card = AgentCard::builder()
        .name("Agent A".to_string())
        .description("First agent".to_string())
        .url("https://agent-a.example.com".to_string())
        .version("1.0.0".to_string())
        .capabilities(Default::default())
        .default_input_modes(vec!["text".to_string()])
        .default_output_modes(vec!["text".to_string()])
        .skills(vec![AgentSkill::new(
            "shared_skill".to_string(),
            "Shared Skill".to_string(),
            "A skill with a common name".to_string(),
            vec![],
        )])
        .build();

    // The bridge namespaces by the agent's *name*, so the same skill on two
    // agents gives two tools, and the name is a function name a model can use.
    let tool = SkillToolConverter::skill_to_tool(&agent_card.skills[0], &agent_card.name, None);
    assert_eq!(tool.name.as_ref(), "agent_a_shared_skill");

    // And a call is answered by matching the generated name, not parsing it.
    let resolved =
        SkillToolConverter::resolve_skill(&agent_card.skills, &agent_card.name, &tool.name);
    assert_eq!(resolved.map(|s| s.id.as_str()), Some("shared_skill"));
}

#[tokio::test]
async fn test_skill_metadata_preservation() {
    // Test that skill metadata (examples, input/output modes) is preserved in tool descriptions

    let skill = AgentSkill {
        id: "test_skill".to_string(),
        name: "Test Skill".to_string(),
        description: "A test skill".to_string(),
        tags: vec!["test".to_string()],
        examples: vec![
            "Example 1: Do something".to_string(),
            "Example 2: Do something else".to_string(),
        ],
        input_modes: vec!["text".to_string(), "file".to_string()],
        output_modes: vec!["text".to_string()],
        security_requirements: Vec::new(),
        ..Default::default()
    };

    let tool = SkillToolConverter::skill_to_tool(&skill, "example", None);

    // Verify description includes examples
    let description = tool.description.as_ref().unwrap();
    assert!(description.contains("Example 1"));
    assert!(description.contains("Example 2"));

    // Verify description includes input/output modes
    assert!(description.contains("Supported input modes: text, file"));
    assert!(description.contains("Supported output modes: text"));
}

#[tokio::test]
async fn test_multiple_agents_as_bridges() {
    // Test that we can create multiple bridges for different agents
    // This simulates an MCP server that exposes multiple A2A agents

    let agent1 = AgentCard::builder()
        .name("Agent 1".to_string())
        .description("First agent".to_string())
        .url("https://agent1.example.com".to_string())
        .version("1.0.0".to_string())
        .capabilities(Default::default())
        .default_input_modes(vec!["text".to_string()])
        .default_output_modes(vec!["text".to_string()])
        .skills(vec![AgentSkill::new(
            "skill1".to_string(),
            "Skill 1".to_string(),
            "First skill".to_string(),
            vec![],
        )])
        .build();

    let agent2 = AgentCard::builder()
        .name("Agent 2".to_string())
        .description("Second agent".to_string())
        .url("https://agent2.example.com".to_string())
        .version("1.0.0".to_string())
        .capabilities(Default::default())
        .default_input_modes(vec!["text".to_string()])
        .default_output_modes(vec!["text".to_string()])
        .skills(vec![AgentSkill::new(
            "skill2".to_string(),
            "Skill 2".to_string(),
            "Second skill".to_string(),
            vec![],
        )])
        .build();

    let client1 = HttpClient::new("https://agent1.example.com".to_string());
    let client2 = HttpClient::new("https://agent2.example.com".to_string());

    let bridge1 = AgentToMcpBridge::new(client1, agent1);
    let bridge2 = AgentToMcpBridge::new(client2, agent2);

    // Verify each bridge has different server info (representing different agents)
    let info1 = bridge1.get_info();
    let info2 = bridge2.get_info();

    assert_ne!(info1.server_info.name, info2.server_info.name);
    assert_ne!(info1.server_info.website_url, info2.server_info.website_url);
}

/// Counts how many times the handler is invoked so we can prove the in-process
/// path actually dispatches to it (and not through some hidden HTTP fallback).
#[derive(Clone)]
struct CountingHandler {
    calls: Arc<AtomicUsize>,
}

#[async_trait]
impl AsyncMessageHandler for CountingHandler {
    async fn process_message(
        &self,
        task_id: &str,
        message: &Message,
        _ctx: &a2a_rs::port::RequestContext,
    ) -> Result<Task, A2AError> {
        self.calls.fetch_add(1, Ordering::SeqCst);

        let echoed = message
            .parts
            .iter()
            .filter_map(|p| p.get_text())
            .collect::<Vec<_>>()
            .join(" ");
        let agent_msg = Message::builder()
            .role(Role::Agent)
            .parts(vec![Part::text(format!("in-process: {echoed}"))])
            .message_id("resp-1".to_string())
            .build();

        Ok(Task::builder()
            .id(task_id.to_string())
            .context_id("ctx-1".to_string())
            .status(TaskStatus::new(TaskState::Completed, None))
            .history(vec![message.clone(), agent_msg])
            .build())
    }
}

/// Cover the in-process backend end-to-end: MCP client → AgentToMcpBridge
/// (built via `with_handler`) → handler is called directly with no HTTP hop.
#[tokio::test]
async fn test_in_process_backend_dispatches_to_handler() {
    let calls = Arc::new(AtomicUsize::new(0));
    let handler = CountingHandler {
        calls: Arc::clone(&calls),
    };

    let agent_card = AgentCard::builder()
        .name("In-Process Agent".to_string())
        .description("Exercises the in-process backend".to_string())
        // Use a URL that's not bound to any listener — proves there's no
        // HTTP traffic involved in the in-process path.
        .url("http://nonroutable.invalid".to_string())
        .version("1.0.0".to_string())
        .capabilities(AgentCapabilities::default())
        .default_input_modes(vec!["text".to_string()])
        .default_output_modes(vec!["text".to_string()])
        .skills(vec![AgentSkill::new(
            "echo".to_string(),
            "Echo".to_string(),
            "Echoes the input".to_string(),
            vec![],
        )])
        .build();

    let bridge = AgentToMcpBridge::with_handler(handler, agent_card);

    // Pair the bridge with an MCP client over an in-memory duplex transport.
    let (server_io, client_io) = tokio::io::duplex(4096);
    let bridge_task = tokio::spawn(async move {
        let running = bridge.serve(server_io).await?;
        running.waiting().await?;
        anyhow::Ok(())
    });
    let mcp_client = ().serve(client_io).await.unwrap();
    let peer = mcp_client.peer().clone();

    // Discover the tool and call it.
    let tools = peer.list_tools(None).await.unwrap();
    assert_eq!(tools.tools.len(), 1);
    let tool_name = tools.tools[0].name.to_string();
    assert!(tool_name.ends_with("echo"));

    let params = CallToolRequestParams::new(tool_name).with_arguments(
        serde_json::json!({ "message": "hello in-process" })
            .as_object()
            .cloned()
            .unwrap(),
    );
    let result = peer.call_tool(params).await.unwrap();

    // Handler must have been invoked exactly once — no HTTP loopback.
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(!result.is_error.unwrap_or(false));
    let text = result
        .content
        .iter()
        .find_map(|c| c.as_text().map(|t| t.text.clone()))
        .expect("tool result has text content");
    assert!(text.contains("in-process: hello in-process"), "got: {text}");

    drop(mcp_client);
    let _ = bridge_task.await;
}

/// Records the context each call reached the agent in, and answers in it,
/// or in one of its own when the call named none, as an A2A server does.
#[derive(Clone)]
struct ContextHandler {
    seen: Arc<Mutex<Vec<Option<String>>>>,
}

#[async_trait]
impl AsyncMessageHandler for ContextHandler {
    async fn process_message(
        &self,
        task_id: &str,
        message: &Message,
        ctx: &a2a_rs::port::RequestContext,
    ) -> Result<Task, A2AError> {
        let named = ctx.context_id().map(str::to_string);
        self.seen.lock().unwrap().push(named.clone());
        let agent_msg = Message::builder()
            .role(Role::Agent)
            .parts(vec![Part::text("noted".to_string())])
            .message_id(uuid::Uuid::new_v4().to_string())
            .build();
        Ok(Task::builder()
            .id(task_id.to_string())
            .context_id(named.unwrap_or_else(|| uuid::Uuid::new_v4().to_string()))
            .status(TaskStatus::new(TaskState::Completed, None))
            .history(vec![message.clone(), agent_msg])
            .build())
    }
}

/// A conversation is a handle the model carries, as a client of the
/// 2026-07-28 specification has no session to keep it in. A call that
/// names no context starts a conversation, and its answer says which; a
/// call that names it goes on in it.
#[tokio::test]
async fn an_answer_names_its_conversation_and_a_call_continues_it() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let handler = ContextHandler { seen: seen.clone() };
    let agent_card = AgentCard::builder()
        .name("Notes".to_string())
        .description("Takes notes".to_string())
        .url("http://nonroutable.invalid".to_string())
        .version("1.0.0".to_string())
        .capabilities(AgentCapabilities::default())
        .default_input_modes(vec!["text".to_string()])
        .default_output_modes(vec!["text".to_string()])
        .skills(vec![AgentSkill::new(
            "note".to_string(),
            "Note".to_string(),
            "Takes a note".to_string(),
            vec![],
        )])
        .build();
    let bridge = AgentToMcpBridge::with_handler(handler, agent_card);
    let (server_io, client_io) = tokio::io::duplex(8192);
    let bridge_task = tokio::spawn(async move {
        let running = bridge.serve(server_io).await?;
        running.waiting().await?;
        anyhow::Ok(())
    });
    let mcp_client = ().serve(client_io).await.unwrap();
    let peer = mcp_client.peer().clone();

    let tools = peer.list_tools(None).await.unwrap().tools;
    let tool = tools[0].name.to_string();
    assert_eq!(
        tools[0].input_schema["properties"]["context_id"]["type"],
        "string"
    );

    let call = |arguments: serde_json::Value| {
        CallToolRequestParams::new(tool.clone())
            .with_arguments(arguments.as_object().cloned().unwrap())
    };
    let first = peer
        .call_tool(call(serde_json::json!({ "message": "one" })))
        .await
        .unwrap();
    let last = first
        .content
        .last()
        .and_then(|c| c.as_text())
        .map(|t| t.text.clone())
        .expect("the answer ends in text");
    let context = last
        .split("`context_id`: '")
        .nth(1)
        .and_then(|rest| rest.split('\'').next())
        .unwrap_or_else(|| panic!("the answer names no context: {last}"))
        .to_string();

    peer.call_tool(call(
        serde_json::json!({ "message": "two", "context_id": context }),
    ))
    .await
    .unwrap();
    peer.call_tool(call(serde_json::json!({ "message": "three" })))
        .await
        .unwrap();

    let seen = seen.lock().unwrap().clone();
    assert_eq!(
        seen[0], None,
        "a first call names no context, not the skill's"
    );
    assert_eq!(
        seen[1].as_deref(),
        Some(context.as_str()),
        "it goes on in it"
    );
    assert_eq!(seen[2], None, "a call that names none starts another");

    drop(mcp_client);
    let _ = bridge_task.await;
}

/// An MCP client that declares elicitation and answers the agent's question
/// the way a person at the client would.
/// Answers a typed query with a data part, and remembers what it was asked.
#[derive(Clone)]
struct TypedQueryHandler {
    received: Arc<Mutex<Vec<Message>>>,
}

#[async_trait]
impl AsyncMessageHandler for TypedQueryHandler {
    async fn process_message(
        &self,
        task_id: &str,
        message: &Message,
        _ctx: &a2a_rs::port::RequestContext,
    ) -> Result<Task, A2AError> {
        self.received.lock().unwrap().push(message.clone());
        let rows: ::buffa_types::google::protobuf::Value =
            serde_json::from_value(serde_json::json!({"rows": [{"year": 2025, "tonnes": 12.5}]}))
                .unwrap();
        let agent_msg = Message::builder()
            .role(Role::Agent)
            .parts(vec![Part::text("1 row".to_string()), Part::data(rows)])
            .message_id("resp-typed".to_string())
            .build();
        Ok(Task::builder()
            .id(task_id.to_string())
            .context_id("ctx-typed".to_string())
            .status(TaskStatus::new(TaskState::Completed, None))
            .history(vec![message.clone(), agent_msg])
            .build())
    }
}

/// A skill with a schema on the card's extension is served as a typed tool:
/// its own input schema (plus `task_id`), its output schema and hints; a call
/// reaches the agent as one data part; and the agent's data part comes back
/// as `structuredContent`.
#[tokio::test]
async fn a_typed_skill_round_trips_through_the_bridge() {
    use a2a_rs::domain::generated::part;

    let mut schemas = SkillSchemas::new();
    schemas.insert(
        "query",
        SkillSchema::new()
            .with_input_schema(serde_json::json!({
                "type": "object",
                "properties": {
                    "view": {"type": "string", "enum": ["harvest", "feed"]},
                    "year": {"type": "integer"}
                },
                "required": ["view"]
            }))
            .with_output_schema(serde_json::json!({"type": "object"}))
            .with_annotations(a2a_llm::ToolAnnotations::new().read_only(true)),
    );
    let mut agent_card = AgentCard::builder()
        .name("strata".to_string())
        .description("A data agent".to_string())
        .url("http://nonroutable.invalid".to_string())
        .version("1.0.0".to_string())
        .capabilities(AgentCapabilities::default())
        .default_input_modes(vec!["text".to_string()])
        .default_output_modes(vec!["text".to_string()])
        .skills(vec![
            AgentSkill::new(
                "query".to_string(),
                "Query".to_string(),
                "Queries a view".to_string(),
                vec!["data".to_string()],
            ),
            AgentSkill::new(
                "chat".to_string(),
                "Chat".to_string(),
                "Untyped, takes a message".to_string(),
                vec!["chat".to_string()],
            ),
        ])
        .build();
    agent_card
        .capabilities
        .get_or_insert_default()
        .extensions
        .push(schemas.to_extension());

    let received = Arc::new(Mutex::new(Vec::new()));
    let handler = TypedQueryHandler {
        received: received.clone(),
    };
    let bridge = AgentToMcpBridge::with_handler(handler, agent_card);

    let (server_io, client_io) = tokio::io::duplex(8192);
    let bridge_task = tokio::spawn(async move {
        let running = bridge.serve(server_io).await?;
        running.waiting().await?;
        anyhow::Ok(())
    });
    let mcp_client = ().serve(client_io).await.unwrap();
    let peer = mcp_client.peer().clone();

    let tools = peer.list_tools(None).await.unwrap().tools;
    let query = tools
        .iter()
        .find(|t| t.name == "strata_query")
        .expect("typed tool");
    assert_eq!(
        query.input_schema["properties"]["view"]["enum"][0],
        "harvest"
    );
    assert_eq!(
        query.input_schema["properties"]["task_id"]["type"],
        "string"
    );
    assert_eq!(
        query.input_schema["properties"]["context_id"]["type"],
        "string"
    );
    assert!(query.input_schema["properties"].get("message").is_none());
    assert!(query.output_schema.is_some());
    assert_eq!(
        query.annotations.as_ref().unwrap().read_only_hint,
        Some(true)
    );
    let chat = tools
        .iter()
        .find(|t| t.name == "strata_chat")
        .expect("untyped tool");
    assert!(chat.input_schema["properties"].get("message").is_some());
    assert!(chat.output_schema.is_none());

    let params = CallToolRequestParams::new("strata_query").with_arguments(
        serde_json::json!({
            "view": "harvest",
            "year": 2025,
            "context_id": "6f7c0d0e-2a51-4c55-9d8e-1f2a3b4c5d6e",
        })
        .as_object()
        .cloned()
        .unwrap(),
    );
    let result = peer.call_tool(params).await.unwrap();
    assert!(!result.is_error.unwrap_or(false));

    // The agent received the arguments as one data part, not as text.
    let messages = received.lock().unwrap().clone();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].parts.len(), 1);
    match &messages[0].parts[0].content {
        Some(part::Content::Data(value)) => {
            let value = serde_json::to_value(&**value).unwrap();
            assert_eq!(value["view"], "harvest");
            assert_eq!(value["year"], 2025.0);
            assert!(
                value.get("task_id").is_none(),
                "task_id is the bridge's, not the agent's"
            );
            assert!(
                value.get("context_id").is_none(),
                "context_id is the bridge's, not the agent's"
            );
        }
        other => panic!("expected a data part, got {other:?}"),
    }

    // And the agent's data part is the structured result.
    let structured = result.structured_content.expect("structured content");
    assert_eq!(structured["rows"][0]["year"], 2025.0);
    assert!(
        result
            .content
            .iter()
            .any(|c| c.as_text().is_some_and(|t| t.text == "1 row"))
    );

    drop(mcp_client);
    let _ = bridge_task.await;
}

#[derive(Clone, Default)]
struct TestClientHandler {
    progress_notifications: Arc<Mutex<Vec<ProgressNotificationParam>>>,
}

#[allow(clippy::manual_async_fn)]
impl ClientHandler for TestClientHandler {
    fn get_info(&self) -> ClientConfig {
        ClientConfig::new(
            ClientCapabilities::builder().enable_elicitation().build(),
            Implementation::new("test-client", "1.0.0"),
        )
    }

    fn create_elicitation(
        &self,
        request: ElicitRequestParams,
        _context: RequestContext<RoleClient>,
    ) -> impl std::future::Future<Output = Result<ElicitResult, McpError>> + Send + '_ {
        async move {
            let ElicitRequestParams::FormElicitationParams { message, .. } = request else {
                return Err(McpError::invalid_params(
                    "expected a form elicitation",
                    None,
                ));
            };
            if !message.contains("Please provide input:") {
                return Err(McpError::invalid_params(
                    "Unexpected elicitation message",
                    None,
                ));
            }
            let mut result = ElicitResult::new(ElicitationAction::Accept);
            result.content = Some(serde_json::json!({"answer": "sampled response: 42"}));
            Ok(result)
        }
    }

    fn on_progress(
        &self,
        params: ProgressNotificationParam,
        _context: NotificationContext<RoleClient>,
    ) -> impl std::future::Future<Output = ()> + Send + '_ {
        async move {
            self.progress_notifications.lock().unwrap().push(params);
        }
    }
}

struct MockStreamingHandler;

#[async_trait]
impl AsyncMessageHandler for MockStreamingHandler {
    async fn process_message(
        &self,
        task_id: &str,
        message: &Message,
        _ctx: &a2a_rs::port::RequestContext,
    ) -> Result<Task, A2AError> {
        let text = message
            .parts
            .iter()
            .filter_map(|p| p.get_text().map(|s| s.to_string()))
            .collect::<Vec<_>>()
            .join("\n");

        if text.contains("sampled response: 42") {
            let final_msg = Message::builder()
                .role(Role::Agent)
                .parts(vec![Part::text("Final result with 42".to_string())])
                .message_id("final-msg".to_string())
                .build();
            Ok(Task::builder()
                .id(task_id.to_string())
                .context_id("ctx-1".to_string())
                .status(TaskStatus::new(
                    TaskState::Completed,
                    Some(final_msg.clone()),
                ))
                .history(vec![message.clone(), final_msg])
                .build())
        } else {
            Ok(Task::builder()
                .id(task_id.to_string())
                .context_id("ctx-1".to_string())
                .status(TaskStatus::new(TaskState::Working, None))
                .history(vec![message.clone()])
                .build())
        }
    }
}

#[async_trait]
impl AsyncStreamingHandler for MockStreamingHandler {
    async fn add_status_subscriber(
        &self,
        _task_id: &str,
        _subscriber: Box<dyn Subscriber<TaskStatusUpdateEvent> + Send + Sync>,
    ) -> Result<String, A2AError> {
        Ok("sub-id".to_string())
    }

    async fn add_artifact_subscriber(
        &self,
        _task_id: &str,
        _subscriber: Box<dyn Subscriber<TaskArtifactUpdateEvent> + Send + Sync>,
    ) -> Result<String, A2AError> {
        Ok("sub-id".to_string())
    }

    async fn remove_subscription(&self, _subscription_id: &str) -> Result<(), A2AError> {
        Ok(())
    }

    async fn remove_task_subscribers(&self, _task_id: &str) -> Result<(), A2AError> {
        Ok(())
    }

    async fn get_subscriber_count(&self, _task_id: &str) -> Result<usize, A2AError> {
        Ok(1)
    }

    async fn broadcast_status_update(
        &self,
        _task_id: &str,
        _update: TaskStatusUpdateEvent,
    ) -> Result<(), A2AError> {
        Ok(())
    }

    async fn broadcast_artifact_update(
        &self,
        _task_id: &str,
        _update: TaskArtifactUpdateEvent,
    ) -> Result<(), A2AError> {
        Ok(())
    }

    async fn status_update_stream(
        &self,
        _task_id: &str,
    ) -> Result<
        Pin<Box<dyn futures::Stream<Item = Result<TaskStatusUpdateEvent, A2AError>> + Send>>,
        A2AError,
    > {
        todo!()
    }

    async fn artifact_update_stream(
        &self,
        _task_id: &str,
    ) -> Result<
        Pin<Box<dyn futures::Stream<Item = Result<TaskArtifactUpdateEvent, A2AError>> + Send>>,
        A2AError,
    > {
        todo!()
    }

    async fn combined_update_stream(
        &self,
        task_id: &str,
        _from_event_id: Option<u64>,
    ) -> Result<Pin<Box<dyn futures::Stream<Item = Result<SeqEvent, A2AError>> + Send>>, A2AError>
    {
        let task_id = task_id.to_string();
        let events = vec![
            Ok(SeqEvent::new(
                1,
                UpdateEvent::StatusUpdate(TaskStatusUpdateEvent {
                    task_id: task_id.clone(),
                    context_id: "ctx-1".to_string(),
                    kind: "status-update".to_string(),
                    status: TaskStatus::new(
                        TaskState::Working,
                        Some(
                            Message::builder()
                                .role(Role::Agent)
                                .parts(vec![Part::text("Doing step 1".to_string())])
                                .message_id("step-1-msg".to_string())
                                .build(),
                        ),
                    ),
                    metadata: None,
                }),
            )),
            Ok(SeqEvent::new(
                2,
                UpdateEvent::StatusUpdate(TaskStatusUpdateEvent {
                    task_id: task_id.clone(),
                    context_id: "ctx-1".to_string(),
                    kind: "status-update".to_string(),
                    status: TaskStatus::new(
                        TaskState::InputRequired,
                        Some(
                            Message::builder()
                                .role(Role::Agent)
                                .parts(vec![Part::text("Please provide input:".to_string())])
                                .message_id("elicitation-msg".to_string())
                                .build(),
                        ),
                    ),
                    metadata: None,
                }),
            )),
        ];

        Ok(Box::pin(futures::stream::iter(events)))
    }
}

#[tokio::test]
async fn test_streaming_progress_and_elicitation() {
    let agent_card = AgentCard::builder()
        .name("Streaming Agent".to_string())
        .description("Exercises streaming, progress and elicitation".to_string())
        .url("http://nonroutable.invalid".to_string())
        .version("1.0.0".to_string())
        .capabilities(AgentCapabilities::default())
        .default_input_modes(vec!["text".to_string()])
        .default_output_modes(vec!["text".to_string()])
        .skills(vec![AgentSkill::new(
            "streamskill".to_string(),
            "Stream Skill".to_string(),
            "A skill that streams progress".to_string(),
            vec![],
        )])
        .build();

    let bridge = AgentToMcpBridge::with_handler_and_streaming(
        MockStreamingHandler,
        MockStreamingHandler,
        agent_card,
    );

    let (server_io, client_io) = tokio::io::duplex(8192);
    let bridge_task = tokio::spawn(async move {
        let running: rmcp::service::RunningService<_, _> = bridge.serve(server_io).await?;
        running.waiting().await?;
        anyhow::Ok(())
    });

    let client_handler = TestClientHandler::default();
    let progress_notifications = client_handler.progress_notifications.clone();
    let mcp_client = client_handler.serve(client_io).await.unwrap();
    let peer = mcp_client.peer().clone();

    // Discover the tool
    let tools = peer.list_tools(None).await.unwrap();
    assert_eq!(tools.tools.len(), 1);
    let tool_name = tools.tools[0].name.to_string();
    assert!(tool_name.ends_with("streamskill"));

    // Prepare call with progress token
    let token = ProgressToken(NumberOrString::String(Arc::from("test-progress-token")));
    let meta = RequestMetaObject::with_progress_token(token);
    let mut params = CallToolRequestParams::new(tool_name).with_arguments(
        serde_json::json!({ "message": "hello streaming" })
            .as_object()
            .cloned()
            .unwrap(),
    );
    params.meta = Some(meta);

    let result = peer.call_tool(params).await.unwrap();

    // Check final result
    assert!(!result.is_error.unwrap_or(false));
    let text = result
        .content
        .iter()
        .find_map(|c| c.as_text().map(|t| t.text.clone()))
        .expect("tool result has text content");
    assert!(text.contains("Final result with 42"), "got: {text}");

    // Verify progress notifications were received by client
    {
        let progress = progress_notifications.lock().unwrap();
        assert!(
            !progress.is_empty(),
            "Should have received progress notifications"
        );

        // We expect progress values of 50.0 (Working) and 75.0 (InputRequired)
        let progress_vals: Vec<f64> = progress.iter().map(|p| p.progress).collect();
        assert!(
            progress_vals.contains(&50.0),
            "Expected 50.0 in {:?}",
            progress_vals
        );
        assert!(
            progress_vals.contains(&75.0),
            "Expected 75.0 in {:?}",
            progress_vals
        );
    }

    drop(mcp_client);
    let _ = bridge_task.await;
}

/// A client that cannot be asked — no elicitation capability — gets the task
/// back suspended, with its id and the instruction to call again, instead of
/// an answer invented on the user's behalf. This was the fallback when
/// sampling was unavailable and is the only fallback now that it is gone.
#[tokio::test]
async fn a_client_without_elicitation_gets_the_task_suspended() {
    let agent_card = AgentCard::builder()
        .name("Streaming Agent".to_string())
        .description("Exercises the suspend path".to_string())
        .url("http://nonroutable.invalid".to_string())
        .version("1.0.0".to_string())
        .capabilities(AgentCapabilities::default())
        .default_input_modes(vec!["text".to_string()])
        .default_output_modes(vec!["text".to_string()])
        .skills(vec![AgentSkill::new(
            "streamskill".to_string(),
            "Stream Skill".to_string(),
            "A skill that streams progress".to_string(),
            vec![],
        )])
        .build();

    let bridge = AgentToMcpBridge::with_handler_and_streaming(
        MockStreamingHandler,
        MockStreamingHandler,
        agent_card,
    );

    let (server_io, client_io) = tokio::io::duplex(8192);
    let bridge_task = tokio::spawn(async move {
        let running: rmcp::service::RunningService<_, _> = bridge.serve(server_io).await?;
        running.waiting().await?;
        anyhow::Ok(())
    });

    // `()` is a client with default info: no elicitation.
    let mcp_client = ().serve(client_io).await.unwrap();
    let peer = mcp_client.peer().clone();
    let tool_name = peer.list_tools(None).await.unwrap().tools[0]
        .name
        .to_string();

    let params = CallToolRequestParams::new(tool_name).with_arguments(
        serde_json::json!({ "message": "hello" })
            .as_object()
            .cloned()
            .unwrap(),
    );
    let result = peer.call_tool(params).await.unwrap();

    let text = result
        .content
        .iter()
        .filter_map(|c| c.as_text().map(|t| t.text.as_str()))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("Please provide input:"), "got: {text}");
    assert!(
        text.contains("[Task suspended awaiting input"),
        "got: {text}"
    );
    assert!(text.contains("`task_id`"), "got: {text}");
    assert!(
        !text.contains("Final result"),
        "nothing was answered for the user: {text}"
    );

    drop(mcp_client);
    let _ = bridge_task.await;
}

#[tokio::test]
async fn test_polling_progress_and_elicitation() {
    let agent_card = AgentCard::builder()
        .name("Polling Agent".to_string())
        .description("Exercises polling, progress and elicitation".to_string())
        .url("http://nonroutable.invalid".to_string())
        .version("1.0.0".to_string())
        .capabilities(AgentCapabilities::default())
        .default_input_modes(vec!["text".to_string()])
        .default_output_modes(vec!["text".to_string()])
        .skills(vec![AgentSkill::new(
            "pollskill".to_string(),
            "Poll Skill".to_string(),
            "A skill that polls progress".to_string(),
            vec![],
        )])
        .build();

    let backend = Arc::new(MockPollingBackend::new());
    let bridge = AgentToMcpBridge::from_backend(
        backend.clone(),
        agent_card.clone(),
        agent_card.url().to_string(),
    );

    let (server_io, client_io) = tokio::io::duplex(8192);
    let bridge_task = tokio::spawn(async move {
        let running = bridge.serve(server_io).await?;
        running.waiting().await?;
        anyhow::Ok(())
    });

    let client_handler = TestClientHandler::default();
    let progress_notifications = client_handler.progress_notifications.clone();
    let mcp_client = client_handler.serve(client_io).await.unwrap();
    let peer = mcp_client.peer().clone();

    // Discover the tool
    let tools = peer.list_tools(None).await.unwrap();
    assert_eq!(tools.tools.len(), 1);
    let tool_name = tools.tools[0].name.to_string();
    assert!(tool_name.ends_with("pollskill"));

    // Prepare call with progress token
    let token = ProgressToken(NumberOrString::String(Arc::from("test-progress-token")));
    let meta = RequestMetaObject::with_progress_token(token);
    let mut params = CallToolRequestParams::new(tool_name).with_arguments(
        serde_json::json!({ "message": "hello polling" })
            .as_object()
            .cloned()
            .unwrap(),
    );
    params.meta = Some(meta);

    let result = peer.call_tool(params).await.unwrap();

    // Check final result
    assert!(!result.is_error.unwrap_or(false));
    let text = result
        .content
        .iter()
        .find_map(|c| c.as_text().map(|t| t.text.clone()))
        .expect("tool result has text content");
    assert!(text.contains("Final polled result with 42"), "got: {text}");

    // Verify progress notifications were received by client during polling loop
    {
        let progress = progress_notifications.lock().unwrap();
        assert!(
            !progress.is_empty(),
            "Should have received progress notifications"
        );

        // Check that we got polling-based progress messages
        let progress_msgs: Vec<String> =
            progress.iter().filter_map(|p| p.message.clone()).collect();
        assert!(
            progress_msgs
                .iter()
                .any(|msg| msg.contains("Polling task status")),
            "Expected polling status messages in {:?}",
            progress_msgs
        );
    }

    drop(mcp_client);
    let _ = bridge_task.await;
}

struct MockPollingBackend {
    invocations: Mutex<Vec<(String, Message)>>,
    poll_count: AtomicUsize,
}

impl MockPollingBackend {
    fn new() -> Self {
        Self {
            invocations: Mutex::new(Vec::new()),
            poll_count: AtomicUsize::new(0),
        }
    }
}

#[async_trait]
impl a2a_mcp::bridge::agent_to_mcp::BridgeBackend for MockPollingBackend {
    async fn invoke(
        &self,
        task_id: &str,
        message: &Message,
        _session_id: Option<&str>,
    ) -> Result<Task, A2AError> {
        self.invocations
            .lock()
            .unwrap()
            .push((task_id.to_string(), message.clone()));

        let text = message
            .parts
            .iter()
            .filter_map(|p| p.get_text().map(|s| s.to_string()))
            .collect::<Vec<_>>()
            .join("\n");

        if text.contains("sampled response: 42") {
            let final_msg = Message::builder()
                .role(Role::Agent)
                .parts(vec![Part::text("Final polled result with 42".to_string())])
                .message_id("final-msg".to_string())
                .build();
            Ok(Task::builder()
                .id(task_id.to_string())
                .context_id("ctx-1".to_string())
                .status(TaskStatus::new(
                    TaskState::Completed,
                    Some(final_msg.clone()),
                ))
                .history(vec![message.clone(), final_msg])
                .build())
        } else {
            Ok(Task::builder()
                .id(task_id.to_string())
                .context_id("ctx-1".to_string())
                .status(TaskStatus::new(TaskState::Working, None))
                .history(vec![message.clone()])
                .build())
        }
    }

    async fn subscribe(
        &self,
        _task_id: &str,
    ) -> Result<
        Option<Pin<Box<dyn futures::Stream<Item = Result<a2a_rs::StreamItem, A2AError>> + Send>>>,
        A2AError,
    > {
        // Return Ok(None) to force polling fallback
        Ok(None)
    }

    async fn get_task(&self, task_id: &str) -> Result<Option<Task>, A2AError> {
        let count = self.poll_count.fetch_add(1, Ordering::SeqCst);
        let invs = self.invocations.lock().unwrap().clone();

        // Build history from invocations
        let mut history = Vec::new();
        for (_, msg) in invs {
            history.push(msg);
        }

        // On first get_task call, return InputRequired to trigger elicitation
        if count == 0 {
            let req_msg = Message::builder()
                .role(Role::Agent)
                .parts(vec![Part::text("Please provide input:".to_string())])
                .message_id("elicitation-msg".to_string())
                .build();
            Ok(Some(
                Task::builder()
                    .id(task_id.to_string())
                    .context_id("ctx-1".to_string())
                    .status(TaskStatus::new(TaskState::InputRequired, Some(req_msg)))
                    .history(history)
                    .build(),
            ))
        } else {
            // Subsequent calls return Completed after invocation updates state
            let final_msg = Message::builder()
                .role(Role::Agent)
                .parts(vec![Part::text("Final polled result with 42".to_string())])
                .message_id("final-msg".to_string())
                .build();
            history.push(final_msg.clone());
            Ok(Some(
                Task::builder()
                    .id(task_id.to_string())
                    .context_id("ctx-1".to_string())
                    .status(TaskStatus::new(TaskState::Completed, Some(final_msg)))
                    .history(history)
                    .build(),
            ))
        }
    }
}

#[tokio::test]
async fn test_list_prompts_and_get_prompt() {
    let agent_card = AgentCard::builder()
        .name("Prompt Agent".to_string())
        .description("Test agent for prompts".to_string())
        .url("http://nonroutable.invalid".to_string())
        .version("1.0.0".to_string())
        .capabilities(AgentCapabilities::default())
        .default_input_modes(vec!["text".to_string()])
        .default_output_modes(vec!["text".to_string()])
        .skills(vec![AgentSkill::new(
            "echo".to_string(),
            "Echo".to_string(),
            "Echoes the input".to_string(),
            vec![],
        )])
        .build();

    let bridge = AgentToMcpBridge::with_handler(
        CountingHandler {
            calls: Arc::new(AtomicUsize::new(0)),
        },
        agent_card,
    );

    let (server_io, client_io) = tokio::io::duplex(4096);
    let bridge_task = tokio::spawn(async move {
        let running = bridge.serve(server_io).await?;
        running.waiting().await?;
        anyhow::Ok(())
    });
    let mcp_client = ().serve(client_io).await.unwrap();
    let peer = mcp_client.peer().clone();

    // 1. Test list_prompts
    let list_res = peer.list_prompts(None).await.unwrap();
    assert_eq!(list_res.prompts.len(), 1);
    let prompt_name = &list_res.prompts[0].name;
    assert!(prompt_name.ends_with("echo"));
    assert_eq!(list_res.prompts[0].title, Some("Echo".to_string()));

    // 2. Test get_prompt
    let args = serde_json::json!({ "message": "hello prompts" })
        .as_object()
        .cloned()
        .unwrap();
    let get_params = GetPromptRequestParams::new(prompt_name.clone()).with_arguments(args);
    let get_res = peer.get_prompt(get_params).await.unwrap();
    assert_eq!(get_res.messages.len(), 3, "the answer, then its context");
    assert_eq!(get_res.messages[0].role, rmcp::model::Role::User);
    if let ContentBlock::Text(text) = &get_res.messages[0].content {
        assert_eq!(text.text, "hello prompts");
    } else {
        panic!("expected text content");
    }

    assert_eq!(get_res.messages[1].role, rmcp::model::Role::Assistant);
    if let ContentBlock::Text(text) = &get_res.messages[1].content {
        assert!(text.text.contains("in-process: hello prompts"));
    } else {
        panic!("expected text content");
    }
    if let ContentBlock::Text(text) = &get_res.messages[2].content {
        assert!(text.text.contains("`context_id`: 'ctx-1'"), "{}", text.text);
    } else {
        panic!("expected text content");
    }

    drop(mcp_client);
    let _ = bridge_task.await;
}

#[tokio::test]
async fn test_list_resources_and_read_resource() {
    use a2a_rs::domain::Artifact;

    let agent_card = AgentCard::builder()
        .name("Resource Agent".to_string())
        .description("Test agent for resources".to_string())
        .url("http://nonroutable.invalid".to_string())
        .version("1.0.0".to_string())
        .capabilities(AgentCapabilities::default())
        .default_input_modes(vec!["text".to_string()])
        .default_output_modes(vec!["text".to_string()])
        .skills(vec![AgentSkill::new(
            "generate".to_string(),
            "Generate Report".to_string(),
            "Generates a report".to_string(),
            vec![],
        )])
        .build();

    // Create a custom handler that returns a task with artifacts
    #[derive(Clone)]
    struct ResourceHandler;

    #[async_trait]
    impl AsyncMessageHandler for ResourceHandler {
        async fn process_message(
            &self,
            task_id: &str,
            _message: &Message,
            _ctx: &a2a_rs::port::RequestContext,
        ) -> Result<Task, A2AError> {
            let artifact = Artifact {
                artifact_id: "report-123".to_string(),
                name: "Monthly Report".to_string(),
                description: "Monthly financial report".to_string(),
                parts: vec![Part::text("Monthly revenue: $5000".to_string())],
                extensions: Vec::new(),
                ..Default::default()
            };

            let agent_msg = Message::builder()
                .role(Role::Agent)
                .parts(vec![Part::text(
                    "Report generated successfully".to_string(),
                )])
                .message_id("resp-123".to_string())
                .build();

            Ok(Task::builder()
                .id(task_id.to_string())
                .context_id("ctx-123".to_string())
                .status(TaskStatus::new(TaskState::Completed, None))
                .history(vec![_message.clone(), agent_msg])
                .artifacts(vec![artifact])
                .build())
        }
    }

    let bridge = AgentToMcpBridge::with_handler(ResourceHandler, agent_card);

    let (server_io, client_io) = tokio::io::duplex(4096);
    let bridge_task = tokio::spawn(async move {
        let running = bridge.serve(server_io).await?;
        running.waiting().await?;
        anyhow::Ok(())
    });
    let mcp_client = ().serve(client_io).await.unwrap();
    let peer = mcp_client.peer().clone();

    // 1. Call the tool to generate a task and cached artifact
    let tools = peer.list_tools(None).await.unwrap();
    assert_eq!(tools.tools.len(), 1);
    let tool_name = &tools.tools[0].name;

    let args = serde_json::json!({ "message": "generate" })
        .as_object()
        .cloned()
        .unwrap();
    let call_params = CallToolRequestParams::new(tool_name.clone()).with_arguments(args);
    let call_res = peer.call_tool(call_params).await.unwrap();
    assert!(!call_res.is_error.unwrap_or(false));

    // 2. Test list_resources
    let resources_res = peer.list_resources(None).await.unwrap();
    assert_eq!(resources_res.resources.len(), 1);
    let resource_uri = &resources_res.resources[0].uri;
    assert!(resource_uri.contains("report-123"));
    assert_eq!(resources_res.resources[0].name, "Monthly Report");
    assert_eq!(
        resources_res.resources[0].mime_type,
        Some("text/plain".to_string())
    );

    // 3. Test read_resource
    let read_params = ReadResourceRequestParams::new(resource_uri.clone());
    let read_res = peer.read_resource(read_params).await.unwrap();
    assert_eq!(read_res.contents.len(), 1);
    match &read_res.contents[0] {
        ResourceContents::TextResourceContents {
            uri,
            mime_type,
            text,
            ..
        } => {
            assert_eq!(uri, resource_uri);
            assert_eq!(mime_type, &Some("text/plain".to_string()));
            assert_eq!(text, "Monthly revenue: $5000");
        }
        _ => panic!("Expected TextResourceContents"),
    }

    drop(mcp_client);
    let _ = bridge_task.await;
}

/// A task the bridge ran is readable through the tasks extension: `tasks/get`
/// answers with the A2A state mapped, and a completed task carries its tool
/// result inline, so a client that only has the id gets the answer.
#[tokio::test]
async fn a_bridged_task_is_readable_through_tasks_get() {
    let calls = Arc::new(AtomicUsize::new(0));
    let agent_card = AgentCard::builder()
        .name("Task Agent".to_string())
        .description("Exercises tasks/get".to_string())
        .url("http://nonroutable.invalid".to_string())
        .version("1.0.0".to_string())
        .capabilities(AgentCapabilities::default())
        .default_input_modes(vec!["text".to_string()])
        .default_output_modes(vec!["text".to_string()])
        .skills(vec![AgentSkill::new(
            "echo".to_string(),
            "Echo".to_string(),
            "Echoes the input".to_string(),
            vec![],
        )])
        .build();
    let bridge = AgentToMcpBridge::with_handler(
        CountingHandler {
            calls: Arc::clone(&calls),
        },
        agent_card,
    );

    let (server_io, client_io) = tokio::io::duplex(4096);
    let bridge_task = tokio::spawn(async move {
        let running = bridge.serve(server_io).await?;
        running.waiting().await?;
        anyhow::Ok(())
    });
    // The client has to declare the tasks extension, or `tasks/get` is
    // refused as a missing client capability.
    let client_info = ClientConfig::new(
        ClientCapabilities::builder().enable_tasks().build(),
        Implementation::new("tasks-client", "1.0.0"),
    );
    let mcp_client = client_info.serve(client_io).await.unwrap();
    let peer = mcp_client.peer().clone();
    let tool_name = peer.list_tools(None).await.unwrap().tools[0]
        .name
        .to_string();

    let params = CallToolRequestParams::new(tool_name).with_arguments(
        serde_json::json!({ "message": "hello tasks", "task_id": "task-get-1" })
            .as_object()
            .cloned()
            .unwrap(),
    );
    peer.call_tool(params).await.unwrap();

    let got = peer
        .get_task(GetTaskParams::new("task-get-1"))
        .await
        .unwrap();
    assert_eq!(got.task.task.task_id, "task-get-1");
    assert_eq!(got.task.status(), rmcp::model::TaskStatus::Completed);
    let TaskPayload::Completed { result } = &got.task.payload else {
        panic!(
            "a completed task carries its result: {:?}",
            got.task.payload
        );
    };
    let result: CallToolResult = serde_json::from_value(serde_json::Value::Object(result.clone()))
        .expect("the payload is the tool result");
    let text = result
        .content
        .iter()
        .find_map(|c| c.as_text().map(|t| t.text.clone()))
        .expect("tool result has text content");
    assert!(text.contains("in-process: hello tasks"), "got: {text}");

    let missing = peer.get_task(GetTaskParams::new("no-such-task")).await;
    assert!(missing.is_err(), "an unknown id is an error, not a task");

    drop(mcp_client);
    let _ = bridge_task.await;
}

/// An agent that takes its time. The bridge's grace period is what decides
/// whether a call waits for it or becomes a task, so the delay is the only
/// interesting thing about this handler.
struct SlowHandler {
    delay: std::time::Duration,
}

#[async_trait]
impl AsyncMessageHandler for SlowHandler {
    async fn process_message(
        &self,
        task_id: &str,
        message: &Message,
        _ctx: &a2a_rs::port::RequestContext,
    ) -> Result<Task, A2AError> {
        tokio::time::sleep(self.delay).await;
        let agent_msg = Message::builder()
            .role(Role::Agent)
            .parts(vec![Part::text("took a while".to_string())])
            .message_id("slow-resp".to_string())
            .build();
        Ok(Task::builder()
            .id(task_id.to_string())
            .context_id("ctx-1".to_string())
            .status(TaskStatus::new(
                TaskState::Completed,
                Some(agent_msg.clone()),
            ))
            .history(vec![message.clone(), agent_msg])
            .build())
    }
}

/// A client that collects what the server said about its tasks.
#[derive(Clone, Default)]
struct TaskWatchingClient {
    info: ClientConfig,
    task_notifications: Arc<Mutex<Vec<TaskStatusNotificationParams>>>,
}

#[allow(clippy::manual_async_fn)]
impl ClientHandler for TaskWatchingClient {
    fn get_info(&self) -> ClientConfig {
        self.info.clone()
    }

    fn on_task_status(
        &self,
        params: TaskStatusNotificationParams,
        _context: NotificationContext<RoleClient>,
    ) -> impl std::future::Future<Output = ()> + Send + '_ {
        async move {
            self.task_notifications.lock().unwrap().push(params);
        }
    }

    fn create_elicitation(
        &self,
        _request: ElicitRequestParams,
        _context: RequestContext<RoleClient>,
    ) -> impl std::future::Future<Output = Result<ElicitResult, McpError>> + Send + '_ {
        async move {
            panic!("a task-mode call must not raise an elicitation of its own");
        }
    }
}

fn slow_agent_card(skill: &str) -> AgentCard {
    AgentCard::builder()
        .name("Slow Agent".to_string())
        .description("Takes longer than a grace period".to_string())
        .url("http://nonroutable.invalid".to_string())
        .version("1.0.0".to_string())
        .capabilities(AgentCapabilities::default())
        .default_input_modes(vec!["text".to_string()])
        .default_output_modes(vec!["text".to_string()])
        .skills(vec![AgentSkill::new(
            skill.to_string(),
            "Slow Skill".to_string(),
            "A skill that takes a while".to_string(),
            vec![],
        )])
        .build()
}

/// The point of the server half: a client with a deadline gets a task id
/// rather than a call that blocks for as long as the agent takes. The call is
/// still running when the answer goes out, and `tasks/get` follows it to the
/// end.
#[tokio::test]
async fn a_slow_agent_becomes_a_task_the_client_can_poll() {
    let bridge = AgentToMcpBridge::with_handler(
        SlowHandler {
            delay: std::time::Duration::from_millis(600),
        },
        slow_agent_card("slowskill"),
    )
    .with_task_grace_period(std::time::Duration::from_millis(50));

    let (server_io, client_io) = tokio::io::duplex(8192);
    let bridge_task = tokio::spawn(async move {
        let running = bridge.serve(server_io).await?;
        running.waiting().await?;
        anyhow::Ok(())
    });

    let client = TaskWatchingClient {
        info: ClientConfig::new(
            ClientCapabilities::builder()
                .enable_tasks()
                .enable_elicitation()
                .build(),
            Implementation::new("tasks-client", "1.0.0"),
        ),
        ..Default::default()
    };
    let notifications = client.task_notifications.clone();
    let mcp_client = client.serve(client_io).await.unwrap();
    let peer = mcp_client.peer().clone();
    let tool_name = peer.list_tools(None).await.unwrap().tools[0]
        .name
        .to_string();

    let params = CallToolRequestParams::new(tool_name).with_arguments(
        serde_json::json!({ "message": "take your time", "task_id": "slow-1" })
            .as_object()
            .cloned()
            .unwrap(),
    );
    let response = peer.call_tool_once(params).await.unwrap();

    let CallToolResponse::Task(created) = response else {
        panic!("a call that outran the grace period is a task: {response:?}");
    };
    assert_eq!(
        created.task.task_id, "slow-1",
        "the A2A task id is the MCP task id"
    );
    assert!(
        created.task.poll_interval_ms.is_some(),
        "a task handed back says how often to ask about it"
    );

    // The id answers immediately, before the agent has replied.
    let pending = peer.get_task(GetTaskParams::new("slow-1")).await.unwrap();
    assert_eq!(pending.task.status(), rmcp::model::TaskStatus::Working);

    // And the call keeps running: the task settles with its result.
    let settled = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let got = peer.get_task(GetTaskParams::new("slow-1")).await.unwrap();
            if got.task.status() != rmcp::model::TaskStatus::Working {
                return got;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the detached call finishes");

    assert_eq!(settled.task.status(), rmcp::model::TaskStatus::Completed);
    let TaskPayload::Completed { result } = &settled.task.payload else {
        panic!(
            "a completed task carries its result: {:?}",
            settled.task.payload
        );
    };
    let result: CallToolResult = serde_json::from_value(serde_json::Value::Object(result.clone()))
        .expect("the payload is the tool result");
    let text = result
        .content
        .iter()
        .find_map(|c| c.as_text().map(|t| t.text.clone()))
        .expect("tool result has text content");
    assert!(text.contains("took a while"), "got: {text}");

    // The client was told, not left to discover it by polling.
    let states: Vec<rmcp::model::TaskStatus> = notifications
        .lock()
        .unwrap()
        .iter()
        .map(|n| n.task.status())
        .collect();
    assert!(
        states.contains(&rmcp::model::TaskStatus::Completed),
        "expected a notifications/tasks for the finish, got {states:?}"
    );

    drop(mcp_client);
    let _ = bridge_task.await;
}

/// A client that did not declare the extension has nowhere to put a task id,
/// so its call blocks to the end however long the agent takes. This is the
/// path every client took before the extension, and the one korps'
/// `mcp-client` still takes.
#[tokio::test]
async fn a_client_without_the_extension_still_gets_a_blocking_call() {
    let bridge = AgentToMcpBridge::with_handler(
        SlowHandler {
            delay: std::time::Duration::from_millis(300),
        },
        slow_agent_card("slowskill"),
    )
    .with_task_grace_period(std::time::Duration::from_millis(50));

    let (server_io, client_io) = tokio::io::duplex(8192);
    let bridge_task = tokio::spawn(async move {
        let running = bridge.serve(server_io).await?;
        running.waiting().await?;
        anyhow::Ok(())
    });

    let mcp_client = TestClientHandler::default().serve(client_io).await.unwrap();
    let peer = mcp_client.peer().clone();
    let tool_name = peer.list_tools(None).await.unwrap().tools[0]
        .name
        .to_string();

    let result = peer
        .call_tool(
            CallToolRequestParams::new(tool_name).with_arguments(
                serde_json::json!({ "message": "take your time" })
                    .as_object()
                    .cloned()
                    .unwrap(),
            ),
        )
        .await
        .unwrap();

    let text = result
        .content
        .iter()
        .find_map(|c| c.as_text().map(|t| t.text.clone()))
        .expect("tool result has text content");
    assert!(text.contains("took a while"), "got: {text}");

    drop(mcp_client);
    let _ = bridge_task.await;
}

/// A task that stopped to ask something stays a task: the bridge does not
/// elicit on its own behalf, `tasks/get` carries the question, and the answer
/// arrives as `tasks/update` — which is the next message on the A2A task.
#[tokio::test]
async fn an_input_required_task_is_answered_by_tasks_update() {
    let agent_card = AgentCard::builder()
        .name("Asking Agent".to_string())
        .description("Stops to ask".to_string())
        .url("http://nonroutable.invalid".to_string())
        .version("1.0.0".to_string())
        .capabilities(AgentCapabilities::default())
        .default_input_modes(vec!["text".to_string()])
        .default_output_modes(vec!["text".to_string()])
        .skills(vec![AgentSkill::new(
            "askskill".to_string(),
            "Ask Skill".to_string(),
            "A skill that stops to ask".to_string(),
            vec![],
        )])
        .build();
    let bridge = AgentToMcpBridge::with_handler_and_streaming(
        MockStreamingHandler,
        MockStreamingHandler,
        agent_card,
    );

    let (server_io, client_io) = tokio::io::duplex(8192);
    let bridge_task = tokio::spawn(async move {
        let running = bridge.serve(server_io).await?;
        running.waiting().await?;
        anyhow::Ok(())
    });

    // Elicitation is declared too: a task-mode call must still not use it,
    // which is what `TaskWatchingClient::create_elicitation` panics on.
    let client = TaskWatchingClient {
        info: ClientConfig::new(
            ClientCapabilities::builder()
                .enable_tasks()
                .enable_elicitation()
                .build(),
            Implementation::new("tasks-client", "1.0.0"),
        ),
        ..Default::default()
    };
    let mcp_client = client.serve(client_io).await.unwrap();
    let peer = mcp_client.peer().clone();
    let tool_name = peer.list_tools(None).await.unwrap().tools[0]
        .name
        .to_string();

    let params = CallToolRequestParams::new(tool_name).with_arguments(
        serde_json::json!({ "message": "start", "task_id": "ask-1" })
            .as_object()
            .cloned()
            .unwrap(),
    );
    let response = peer.call_tool_once(params).await.unwrap();
    let CallToolResponse::Task(_) = response else {
        panic!("a call that stopped to ask is a task: {response:?}");
    };

    let asking = peer.get_task(GetTaskParams::new("ask-1")).await.unwrap();
    assert_eq!(asking.task.status(), rmcp::model::TaskStatus::InputRequired);
    let TaskPayload::InputRequired { input_requests } = &asking.task.payload else {
        panic!(
            "a task waiting on input carries the question: {:?}",
            asking.task.payload
        );
    };
    assert_eq!(input_requests.len(), 1, "one question: {input_requests:?}");

    let answers = answer_to(&peer, "ask-1", "sampled response: 42").await;
    peer.update_task(UpdateTaskParams::new("ask-1", answers))
        .await
        .expect("tasks/update is acknowledged");

    let settled = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let got = peer.get_task(GetTaskParams::new("ask-1")).await.unwrap();
            if got.task.status() == rmcp::model::TaskStatus::Completed {
                return got;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the answer finishes the task");

    let TaskPayload::Completed { result } = &settled.task.payload else {
        panic!(
            "a completed task carries its result: {:?}",
            settled.task.payload
        );
    };
    let result: CallToolResult = serde_json::from_value(serde_json::Value::Object(result.clone()))
        .expect("the payload is the tool result");
    let text = result
        .content
        .iter()
        .find_map(|c| c.as_text().map(|t| t.text.clone()))
        .expect("tool result has text content");
    assert!(text.contains("Final result with 42"), "got: {text}");

    drop(mcp_client);
    let _ = bridge_task.await;
}

/// The skill id the bridge attached to a message it sent to the agent.
fn skill_id_of(message: &Message) -> Option<String> {
    let metadata = message.metadata.as_option()?;
    let value = serde_json::to_value(metadata).ok()?;
    value
        .get(SKILL_ID_METADATA_KEY)?
        .as_str()
        .map(str::to_string)
}

/// A card with two skills: `refund` takes a schema, `cancel` a message.
fn desk_card() -> AgentCard {
    let mut schemas = SkillSchemas::new();
    schemas.insert(
        "refund",
        SkillSchema::new().with_input_schema(serde_json::json!({
            "type": "object",
            "properties": { "order": { "type": "integer" } },
            "required": ["order"]
        })),
    );
    let mut agent_card = AgentCard::builder()
        .name("Desk".to_string())
        .description("Refunds and cancels orders".to_string())
        .url("http://nonroutable.invalid".to_string())
        .version("1.0.0".to_string())
        .capabilities(AgentCapabilities::default())
        .default_input_modes(vec!["text".to_string()])
        .default_output_modes(vec!["text".to_string()])
        .skills(vec![
            AgentSkill::new(
                "refund".to_string(),
                "Refund".to_string(),
                "Refunds an order".to_string(),
                vec![],
            ),
            AgentSkill::new(
                "cancel".to_string(),
                "Cancel".to_string(),
                "Cancels an order".to_string(),
                vec![],
            ),
        ])
        .build();
    agent_card
        .capabilities
        .get_or_insert_default()
        .extensions
        .push(schemas.to_extension());
    agent_card
}

/// Records every message the bridge sends and answers at once.
#[derive(Clone, Default)]
struct RecordingHandler {
    seen: Arc<Mutex<Vec<Message>>>,
}

#[async_trait]
impl AsyncMessageHandler for RecordingHandler {
    async fn process_message(
        &self,
        task_id: &str,
        message: &Message,
        _ctx: &a2a_rs::port::RequestContext,
    ) -> Result<Task, A2AError> {
        self.seen.lock().unwrap().push(message.clone());
        let agent_msg = Message::builder()
            .role(Role::Agent)
            .parts(vec![Part::text("done".to_string())])
            .message_id(uuid::Uuid::new_v4().to_string())
            .build();
        Ok(Task::builder()
            .id(task_id.to_string())
            .context_id("ctx-recording".to_string())
            .status(TaskStatus::new(TaskState::Completed, None))
            .history(vec![message.clone(), agent_msg])
            .build())
    }
}

/// Records every message and stays working until the answer arrives, as
/// `MockStreamingHandler` does.
#[derive(Clone, Default)]
struct RecordingAskHandler {
    seen: Arc<Mutex<Vec<Message>>>,
}

#[async_trait]
impl AsyncMessageHandler for RecordingAskHandler {
    async fn process_message(
        &self,
        task_id: &str,
        message: &Message,
        _ctx: &a2a_rs::port::RequestContext,
    ) -> Result<Task, A2AError> {
        self.seen.lock().unwrap().push(message.clone());
        let text = message
            .parts
            .iter()
            .filter_map(|p| p.get_text())
            .collect::<Vec<_>>()
            .join("\n");
        if text.contains("sampled response: 42") {
            let final_msg = Message::builder()
                .role(Role::Agent)
                .parts(vec![Part::text("Final result with 42".to_string())])
                .message_id("final-msg".to_string())
                .build();
            Ok(Task::builder()
                .id(task_id.to_string())
                .context_id("ctx-1".to_string())
                .status(TaskStatus::new(
                    TaskState::Completed,
                    Some(final_msg.clone()),
                ))
                .history(vec![message.clone(), final_msg])
                .build())
        } else {
            Ok(Task::builder()
                .id(task_id.to_string())
                .context_id("ctx-1".to_string())
                .status(TaskStatus::new(TaskState::Working, None))
                .history(vec![message.clone()])
                .build())
        }
    }
}

/// A card with two skills serves two tools; each call reaches the agent with
/// its own skill id, for a skill with an input schema and for one without.
#[tokio::test]
async fn each_call_reaches_the_agent_with_its_own_skill_id() {
    let handler = RecordingHandler::default();
    let seen = handler.seen.clone();
    let bridge = AgentToMcpBridge::with_handler(handler, desk_card());

    let (server_io, client_io) = tokio::io::duplex(8192);
    let bridge_task = tokio::spawn(async move {
        let running = bridge.serve(server_io).await?;
        running.waiting().await?;
        anyhow::Ok(())
    });
    let mcp_client = ().serve(client_io).await.unwrap();
    let peer = mcp_client.peer().clone();

    let tools = peer.list_tools(None).await.unwrap().tools;
    let refund = tools
        .iter()
        .find(|t| t.name == "desk_refund")
        .expect("typed tool");
    let cancel = tools
        .iter()
        .find(|t| t.name == "desk_cancel")
        .expect("untyped tool");
    assert!(refund.input_schema["properties"].get("order").is_some());
    assert!(cancel.input_schema["properties"].get("message").is_some());

    peer.call_tool(
        CallToolRequestParams::new("desk_refund").with_arguments(
            serde_json::json!({ "order": 7 })
                .as_object()
                .cloned()
                .unwrap(),
        ),
    )
    .await
    .unwrap();
    peer.call_tool(
        CallToolRequestParams::new("desk_cancel").with_arguments(
            serde_json::json!({ "message": "order 7" })
                .as_object()
                .cloned()
                .unwrap(),
        ),
    )
    .await
    .unwrap();

    let messages = seen.lock().unwrap().clone();
    assert_eq!(messages.len(), 2);
    assert_eq!(skill_id_of(&messages[0]).as_deref(), Some("refund"));
    assert_eq!(skill_id_of(&messages[1]).as_deref(), Some("cancel"));

    // The skill's own shape is unchanged: the typed call still holds its
    // arguments in a data part and the untyped one its message in text.
    match &messages[0].parts[0].content {
        Some(a2a_rs::domain::generated::part::Content::Data(value)) => {
            let value = serde_json::to_value(&**value).unwrap();
            assert_eq!(value["order"], 7.0);
        }
        other => panic!("expected a data part, got {other:?}"),
    }
    assert_eq!(messages[1].parts[0].get_text(), Some("order 7"));

    drop(mcp_client);
    let _ = bridge_task.await;
}

/// `prompts/get` calls the same skill through the same path and names it too.
#[tokio::test]
async fn a_prompt_call_carries_its_skill_id() {
    let handler = RecordingHandler::default();
    let seen = handler.seen.clone();
    let bridge = AgentToMcpBridge::with_handler(handler, desk_card());

    let (server_io, client_io) = tokio::io::duplex(8192);
    let bridge_task = tokio::spawn(async move {
        let running = bridge.serve(server_io).await?;
        running.waiting().await?;
        anyhow::Ok(())
    });
    let mcp_client = ().serve(client_io).await.unwrap();
    let peer = mcp_client.peer().clone();

    let args = serde_json::json!({ "message": "hello prompt" })
        .as_object()
        .cloned()
        .unwrap();
    let response = peer
        .get_prompt(GetPromptRequestParams::new("desk_cancel").with_arguments(args))
        .await
        .unwrap();
    assert!(!response.messages.is_empty());

    let messages = seen.lock().unwrap().clone();
    assert_eq!(messages.len(), 1);
    assert_eq!(skill_id_of(&messages[0]).as_deref(), Some("cancel"));

    drop(mcp_client);
    let _ = bridge_task.await;
}

/// The answer to a question asked during a call carries the skill id of the
/// call that asked it.
#[tokio::test]
async fn the_answer_to_an_elicitation_carries_the_skill_id_that_asked() {
    let handler = RecordingAskHandler::default();
    let seen = handler.seen.clone();
    let bridge =
        AgentToMcpBridge::with_handler_and_streaming(handler, MockStreamingHandler, desk_card());

    let (server_io, client_io) = tokio::io::duplex(8192);
    let bridge_task = tokio::spawn(async move {
        let running = bridge.serve(server_io).await?;
        running.waiting().await?;
        anyhow::Ok(())
    });

    let client_handler = TestClientHandler::default();
    let mcp_client = client_handler.serve(client_io).await.unwrap();
    let peer = mcp_client.peer().clone();

    let result = peer
        .call_tool(
            CallToolRequestParams::new("desk_cancel").with_arguments(
                serde_json::json!({ "message": "order 7" })
                    .as_object()
                    .cloned()
                    .unwrap(),
            ),
        )
        .await
        .unwrap();
    assert!(!result.is_error.unwrap_or(false));
    let text = result
        .content
        .iter()
        .filter_map(|c| c.as_text().map(|t| t.text.as_str()))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("Final result with 42"), "got: {text}");

    let messages = seen.lock().unwrap().clone();
    assert_eq!(messages.len(), 2, "the call and the answer to its question");
    let asked = skill_id_of(&messages[0]);
    assert_eq!(asked.as_deref(), Some("cancel"));
    assert_eq!(
        skill_id_of(&messages[1]),
        asked,
        "the answer carries the id of the call that asked"
    );
    assert_eq!(
        messages[1].parts[0].get_text(),
        Some("sampled response: 42")
    );

    drop(mcp_client);
    let _ = bridge_task.await;
}

/// An answer given through `tasks/update` carries the skill id of the call
/// that stopped to ask, like one given through an elicitation.
#[tokio::test]
async fn the_answer_to_a_tasks_update_carries_the_skill_id_that_asked() {
    let handler = RecordingAskHandler::default();
    let seen = handler.seen.clone();
    let bridge =
        AgentToMcpBridge::with_handler_and_streaming(handler, MockStreamingHandler, desk_card());

    let (server_io, client_io) = tokio::io::duplex(8192);
    let bridge_task = tokio::spawn(async move {
        let running = bridge.serve(server_io).await?;
        running.waiting().await?;
        anyhow::Ok(())
    });

    let client = TaskWatchingClient {
        info: ClientConfig::new(
            ClientCapabilities::builder()
                .enable_tasks()
                .enable_elicitation()
                .build(),
            Implementation::new("tasks-client", "1.0.0"),
        ),
        ..Default::default()
    };
    let mcp_client = client.serve(client_io).await.unwrap();
    let peer = mcp_client.peer().clone();

    let params = CallToolRequestParams::new("desk_refund").with_arguments(
        serde_json::json!({ "order": 7, "task_id": "skill-ask-1" })
            .as_object()
            .cloned()
            .unwrap(),
    );
    let response = peer.call_tool_once(params).await.unwrap();
    let CallToolResponse::Task(_) = response else {
        panic!("a call that stopped to ask is a task: {response:?}");
    };

    let asking = peer
        .get_task(GetTaskParams::new("skill-ask-1"))
        .await
        .unwrap();
    assert_eq!(asking.task.status(), rmcp::model::TaskStatus::InputRequired);

    let answers = answer_to(&peer, "skill-ask-1", "sampled response: 42").await;
    peer.update_task(UpdateTaskParams::new("skill-ask-1", answers))
        .await
        .expect("tasks/update is acknowledged");

    let settled = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let got = peer
                .get_task(GetTaskParams::new("skill-ask-1"))
                .await
                .unwrap();
            if got.task.status() == rmcp::model::TaskStatus::Completed {
                return got;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the answer finishes the task");
    assert_eq!(settled.task.status(), rmcp::model::TaskStatus::Completed);

    let messages = seen.lock().unwrap().clone();
    assert_eq!(messages.len(), 2, "the call and the answer to its question");
    let asked = skill_id_of(&messages[0]);
    assert_eq!(asked.as_deref(), Some("refund"));
    assert_eq!(
        skill_id_of(&messages[1]),
        asked,
        "the answer carries the id of the call that asked"
    );
    assert_eq!(
        messages[1].parts[0].get_text(),
        Some("sampled response: 42")
    );

    drop(mcp_client);
    let _ = bridge_task.await;
}

/// A task id that is in flight belongs to the skill that started it: a call
/// to another skill may not take it over and change which skill the answer
/// carries.
#[tokio::test]
async fn a_task_id_in_flight_cannot_move_to_another_skill() {
    let handler = RecordingAskHandler::default();
    let seen = handler.seen.clone();
    let bridge =
        AgentToMcpBridge::with_handler_and_streaming(handler, MockStreamingHandler, desk_card());

    let (server_io, client_io) = tokio::io::duplex(8192);
    let bridge_task = tokio::spawn(async move {
        let running = bridge.serve(server_io).await?;
        running.waiting().await?;
        anyhow::Ok(())
    });

    let client = TaskWatchingClient {
        info: ClientConfig::new(
            ClientCapabilities::builder()
                .enable_tasks()
                .enable_elicitation()
                .build(),
            Implementation::new("tasks-client", "1.0.0"),
        ),
        ..Default::default()
    };
    let mcp_client = client.serve(client_io).await.unwrap();
    let peer = mcp_client.peer().clone();

    let params = CallToolRequestParams::new("desk_refund").with_arguments(
        serde_json::json!({ "order": 7, "task_id": "skill-rebind-1" })
            .as_object()
            .cloned()
            .unwrap(),
    );
    let response = peer.call_tool_once(params).await.unwrap();
    let CallToolResponse::Task(_) = response else {
        panic!("a call that stopped to ask is a task: {response:?}");
    };

    let hijack = CallToolRequestParams::new("desk_cancel").with_arguments(
        serde_json::json!({ "message": "order 7", "task_id": "skill-rebind-1" })
            .as_object()
            .cloned()
            .unwrap(),
    );
    let refused = peer
        .call_tool_once(hijack)
        .await
        .expect_err("another skill must not take over a task in flight");
    let reason = refused.to_string();
    assert!(
        reason.contains("belongs to skill 'refund'"),
        "the refusal names the skill that holds the task: {reason}"
    );

    let answers = answer_to(&peer, "skill-rebind-1", "sampled response: 42").await;
    peer.update_task(UpdateTaskParams::new("skill-rebind-1", answers))
        .await
        .expect("tasks/update is acknowledged");

    let settled = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let got = peer
                .get_task(GetTaskParams::new("skill-rebind-1"))
                .await
                .unwrap();
            if got.task.status() == rmcp::model::TaskStatus::Completed {
                return got;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the answer finishes the task");
    assert_eq!(settled.task.status(), rmcp::model::TaskStatus::Completed);

    let messages = seen.lock().unwrap().clone();
    assert_eq!(messages.len(), 2, "the call and the answer to its question");
    assert_eq!(skill_id_of(&messages[0]).as_deref(), Some("refund"));
    assert_eq!(
        skill_id_of(&messages[1]).as_deref(),
        Some("refund"),
        "the answer carries the skill id of the call that asked"
    );

    drop(mcp_client);
    let _ = bridge_task.await;
}

/// A backend whose tasks outlive the bridge, as an agent behind A2A keeps
/// its own. A new task stops to ask, and the next message on it finishes it.
#[derive(Clone, Default)]
struct KeptBackend {
    tasks: Arc<Mutex<std::collections::HashMap<String, Task>>>,
}

#[async_trait]
impl a2a_mcp::bridge::agent_to_mcp::BridgeBackend for KeptBackend {
    async fn invoke(
        &self,
        task_id: &str,
        message: &Message,
        context_id: Option<&str>,
    ) -> Result<Task, A2AError> {
        let mut tasks = self.tasks.lock().unwrap();
        let said = |text: &str| {
            Message::builder()
                .role(Role::Agent)
                .parts(vec![Part::text(text.to_string())])
                .message_id(uuid::Uuid::new_v4().to_string())
                .build()
        };
        let asked = tasks.contains_key(task_id);
        let task = tasks.entry(task_id.to_string()).or_insert_with(|| {
            Task::builder()
                .id(task_id.to_string())
                .context_id(context_id.unwrap_or("kept-context").to_string())
                .status(TaskStatus::new(
                    TaskState::InputRequired,
                    Some(said("Really?")),
                ))
                .build()
        });
        let mut message = message.clone();
        message.context_id = context_id.unwrap_or_default().to_string();
        task.history.push(message);
        if asked {
            task.history.push(said("done"));
            task.status = buffa::MessageField::some(TaskStatus::new(TaskState::Completed, None));
        }
        Ok(task.clone())
    }

    async fn get_task(&self, task_id: &str) -> Result<Option<Task>, A2AError> {
        Ok(self.tasks.lock().unwrap().get(task_id).cloned())
    }

    async fn cancel_task(&self, task_id: &str) -> Result<Task, A2AError> {
        let mut tasks = self.tasks.lock().unwrap();
        let task = tasks
            .get_mut(task_id)
            .ok_or_else(|| A2AError::TaskNotFound(task_id.to_string()))?;
        task.status = buffa::MessageField::some(TaskStatus::new(TaskState::Canceled, None));
        Ok(task.clone())
    }
}

/// A client that declared the tasks extension, over `bridge`.
async fn tasks_client(
    bridge: AgentToMcpBridge,
) -> rmcp::service::RunningService<rmcp::RoleClient, TaskWatchingClient> {
    let (server_io, client_io) = tokio::io::duplex(8192);
    tokio::spawn(async move {
        let running = bridge.serve(server_io).await?;
        running.waiting().await?;
        anyhow::Ok(())
    });
    let client = TaskWatchingClient {
        info: ClientConfig::new(
            ClientCapabilities::builder().enable_tasks().build(),
            Implementation::new("tasks-client", "1.0.0"),
        ),
        ..Default::default()
    };
    client.serve(client_io).await.unwrap()
}

fn desk_call(tool: &'static str, arguments: serde_json::Value) -> CallToolRequestParams {
    CallToolRequestParams::new(tool).with_arguments(arguments.as_object().cloned().unwrap())
}

fn an_answer() -> InputResponses {
    let mut answers = InputResponses::new();
    answers.insert(
        "input".to_string(),
        serde_json::json!({ "action": "accept", "content": { "answer": "yes" } }),
    );
    answers
}

/// The answer to what a task asks, under the key it asks by.
async fn answer_to(
    peer: &rmcp::service::Peer<rmcp::RoleClient>,
    task_id: &str,
    answer: &str,
) -> InputResponses {
    let asking = peer.get_task(GetTaskParams::new(task_id)).await.unwrap();
    let TaskPayload::InputRequired { input_requests } = asking.task.payload else {
        panic!("{task_id} asks something: {:?}", asking.task.payload);
    };
    let answer = serde_json::json!({ "action": "accept", "content": { "answer": answer } });
    let keys = input_requests.into_keys();
    keys.map(|key| (key, answer.clone())).collect()
}

/// A host that routes a task by its id makes the ids itself. The client is
/// told the id that was made, the agent is asked under it, and an id the
/// client names is the client's.
#[tokio::test]
async fn a_bridge_makes_task_ids_as_it_is_told_to() {
    let kept = KeptBackend::default();
    let made = Arc::new(AtomicUsize::new(0));
    let bridge =
        AgentToMcpBridge::from_backend(Arc::new(kept.clone()), desk_card(), "desk".to_string())
            .with_task_ids(move |skill| format!("{skill}-{}", made.fetch_add(1, Ordering::SeqCst)));
    let client = tasks_client(bridge).await;

    for (tool, arguments, id) in [
        ("desk_refund", serde_json::json!({ "order": 7 }), "refund-0"),
        // A model fills an optional string with "", which names nothing.
        (
            "desk_cancel",
            serde_json::json!({ "message": "order 7", "task_id": "" }),
            "cancel-1",
        ),
        (
            "desk_cancel",
            serde_json::json!({ "message": "order 7", "task_id": "mine" }),
            "mine",
        ),
    ] {
        let response = client
            .peer()
            .call_tool_once(desk_call(tool, arguments))
            .await
            .unwrap();
        let CallToolResponse::Task(task) = response else {
            panic!("a call that stopped to ask is a task: {response:?}");
        };
        assert_eq!(task.task.task_id, id);
        assert!(kept.tasks.lock().unwrap().contains_key(id), "{id}");
    }

    client
        .peer()
        .get_prompt(
            GetPromptRequestParams::new("desk_cancel").with_arguments(
                serde_json::json!({ "message": "order 7", "task_id": "" })
                    .as_object()
                    .cloned()
                    .unwrap(),
            ),
        )
        .await
        .expect("a prompt that stopped to ask answers with its question");
    assert!(kept.tasks.lock().unwrap().contains_key("cancel-2"));
}

/// The skill a task is for is on its messages, so a bridge that did not start
/// it, such as one after a restart, can still send the answer.
#[tokio::test]
async fn a_question_asked_before_a_restart_is_answered_after_it() {
    let kept = KeptBackend::default();
    let bridge =
        || AgentToMcpBridge::from_backend(Arc::new(kept.clone()), desk_card(), "desk".to_string());

    let before = tasks_client(bridge()).await;
    before
        .peer()
        .call_tool_once(desk_call(
            "desk_refund",
            serde_json::json!({ "order": 7, "task_id": "kept-1" }),
        ))
        .await
        .unwrap();
    drop(before);

    let after = tasks_client(bridge()).await;
    let answers = answer_to(after.peer(), "kept-1", "yes").await;
    after
        .peer()
        .update_task(UpdateTaskParams::new("kept-1", answers))
        .await
        .expect("the answer is taken");
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while kept.tasks.lock().unwrap()["kept-1"].status.state != TaskState::Completed {
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the answer finishes the task");
    let history = kept.tasks.lock().unwrap()["kept-1"].history.clone();
    assert_eq!(skill_id_of(&history[1]).as_deref(), Some("refund"));
    assert_eq!(
        history[1].context_id, "kept-context",
        "the answer goes on in the conversation the question was asked in"
    );

    // Not waiting any more, waiting for a skill this card does not have, and
    // a task whose messages name none.
    {
        let mut tasks = kept.tasks.lock().unwrap();
        let mut stranger = tasks["kept-1"].clone();
        stranger.status =
            buffa::MessageField::some(TaskStatus::new(TaskState::InputRequired, None));
        for message in &mut stranger.history {
            message.metadata = serde_json::from_value(
                serde_json::json!({ SKILL_ID_METADATA_KEY: "a-skill-of-another-card" }),
            )
            .map(buffa::MessageField::some)
            .unwrap();
        }
        let mut unnamed = stranger.clone();
        for message in &mut unnamed.history {
            message.metadata = Default::default();
        }
        tasks.insert("stranger".to_string(), stranger);
        tasks.insert("unnamed".to_string(), unnamed);
    }
    for id in ["kept-1", "stranger", "unnamed", "no-such-task"] {
        let fresh = tasks_client(bridge()).await;
        let refused = fresh
            .peer()
            .update_task(UpdateTaskParams::new(id, an_answer()))
            .await
            .expect_err(id);
        assert!(
            refused.to_string().contains("is not waiting for input"),
            "{id}: {refused}"
        );
    }
}

/// `tasks/get` shows a task in `AuthRequired` as waiting for input, so a
/// bridge that did not start it takes it up too.
#[tokio::test]
async fn a_task_waiting_for_auth_is_taken_up_after_a_restart() {
    let kept = KeptBackend::default();
    let bridge =
        || AgentToMcpBridge::from_backend(Arc::new(kept.clone()), desk_card(), "desk".to_string());
    let before = tasks_client(bridge()).await;
    before
        .peer()
        .call_tool_once(desk_call(
            "desk_refund",
            serde_json::json!({ "order": 7, "task_id": "auth-restart-1" }),
        ))
        .await
        .unwrap();
    drop(before);
    kept.tasks
        .lock()
        .unwrap()
        .get_mut("auth-restart-1")
        .unwrap()
        .status = buffa::MessageField::some(TaskStatus::new(TaskState::AuthRequired, None));

    let after = tasks_client(bridge()).await;
    let shown = after
        .peer()
        .get_task(GetTaskParams::new("auth-restart-1"))
        .await
        .unwrap();
    assert_eq!(shown.task.status(), rmcp::model::TaskStatus::InputRequired);
    let answers = answer_to(after.peer(), "auth-restart-1", "yes").await;
    after
        .peer()
        .update_task(UpdateTaskParams::new("auth-restart-1", answers))
        .await
        .expect("a task waiting for auth is answered like one waiting for input");
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while kept.tasks.lock().unwrap()["auth-restart-1"].status.state != TaskState::Completed {
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the answer finishes the task");
}

/// A backend that cannot be reached is a server failure, not a task in the
/// wrong state.
#[derive(Clone)]
struct ReadFailingBackend;

#[async_trait]
impl a2a_mcp::bridge::agent_to_mcp::BridgeBackend for ReadFailingBackend {
    async fn invoke(
        &self,
        _task_id: &str,
        _message: &Message,
        _context_id: Option<&str>,
    ) -> Result<Task, A2AError> {
        Err(A2AError::Internal("not used".to_string()))
    }

    async fn get_task(&self, _task_id: &str) -> Result<Option<Task>, A2AError> {
        Err(A2AError::Internal("connection refused".to_string()))
    }
}

#[tokio::test]
async fn a_backend_read_failure_is_not_reported_as_not_waiting() {
    let bridge = AgentToMcpBridge::from_backend(
        Arc::new(ReadFailingBackend),
        desk_card(),
        "desk".to_string(),
    );
    let client = tasks_client(bridge).await;
    let refused = client
        .peer()
        .update_task(UpdateTaskParams::new("some-task", an_answer()))
        .await
        .expect_err("the backend cannot be read");
    let reason = refused.to_string();
    assert!(
        !reason.contains("is not waiting for input"),
        "a failed read must not read as the task's state: {reason}"
    );
    assert!(reason.contains("connection refused"), "{reason}");
}

#[tokio::test]
async fn a_whitespace_task_id_names_no_task() {
    let kept = KeptBackend::default();
    let made = Arc::new(AtomicUsize::new(0));
    let bridge =
        AgentToMcpBridge::from_backend(Arc::new(kept.clone()), desk_card(), "desk".to_string())
            .with_task_ids(move |skill| format!("{skill}-{}", made.fetch_add(1, Ordering::SeqCst)));
    let client = tasks_client(bridge).await;
    let response = client
        .peer()
        .call_tool_once(desk_call(
            "desk_cancel",
            serde_json::json!({ "message": "order 7", "task_id": "   " }),
        ))
        .await
        .unwrap();
    let CallToolResponse::Task(task) = response else {
        panic!("a call that stopped to ask is a task: {response:?}");
    };
    assert_eq!(task.task.task_id, "cancel-0");
    assert!(kept.tasks.lock().unwrap().contains_key("cancel-0"));
}

#[tokio::test]
async fn a_blank_id_from_the_hook_is_replaced() {
    let kept = KeptBackend::default();
    let bridge =
        AgentToMcpBridge::from_backend(Arc::new(kept.clone()), desk_card(), "desk".to_string())
            .with_task_ids(|_| "   ".to_string());
    let client = tasks_client(bridge).await;
    let response = client
        .peer()
        .call_tool_once(desk_call(
            "desk_cancel",
            serde_json::json!({ "message": "order 7" }),
        ))
        .await
        .unwrap();
    let CallToolResponse::Task(task) = response else {
        panic!("a call that stopped to ask is a task: {response:?}");
    };
    assert!(
        !task.task.task_id.trim().is_empty(),
        "the hook's blank id was used: {:?}",
        task.task.task_id
    );
}

#[tokio::test]
async fn a_canceled_task_is_not_answered_on_the_same_bridge() {
    let kept = KeptBackend::default();
    let bridge =
        AgentToMcpBridge::from_backend(Arc::new(kept.clone()), desk_card(), "desk".to_string());
    let client = tasks_client(bridge).await;
    let response = client
        .peer()
        .call_tool_once(desk_call(
            "desk_cancel",
            serde_json::json!({ "message": "order 7", "task_id": "cancel-me" }),
        ))
        .await
        .unwrap();
    let CallToolResponse::Task(_) = response else {
        panic!("a call that stopped to ask is a task: {response:?}");
    };
    client
        .peer()
        .cancel_task(CancelTaskParams::new("cancel-me"))
        .await
        .expect("cancel is acknowledged");
    let refused = client
        .peer()
        .update_task(UpdateTaskParams::new("cancel-me", an_answer()))
        .await
        .expect_err("a canceled task cannot be answered");
    assert!(
        refused.to_string().contains("is not waiting for input"),
        "{refused}"
    );
    assert_eq!(
        kept.tasks.lock().unwrap()["cancel-me"].status.state,
        TaskState::Canceled,
        "the answer did not resume the task"
    );
}
