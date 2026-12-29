# A2A-RMCP Integration

A bridge between Agent-to-Agent (A2A) protocol and Rusty Model Context Protocol (RMCP)

## Overview

This crate provides integration between the A2A protocol and RMCP, enabling bidirectional communication between these protocols. It follows a bridge pattern with adapter layers for message conversion and protocol translation.

## Key Features

- Use A2A agents as RMCP tools
- Expose RMCP tools as A2A agents
- Bidirectional message conversion
- State management across protocols

## Examples

Both run end-to-end with no external setup — they wire up the A2A and MCP
sides in-process over an in-memory duplex transport.

- `cargo run --example a2a_as_mcp_server -p a2a-mcp` — spins up a tiny A2A
  HTTP agent, bridges it with `AgentToMcpBridge`, and demonstrates an MCP
  client listing and calling its tools.
- `cargo run --example a2a_with_mcp_tools -p a2a-mcp` — wraps an A2A handler
  with `McpToA2ABridge` so `TOOL_CALL: <name>` messages get routed to an
  in-process MCP server.

## Architecture

```mermaid
flowchart TD
    subgraph A2A[A2A Protocol]
        A2AAgent[A2A Agent]
        A2AClient[A2A Client]
    end

    subgraph Bridge[a2a-mcp Bridge]
        A2AMCPBridge[AgentToMcpBridge\n(A2A Agent as MCP Server)]
        MCPA2ABridge[McpToA2ABridge\n(MCP Server as A2A Agent)]
        
        A2AMCPBridge <--> |MessageConverter| Converters
        MCPA2ABridge <--> |MessageConverter| Converters
    end

    subgraph MCP[MCP Protocol]
        MCPClient[MCP Client]
        MCPServer[MCP Server]
    end

    A2AAgent <--> |A2A Messages| A2AMCPBridge
    A2AMCPBridge <--> |MCP JSON-RPC| MCPClient
    
    A2AClient <--> |A2A Messages| MCPA2ABridge
    MCPA2ABridge <--> |MCP JSON-RPC| MCPServer
```

## Skill schema extension v1

An A2A `AgentSkill` has no input schema, output schema, title or effect
hints, and an MCP tool has all four. Without them a skill served as a tool
takes one `message` string, and a tool served as a skill loses its type.
The gap is closed by an `AgentExtension` on the card, because
`AgentSkill` has no metadata field and extensions are the one place the spec
leaves for this.

The extension's `uri` is the address of this section:

```
https://github.com/EmilLindfors/a2a-rs/blob/master/a2a-mcp/README.md#skill-schema-extension-v1
```

`required` is `false`. A client that does not read the extension still
talks to the agent, one string at a time. `params` is keyed by skill id:

```json
{
  "uri": "https://github.com/EmilLindfors/a2a-rs/blob/master/a2a-mcp/README.md#skill-schema-extension-v1",
  "required": false,
  "params": {
    "skills": {
      "query": {
        "inputSchema": {
          "type": "object",
          "properties": {
            "view": { "type": "string", "enum": ["harvest", "feed"] },
            "year": { "type": "integer" }
          },
          "required": ["view"]
        },
        "outputSchema": { "type": "object" },
        "title": "Query a view",
        "annotations": { "readOnly": true, "openWorld": false }
      }
    }
  }
}
```

Every field of a skill's entry is optional. `annotations` uses `a2a-llm`'s
`ToolAnnotations` names: `readOnly`, `destructive`, `idempotent`,
`openWorld`. In Rust, `SkillSchemas::to_extension` builds the extension and
`SkillSchemas::from_card` reads it.

What the bridges do with it:

- `AgentToMcpBridge` serves a skill with an `inputSchema` as a tool whose
  input schema is that schema, with optional `task_id` and `context_id`
  string properties added unless the schema declares them. A suspended task
  is continued by calling again with the `task_id` from the result. The
  `outputSchema`, `title` and `annotations` go on the tool as they are.
- A call to a typed tool reaches the agent as one data part holding the
  arguments, without `task_id` or `context_id`. An untyped skill still gets
  a text part.
- With an `outputSchema`, a single data part in the agent's final message
  (or in its single artifact) becomes the tool result's `structuredContent`
  beside the text. The value is not validated against the schema.
- `McpToA2ABridge::agent_skills` produces skills and the extension from a
  server's tools, so a typed tool round-trips through both bridges.

