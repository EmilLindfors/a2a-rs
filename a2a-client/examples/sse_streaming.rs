//! A web page that sends messages to an agent and shows the answers as they come.
//!
//! # Running the example
//!
//! 1. Start an agent, such as the one from `a2a-rs` that repeats what it is told:
//!    ```bash
//!    cargo run -p a2a-rs --example jsonrpc_server --features jsonrpc-server
//!    ```
//!
//! 2. Start this example with the agent's address:
//!    ```bash
//!    cargo run -p a2a-web-client --example sse_streaming -- http://localhost:8137
//!    ```
//!
//! 3. Open http://localhost:3000 and send a message.

use a2a_client::{WebA2AClient, components::resume_sse_stream};
use a2a_rs::domain::{Message, SendCompletion, Task};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{Html, IntoResponse},
    routing::{get, post},
};
use serde::Deserialize;
use std::sync::Arc;

/// Application state shared across handlers
type AppState = Arc<WebA2AClient>;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let agent = std::env::args().nth(1);
    let agent = agent.unwrap_or_else(|| "http://localhost:8080".to_string());

    // The agent's card says how to talk to it.
    let client = Arc::new(WebA2AClient::auto_connect(&agent).await?);

    let app = Router::new()
        .route("/", get(index_handler))
        .route("/send", post(send_message_handler))
        .route("/stream/{task_id}", get(stream_handler))
        .with_state(client);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:3000").await?;
    println!("Talking to the agent at {agent}");
    println!("Open your browser to http://localhost:3000");
    axum::serve(listener, app).await?;

    Ok(())
}

/// Serve the HTML frontend
async fn index_handler() -> Html<&'static str> {
    Html(include_str!("sse_streaming_index.html"))
}

#[derive(Deserialize)]
struct SendMessageRequest {
    text: String,
    /// The task that asked for the message, if one did.
    task_id: Option<String>,
}

/// Send a message to the agent, and answer with the task it is for.
///
/// `WhenCreated` asks the agent not to wait for the end of the task, because the page
/// follows it from here. An agent may be done at once all the same.
async fn send_message_handler(
    State(client): State<AppState>,
    Json(request): Json<SendMessageRequest>,
) -> Result<Json<Task>, StatusCode> {
    let message = Message::user_text(request.text, uuid::Uuid::new_v4().to_string());
    let task_id = request.task_id.as_deref();
    let sent = client
        .transport
        .send_task_message(task_id, &message, None, None, SendCompletion::WhenCreated)
        .await;
    sent.map(Json).map_err(|e| {
        eprintln!("Failed to send message: {e}");
        StatusCode::BAD_GATEWAY
    })
}

/// Stream task updates via SSE
async fn stream_handler(
    State(client): State<AppState>,
    Path(task_id): Path<String>,
    headers: HeaderMap,
) -> impl IntoResponse {
    resume_sse_stream(client, task_id, &headers)
}
