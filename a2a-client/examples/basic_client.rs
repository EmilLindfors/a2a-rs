//! Sends a message to an agent and shows what it answers.
//!
//! # Running the example
//!
//! 1. Start an agent, such as the one from `a2a-rs` that repeats what it is told:
//!    ```bash
//!    cargo run -p a2a-rs --example jsonrpc_server --features jsonrpc-server
//!    ```
//!
//! 2. Run this example with the agent's address:
//!    ```bash
//!    cargo run -p a2a-web-client --example basic_client -- http://localhost:8137
//!    ```

use a2a_client::WebA2AClient;
use a2a_client::components::MessageView;
use a2a_rs::domain::{Message, SendCompletion};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let agent = std::env::args().nth(1);
    let agent = agent.unwrap_or_else(|| "http://localhost:8080".to_string());

    // The agent's card says how to talk to it.
    let client = WebA2AClient::auto_connect(&agent).await?;
    println!(
        "Talking to the agent at {agent} over {}",
        client.transport.protocol()
    );

    // `None` starts a new conversation: the server names the task and sends the
    // id back on the response. `WhenSettled` waits for the agent to finish it.
    let id = uuid::Uuid::new_v4().to_string();
    let message = Message::user_text("Hello!".to_string(), id);
    let task = client
        .transport
        .send_task_message(None, &message, None, None, SendCompletion::WhenSettled)
        .await?;
    println!("Task {} is {:?}", task.id, task.status.state);

    // The agent keeps the conversation, which can be asked for later.
    let task = client.transport.get_task(&task.id, None).await?;
    println!("The conversation so far:");
    for message in task.history {
        let message = MessageView::from_message(message);
        println!("  {}: {}", message.role, message.content);
    }

    Ok(())
}
