# a2a-rs

[![Crates.io](https://img.shields.io/crates/v/a2a-rs.svg)](https://crates.io/crates/a2a-rs)
[![Documentation](https://docs.rs/a2a-rs/badge.svg)](https://docs.rs/a2a-rs)
[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](https://opensource.org/licenses/MIT)

The [Agent2Agent (A2A) protocol](https://a2a-protocol.org/) 1.0 in Rust: its types, a client, a
server, and the storage behind them.

- **Client and server** for JSON-RPC 2.0, gRPC and ConnectRPC, and a server for HTTP+JSON
- **Streaming** that resumes without a gap, and webhooks with retries
- **Authentication** by bearer token, API key, JWT, OAuth2 introspection and OpenID Connect
- **Storage** in memory, SQLite or PostgreSQL
- **Ports and adapters**: storage, streaming, webhooks and authentication are traits, and an agent's
  own logic knows none of them

## Talk to an agent

```bash
cargo add a2a-rs --features http-client,jsonrpc-client
cargo add tokio --features full
```

```rust,no_run
use a2a_rs::domain::SendCompletion;
use a2a_rs::{Message, auto_connect};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // The agent's card says which transport it speaks.
    let agent = auto_connect("http://127.0.0.1:8080").await?;

    // Without a task id the agent makes a new task. `WhenSettled` waits until it
    // has finished the task or needs something for it.
    let message = Message::user_text("hello, agent".to_string(), "message-1".to_string());
    let task = agent
        .send_task_message(None, &message, None, None, SendCompletion::WhenSettled)
        .await?;

    println!("task {} is {:?}", task.id, task.status.state);
    for part in &task.status.message.parts {
        println!("{}", part.get_text().unwrap_or_default());
    }
    Ok(())
}
```

`agent` is a `Transport`, which also gets, lists and cancels tasks, subscribes to them and sets up
webhooks. `RetryingTransport` wraps one so that a subscription goes on after a lost connection.

## Build an agent

```bash
cargo add a2a-rs --features http-server
cargo add async-trait
cargo add tokio --features full
cargo add uuid --features v4
```

```rust,no_run
use a2a_rs::adapter::business::{Responder, ResponderMessageHandler};
use a2a_rs::adapter::{
    ConnectRpcAdapter, HttpServer, InMemoryStreamingHandler, InMemoryTaskStorage, SimpleAgentInfo,
};
use a2a_rs::domain::{A2AError, Message, Task, TaskState};

/// The agent: reply with the message in capitals, and finish the task.
struct Shout;

#[async_trait::async_trait]
impl Responder for Shout {
    async fn respond(
        &self,
        message: &Message,
        _task: &Task,
    ) -> Result<(Message, TaskState), A2AError> {
        let text: Vec<&str> = message.parts.iter().filter_map(|p| p.get_text()).collect();
        let louder = text.join(" ").to_uppercase();
        let reply = Message::agent_text(louder, uuid::Uuid::new_v4().to_string());
        Ok((reply, TaskState::Completed))
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let storage = InMemoryTaskStorage::new();
    let streaming = InMemoryStreamingHandler::new();
    let handler = ResponderMessageHandler::new(
        storage.clone(),
        streaming.clone(),
        storage.push_notifier(),
        Shout,
    );

    let card = SimpleAgentInfo::new("shout".to_string(), "http://127.0.0.1:8080".to_string())
        .with_description("Repeats what you say, louder".to_string())
        .with_streaming();
    let processor = ConnectRpcAdapter::new(handler, storage.clone(), storage.clone(), card.clone())
        .with_streaming_handler(streaming)
        .with_push_notifier(storage.push_notifier());

    // Open to whoever can reach it, which is this machine only. `with_auth` takes an
    // authenticator, and an agent that listens on a network needs one.
    HttpServer::new(processor, card, "127.0.0.1:8080".to_string())
        .start()
        .await?;
    Ok(())
}
```

`ResponderMessageHandler` keeps the task: it creates it, appends to its history and announces every
change to subscribers and webhooks. An agent that reports progress or makes artifacts implements
`AsyncMessageHandler` instead of `Responder`.

### For clients of other SDKs

`HttpServer` speaks ConnectRPC, which other SDKs do not, and gRPC at the same address. Agents list
gRPC on the card with `SimpleAgentInfo::add_interface`. For JSON-RPC 2.0 and HTTP+JSON there are the
Axum routers `jsonrpc_router` and `rest_router`, as in
[`jsonrpc_server.rs`](https://github.com/EmilLindfors/a2a-rs/blob/master/a2a-rs/examples/jsonrpc_server.rs).

### Before strangers can reach it

- **Name an authenticator.** Without one, anyone who reaches the agent can use it and read every
  task. `HttpServer::with_auth` takes a `BearerTokenAuthenticator` or `ApiKeyAuthenticator`, and with
  the `auth` feature a `JwtAuthenticator`, `OAuth2Authenticator` or `OpenIdConnectAuthenticator`.
  `with_auth` in `a2a_rs::adapter` puts any of them in front of the JSON-RPC and REST routers.
  Each caller then has its own tasks, and is told of another's that there is no such task.
- **Leave the webhooks as they are.** A client names the address of its webhooks, and it is the agent
  that calls it. Only public addresses are called. `HttpPushNotificationSender::any_address` lifts
  that, for development against `localhost` and for agents that share a network.

## Storage

`InMemoryTaskStorage` forgets everything when the process ends. `SqlxTaskStorage` takes its place
and keeps tasks, history, artifacts, webhooks and conversations in SQLite or PostgreSQL. See
[SQLx storage](https://github.com/EmilLindfors/a2a-rs/blob/master/a2a-rs/docs/SQLx_Storage.md).

## Feature flags

The default is `server` and `tracing`. Every feature builds on its own.

| Feature | What it adds |
|---|---|
| `server` | Server ports, `TaskService`, in-memory storage and streaming |
| `tracing` | Structured logging via `tracing` |
| `client` | Client ports, without a transport |
| `http-client` | ConnectRPC and gRPC client (`HttpClient`) |
| `jsonrpc-client` | JSON-RPC 2.0 client (`JsonRpcClient`) |
| `http-server` | ConnectRPC and gRPC server on Axum (`HttpServer`) |
| `jsonrpc-server` | JSON-RPC 2.0 and HTTP+JSON routers (`jsonrpc_router`, `rest_router`) |
| `auth` | JWT, OAuth2 and OpenID Connect authenticators |
| `sqlite`, `postgres` | SQLx task storage. With both, the URL decides |
| `full` | All of the above |

## Spec compliance

`a2a-rs` implements A2A 1.0, and agents and clients of other SDKs work with it. What has been run
against which SDK is in the
[`a2acli` README](https://github.com/EmilLindfors/a2a-rs/blob/master/a2a-cli/README.md#what-has-been-crossed).

Two things go beyond the specification, and a client that does not know them never notices:

- **ConnectRPC** is a transport of its own, listed on the card as `CONNECTRPC`. Two `a2a-rs` peers
  prefer it.
- **A stream resumes where it broke off** when the client sends `Last-Event-ID`. The specification
  has a client subscribe again and start from the task as it is by then.

Where it differs:

- A message may name a task that does not exist, and the agent makes one with that id. The
  specification lets only the agent choose ids (§3.4.2).
- A request without an `A2A-Version` header is read as 1.0. The specification has a server read it
  as 0.3 (§3.6.2).
- A message to a finished task reaches the agent, which decides what to do with it. The specification
  has it refused with `UnsupportedOperationError` (§3.1.1).
- An extension that the card marks as `required` is not enforced, and webhooks are taken even if the
  card does not say that the agent sends them.
- Agent card signatures and mTLS can be described on a card. Signing, verifying and client
  certificates are up to you.
- The REST paths that start with a tenant are not served.

## Examples

| Example | What it shows |
|---|---|
| [`quickstart`](https://github.com/EmilLindfors/a2a-rs/blob/master/a2a-rs/examples/quickstart.rs) | The agent above, and a client that calls it |
| [`http_client_server`](https://github.com/EmilLindfors/a2a-rs/blob/master/a2a-rs/examples/http_client_server.rs) | Bearer authentication over ConnectRPC |
| [`jsonrpc_server`](https://github.com/EmilLindfors/a2a-rs/blob/master/a2a-rs/examples/jsonrpc_server.rs), [`jsonrpc_client`](https://github.com/EmilLindfors/a2a-rs/blob/master/a2a-rs/examples/jsonrpc_client.rs) | JSON-RPC and HTTP+JSON, for any SDK |
| [`sqlx_storage_demo`](https://github.com/EmilLindfors/a2a-rs/blob/master/a2a-rs/examples/sqlx_storage_demo.rs), [`storage_comparison`](https://github.com/EmilLindfors/a2a-rs/blob/master/a2a-rs/examples/storage_comparison.rs) | Tasks in a database |
| [`builder_patterns`](https://github.com/EmilLindfors/a2a-rs/blob/master/a2a-rs/examples/builder_patterns.rs) | Building messages and tasks |
| [`v03_security_example`](https://github.com/EmilLindfors/a2a-rs/blob/master/a2a-rs/examples/v03_security_example.rs) | Security schemes on an agent card |

Run one from a clone of the repository:

```bash
cargo run -p a2a-rs --example quickstart --features full
```

## License

[MIT](LICENSE)
