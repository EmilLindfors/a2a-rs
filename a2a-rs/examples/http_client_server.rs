//! A complete HTTP example that runs both server and client together

use std::time::Duration;
use tokio::time::sleep;

use a2a_rs::adapter::business::ResponderMessageHandler;
use a2a_rs::adapter::{
    BearerTokenAuthenticator, ConnectRpcAdapter, Credential, HttpClient, HttpServer,
    InMemoryStreamingHandler, InMemoryTaskStorage, NoopPushNotificationSender, SimpleAgentInfo,
};

mod common;
use a2a_rs::Transport;
use a2a_rs::domain::{Message, Part, Role, SendCompletion};
use a2a_rs::observability;
use common::SlowEcho;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Initialize tracing for better observability
    observability::init_tracing();

    println!("🚀 Starting HTTP Full Example");
    println!("==============================");

    // Start the server in a background task
    let server_handle = tokio::spawn(async {
        run_server().await.expect("Server failed");
    });

    // Give the server time to start
    sleep(Duration::from_millis(500)).await;

    // Run the client
    let outcome = run_client().await;
    match &outcome {
        Ok(_) => println!("✅ Client completed successfully"),
        Err(e) => println!("❌ Client failed: {}", e),
    }

    // Abort the server
    server_handle.abort();

    println!("🏁 HTTP Full Example completed");
    outcome
}

async fn run_server() -> Result<(), Box<dyn std::error::Error>> {
    println!("🌐 Starting HTTP server...");

    // Create server components
    let storage = InMemoryTaskStorage::with_push_sender(NoopPushNotificationSender);
    let streaming = InMemoryStreamingHandler::new();
    let handler = ResponderMessageHandler::new(
        storage.clone(),
        streaming.clone(),
        storage.push_notifier(),
        SlowEcho,
    );

    // Create agent info
    let agent_info = SimpleAgentInfo::new(
        "Example A2A Agent".to_string(),
        "http://localhost:8080".to_string(),
    )
    .with_description("An example A2A agent using the a2a-protocol crate".to_string())
    .with_provider(
        "Example Organization".to_string(),
        "https://example.org".to_string(),
    )
    .with_documentation_url("https://example.org/docs".to_string())
    .with_streaming()
    .add_comprehensive_skill(
        "echo".to_string(),
        "Echo Skill".to_string(),
        Some("Echoes back the user's message".to_string()),
        vec!["echo".to_string(), "respond".to_string()],
        Some(vec!["Echo: Hello World".to_string()]),
        Some(vec!["text".to_string()]),
        Some(vec!["text".to_string()]),
    );

    let processor = ConnectRpcAdapter::new(
        handler,
        storage.clone(),
        storage.clone(),
        agent_info.clone(),
    )
    .with_streaming_handler(streaming);

    // Server with bearer token authentication
    let credentials = vec![Credential::new("client", "secret-token").unwrap()];
    let authenticator = BearerTokenAuthenticator::new(credentials);
    let server = HttpServer::with_auth(
        processor,
        agent_info,
        "127.0.0.1:8080".to_string(),
        authenticator,
    );

    println!("🔗 HTTP server listening on http://127.0.0.1:8080");
    server
        .start()
        .await
        .map_err(|e| Box::new(e) as Box<dyn std::error::Error>)
}

async fn run_client() -> Result<(), Box<dyn std::error::Error>> {
    println!("📱 Starting HTTP client...");

    // Create HTTP client with authentication
    let client = HttpClient::with_auth(
        "http://127.0.0.1:8080".to_string(),
        "secret-token".to_string(),
    );

    // Note: HTTP client communicates via ConnectRPC over HTTP
    println!("📋 HTTP client connected successfully");

    // Test 3: Create and send message to task
    println!("📨 Testing task creation and messaging...");

    let message = Message::builder()
        .role(Role::User)
        .parts(vec![Part::text(
            "Hello from HTTP client! Please echo this message.".to_string(),
        )])
        .message_id(uuid::Uuid::new_v4().to_string())
        .build();

    // `None` lets the server name the task; the id comes back on the response
    // and every follow-up below uses it.
    let task_id = match client
        .send_task_message(None, &message, None, None, SendCompletion::WhenSettled)
        .await
    {
        Ok(response) => {
            println!("✅ Task created with ID: {}", response.id);
            println!("   Status: {:?}", response.status.state);
            response.id
        }
        Err(e) => {
            println!("❌ Failed to send message: {}", e);
            return Err(e.into());
        }
    };

    // Test 4: Get task back
    println!("📤 Testing task retrieval...");
    match client.get_task(&task_id, None).await {
        Ok(task) => {
            println!("✅ Retrieved task: {}", task.id);
            println!("   Status: {:?}", task.status.state);
            println!("   History entries: {}", task.history.len());
        }
        Err(e) => {
            println!("❌ Failed to get task: {}", e);
            return Err(e.into());
        }
    }

    // Test 5: Cancel a task. That takes one the agent is still at work on, and
    // `WhenCreated` answers while it is.
    println!("🛑 Testing task cancellation...");
    let message = Message::user_text(
        "Never mind this one.".to_string(),
        uuid::Uuid::new_v4().to_string(),
    );
    let working = client
        .send_task_message(None, &message, None, None, SendCompletion::WhenCreated)
        .await?;
    match client.cancel_task(&working.id).await {
        Ok(task) => {
            println!("✅ Task canceled: {}", task.id);
            println!("   Final status: {:?}", task.status.state);
        }
        Err(e) => {
            println!("❌ Failed to cancel task: {}", e);
            return Err(e.into());
        }
    }

    println!("🎉 All HTTP client tests passed!");
    Ok(())
}