Tool names are `{namespace}_{skill id}`, where the namespace is the agent's
`name` lowercased and reduced to `[a-z0-9_]`, prefixed with `agent_` when it
does not start with a letter. Gemini caps a function name at 64 characters;
a long name is shortened with `AgentToMcpBridge::with_namespace`.

## Which skill a call is for

A card with several skills serves several MCP tools. The message alone does
not always say which one was called, so `AgentToMcpBridge` puts the skill's id
from the card in every A2A message it sends to the agent, under
`Message.metadata[SKILL_ID_METADATA_KEY]` (`"a2a_rs_skill_id"`) as a JSON
string:

```json
{ "a2a_rs_skill_id": "refund" }
```

This covers a `tools/call`, a `prompts/get`, and the answer to a question a
task stopped on — from an elicitation and from `tasks/update` — so the answer
carries the id of the call that asked it. Because it rides in `Message`
metadata it reaches an agent over HTTP as well as in-process.

`Message.metadata` is set by the sender and is not authenticated: an agent
reachable directly over A2A can be sent any value under this key. Treat the
id as advisory — which tool the bridge handled the call for — not as an
authorization check.

The key is its own, not `MCP_TOOL_CALL_METADATA_KEY`: a message carrying that
key is an MCP tool call to `McpToA2ABridge`, which would run it instead of
handing it to the agent inside. An agent handler reads the id from the
incoming message's metadata:

```rust
use a2a_mcp::SKILL_ID_METADATA_KEY;

fn skill_id_of(message: &a2a_rs::domain::Message) -> Option<String> {
    let metadata = message.metadata.as_option()?;
    let metadata = serde_json::to_value(metadata).ok()?;
    metadata
        .get(SKILL_ID_METADATA_KEY)?
        .as_str()
        .map(str::to_string)
}
```

A question is also answered by a bridge that did not start its task, such as
one after a restart, when its backend implements `get_task`. The bridge asks
the backend for the task and reads the skill from the task's messages. A
backend that should not let a caller answer a task returns `None` for it (or
`TaskNotFound`). The in-process backends behind `with_handler` and
`with_handler_and_streaming` do not implement `get_task`, so a new bridge over
one of them cannot read a task it did not start; use `from_backend` with a
backend that can, or an HTTP agent.

## Ids that say where a task is

`tasks/get`, `tasks/cancel`, `tasks/update` and `resources/read` carry a task's
id and nothing else. A host that serves several agents behind one bridge has to
find the agent from the id. `with_task_ids` makes the id of each task a call
starts, from the id of the skill:

```rust,ignore
let bridge = AgentToMcpBridge::from_backend(backend, card, namespace)
    .with_task_ids(|skill_id| format!("{skill_id}.{}", uuid::Uuid::new_v4()));
```

Without it an id is a random UUID. A client can still name an id of its own in
`task_id`, and the backend decides whether to take it. An id is new and
non-empty; an empty or whitespace-only `task_id` names no task.

## Serving several users

A bridge remembers the tasks of its calls, and its clones share them. Each caller
is served from their own part of that, and the agent is told who they are.

Over HTTP the bridge has to know who is calling. It refuses a request from
nobody it can name, with "This server cannot tell who is calling".

- **Users sign in through `a2a_rs::adapter::with_auth`.** Put it around the MCP
  router. The bridge finds the principal by itself.
- **Users sign in some other way.** Name them with `with_callers`, from something
  the host has checked:

  ```rust,ignore
  let bridge = AgentToMcpBridge::with_handler(handler, card).with_callers(|ctx| {
      let request = ctx.extensions.get::<http::request::Parts>()?;
      let user = request.extensions.get::<MyUser>()?;
      Some(AuthPrincipal::new(user.id.clone(), "my-sign-in".to_string()))
  });
  ```

- **There is nobody to tell apart.** Say so with `with_one_caller`. Everybody who
  reaches the bridge can then read and answer every task.

Over stdio, and any transport other than rmcp's HTTP server, everybody that a
bridge and its clones serve is one caller unless `with_callers` names them.

The agent decides what each caller reaches, so it has to be told them apart:

- **In process**, behind `with_handler`, it finds the caller in its
  `RequestContext`, as it does behind an A2A server.
