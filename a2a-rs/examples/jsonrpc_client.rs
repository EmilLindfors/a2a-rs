//! A wire-compatible JSON-RPC 2.0 A2A client — the counterpart to
//! [`jsonrpc_server`].
//!
//! It demonstrates the **auto-connect** path: fetch the agent card, negotiate a
//! transport from the interfaces it advertises ([`connect`] +
//! [`default_registry`]), and fall back to a direct [`JsonRpcClient`] if the card
//! can't be fetched or negotiated. Then it drives the negotiated
//! [`Transport`](a2a_rs::Transport) port through two tasks: one is sent, read
//! back and followed over SSE until it is done, and the other is canceled.
//!
//! Start the server in one terminal:
//! ```sh
//! cargo run -p a2a-rs --example jsonrpc_server --features jsonrpc-server
//! ```
//! …then the client in another (default target `http://127.0.0.1:8137`, or pass
//! a base URL):
//! ```sh
//! cargo run -p a2a-rs --example jsonrpc_client --features jsonrpc-client
//! cargo run -p a2a-rs --example jsonrpc_client --features jsonrpc-client -- http://127.0.0.1:8137
//! ```

use futures::StreamExt;

use a2a_rs::domain::{Message, SendCompletion};
use a2a_rs::{JsonRpcClient, StreamItem, Transport, connect, default_registry};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let base_url = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "http://127.0.0.1:8137".to_string());

    // 1. Auto-connect: fetch the card and let the negotiator pick a transport the
    //    client compiled in, ranked by client preference. If the card can't be
    //    fetched or negotiated, fall back to a direct JSON-RPC client.
    let transport: Box<dyn Transport> = match connect(&base_url, &default_registry()).await {
        Ok(t) => {
            println!("✅ negotiated transport: {}", t.protocol());
            t
        }
        Err(e) => {
            println!("⚠️  card negotiation failed ({e}); falling back to direct JSON-RPC client");
            Box::new(JsonRpcClient::new(base_url.clone()))
        }
    };

    // 2. Send a message. The agent makes a task of it, and `WhenCreated` has it
    //    answer with the task right away, while it is still at work.
    let hello = Message::user_text("hello".to_string(), "m1".to_string());
    let task = transport
        .send_task_message(None, &hello, None, None, SendCompletion::WhenCreated)
        .await?;
    println!("📨 sent message; task id = {}", task.id);

    // 3. Read the task back.
    let fetched = transport.get_task(&task.id, None).await?;
    println!("📥 get_task → state {:?}", fetched.status.state);

    // 4. Follow the task over SSE. The first event is the task as it is now, live
    //    updates come after it, and the stream ends with the task.
    println!("📡 following the task…");
    let mut stream = transport.subscribe_to_task(&task.id, None, None).await?;
    while let Some(event) = stream.next().await {
        match event?.item {
            StreamItem::Task(t) => println!("   • snapshot: {:?}", t.status.state),
            StreamItem::StatusUpdate(u) => {
                println!("   • status: {:?}", u.status.state);
                for text in u.status.message.parts.iter().filter_map(|p| p.get_text()) {
                    println!("     {text}");
                }
            }
            StreamItem::ArtifactUpdate(_) => println!("   • artifact update"),
        }
    }

    // 5. Send another and cancel it before it is done.
    let again = Message::user_text("never mind".to_string(), "m2".to_string());
    let task = transport
        .send_task_message(None, &again, None, None, SendCompletion::WhenCreated)
        .await?;
    let canceled = transport.cancel_task(&task.id).await?;
    println!("🛑 canceled; final state {:?}", canceled.status.state);

    Ok(())
}
