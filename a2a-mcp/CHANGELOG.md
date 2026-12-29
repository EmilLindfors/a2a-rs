# Changelog

All notable changes to this crate will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.12.0](https://github.com/EmilLindfors/a2a-rs/compare/a2a-mcp-v0.11.6...a2a-mcp-v0.12.0) - 2026-12-29

### Fixed

- *(a2a-mcp)* Each user of a shared bridge reaches only their own tasks

## [0.11.6](https://github.com/EmilLindfors/a2a-rs/compare/a2a-mcp-v0.11.5...a2a-mcp-v0.11.6) - 2026-12-29

### Documentation

- Say what a server does not do for a handler

### Fixed

- *(a2a-mcp)* What a server says is part of the A2A conversation
- *(a2a-mcp)* A tool that fails as a task has a result that says so
- *(a2a-mcp)* Do not ask the A2A side again what it has answered
- *(a2a-mcp)* Each question of a task has a key of its own
- *(a2a-mcp)* Ask a 2026-07-28 client what the agent needs
- *(a2a-mcp)* A tool call does not wait for what the agent has already said
- *(a2a-mcp)* A tool call its client gives up stops the agent
- *(a2a-mcp)* A typed tool that becomes a task keeps its structured result
- *(a2a-mcp)* A tool's answer is what the agent said, not the question
- *(a2a-rs)* A handler's checks and changes to a message are made

### Other

- Merge branch 'master' into claude/laughing-archimedes-f7e3qd
- Drop dependencies that nothing uses
- *(a2a-mcp)* Watch a long tool call on the paused clock

## [0.11.5](https://github.com/EmilLindfors/a2a-rs/compare/a2a-mcp-v0.11.4...a2a-mcp-v0.11.5) - 2026-12-19

### Added

- *(a2a-mcp)* A host can make the ids of the tasks a bridge starts

### Documentation

- *(a2a-mcp)* The skill id is advisory, and a task stays with its skill

### Fixed

- *(a2a-mcp)* Take up every task that waits, and none that does not
- *(a2a-mcp)* A task in flight stays with the skill that started it
- *(a2a-mcp)* An MCP call tells the agent which skill it was for

### Other

- *(a2a-mcp)* Check the skill id key against every MCP envelope

## [0.11.4](https://github.com/EmilLindfors/a2a-rs/compare/a2a-mcp-v0.11.3...a2a-mcp-v0.11.4) - 2026-12-02

### Fixed

- *(a2a-mcp)* Build against rmcp 3.12

### Other

- *(deps)* Base64 0.23, bon 3, webpki-roots 1.0, criterion 0.8

## [0.11.3](https://github.com/EmilLindfors/a2a-rs/compare/a2a-mcp-v0.11.2...a2a-mcp-v0.11.3) - 2026-10-20

### Other

- Updated the following local packages: a2a-llm

## [0.11.2](https://github.com/EmilLindfors/a2a-rs/compare/a2a-mcp-v0.11.1...a2a-mcp-v0.11.2) - 2026-10-19

### Added

- *(a2a-mcp)* A conversation over the bridge is a handle the model carries

## [0.11.1](https://github.com/EmilLindfors/a2a-rs/compare/a2a-mcp-v0.11.0...a2a-mcp-v0.11.1) - 2026-10-15

### Fixed

- *(a2a-mcp)* Rmcp 3.5, and serve() still asks for a revision with an initialize handshake

## [0.11.0](https://github.com/EmilLindfors/a2a-rs/compare/a2a-mcp-v0.10.2...a2a-mcp-v0.11.0) - 2026-09-23

### Fixed

- *(a2a-rs)* Connectrpc 0.9.1 and buffa 0.9.2, past RUSTSEC-2026-0304

## [0.10.2](https://github.com/EmilLindfors/a2a-rs/compare/a2a-mcp-v0.10.1...a2a-mcp-v0.10.2) - 2026-09-07

### Added

- *(a2a-mcp)* A question a server asks mid-call reaches the A2A side
- *(a2a-mcp)* A slow agent behind the bridge is a task, not a blocked call

## [0.10.1](https://github.com/EmilLindfors/a2a-rs/compare/a2a-mcp-v0.10.0...a2a-mcp-v0.10.1) - 2026-09-07

### Added

- *(a2a-mcp)* A tool call the server made a task of is one A2A task
- *(a2a-mcp)* File parts survive the bridge
- *(a2a-mcp)* A server's question pauses the task, and the next message answers it

## [0.10.0](https://github.com/EmilLindfors/a2a-rs/compare/a2a-mcp-v0.9.0...a2a-mcp-v0.10.0) - 2026-09-05

### Added

- A2a-mcp on rmcp 3.2, MCP 2026-07-28

## [0.9.0](https://github.com/EmilLindfors/a2a-rs/compare/a2a-mcp-v0.8.1...a2a-mcp-v0.9.0) - 2026-09-04

### Added

- MCP for a data server — typed tools, resources, elicitation, names

## [0.8.1](https://github.com/EmilLindfors/a2a-rs/compare/a2a-mcp-v0.8.0...a2a-mcp-v0.8.1) - 2026-09-03

### Documentation

- A release-plz release with only skipped commits writes a release entry

## [0.8.0](https://github.com/EmilLindfors/a2a-rs/compare/a2a-mcp-v0.7.2...a2a-mcp-v0.8.0) - 2026-09-03

### Changed

- The context id is called context_id on the client port

### Fixed

- A bridged skill's tool name is a function name, and a call resolves by it

## [0.7.2](https://github.com/EmilLindfors/a2a-rs/compare/a2a-mcp-v0.7.1...a2a-mcp-v0.7.2) - 2026-09-01

### Other

- Updated the following local packages: a2a-llm (0.3 -> 0.4)
- Updated the following local packages: a2a-rs (0.8.2 -> 0.8.3)

## [0.7.1](https://github.com/EmilLindfors/a2a-rs/compare/a2a-mcp-v0.7.0...a2a-mcp-v0.7.1) - 2026-08-31

### Other

- Updated the following local packages: a2a-llm (0.2 -> 0.3)
- Updated the following local packages: a2a-rs (0.8.0 -> 0.8.2)

## [0.7.0](https://github.com/EmilLindfors/a2a-rs/compare/a2a-mcp-v0.6.1...a2a-mcp-v0.7.0) - 2026-08-25

### Fixed

- Require tags on every skill
- Accept SendMessage with no task id ([#51](https://github.com/EmilLindfors/a2a-rs/pull/51))

## [0.6.1](https://github.com/EmilLindfors/a2a-rs/compare/a2a-mcp-v0.6.0...a2a-mcp-v0.6.1) - 2026-08-18

### Changed

- Split the workspace along protocol vs platform

## [0.6.0](https://github.com/EmilLindfors/a2a-rs/compare/a2a-mcp-v0.5.0...a2a-mcp-v0.6.0) - 2026-08-15

### Added

- *(a2a-rs)* Carry the authenticated caller to the message handler

## [0.5.0](https://github.com/EmilLindfors/a2a-rs/compare/a2a-mcp-v0.4.1...a2a-mcp-v0.5.0) - 2026-07-31

### Added

- *(a2a-agents)* Close out the pre-release CLI audit

### Fixed

- *(a2a-rs)* Honour `return_immediately` on `SendMessage`

### Build

- Raise the minimum supported Rust version to 1.96

## [0.4.0](https://github.com/EmilLindfors/a2a-rs/compare/a2a-mcp-v0.3.0...a2a-mcp-v0.4.0) - 2026-06-05

### Added

- *(0.4)* Finish mcp-client framework integration + a2a-mcp edition 2024
- *(a2a-agents)* MCP server over Streamable HTTP transport

### Documentation

- Doc-comment audit, add ROADMAP, retire stale planning docs

### Feat

- *(a2a-rs)* Client Transport port + JSON-RPC 2.0 client + card negotiation

### Refactor

- *(a2a-rs)* Split streaming & push out of storage adapters (Phase 4 final)

## [0.3.0](https://github.com/EmilLindfors/a2a-rs/compare/a2a-mcp-v0.1.0...a2a-mcp-v0.3.0) - 2026-05-27

### Changed - Breaking

- **`McpToA2ABridge` tool-call wire format replaced.** The bridge no longer
  detects tool calls by scanning `Message.parts` for a `Text` part starting
  with `TOOL_CALL: <name>`. It now reads a typed [`McpToolCall`] envelope
  from `Message.metadata` under the key `a2a_rs_tool_call` (exported as
  `MCP_TOOL_CALL_METADATA_KEY`). The `parts` vector is no longer inspected
  for routing and is free for any display/logging payload.

  Migration: replace ad-hoc message construction with
  `create_tool_call_message(name, args)` or `attach_tool_call(&mut msg, name, args)`.
  Messages built with the previous `TOOL_CALL:` text prefix are now treated as
  ordinary text and forwarded to the inner `AsyncMessageHandler` unchanged.

  ```rust
  // Before
  let msg = Message::builder()
      .role(Role::User)
      .parts(vec![
          Part::Text { text: "TOOL_CALL: add".into(), metadata: None },
          Part::Data { data: data_map, metadata: None },
      ])
      .message_id(id)
      .build();

  // After
  let msg = a2a_mcp::create_tool_call_message("add", json!({"a": 5, "b": 7}));
  ```

- **`AgentToMcpBridge::new` signature simplified.** The redundant
  `agent_url: String` parameter has been removed; the bridge now derives its
  MCP tool-name namespace from `agent_card.url`. For the rare cases where the
  namespace should differ from the advertised URL (e.g. tunnels, reverse
  proxies), use the new `AgentToMcpBridge::with_namespace(client, card, namespace)`
  constructor.

  ```rust
  // Before
  let bridge = AgentToMcpBridge::new(client, card, "https://...".to_string());

  // After
  let bridge = AgentToMcpBridge::new(client, card);
  // Or, with explicit namespace:
  let bridge = AgentToMcpBridge::with_namespace(client, card, "internal-alias".into());
  ```

### Added

- **MCP prompts ↔ A2A skills mapping for `McpToA2ABridge`**:
  - Automatically query downstream MCP prompts via `list_prompts` and expose them as A2A skills.
  - Route prompt calls using a typed `MCP_PROMPT_CALL_METADATA_KEY` (`"a2a_rs_prompt_call"`) envelope in `Message.metadata` to `self.mcp_peer.get_prompt`.
  - Convert `PromptMessage`s back to A2A messages.
- **Dynamic Auth Bridging**:
  - Parse `self.agent_card.security_schemes` in `AgentToMcpBridge::get_info` and advertise `"io.modelcontextprotocol/oauth-client-credentials"` extension capability if OAuth2 client credentials scheme is present.
- **Bidirectional Task Cancellation**:
  - Added `cancel_task` to the `BridgeBackend` trait and implemented it for HTTP and WebSocket backends.
  - Implemented `cancel_task` on `AgentToMcpBridge` to support upstream cancellation.
  - Implemented `RequestCancelGuard` in `McpToA2ABridge` to cancel downstream MCP tool/prompt requests if the wrapping A2A task is canceled/dropped.
- **`McpToA2ABridge` Progress Streaming & Token Matching**:
  - Dynamic matching of auto-generated client progress tokens returned by `rmcp` to correctly route downstream progress updates to A2A clients via `streaming_handler`.
- **Task streaming, progress reporting, and client sampling support for `AgentToMcpBridge`**:
  - Support streaming task status, progress updates, and artifacts from the agent back to MCP clients.
  - Implement MCP progress notification support using `progress_token` (retrieved from `RequestContext::meta`).
  - Implement client-driven LLM sampling support: if the streaming task or polling loop transitions to `InputRequired`, the bridge suspends execution, converts the task history and current prompt into sampling messages, requests input from the client peer via `peer.create_message`, and resumes the task with the response.
  - Added polling fallback loop for backends that do not support status streams (e.g. HTTP backends).
- **Public `BridgeBackend` trait & WebSocket Backend**:
  - Re-exported `BridgeBackend` as a public trait to allow custom backend implementations.
  - Implemented `WebSocketBackend` for communication with WebSocket-based agents (enabled via the `"ws-client"` feature).
  - Added `AgentToMcpBridge::with_websocket` and `with_websocket_and_namespace` constructors.
- **In-process backend for `AgentToMcpBridge`.** Two new constructors —
  `AgentToMcpBridge::with_handler(handler, card)` and
  `with_handler_and_namespace(handler, card, namespace)` — call an
  in-process `AsyncMessageHandler` directly instead of dialing the agent
  over HTTP. When the bridge and the wrapped agent live in the same
  process, this skips the loopback HTTP server entirely.

  ```rust
  // HTTP-backed (unchanged) — for agents in another process/host:
  let bridge = AgentToMcpBridge::new(HttpClient::new(url), card);

  // In-process — for agents living in the same process:
  let bridge = AgentToMcpBridge::with_handler(my_handler, card);
  ```

  Covered by `tests/agent_to_mcp_integration.rs::test_in_process_backend_dispatches_to_handler`.
- `McpToolCall` public struct (`{ name, arguments }`) representing the
  tool-call envelope carried in `Message.metadata`.
- `MCP_TOOL_CALL_METADATA_KEY` constant (`"a2a_rs_tool_call"`) — the metadata
  key the bridge looks at.
- `attach_tool_call(&mut Message, name, arguments)` helper for adding a
  tool-call envelope to an existing message without losing its `parts`.
- `AgentToMcpBridge::with_namespace(...)` constructor for explicit
  tool-name namespacing.
- Examples: `a2a_as_mcp_server.rs` (A2A agent exposed as MCP tools),
  `a2a_with_mcp_tools.rs` (A2A handler augmented with MCP tools), and
  `bidirectional_demo.rs` (both bridges in one process: upstream MCP
  client → `AgentToMcpBridge` → A2A HTTP server → `McpToA2ABridge` →
  downstream calculator MCP server).

### Documentation

- The metadata tool-call envelope is now documented in the crate-level
  rustdoc (`lib.rs`) and in `McpToA2ABridge`'s struct docs, including a
  worked example of the on-wire JSON shape.
- Crate-level rustdoc examples in `lib.rs` were promoted from
  `rust,ignore` to compile-checked `no_run` doctests, rewritten against
  the real public API (the previous snippets referenced a non-existent
  `A2AClient`). Doctests are now part of `cargo test --doc -p a2a-mcp`.

## [0.1.0]

### Added

- Initial release: bidirectional bridge between A2A and MCP via `rmcp` 1.7.
- `AgentToMcpBridge` — implements `rmcp::ServerHandler` to expose A2A agent
  skills as MCP tools.
- `McpToA2ABridge` — wraps an `AsyncMessageHandler` and routes designated
  messages to MCP tools on an underlying MCP server.
- Converters: `MessageConverter`, `SkillToolConverter`, `TaskResultConverter`.
- Error type `A2aMcpError` with bidirectional conversion to/from A2A and MCP
  error families.