- **Over HTTP** it knows a caller by the credentials they come with.
  `AgentToMcpBridge::new` takes one client, which is one login, and refuses a
  caller with a name. Use `from_backend` with a `PerCallerBackend`, which makes a
  client for each.
- **Behind a `BridgeBackend` of your own**, implement `for_caller`. Without it a
  caller with a name is refused.

## A conversation is a handle

MCP 2026-07-28 has no session, so a conversation is carried by the client.
Every answer ends with a text naming the A2A context it was in:

```text
[To continue this conversation, call this tool again with `context_id`: '…'.]
```

A call that passes that `context_id` goes on in the conversation, with the
history and state the agent keeps for it. A call without one starts a new
conversation. The bridge checks nothing about a named context; the agent
behind it decides what one reaches.

## A long call is a task

A client that declares the `io.modelcontextprotocol/tasks` extension
(SEP-2663) does not block on a slow agent. `AgentToMcpBridge` answers
`tools/call` with the result when the agent is quick, and with a task id when
it is not — the A2A task id, so `tasks/get`, `tasks/update` and `tasks/cancel`
all name the same task on both sides.

- The switch is a grace period, `DEFAULT_TASK_GRACE` (5 seconds), set with
  `with_task_grace_period` or turned off with `without_task_results`. SEP-2663
  has no per-call opt-in, so when to stop blocking is the server's policy.
- Past the grace the call keeps running detached. Each change is a
  `notifications/tasks` carrying the same `DetailedTask` `tasks/get` would
  return.
- The task ends as the call would have. A tool that fails is `completed`, with
  a result whose `isError` is set. A call that the agent does not answer is
  `failed`, with the error, rather than left reading `working`.
- A task that stops to ask something stays `InputRequired`; the bridge does
  not raise an elicitation of its own. `tasks/update` carries the answer,
  which becomes the next A2A message on that task, and driving resumes.
- A task id in flight belongs to the skill that started it. A `tools/call`
  naming it for another skill is refused rather than moving the task, so an
  answer through `tasks/update` carries the asking call's skill id.
- A client that did not declare the extension blocks to the end as before,
  cancel-on-disconnect included, or until the agent needs something.

## An agent that needs something

An agent that stops on `InputRequired` has a question for the user.
`AgentToMcpBridge` asks the user of the MCP client, with a form of one field,
and the answer is the next A2A message on the task. The key of the question in
`inputRequests` is the id of the agent's message, and the answer has to come
under it. How it is asked depends on the client:

- A client that holds the task finds the question in `tasks/get` and answers it
  with `tasks/update`.
- A client that waits for a `tools/call` or a `prompts/get` is sent an
  `elicitation/create` before MCP 2026-07-28. From that revision on the call is
  answered with an `InputRequiredResult`, and the client makes it again with the
  user's answer. rmcp's `call_tool` and `get_prompt` do that by themselves.
- A client that declares no elicitation, or only links, cannot be asked. The call
  returns what the agent says and the `task_id` to go on with, as it does when
  the user declines.

A call that stops on `AuthRequired` returns what the agent says, with the
`task_id`. A form is no place for a credential.

## A question asked mid-call

A server behind `McpToA2ABridge` has two ways to ask the A2A side something. The
`input_required` result shape pauses the task and the next message answers it.
The other is `create_elicitation` on the client while `tools/call` is still
open, and nothing in that request names the call it belongs to — MCP 2026-07-28
has no related-task metadata on a server-to-client request.

`ElicitationRouter` routes it by what can be proved: the calls the bridge has
open. With one open the question is that call's, so the A2A task pauses with
it and the next message answers; the call stays open across that and finishes
with the answer. With two open the question is unknowable, and the router
refuses it with an error naming the count rather than pause the wrong task.

The router is separate from the bridge for the same reason `ProgressDispatcher`
is: the bridge is built *from* a peer, so it cannot be the handler that peer
was served with.

```rust
let router = ElicitationRouter::new();
let client = ProgressClientHandler::new(dispatcher)
    .with_elicitations(router.clone())
    .serve(transport)
    .await?;
let bridge = McpToA2ABridge::new(client.peer().clone(), handler)
    .await?
    .with_elicitation_router(router);
```

A consumer that serves the bridge itself as the client handler needs none of
that; the bridge has its own router.

## Development Status

See the workspace [TODO.md](../TODO.md) for open and deferred work.