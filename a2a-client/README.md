# a2a-web-client

A reusable Rust library for building web-based frontends for A2A (Agent-to-Agent) Protocol agents.

It is meant to be part of your own web application, not an application of its own. The crate is
`a2a-web-client`, and the library in it is `a2a_client`.

## Features

- 🔌 **One client for any agent** - It reads the agent's card and speaks the binding it finds there, ConnectRPC or JSON-RPC 2.0
- 📡 **SSE streaming** - A task's updates for a browser, which go on after a lost connection, with polling for an agent that does not stream
- 🎨 **View models** - What a page shows of a task or a message
- 🧩 **No framework needed** - Only the SSE helpers need Axum, and they are behind a feature flag

## Installation

```bash
cargo add a2a-web-client a2a-rs
```

The examples below also need `axum`, `anyhow`, `uuid` with its `v4` feature, and `tokio` with its
`full` feature.

## Quick start

### Send a message

```rust,no_run
use a2a_client::WebA2AClient;
use a2a_client::utils::formatters::{format_message_content, format_task_state};
use a2a_rs::domain::{Message, SendCompletion, TaskState};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // The agent's card says how to talk to it.
    let client = WebA2AClient::auto_connect("http://localhost:8080").await?;

    // The first argument is the task the message is for. Without one the agent
    // makes a new task. `WhenSettled` waits for the agent to finish it, or to ask
    // for something.
    let message = Message::user_text("Hello, agent!".to_string(), uuid::Uuid::new_v4().to_string());
    let task = client
        .transport
        .send_task_message(None, &message, None, None, SendCompletion::WhenSettled)
        .await?;

    let state = task.status.state.as_known().unwrap_or(TaskState::Unknown);
    println!("{}: {}", task.id, format_task_state(&state));
    println!("{}", format_message_content(&task.status.message.parts));
    Ok(())
}
```

`client.transport` is the `Transport` of `a2a-rs`, with everything the protocol lets a client do:
get, list and cancel tasks, subscribe to one, and set up webhooks.

### Stream a task to a browser

```rust,no_run
use std::sync::Arc;

use a2a_client::{WebA2AClient, components::resume_sse_stream};
use axum::extract::{Path, State};
use axum::{Router, http::HeaderMap, response::IntoResponse, routing::get};

async fn stream(
    State(client): State<Arc<WebA2AClient>>,
    Path(task_id): Path<String>,
    headers: HeaderMap,
) -> impl IntoResponse {
    resume_sse_stream(client, task_id, &headers)
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let client = Arc::new(WebA2AClient::auto_connect("http://localhost:8080").await?);
    let app = Router::new()
        .route("/stream/{task_id}", get(stream))
        .with_state(client);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:3000").await?;
    axum::serve(listener, app).await?;
    Ok(())
}
```

The page opens `new EventSource("/stream/" + taskId)` and listens for these events, each with JSON
for its data:

| Event | Data |
|---|---|
| `task-update` | The task. The first event is one, with where the task stands. |
| `task-status` | A status update. |
| `artifact` | An artifact, or a piece of one if `append` is true. |
| `task-error` | `code` and `message` of why nothing more can be said about the task. |

There are two things for the page to get right:

- **Close the `EventSource` when the task has ended, or after a `task-error`.** The browser takes the
  end of the stream for a lost connection and opens it again.
- **Show what an agent says as text**, with `textContent` and not `innerHTML`. That goes for the
  names of its artifacts too.

[`examples/sse_streaming_index.html`](examples/sse_streaming_index.html) is a page that does both.

## What is in it

### `WebA2AClient`

- `auto_connect(url)` asks the agent's card for the transport. `auto_connect_with(url, &config)`
  does so with credentials and a timeout.
- `new_http(url)` speaks ConnectRPC without asking.
- `follow(task_id, last_event_id, policy)` is a stream of what happens to a task until it is over. It
  subscribes, goes on after a lost connection, and reads the task every two seconds if the agent
  does not let anyone subscribe. The SSE helpers are built on it.
- `subscribe_resilient(task_id, policy)` is the subscription with its reconnects, and
  `subscribe(task_id)` is a single one.

`AppState` holds a client and an optional webhook token, to share among the handlers of an
application.

### `components`

- `resume_sse_stream(client, task_id, &headers)` streams a task to a browser as above.
  `create_sse_stream(client, task_id)` does the same without a look at the headers, so a browser
  that lost its connection starts over.
- `TaskView::from_task(task)` is a task for a list: its id, its state, how many messages it has, and
  the start of the last one.
- `MessageView::from_message(message)` is a message for a conversation: its id, who said it, and its
  text.

### `utils::formatters`

`format_task_state`, `format_message_content` and `truncate_preview` turn the protocol's types into
text for people.

## Feature flags

- `axum-components` (default): the SSE helpers, which need Axum.

```bash
cargo add a2a-web-client --no-default-features    # without Axum
```

## Examples

Both take the address of an agent. `a2a-rs` has one that repeats what it is told:

```bash
cargo run -p a2a-rs --example jsonrpc_server --features jsonrpc-server

# Send it a message.
cargo run -p a2a-web-client --example basic_client -- http://localhost:8137

# Talk to it on a web page, at http://localhost:3000.
cargo run -p a2a-web-client --example sse_streaming -- http://localhost:8137
```

## Contributing

This library is part of the [a2a-rs](../README.md) workspace. Contributions are welcome! See the
workspace [TODO.md](../TODO.md) for open and deferred work.

## License

MIT

## See also

- [a2a-rs](../a2a-rs) - Core A2A protocol implementation
- [korps](https://github.com/EmilLindfors/korps) - Declarative agent framework (separate repo)
- [A2A Protocol](https://a2a-protocol.org) - The protocol's own documentation
