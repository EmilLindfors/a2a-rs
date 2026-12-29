# Notes

Decisions and hazards worth not re-deriving. This is the *why* behind work that
is already done — kept out of `CHANGELOG.md` (which records *what* changed, per
release) and out of `TODO.md` (which is open work only).

Add to this when a choice was contested, when a default is load-bearing, or when
something bit us in a way that will bite again.

The declarative-agent platform moved to
[korps](https://github.com/EmilLindfors/korps) on 2026-08-17, and its notes went
with it — the CLI, fleets, the control plane, runtimes, the registry, container
hardening, and the LLM handler's context and tool-calling behaviour are all in
that repo's `NOTES.md` now. A few entries that both repos need are in both.

---

## Direction

**Pre-1.0 with only in-workspace consumers.** Break cleanly and fix call sites in
one PR. No deprecation shims — they are over-engineering at this stage. See
`.claude/skills/api_stability_posture`.

---

## Design rules being applied

**Ports are capabilities, not technologies**, and infrastructure lives in the
platform layer ([korps](https://github.com/EmilLindfors/korps)), never in `a2a-rs`. That is why sandboxing,
registry, and runtime are all in the platform crate. See
`.claude/rules/hexagonal_architecture.md`.

**A rule two adapters both need lives in the domain, not in each of them.**
`cancel`'s eligibility check was copy-pasted into the in-memory and sqlx stores,
and both were wrong the same way (`Working` only). One `TaskState::is_cancelable`
next to `is_terminal` fixes it once and makes the next adapter correct by
default. The general form: when two adapters implement the same port, anything
they must agree on is domain knowledge that leaked, and the duplicate is where
the drift will start.

**A task state is a promise to the client, not a label.** `EchoResponder`
attached its reply and reported `Working`, which reads as "still thinking" to
every conformant A2A client — so they waited forever on an agent that was
finished. Reference implementations get copied and get pointed at by other SDKs'
clients, so a state that is merely *approximately* right there is a bug in every
implementation downstream. The test is whether a caller acting on the state would
be acting correctly; if not, the state is wrong no matter how it is documented.

---

## Choices that had a real alternative

**A pinned provider is a fixed order, not sticky routing.** (2026-10-20)
OpenRouter serves `openai/gpt-6-luna` from eight endpoints: OpenAI's four
tiers, Azure in three regions and Bedrock. Each keeps its own prompt
cache, and from GPT-5.6 on OpenAI bills a cache write at 1.25 times the
input. OpenRouter's sticky routing keeps one conversation on one provider,
but only after a cache hit or with a `session_id`, and for 10 minutes. It
is off once `provider.order` is set. A fixed order also keeps the prefix
every conversation shares, the system prompt and the tools, on one cache.
`ProviderRouting::prefer` allows fallbacks, so an outage costs a cold
cache and not a failed turn. Nothing derives a provider from a model's
name: OpenRouter's slug for a maker's endpoint is not always the maker's
name.

**Which model a request goes to is its reasoning.** (2026-10-20) A
provider is bound to one model, and a request carries its own reasoning.
`ByReasoning` holds two providers and sends a request whose reasoning is
an effort or a budget to the thinking one. `Off` and none go to the plain
one. A host chooses how hard a turn thinks already, so the model follows
from that choice without a second knob per turn.

**The public card is outside the authenticator.** (2026-10-15)
`HttpServer` merges the card and skill routes after the auth layer, as it
merges the open router. A2A has two cards: the public one at the
well-known path, and the extended one a signed-in caller asks for by RPC.
The public card names the security schemes, so a client that cannot read
it cannot learn how to sign in. korps-fleet probes an agent's liveness by
its card, and read every agent behind `[server.auth]` as down while it
served. A server that wants its skills hidden puts them on the extended
card.

**The CI here does not build korps.** (2026-08-25) A downstream canary existed
from 2026-08-18: it checked both repos out as siblings and wrote a
`[patch.crates-io]` so korps built against the PR's source. It is gone, and the
repos stay separate.

It had two failure modes, and they are worth recording because they are what
this kind of canary costs rather than accidents of this one. korps is private
and this repo is public, so cloning it needed a `KORPS_CANARY_TOKEN` secret;
without one the job skipped and reported success, which is a green tick that
means nothing. And when korps dropped its own `[patch.crates-io]` to build from
crates.io, the sibling checkout silently stopped meaning anything — cargo
resolved published `a2a-rs` and the job went green regardless of the PR, for a
week, with nothing saying so.

Both were fixable, and the second was fixed. The reason to remove it anyway is
that it wires a public repo's CI to a private repo's source: a coupling this
repo has nowhere else and does not want, given that the protocol crates are MIT
and korps is not. **Nothing here depends on korps, so nothing here should need
to know korps exists in order to go green.**

The cost is real and is accepted: no automated signal here says when a change
breaks korps. Checking is a manual step and stays one — point korps'
`[patch.crates-io]` at a local checkout of this repo and build, which is one
edit-compile loop. The place that signal belongs is korps' own CI, which builds
this repo's crates by definition.

**The card's URL is dialed, and the caller's is not the fallback.** (2026-09-03)

`auto_connect(base_url)` fetches the card from `base_url` and then sends every
request to the interface URL the card advertises. korps' fleet-wake
falsification found the sharp edge: an agent with a wrong `advertised_url`
fails every delegation, including from a caller that reached its card at the
real address a moment earlier — and the error names only the URL that was
dialed, which the caller never typed.

Two remedies were on the table and both were declined. Letting the caller's
address *win* breaks the legitimate cases: upstream's `helloworld-server`
serves JSON-RPC on a sub-path of the card's origin, and a card served through a
gateway may name an RPC host the gateway does not forward — the card is the
spec's authority on where the agent's interfaces are. Making it the *fallback*
means detecting a connection-level failure on the first request and swapping
the transport underneath the caller, for a mistake whose fix is one line in the
server's config. So the rule stands, and the cost is paid where it is cheap:
`connect_with` compares origins (scheme, host, port — the path is the card's)
at the one moment both URLs are known and logs a warning naming both. The
direct-client fallback is still only for a card that cannot be fetched or
negotiated at all.

**The generated message types are pinned to buffa 0.3's field shapes.**
(2026-09-23)

The generated types are `a2a-rs`'s public domain types, and `buffa` 0.9 changed
two defaults under them. A singular message field became
`MessageField<T, Inline<T>>` instead of `MessageField<T>`, and a map field
became a `HashMap` with the `foldhash` hasher. Taking the defaults would have
broken every consumer that builds a `Task` or an `AgentCard` in a way the
protocol does not see. So `build.rs` sets `pointer_fields` to `Box` and
`map_fields` to `std::collections::HashMap` for every field. That costs one
allocation per set submessage, which is what 0.3 did. `buffa_config` replaces
connectrpc-build's defaults wholesale, so `build.rs` turns `generate_json` back
on itself.

**The A2A error code rides ConnectRPC as a detail, not as the Connect code.**
(2026-09-02)

Connect has sixteen error codes and A2A has its own numbered set, and no table
between them inverts: `MethodNotFound` and `UnsupportedOperation` are both
`Unimplemented`, and "this agent does not do push" has no Connect code at all,
so it went out as `Internal` and came back as a server fault. The adapter had
one table per direction, each with a catch-all, which is the shape that
guarantees the next variant decodes as something else too (#72).

The alternative was more arms in both tables. It fixes the two cases named and
leaves the class: any variant absent from either table is one forgotten arm
from `-32603` again, and nothing makes the two tables agree. So the code does
not go through the Connect code at all. The server attaches the JSON-RPC error
object — the same one the JSON-RPC binding sends — as a Connect error detail,
and the client reads it back through the JSON-RPC table. `connect_wire` holds
both directions for the same reason `jsonrpc_wire` does, and the JSON-RPC
table is now exhaustive over `A2AError`, so a variant added without a code is
a compile error rather than a mislabelled refusal.

The detail's `type` is `a2a_rs.JsonRpcError` with the object in `debug` and no
`value`. Connect names a detail by its protobuf message and carries the message
base64-encoded in `value`; A2A's JSON-RPC error is not a protobuf message and
inventing one for the purpose would be a second definition of the same thing.
The Connect code is still set, to the nearest category, for a client that is
not ours and reads nothing else. That client sees exactly what it saw before;
ours sees the refusal the server made.

**A refused Connect stream is an error behind an `Ok(None)`.** (2026-09-02)

A Connect streaming call answers HTTP 200 before the handler has run, so a
handler that refuses before any stream exists says so in the END_STREAM
envelope, and the client library reports that envelope as an ordinary end of
stream — `message()` returns `Ok(None)` and the error is parked in
`ServerStream::error()` for whoever thinks to ask. Our `unfold` did not, so a
refused subscription and an instantly settled task were the same empty stream
(#71). This is the silence bug the honesty rule exists for: a caller trusting
the stream reported "the peer said nothing" when the truth was "the peer said
no". The read is one line and the hazard is that it is invisible: every other
path through that `unfold` was correct, every test with a working streaming
backend passed, and only a server that refuses shows it. The test that pins it
subscribes against the adapter's default `NoopStreamingHandler`, which is the
configuration that had never been exercised over a socket.

**The stream log is a port, not a field on the streaming handler.** (2026-08-23)

`InMemoryStreamingHandler` owned both halves of streaming: who is listening, and
what has been said. The first is this process's business and a restart may
forget it. The second a resuming client still needs, and forgetting it is what
made ids restart at 1 — handing a reconnecting client ids it had already seen,
for different events.

The alternative was a second streaming-handler adapter that talked to a
database. That would have duplicated the fan-out, because live readers still
need an in-process broadcast channel whichever store the events are in. Making
the log a port instead leaves one fan-out (`StreamingFanout<L>`) and makes
durability a matter of which log it was given.

The id is assigned by the log, inside the insert. A counter in the process
cannot be right across a restart, and reading `MAX(id)` first and binding it
leaves a window where two appends pick the same number; computing it in the
statement means the primary key settles a collision rather than one event
overwriting another.

`task_events` has no foreign key to `tasks`. The two are separate ports and need
not be the same database, and an append rejected because the task row had not
landed yet would drop an event on the one path whose job is not to drop events.
The cost is that nothing reclaims the rows implicitly, so `delete_context` names
the table like every other one it sweeps.

**A replay that cannot cover the gap is dropped, not sent.** (2026-08-23)

A bounded log discards its oldest events, so a client disconnected long enough
asks for a tail that is no longer whole. What is left starts partway through the
gap. Sending it looks like a successful resume and is not: those events are
older than the task snapshot the service sends ahead of the stream, so a status
update re-applies stale state and an artifact update with `append` duplicates
content. `Replay::complete` is what lets the fan-out tell the two cases apart,
and the incomplete one streams live from the snapshot — which is what a client
that never sent `Last-Event-ID` gets, and is coherent.

**A ConnectRPC event id rides in the payload's metadata, and only when asked
for.** (2026-08-23)

The SSE transports carry the per-task event id in the W3C `id:` field, which is
protocol-level and invisible to a client that does not read it. ConnectRPC has
no equivalent: `StreamResponse` is a payload oneof with no room for anything
else, and a per-message value cannot go in a header or a trailer. So the id goes
into `TaskStatusUpdateEvent.metadata` / `TaskArtifactUpdateEvent.metadata` under
`a2a_rs_event_id`.

That is a change to the agent's own metadata bag, not an inert field, so it is
gated on the `a2a-rs-event-ids` request header: a client that does not send it
gets the bytes the spec describes, and our client strips the key before the
event reaches the caller. The alternative — stamp it for everyone — would put a
key nobody wrote into every third-party SDK's view of the payload, and the id is
only useful to a client that knows to look.

The gate cannot be "the client is resuming". Resuming needs the id of the last
event received *before* the disconnect, so ids have to flow from the first
event; a header sent only on reconnect would arrive one connection too late.

The id is a string. `google.protobuf.Struct` numbers are doubles and an event id
is a `u64`, so a number would round past 2^53.

**Conversation memory lives in the protocol, not in the handler.** (2026-08-14)

The alternative was a `HashMap<ContextId, Vec<ChatMessage>>` on `LlmHandler`:
faster, and it keeps the tool-call rounds. It loses on the platform this repo
actually ships. `korps-fleet control-plane` recovers its fleet on startup, so agents get
restarted on purpose — in-process conversation state would reset silently on
every bounce, and would be per-replica the moment anyone runs two. Reconstructing
from `task_history` on each turn keeps the handler stateless, makes sqlx storage
give durable conversations for free, and makes restart and replica behaviour
correct by construction.

The cost is real and accepted: only A2A `Message`s round-trip, so tool-call
rounds are lost between turns. Tool results are the bulk of the tokens and are
re-derivable; the assistant's conclusion from them is in the history.

The design follows Google ADK rather than being invented here. ADK is A2A's
reference companion, and its `Session` *is* `context_id` by construction, so the
mapping is protocol-native: ADK's event log is `task_history`, `Session.state`
is a per-context scratchpad, `MemoryService` is the deferred retrieval tier.
Four invariants are common to ADK, LangGraph checkpointers, and the OpenAI
Responses API, and none of them is worth re-deriving:

1. The log is append-only and never rewritten. Compaction appends a summary and
   advances a watermark.
2. The prompt is a projection, recomputed every turn, never the source of truth.
3. Tool results are evicted before turns are. Anthropic shipped this as
   first-class server-side context editing.
4. Compaction triggers on tokens, not turn count.

**PostgreSQL is one store over two schemas, not two stores.** (2026-08-16)

The alternative was a second adapter, and the evidence against it was already in
the repo: `migrations/` carried `_postgres.sql` files for the first two
migrations and none of the last three. Two copies of a store drift, and the
drifted copy is the one nobody runs.

So the queries are written once and executed through sqlx's `Any` driver, which
picks the backend from the URL at runtime. Three constraints follow, and all of
them are worth knowing before touching this again:

- **The driver decodes text, integers, floats, booleans and bytes, and converts
  a row whole.** A `jsonb` or `timestamptz` column in a result set fails the
  read even if nothing asks for it, which is why the PostgreSQL schema stores
  JSON as `TEXT` and why every query names its columns instead of `SELECT *`.
  Nothing queries into the JSON, so `jsonb` would buy operators nothing.
- **Nothing may execute on a borrowed connection.** sqlx implements `Executor`
  for `&'c mut AnyConnection` at a single lifetime, so a future holding that
  borrow across an await can only be proved `Send` at a concrete lifetime — and
  a caller that spawns asks for every lifetime. `korps-fleet up` puts each agent on a
  `JoinSet`, so the whole construction path stops compiling, reported as
  "implementation of `Executor` is not general enough" at the spawn site, a long
  way from the cause. Execute through `&AnyPool`, always. (Checked against sqlx
  0.9: the impl has the same shape there, and 0.9 costs an `AssertSqlSafe`
  wrapper at every dynamic call site, so it buys nothing here.)
- **`sqlite::memory:` has to be given a name.** An anonymous in-memory database
  gets a fresh one invented per URL *parse*, and this driver parses per
  connection — so a ten-connection pool would be ten empty databases and the
  second query would not see the first one's table. `pooled_url` pins one.

**A status was set when its history row says it was.** (2026-12-25)

`tasks` holds what a task's status is and nothing about when, and `row_to_task`
filled the gap with the clock, so a finished task's status time moved on every
read (#146). Three places could have held it:

- `tasks.updated_at` moves on every write to the row, and keeping an artifact is
  one. It is when the task was last touched, not when it reached this status.
- A `status_timestamp` column would be right for the rows a current build writes
  and wrong for any that 0.12.2 updates beside it. During a rolling deploy that
  build would set the new state and leave the column holding the last one's time.
- The newest `task_history` row is written for every status by every build there
  has been, so old rows and a mixed fleet both read correctly. That is the one.

It holds only while the two rows are written together, so `write_status` is a
transaction and the one place either is written. The cost is one index lookup
per task returned. On PostgreSQL the row takes `statement_timestamp()` rather
than the column's `now()`: `now()` is when the transaction opened, and one that
then waited for the task's row would record a time before the status it replaced.

**A listing reads the status history backwards.** (2026-12-25)

`ListTasks` has to sort by status time and page by cursor, and since the entry
above the status time is on the newest `task_history` row. So the listing starts
there: `task_history` from the newest row down its `timestamp` index, keeping a
row when no later one belongs to the same task, stopping when the page is full.
No migration, and at 100,000 tasks with four statuses each a page takes 0.3 ms
on SQLite and 1 ms on PostgreSQL, however deep. Sorting the tasks took 128 and
20.

Three things that look like they could be simpler:

- **The token holds the time as the store wrote it.** SQLite compares text, and
  a file two builds have written to spells one moment two ways, `…:05` and
  `…:05.000`. A token made from the parsed time returns every task that shares
  the older spelling's second again, on every page after it.
- **SQLite is told which table to read first** once a filter matches more than a
  couple of thousand tasks. It keeps no statistics, takes `status_state = ?` to
  match few rows because the column is indexed, and sorts all of them, which for
  `completed` is most of the store: 530 ms against 0.3. The count the response
  needs anyway is what decides.
- **A task with no history row is given one at startup**, next to the 004
  backfill. The listing would not see it otherwise, and an older build could
  leave one by stopping between its two writes.

**Webhooks are read from the database each time a task has news.** (2026-12-25)

`SqlxTaskStorage` stored webhooks and called them from a copy in memory, which
only the process that set one had. Loading the copy at startup would have fixed
the restart and not the replica, and a copy that expires calls a webhook for a
while after it was deleted, which the specification rules out. So there is no
copy. It costs one read by primary key for every update of every task, next to
the write that made the update.

**A webhook named in a message is set before its task has any news.** (2026-12-25)

The handler creates the task and announces its first update in one go. Setting
the webhook afterwards misses that update, and beforehand there was no task for
the foreign key to find. `TaskService` now creates the task when the store asks
for one, and only then, so a webhook that is refused leaves no task behind. A
handler may no longer read "a message that named no task" as "no task yet",
which is why the port tells it to ask `exists`.

**A webhook's id is its own within its task.** (2026-12-25)

The key was the id alone, and clients choose it. It is `(task_id, id)` since
migration 010. An extra column for the client's id would have let an older build
on the same PostgreSQL database go on setting webhooks, since its upsert says
`ON CONFLICT (id)`. That build would also have been shown an id the client does
not know, and a webhook deleted through it would have stayed, without a word.
Setting one fails there instead, and says so. SQLite's `INSERT OR REPLACE` names
no key and works on either.

**A webhook leads to a public address unless the operator says otherwise.**
(2026-12-25)

The specification asks an agent to refuse webhooks on local and private addresses
(§13.2). For a day that was a sender to choose, because refusing them ends
development against `localhost` and breaks a fleet that shares a machine or a
network. But those who need the refusal are the ones who do not know to ask for
it, and the others find out on the first webhook they set. So the default refuses,
and `HttpPushNotificationSender::any_address` is the one to choose. The port still
takes `http://localhost`, since which addresses may be called is the sender's to
say.

It checks the address in the client's resolver, which hands out the one that is
connected to. A check of the name when the webhook is set is worth little by
itself, since the name's owner can point it somewhere else a minute later. There
are two ways around a resolver. A redirect can name an address outright, and no
sender follows one. A proxy looks names up by itself, and the default uses none.

**Passing against one foreign SDK says little about the next.** (2026-12-25)

`a2acli` passed against upstream's Rust `helloworld-server` in August, and in
December could not make one call to a stock agent on the official Python SDK.
Nothing here had changed. The specification has an agent read a request without
`A2A-Version` as 0.3 (§3.6.2); the Python server does, and the Rust one did not
look. The two servers we had read event streams from both end a line with `\n`,
and the Python one's SSE library ends it with `\r\n`.

So `foreign_agent_test.rs` holds a hand-written agent that does what the Python
SDK does and our own server does not. A client tested only against this crate's
server cannot tell agreeing with the specification from agreeing with itself.

**A timeout is for an answer, and a stream is not one.** (2026-12-25)

`connectrpc` holds a call to its deadline as a whole, streams included, as gRPC
does, and `ClientConfig::with_default_timeout` gives every call one. So neither
client sets a default: a request with one answer brings its timeout along, and a
subscription has to be opened in that time and then has none. It took this long
to be seen because `subscribe_resilient` reconnects, resumes and says nothing.

What the deadline did do was notice a connection that had died without a word.
That is now said as what it is: `subscribe_resilient` subscribes again after five
minutes of silence. It cannot be left to the socket, because `connectrpc`'s client
has no TCP keepalive and no way to ask for it (reqwest, under the JSON-RPC
client, turns it on by itself).

**An answer without a task is a completed task without an id.** (2026-12-25)

`Transport::send_task_message` returns a `Task`, and an agent is free to answer
with a message and make none. An enum would put a second case in front of every
caller, and all of them would do the same with it: show what the agent said. The
`id` stays empty because any other would be made up, and a caller would go and
ask the agent about it.

**Listen first, then read the task.** (2026-12-25)

`subscribe` read the task and then opened its stream. A task that finished in
between was read as working, and its last event went out before anyone was
listening, so the caller waited for an end that had already been announced. The
other order can deliver an update that the task it read already shows, which a
reader has to cope with in any case: a streamed message replays everything since
it was sent after the task it returns. Twice is better than never.

**A subscription that is refused is over, unless the task is.** (2026-12-25)

`subscribe_resilient` treated every failure as a dropped connection. Most
refusals would only be repeated, so they are passed on. One is news instead: an
agent refuses a subscription to a finished task, and a client that has been
following that task is waiting to hear exactly that. So `UnsupportedOperation`
after a disconnect fetches the task and ends the stream with it. On the first
attempt it is passed on, since a caller that subscribes to a finished task has
made a mistake and `Transport::subscribe_to_task` says so too.

**A page asks for a task that is already over, and that is no mistake.** (2026-12-25)

It sends a message, is told the id of the task, and asks for its updates. An agent
that answers at once is done in between. So `WebA2AClient::follow` reads the task
after any refusal, without a look at which one it is. An agent without streaming
refuses, every agent does once the task is over, and the Python SDK's older
handler calls a task unknown that nobody is at work on. How the task stands
settles all three.

It goes on reading until the task has ended. `a2acli` stops when the task has
settled, because it has shown the question by then and exits. A page stays open,
and the answer may come from another one.

Only when the task cannot be read either is there an error, and then it is the
refusal. The page gets its name and code and the log the rest, because an error's
text can hold an address or a path, and a page is where anyone can read it.

**One table of errors, and it is 1.0.1's.** (2026-12-25)

The specification gives each error a JSON-RPC code, a gRPC status and an HTTP
status (§5.4). 1.0.0 made a task that cannot be canceled a 409 and most refusals
`UNIMPLEMENTED`; 1.0.1 made them 400 and `FAILED_PRECONDITION`, and the official
Python SDK followed. A client cannot say which of the two it was written for,
since a patch version does not count in `A2A-Version`, so there is one table to
answer from, and it is the later one.

In it the HTTP status is always the one Connect gives the gRPC status, so
`connect_code` is the whole table and HTTP+JSON reads its statuses there. Six of
the nine errors are then the same 400 `FAILED_PRECONDITION`. What tells them
apart is `ErrorInfo.reason`, and another SDK's client goes by nothing else, so a
reason spelled our own way is an error it does not know.

**gRPC is served without being offered.** (2026-12-25)

`connectrpc` answers gRPC wherever it answers Connect, so an `HttpServer` always
could, and what was missing were the errors: the A2A code travels in a detail of
our own, which no other SDK reads. They carry Google's `ErrorInfo` beside it now.

The card says nothing of it unless the agent does. gRPC needs HTTP/2 from end to
end, and a proxy that speaks HTTP/1.1 to the agent is common. A client that prefers
gRPC would pick the interface and fail where ConnectRPC and JSON-RPC work. Nor
could we fill in the address: the specification's cards give a URL and the Python
SDK's give `host:port`, because that is what its gRPC library takes. The client
reads both.

**A refused stream is a stream with a refusal in it.** (2026-12-25)

A gRPC server that refuses a call before it answers anything may put the status in
the response's headers. `connectrpc` puts the code and the message there and the
details in the trailers, and its client reads the headers and stops. So every
refusal of a subscription lost the one thing that tells `UnsupportedOperation`
from a task that cannot be canceled. `ConnectRpcAdapter` opens the stream and ends
it with the refusal, which puts all of it in the trailers.

**A request that names no version is taken for one in ours.** (2026-12-25)

The specification has a server read it as 0.3 (§3.6.2), and one that speaks only
1.0 would then refuse it. Every release of this crate so far leaves the header
out, as does everyone with a `curl` command, and all of them speak 1.0. Refusing
them would break each deployed client on the day its agent is upgraded, to turn
away 0.3 clients whose method names give them away anyway. It can change once
clients that send the header are what is out there.

**A handler says whether its work outlives the request.** (2026-12-25)

A `Responder` answered inside the request that brought the message, so a client
that timed out took a minute of a model's work with it and left the task
`Working`. The service could spawn every handler and be done with it. But a
dropped call is how some of them learn that nobody is waiting:
`McpToA2ABridge` cancels the MCP server's work then, and keeps no task that
the answer could be written to later. Only the handler knows, so it says so with
`outlives_request`, and one that says nothing is treated as before.

A server that leaves such a call still has to know that there is a task to answer
with. It goes by an update that it heard, or, when it has waited long enough, by
what the store has. An answer straight away would need neither, but the streaming
backend of the service and that of the handler can be two, and then the end of
the task is never heard. A test of ours was wired like that, and it worked.

An error goes to the client if that is still there, and to the task either way.
The official Python SDK does the same.

**A database belongs to one agent.** (2026-08-16)

The schema has no agent column and no tenant column — tasks are keyed by a
caller-supplied id, contexts by a caller-supplied `contextId`, and `contexts`
records an *owner* (the authenticated principal), not an agent. So two agents on
one database share both namespaces: `ListTasks` returns the other's work, and a
`contextId` used against both reads back one mixed transcript. Delegation
produces that `contextId` by itself, which makes it the likely case rather than
the perverse one.

Hence one SQLite file per agent, or one PostgreSQL *database* per agent — a
fleet may share a server, not a database — and `fleet_conflicts` reports two
members pointing at the same URL alongside the port and id clashes. What
PostgreSQL buys today is durability across a restart onto another host, and
several instances of *one* agent behind one address. Sharing a database between
different agents is the multi-tenancy item in korps' backlog, not a configuration.

**Migrations take a lock because a fleet starts at once.** (2026-08-16)

A shared database is the reason to run PostgreSQL, so several agents migrating
concurrently is the normal case, not an edge one. Concurrent `CREATE TABLE IF
NOT EXISTS` on related tables does not no-op: it deadlocks, or the loser fails on
the catalog's unique index. This was observed, not predicted — nine concurrent
test processes made four tests flaky before the lock existed.

The lock is `pg_advisory_lock`, and it needs a session to live in. Since nothing
may hold a borrowed connection (above), the session is a *pool of one*, opened
just for the migrations and closed after — closing it releases the lock, so
there is no unlock statement to get wrong on the error path. Behind that, each
migration file is retried once on the duplicate-object and deadlock SQLSTATEs,
which covers the database being migrated by a process that holds no lock.

**OAuth2 identity comes from introspection, and there is no fallback.** (2026-08-16)

`OAuth2Authenticator` had no way to validate an opaque token, so it matched
against a list korps never filled — an agent that rejected every request —
and named the caller `oauth2:{access_token}`, which changes on refresh. RFC 7662
introspection fixes both at once: the server says whether the token is live and
returns `sub`.

A response that names no subject is an **error**. Falling back to the token there
would put the credential back in the principal id, silently, on exactly the
server that gave us nothing better — and everything an agent keys on the caller
(a conversation, a quota) would start over at the next refresh without anything
saying so. `client_id` is accepted as the subject for a client-credentials token,
because that token genuinely has no end user and the client is a stable identity.

The static token list stays for tests and is ignored once introspection is
configured: a list cannot know about a revocation, which is what introspection
is for. And `AgentConfig::validate` refuses an OAuth2 block without an
`introspection_url` rather than warning: an agent that binds its port, serves a
card and refuses every request is the same silent-wrong as the echo fallback for
an unknown handler, and the same answer applies — fail the config, name the key.

(2026-12-21) Every member of the introspection response the struct has no field
for is kept on the principal as its JSON, as `JwtAuthenticator` keeps a token's
other claims. So a string member is quoted and an array is an array, while
`scope`, `client_id` and `exp` stay plain. `active` and `sub` are not
attributes, and `username` is only a fallback for the subject when `sub` is
absent — with `sub` present it is not kept. A server's own claim, such as
`groups`, is what a resource server decides what the caller may do from.

**The middleware reads what the authenticator says it takes.** (2026-08-29)

`AuthState::new` derives its `AuthContextExtractor` from
`authenticator.security_scheme()` rather than assuming a bearer header. The
alternative — a constructor taking extractors, or a defaulted trait method —
was rejected for the reason the honesty rule gives: a default extractor is a
guess about a credential, and the guess was wrong for three of the five
authenticators shipped here. It was not a gap anyone could see from either
side alone, because each half was right: the extractor produced a valid bearer
context, the authenticator correctly refused a scheme that was not its own, and
the server answered 401 to every request.

The scheme is already the value that goes on the agent card, so this makes the
card and the middleware one description instead of two. A new authenticator
gets its extraction from the scheme it declares, and cannot be added in a state
where it authenticates nobody.

Headers only. An API key in a query parameter is a credential in every access
log and referrer, and the middleware does not read one; `with_extractors` is
the escape hatch for an embedder who has decided otherwise.

Amended 2026-12-25: a key is read from where the scheme says it is, a cookie and
the query included. `with_extractors` was in a private module, so nobody could
use the hatch, and `ApiKeyAuthenticator::cookie` and `::query` put a card up that
says where the key goes over a server that did not look there. That is the
failure this note is about. Whoever calls `query` has decided, and its
documentation says what a key in a URL costs. The query is read for a scheme that
says `query` and for no other, because `OAuth2Extractor` finds an `access_token`
there. An HTTP scheme is read by its name, so an embedder's authenticator for
Basic can be reached, and `none`, which `NoopAuthenticator` declares, asks for
nothing.

**A claim that is required has to be there.** (2026-12-25)

`jsonwebtoken` compares a token's `iss` and `aud` with the values it is given, if
the token has them. A token without them passes unless `required_spec_claims`
names them as well, and `nbf` is ignored unless `validate_nbf` is set.
`JwtAuthenticator::with_issuer` and `with_audience` did one half, and no test
called either. A key that signs for several services signs tokens that name no
audience, and each of those was good here.

`authenticate` reads the claims as a map. `Claims` asks for an `iat` and for one
`aud`, neither of which RFC 7519 does, so a token in order was refused as
malformed. The struct is public, and stays as it is for signing.

**The log says why a caller was refused, the answer what to present.** (2026-12-25)

A 401 is the same for a wrong token and for an authorization server that is down.
The client can do nothing with the difference, and is told only which scheme to
use, in `WWW-Authenticate`. The operator can, and the middleware used to drop what
the authenticator said, so nobody could tell the two apart. It is a warning in the
log now. The authenticators' errors name no credential, and
`auth_refusal_log_test` holds them to that.

**Two authenticators for one OIDC provider, because the credential differs.**
(2026-08-17)

`OpenIdConnectAuthenticator` verifies an **ID token**: signature against the
keys discovery published, `iss`, `exp`, and `aud` naming the configured
`client_id`. `OAuth2Authenticator::with_introspection` handles an **opaque
access token**, which cannot be verified locally at all. Keycloak (or any other
provider) serves both, so the choice is made by what the caller presents, not by
who issued it. That is why `[server.auth]` in korps has `oauth2` and no
`oidc`: an agent is a resource server, and what reaches it is an access token.
The OIDC authenticator is a library surface for an embedder whose callers
forward ID tokens.

`aud` is the check doing the work in that path. An ID token is issued to one
client, and an agent that accepted any well-signed one would let every
application the user has signed into speak for them. The nonce is *not* checked,
and cannot be: it binds a token to an authentication request, and the agent
never made one.

The key set is refetched only on a token naming a key we do not have, and at
most once a minute. That failure is what a rotation looks like — and also what a
flood of junk tokens looks like, which is why the floor is there rather than a
refetch per failure.

Amended 2026-12-25: the floor counted the fetches that succeeded. A provider that
was down was asked again for every junk token, and callers who came together
after a rotation each made a request. A failure counts now, and whoever comes
while the provider is being asked waits for that answer. The algorithm is checked
against what the provider's metadata lists, since `openidconnect` takes RS256
alone unless it is told more. It refuses an unsigned token whatever the list says.

**`load` returns the digest and the tail together.** Splitting the conversation
into an `AsyncContextHistory` port and an `AsyncContextDigest` port reads
tidier and is wrong: a digest written between the two reads leaves either a gap
or duplicated turns in the prompt, and nothing in the type system says the two
reads have to agree. One method makes the transaction boundary expressible, so
the split stays collapsed even though it puts two nouns behind one port.

**Digests append and carry a watermark rather than updating in place.** Two
concurrent turns in one context can both decide to compact. Both digests land,
`load` takes the highest `covers_through_seq`, and the loser is duplicated work
rather than corruption. Update-in-place would need a lock across an LLM call to
get the same property.

**Ownership is read before it is claimed.** (2026-08-17)

`SqlxTaskStorage` inserted the `contexts` row and then selected its owner, so
every conversation read and every state-bag read cost two statements. Ownership
is first-write and is never reassigned, which makes an existing row the whole
answer for every turn but the one that opens a context — so the read goes
first, and only its absence writes.

The one-statement version, `INSERT … ON CONFLICT DO UPDATE … RETURNING owner`,
looks better and is worse where it counts: it turns every read into a row
update, leaving a dead tuple per turn on PostgreSQL and firing the `contexts`
update trigger on SQLite.

The claiming path reads back rather than trusting `rows_affected` to say whether
the insert was ours. Two callers can open one context in the same instant, and a
driver that counted an ignored insert as a row would admit the loser to a
conversation it does not own. One statement is not worth resting an
authorization decision on how each backend reports a no-op.

**A cache of an ownership answer is safe because the answer cannot change.**
(2026-08-25)

The read-before-claim above got a turn to one statement per port call, and a
turn makes several: the conversation read, the state-bag read, and one more per
key it remembers. The obvious next step — remember the answer — is the one that
needs an argument, because it is an input to an authorization decision, and a
cache of one is normally a second source of truth about who may read what.

It is not one here, and the reason is narrow enough to write down. `contexts.owner`
is written once, by the claim, and never reassigned: `Open` stays open and
`Owner(x)` stays `x`. A cache entry therefore cannot disagree with the row —
only be *absent* from it, if a retention sweep deleted the context and a
different principal claimed the id afresh.

So the memo is a memo of an immutable value, bounded three ways. Only settled
answers go in, which leaves the claiming path exactly as it was — the absent row
is the one case a caller acts on by writing, and a decision nobody has made yet
is not one to remember. The store evicts what its own sweep deletes, after the
commit rather than before, so a rolled-back sweep cannot drop an entry that is
still true. And the TTL is what covers a sweep run by another replica: it is
seconds rather than the process lifetime, because the duplication worth removing
is *within one turn*, and a window that short needs a sweep of a
context idle for days, a re-claim by a different principal, and a request served
against it, all inside it.

What is cached is the claim, never the verdict. `ContextClaim::verdict` still
runs per request, so one entry cannot admit the wrong caller — only save
re-reading which caller it belongs to.

Bounded at 1024 contexts and cleared whole when it fills. A miss costs one
`SELECT`; that is not worth an LRU, and certainly not the dependency one would
arrive with.

**The agent is a caller of its own, not the absence of one.** (2026-12-14)

The stores took `caller: Option<&str>`, and an agent's own turns — a watch
firing, a background job waking it — passed `None`, because they serve nobody.
`None` already meant "this agent authenticates nobody", and the ownership rule
is right for that and wrong for the agent: a context a principal claimed first
refused the agent's turns, and one the agent opened first was `Open` for good,
readable by any principal that guessed `inbox`. Which happened depended only on
write order (#126).

So `domain::Caller` is `Anonymous | Principal(&str) | Agent`, and both store
ports take it. Three shapes were on the table:

- *A reserved principal string* is additive and unsafe. `bearer` and `api_key`
  name the principal by the credential, so a token with the reserved value
  would be the agent. korps' `korps.open-jobs` and `korps.ledger` filing rests
  on exactly that not happening.
- *Parallel `*_as_agent` methods* are additive and safe, and double both ports
  for one argument's worth of meaning.
- *The enum* breaks every caller and adapter, mechanically. Every caller has to
  change anyway to say "I am the agent", and the crate is pre-1.0.

`Agent` is unreachable from the wire by construction rather than by checking:
`RequestContext::caller` returns `Anonymous` or `Principal`, and no string is
`Agent`. `From<Option<&str>>` maps `None` to `Anonymous`, never to `Agent`.

The agent uses any context and claims none. A context it opens first needs a
record — a digest has a foreign key to `contexts`, and retention measures idleness
from the row — that belongs to nobody yet, which neither NULL (`Open`) nor a
principal can say. Hence `contexts.claim` (migration 009): `0` on a row the
agent opened, `1` on one a caller claimed (with `owner` as before), `2` on one
reserved for the agent. The next caller that is not the agent takes a `0` row
with `UPDATE … WHERE claim = 0` and reads back, as the insert path already did.
Existing rows default to `1`, so nothing already claimed changes meaning. The
rule lives once, in `ContextClaim::access`, and both adapters call it.

"Claims none" is the wrong rule for the agent's *own* records — korps' index of
open jobs and its leases on running turns, which live in a context of their own
because the bag has no scan. Under it, the first caller to name that context
would claim it. Those were filed under reserved principal names, which is the
unsafe shape above. `AsyncContextOwnership::reserve_context` makes such a
context the agent's alone: only `Caller::Agent` passes, whatever principal a
caller names. It refuses a context a principal owns, including one an older
build filed under a reserved name, so those records move to a context of their
own rather than being taken over.

`AsyncContextOwnership::claim_context` is the other half: the agent claims a
shared context for the client it shares it with at startup, so the first write
no longer decides. It also takes an `Open` context, because an agent turn
recorded before this change is indistinguishable from an anonymous caller's,
and claiming it is the only way to close one. That makes the claim cache's
"the answer cannot change" no longer literally true, and it does not need to
be: the store evicts what it re-claims, and on another replica the change only
narrows — the stale entry admits, for a few seconds, the callers every replica
admitted until then. A context another principal owns is never handed over.

An adversarial review turned up four ways the first cut of this fell short,
and the shape changed with them:

- *A sweep undid both.* Retention deleted a reserved row like any other, and
  the agent's next write recreated it unclaimed, so the first principal to name
  `korps.open-jobs` took the agent's records. A claimed `inbox` went the same
  way back to write order, until the next restart. A reserved context is now
  never idle, and `claim_context` writes `claim = 3`, *assigned*: it admits the
  same callers as an owner, and a sweep empties it but keeps the row. The idle
  query leaves an assigned row's own timestamp out, so an emptied one is not
  found again, and the agent re-claiming at every startup does not keep a
  conversation alive. The context-row delete is conditional (`claim IN (0, 1)`)
  so a reservation landing mid-sweep survives it.
- *Older builds read NULL as open.* They select `owner` alone, so unclaimed and
  reserved rows written with NULL would admit every principal while replicas
  overlap or after a rollback. Those rows now carry a random per-row
  placeholder owner; an older build refuses everyone, and this one reads them
  by `claim`.
- *Reserving an open context adopted what was in it.* Any caller could have
  written there. `reserve_context` now takes only an absent or agent-opened
  context. That also removes the one cross-replica cache window that mattered:
  neither of those is ever cached.
- *An unknown marker read as open.* It is now an error for every caller, and
  never idle, until a build that knows it reads the row.

**A task belongs to whoever owns its context, and `TaskService` checks.**
(2026-12-23)

`contexts.owner` was enforced where a conversation is read and nowhere else. The
transports passed the principal to `SendMessage` and dropped it for every other
operation, so any signed-in caller listed, read, canceled and subscribed to
everybody's tasks and rewrote their webhooks. Reported privately by Ugur Celik.

- *The check is in the service.* Most of these calls never reach a message
  handler, so a handler cannot make it, and every transport would have to.
  It comes before anything is written: the inline push config was stored first,
  so a handler that refused the caller had already lost the owner their webhook.
- *Refused reads as absent.* `ContextAccessDenied` on somebody's task confirms
  that a guessed id exists, so the service answers `TaskNotFound` in the same
  words. The tests compare the two answers. A caller who names a *context* is
  still told it belongs to another: without the refusal the id would have been
  accepted as new, so there is nothing left to hide.
- *Reading does not claim.* `ContextClaim::admits` is `access` for a call that
  must not make the caller an owner, or the first to guess an id would own it.
- *No owner means hidden, not free.* Tasks from before this have no `contexts`
  row unless their handler used the conversation store, and nothing says whose
  they are. No principal sees them, or gets them by sending to their context;
  `claim_context` is how an operator hands them out. A server that
  authenticates nobody still sees them, and is otherwise unchanged.
- *The port methods have no default.* A store that wraps another and does not
  forward them would either admit everyone or refuse everyone, and only at
  runtime. That makes this a breaking release, which a caret requirement does
  not pick up by itself; the advisory has to say so.

**A bridge serves each caller from a view of itself.** (2026-12-29)

`AgentToMcpBridge` kept one `tasks_cache` and called its backend as nobody. A host
that served several users from one bridge, which is what cloning it into rmcp's
service factory does, served them all as one. `for_request` now makes the bridge
the request gets: the caller's own tasks, and a backend from `for_caller`.
Everything that touches a task starts there, and the code behind it does not know
that there are others.

- *The agent decides, and the bridge only says who asks.* That is the rule for a
  named context already. So a backend that cannot tell callers apart is refused
  for a caller with a name. The bridge could keep a list of whose task is whose
  instead, but a restart or a second replica would lose it.
- *An HTTP request from nobody is refused.* The bridge cannot see that a host has
  a sign-in it was not told of. Serving such a request as an anonymous one would
  leave those hosts as they were, and nothing would tell them.
- *`TaskNotFound` still falls back to the caller's copy.* An agent says it of a
  task it does not store, and of one it has not taken up yet. The copy holds only
  what the caller's own calls made. `ContextAccessDenied` does not fall back.
- *A caller is who the request is from, not the session.* 2026-07-28 has no
  session, and a session id that leaks is not a sign-in.

`McpToA2ABridge` holds its calls by caller and task id for the same reason.
`TaskService` cannot check a task that nothing stores.

**A finished task is refused in the service, and again in the stock handler.**
(2026-12-25)

A2A 1.0 has a finished task take no more messages (§3.1.1). The service says so
for every handler. The stock one checks for itself too, because it can be called
without the service, and because a task can finish between the two. Nothing in the
stores keeps a task finished: an agent that sets a state itself may still do so.
The refusal comes after the check of the caller, or it would tell a stranger that
the task is there.

**A credential names a principal; it is not the principal's id.** (2026-12-19)

`BearerTokenAuthenticator` and `ApiKeyAuthenticator` returned the credential
itself as `AuthPrincipal::id`. The stores persist that id — `contexts.owner`
for every claimed context and the `scope_key` of a `user:` state row — so a
database dump held live bearer tokens and API keys, and rotating one changed
the principal, orphaning every context and `user:` key under it (#132).

`Credential` is the pair the authenticators now take: a secret a client
presents and the non-secret principal id it authenticates as. The id is
configured, not derived. A hash of the secret would be stable and would keep
the raw token out of the table, but a low-entropy API key is recoverable from a
plain hash by guessing; a keyed hash would add a server secret for no more than
the label already gives. Two entries may share a principal id, which is how a
token rotates without losing what it owned. The constructors change from
`Vec<String>` to `Vec<Credential>`: the old shape has no place to say an id,
and a silent hash would change every stored id anyway.

Rows written before this hold the raw credential as their owner or scope key.
They are not migrated: in SQL an old row is indistinguishable from a JWT or
OIDC subject, so rewriting owners would mean guessing which strings were
secrets. The new principal is refused those contexts, and `claim_context`
refuses them too because ownership never moves from another id. Nothing
removes them on its own: retention is off by default
(`RetentionPolicy::keep_everything()`) and a sweep runs only when the operator
schedules one. A sweep with a context idle window removes a caller-claimed
(`claim = 1`) context once idle, and one with a user-state window removes idle
`user:` rows; a context the agent assigned with `claim_context` (`claim = 3`)
keeps its owner row after a sweep, so a credential in one stays until that row
is rewritten or deleted. Start those conversations in fresh contexts, rewrite
the rows where the credential-to-id mapping is known, and rotate the old
credentials: they were already in the pre-fix database.

`Credential` and `AuthContext` redact the secret in `Debug`, since both are
what a failed-authentication log line reaches for. The static-list OAuth2
fallback takes `Credential` too, so it names the configured principal id rather
than `oauth2:{token}`; the list remains for tests and local development only.

**Neither dialect will hand back the row an upsert replaced.** (2026-08-25)

`remember` reports what the key held, and getting that out of one statement
looked possible from either end and is not. PostgreSQL 17 added `RETURNING
OLD.value`, which is too new to make a floor. The version that works on every
PostgreSQL — `WITH prev AS (SELECT …) INSERT … ON CONFLICT DO UPDATE …
RETURNING (SELECT value FROM prev)` — has no SQLite spelling, because
`RETURNING` there can only name columns of the row that was modified.

So it is a `SELECT` and an upsert, in a transaction. The transaction is not
decoration: without it a concurrent write landing between the two makes
`previous` name a value this call never overwrote, which is a report about
somebody else's write wearing ours. Two round trips on a path that already costs
an LLM call is the cheapest honest answer, and splitting the dialect to save one
of them on PostgreSQL is not worth two code paths through an authorization
boundary's neighbour.

**Wiring conversation memory makes `context_id` an authorization boundary.**
Worth stating because it changes what an existing field means. Nothing reads by
context today, so a guessed `context_id` gets you nothing; once a handler
projects a conversation from it, presenting someone else's id reads their
conversation into your prompt. Hence `contexts.owner`, taken from the
`Authenticator` principal and checked on load. This is what pulled the deferred
multi-tenancy theme forward, and it is not optional to defer again.

**The caller travels in one value, not one more parameter.** Getting the
principal from the auth middleware to the message handler meant changing
`AsyncMessageHandler::process_message`, which already took `session_id:
Option<&str>` that almost nobody read. A fourth positional argument was the
smaller diff and the worse signature; `port::RequestContext` replaces the
`session_id` parameter and carries both facts. Two reasons it is a struct: the
things a handler wants to know about *who is asking* arrive together and grow
together — `tenant` is the next one, and it costs no signature change now — and
a bare `Option<&str>` next to another `Option<&str>` is the shape where an
argument silently lands in the wrong slot.

The principal itself rides in the HTTP request extensions between the middleware
and the transport adapter, because that is the only channel `connectrpc` gives a
tower layer (it moves `parts.extensions` onto its `Context` verbatim). Note the
name collides with `rmcp::service::RequestContext`; `a2a-mcp` aliases one of the
two wherever both are in scope. Since `connectrpc` 0.9 (2026-09-23) its
`Context` is `connectrpc::RequestContext` too, so the ConnectRPC adapter names
that one by its full path.

**The state bag is a row per key, and its scope lives in the key.** (2026-08-17)

Three decisions, each with a real alternative that was tried on paper first.

*A table, not the `contexts.state` column 005 created.* A JSON document per
context needs read-modify-write to add one key, and two turns of one context can
run at once — the same fact that makes `context_digests` append-only. The loser
of that race loses its write, silently. A row per key upserts and has nothing to
lose. The column was dropped in 006 rather than left: nothing had ever written
it, and a column named `state` next to a state table is a schema that lies.

*The scope is a key prefix, not a column the caller passes.* Taken from Google
ADK, which is A2A's reference companion, so the spelling is one a model has
likely seen. It also puts the scope where the model reads it back — in the
prompt, in a `forget` call, in the store — rather than in a parameter it has to
be told about separately. The cost is that `app:tone` and `user:tone` differ by
five characters, which is why an unrecognized prefix is a refusal naming the
three that exist rather than an ordinary key.

*No `app:` scope, and `temp:` stores nothing.* ADK has four; two of them do not
survive the trip. `app:` is agent-wide, so it has no owner to check a caller
against — which makes it a config value the operator writes, not something one
caller's model can set for every other caller. `temp:` is kept precisely because
it stores nothing: without the prefix being parsed, `temp:draft` would be an
ordinary key outliving the turn under a name promising the opposite.

The `user:` scope is what earns the feature. A per-context bag is close to
redundant with the transcript — everything in it was said in this context — and
its value is surviving compaction. A `user:` key is filed under the principal, so
it reaches a conversation that has never seen it, which nothing else in the
memory design does. That is also why a `user:` write with no principal is an
error rather than a fallback to context scope: the fallback would keep the value
and break the promise its name makes.

**`a2acli send` waits by default.** An agent may answer synchronously (the
scaffolded `echo` handler completes in the same call) or asynchronously (the
`llm` handler returns `working` and delivers the reply on a later `get`). A
client that printed only what `send` returned showed nothing at all for the
second kind — which is what the `llm` and `orchestrator` templates scaffold. So
`send` waits for a terminal *or interrupted* state (`input-required` and
`auth-required` are stops too: the agent is waiting on the caller). `--no-wait`
is the escape hatch, not the default, because "send a message to an agent" means
"and show me what it said".

Since blocking `SendMessage` landed the wait is mostly the *server's*: `send`
leaves `return_immediately` at its spec default, so a conformant agent hands
back a settled task and the client-side poll loop never runs. The loop stays as
the fallback for an agent that ignores the flag. `--no-wait` has to switch off
both halves — declining to poll while the server blocks anyway just relocates
the wait somewhere the flag cannot reach. Making that fallback a subscriber
rather than a poll is open work, not a constraint (the reason it polled —
subscriptions never closed — is gone); see `TODO.md`.

---

### Where a task id comes from

Both `task_id` and `context_id` are optional on a client message, and proto3
gives an omitted string field the value `""` — so "absent" and "empty" are the
same thing on the wire, and neither transport can tell them apart. The rule
lives in `TaskService`, not in the adapters and not in the handlers:

- No task id: generate one, and a context id with it.
- A task id naming a task we hold: that task's context wins. A caller that also
  supplied a different one gets a `ValidationError` rather than having its
  message re-homed — the spec requires the two to match, and silently moving a
  message between conversations is the failure that is hardest to notice.
- A task id we have not seen: the client picked it; treat the task as new.

The resolved ids are stamped onto the message before it reaches the handler, so
task history carries them and a handler still receives a resolved `&str`. Two
consequences worth keeping in mind. The lookup costs one storage read per send
that names a task, which is what buys the context inference. And a client cannot
be given back a task id it did not send unless it reads the response — which is
why `Transport::send_task_message` takes `Option<&str>` and callers use
`task.id` afterwards, rather than the id they passed in.

**A conversation is continued by context id, and a flag that hides that costs a
session.** (2026-09-03) `a2acli send --session-id` was already the message's
`context_id` on the wire; nothing said so, and the word "session" does not
suggest it. Driving korps' wake-up session by hand, the only visible way to
continue was `--task-id`, which is a message to an exchange that is over — a
different thing on the wire, and not one every agent accepts. The flag is
`--context-id` now, matching `list`, and a finished task's next-step hint names
it. The port's parameter is still called `session_id`; it maps to `context_id`
in every transport and renaming it is a wider change than the CLI's.

**A conversation over MCP is a handle the answer names.** (2026-10-19) MCP
2026-07-28 removed sessions (SEP-2567), and rmcp serves a request of that
version statelessly, so a bridge built per session is built per request. A
client such as Claude Code could not go on in a conversation, since each call
was a new one. A job an agent filed in its context was lost to the next call. Before that, the bridge sent the skill's id as the context, so every
client's calls of a skill shared one. The choice was between a conversation
per authenticated caller, which merges a person's unrelated work into one
history, and a handle the model carries. Every tool takes an optional
`context_id`, and every answer ends with a text naming its context. It is in
the text, not `structuredContent`, because a model reads the content, and
`structuredContent` is the skill's declared result. This is the shape of
OpenAI's Codex MCP server, whose answer names a `threadId` the next call
passes. The bridge passes on what the client names and checks nothing. The
server behind it decides what a named context reaches, since a context that
holds a conversation is an authorization boundary.

**A skill's schema rides on the card as an extension, because the skill has no
field for it.** (2026-09-04) `AgentSkill` in the proto is id, name, description,
tags, examples, modes and security requirements. There is no `metadata` bag,
unlike `Message`, `Task` and `Part`. The choice was between an
`AgentExtension` in `capabilities.extensions` keyed by skill id, a schema block
appended to the description, and a field the proto does not have. The
extension is the spec's own mechanism for this: a client that does not know the
URI ignores it, `required: false` says so, and the card stays valid for every
conformant client. The cost is one indirection: `SkillSchemas::from_card`
looks the extension up by URI and decodes `params.skills`, and a malformed
extension yields no schemas rather than no card.

**`InputRequired` is a question for the user, so the bridge asks through
elicitation.** (2026-09-04) `AgentToMcpBridge` answered an agent's
`InputRequired` by sampling: it sent the task history to the MCP client's model
through `Peer::create_message` and fed the reply back as the user. `rmcp` 1.8
deprecates that method under SEP-2577, which removes sampling from the protocol
with no replacement. The alternative kept was elicitation, which asks the
client's *user* with a one-field form, and that is what the A2A state means.
When the client has not declared the capability, or declines, the task is
returned suspended with its id. That was the fallback whenever sampling failed
and is the only path now. A client that could sample but not elicit loses the
automatic answer. It gains not having a model answer on the user's behalf.

**The bridge tracks rmcp's major, because MCP's shape lives there.**
(2026-09-05) `a2a-mcp` moved from rmcp 1.7 to 3.2 in one step. Two majors
of rename is mechanical; what it buys is the 2026-07-28 revision, which has
the two shapes the bridge was missing: a tasks extension with `tasks/get`,
and an `InputRequired` result a server can answer a tool call with. Both
TODO §2 items that wanted them are written against these now. The bridge
lets rmcp negotiate the protocol version instead of pinning `2024-11-05`;
a peer that asks for the new revision gets the new results, an older peer
gets the legacy wire shape, and rmcp clears `resultType` for it. What did
not move: `resources/subscribe`, which is legacy-only under the new
revision. Its replacement, `subscriptions/listen`, needs the peer opened
with a discover lifecycle, and the bridge's consumers open peers with
`serve()`. It stays until one of them needs the other. Amended 2026-09-06:
one of them does now, see the next entry, and on a discover session
`resources/subscribe` is `method_not_found`. A consumer that opens with
discover to be pausable has to move to `Peer::listen` in the same change.

**`serve()` never reaches 2026-07-28, so nothing opened with it can be
paused.** (2026-09-06) rmcp 3.2's `ProtocolVersion::LATEST` is 2025-11-25,
and its `initialize` handshake negotiates only the legacy revisions up to
that one whatever the client asks for. 2026-07-28 is reached through the
discover lifecycle alone, `serve_client_with_lifecycle` with
`ClientLifecycleMode::Discover`. A server refuses to send an
`InputRequiredResult` below 2026-07-28 with `-32600`, so a consumer that
opens its peer with `serve()` gets that error where it expected a question.
The test client for the pause path opens with discover; korps' connector
opened with `serve()` and `LATEST` on 2026-09-05 and has to follow, and
when it does, its `resources/subscribe` stops working on the same day.
Amended 2026-10-15: rmcp 3.5 moved `LATEST`, and the default client config,
to 2026-07-28. It added `LATEST_WITH_INITIALIZE` for 2025-11-25. A default
`initialize` now asks for a revision that has no handshake. An rmcp server
falls back to its newest legacy version, but a server that honours the
request puts the session on 2026-07-28. The bridge's client handlers pin
`LATEST_WITH_INITIALIZE`, so `serve()` still lands on a legacy revision.

**A paused tool call is task state in the bridge, and the task's next
message is the answer.** (2026-09-06) rmcp's `call_tool` drives
`input_required` rounds through the client handler inside one request. The
bridge cannot: the party being asked is on the A2A side and answers on its
own clock, through `message/send`. So `McpToA2ABridge` holds the paused
call per task id, with the server's `requestState` and its requests, and
retries on the next message with the answer as `inputResponses`. A new tool
call on the same task supersedes the question. What is not done is the
other arrival path, `create_elicitation` on the client handler while a call
is in flight: nothing correlates that request with the A2A task that raised
it, so with two calls in flight the answer could reach the wrong one. It
waits for the tasks extension's related-task metadata, or a consumer that
serves one call at a time.

**A file crosses the bridge as a resource, and a URI without a scheme is a
file name.** (2026-09-07) An A2A file part with bytes becomes an MCP
embedded resource: text under a textual media type, a blob otherwise, image
content for an image. A file part by URI is a resource link. The resource's
URI is the part's `filename`, since MCP requires a URI and the name is the
one thing the sender said about the file. Coming back, a text resource is a
text part with the text, which is what a model wants of a resource it
read, and that would lose the name. So the rule on the way in is that a URI
with no scheme is a file name and is kept as the part's `filename`; a
resource read from a server always carries a scheme. The alternative was to
send every file as a blob, which round-trips a file as a file but shows a
client base64 where it could show SQL.

**An MCP task is watched inside the request that made it.** (2026-09-07)
`process_message` returns one `Task`, and what it returns is what the
transport stores. So `McpToA2ABridge` does not hand back `Working` and
finish the MCP task in the background: there would be no way to store the
result when it came. It polls `tasks/get` until the task settles or asks,
inside the call, and relays the server's status messages through the
streaming handler meanwhile. The A2A caller's deadline governs, which is
what a caller that wanted to wait asked for; one that did not can
subscribe and read the updates. `notifications/tasks` is not consumed:
the bridge is seldom the session's client handler, and rmcp observes a
task by polling too. rmcp 3.2's tasks are SEP-2663, not the SEP-1319
draft the TODO item was written against: there is no per-call opt-in, so
declaring the extension means any tool may answer with a task, and the
bridge handles one wherever it calls a tool.

Amended 2026-12-25: the transport stores nothing of what `process_message`
returns. A client is handed the bridge's task, and `GetTask` then says that there
is none. `SubscribeToTask` says the same, so over the wire nobody can read the
updates while the call runs. The call still has to be watched inside the request,
as there is nowhere to put its result later. `TODO.md` has what it would take.

**A 2026-07-28 client's capabilities are on the request, not the
handshake.** (2026-09-07) Under the discover lifecycle
`Peer::peer_info()` is not filled from `initialize`; each request carries
the client's capabilities in its metadata, and
`RequestContext::client_capabilities()` reads whichever is there. A
server that reads `peer_info()` to decide whether it may elicit or make
a task sees `None` for exactly the clients that can do both.

**A call made again names its task, and proves nothing by it.** (2026-12-25)
At 2026-07-28 a server asks by answering the call with an `InputRequiredResult`,
and the client makes the call again with the answer and the `requestState` it was
given. That state is the A2A task's id, as it is. The spec wants a signature on a
state that a client could change to reach something, and here it can: another
task. But the tool takes a `task_id` argument, and a client that names another
task there gets as far. What it may do with that task is the agent's to say, in
both. A key would have to be shared by every replica of the bridge and outlive a
restart, to keep out nobody.

Nothing is kept between the two calls, so a client that never comes back costs
nothing, and a new bridge can take the answer when its backend can read the task.
`McpToA2ABridge` does hold a paused call, because an A2A message has nowhere to
carry the state.


---

## Hazards that will recur

**OpenRouter's reference says a `noul` needs `criteria`, and Jev does not.**
(2026-10-15) The Decisions API's OpenAPI marks `criteria` with `true` and
`false` keys as required. Jev 1.13 on OpenRouter answers a noul with only
`instructions`, and with both. So `Question::Noul` keeps `criteria`
optional. A host that enforces the reference refuses with a 400, and
`DecisionError::Refused` carries its words. A `score` answer's
`probabilities` and `legend` are maps keyed by the level index as a string,
as seen from the same host.

**A default that names somebody else's product goes stale silently.**
(2026-08-25) `GEMINI_DEFAULT_MODEL` was `gemini-1.5-pro`. By the time anyone
looked, Google had stopped listing that model on its current models page — and
had not put it on the deprecation schedule either, so there was no announcement
in either direction and nothing failed. Every config naming `provider =
"gemini"` without a `model` had been running on it the whole time.

The failure mode is the point, not the wrong name. A default model is a
one-entry table of a vendor's product line, and it is the one value nobody
writes down: when it stops being true, no config mentions it, no error names
it, and the only symptom is a model you did not choose and cannot see. Moving
it to a current name buys a year and then fails in exactly the same way. So
the Gemini model is required now, and its absence is an error at startup naming
the variable to set.

This is the second time this crate has reached the same conclusion from the
other end. `reasoning` support deliberately refuses a table of which models
accept `reasoning_effort`, and sends the parameter to find out, because a table
answers for the models it lists and is wrong about every one released after it
was written. A default model is that table with one row. **Where a vendor's
product line is the moving part, ask or require — do not record.**

The cost is real and worth naming: Gemini is now the only provider without a
default, and configs that omitted the model break. That is affordable because
the alternative was never "a correct default" but "a default that goes wrong at
a moment nobody picks". `openai` and `openrouter` keep theirs while their
vendors still list those models; when one stops, this is the treatment rather
than a rename.

**A feature is only proven in the direction CI builds it.** (2026-08-25)
`a2a-web-client` gated its `axum` dependency behind `axum-components` and then
declared `pub mod streaming;` — the module that imports axum — with no `cfg`.
So `default-features = false` did not drop the module, it failed to compile. The
flag had been advertised as optional for as long as it existed and never was.

Nothing caught it because nothing turns features off. `build`, `msrv`, `clippy`
and `docs` all run with features on or `--all-features`; a gate that is missing
is invisible to every one of them, and a gate that is *wrong* only misbehaves in
the configuration nobody builds. `cargo check --workspace
--no-default-features` is now a job of its own. The general answer is
`cargo-hack --feature-powerset`, which costs minutes and wants a schedule rather
than a per-PR slot; this is the cheap half, and it covers the mistake that has
actually happened.

The second-order cost is what makes it worth a note. The feature was the only
way out of this crate's axum 0.7, and it did not work — so the version reached
every dependent that wanted `create_sse_stream`, whose return type is an `Sse`.
korps carried a dev-dependency alias for a year to hold two axums apart, and the
crate that made it necessary looked like it had an opt-out. **An integration
point that returns a framework's type decides that framework's version for
everyone downstream**; the escape hatch has to be tested, or it is decoration.
The axum here is 0.8 now, matching the rest of the workspace. `askama_web` is
the shape that avoids the question entirely — a feature per framework *version*,
so the dependent picks — and is worth copying if this crate ever grows a second
integration.

**A test behind a feature passes by not being there.** (2026-12-25)
`storage_parity_test` exists to hold the stores to each other, and CI ran it with
the in-memory store alone. The workspace job builds a2a-rs with whatever features
the other crates turn on, which leaves out `auth`, `sqlite` and `postgres`, and a
`#[cfg]` that is off does not say so: the file compiles, and fewer tests pass. The
PostgreSQL job had the features and a list of files to run. 159 of 570 tests ran in
neither. That job runs all of them now, and without a list.

What the count of a green job is worth has to be compared with something.
`cargo test -p a2a-rs --features full` is the whole suite, and the workspace job
is not.

**Cargo silently skips a binary whose `required-features` are not all enabled.**
It does not warn on `cargo install`; you simply do not get the binary. This is
why `required-features` for `a2a` must stay a subset of `default`, pinned by a
test. It had already broken three ways: `cargo install a2a-agents` produced only
the reimbursement demo, the release-binaries workflow built without `llm` and
`schema`, and the Dockerfile drifted from the list.

**`rust-version` is never checked against your dependency graph.** Cargo errors
when the *toolchain* is below a dependency's floor, never when the declared
`rust-version` is — so a false MSRV claim surfaces only somewhere exotic (for us,
a container build on a pinned builder image). The number now lives once in
`[workspace.package]` and is set to the toolchain we actually build and test
with, not the bare minimum, so it is a claim we exercise. Stable moved to 1.98 on
2026-08-18 and stopped exercising it, so `rust.yml` gained a job pinned to 1.96
— library targets only, since the dev-dependencies behind `--all-targets` have
floors of their own. The number now lives in two places that have to move
together: `[workspace.package] rust-version` and that job's toolchain.

**An empty text part is indistinguishable from a file part on the wire.** proto3
omits a default value, so `Part::text("")` serializes as `{}` and a client
renders it as `[non-text content]` — a line about binary data the agent never
produced. Anything that builds a part from a computed string has to decide what
an empty one *means* before sending it; `LlmHandler` decided it means failure,
because a task that finishes with nothing to show is a failed task whatever the
transport thinks. The class is wider than that one call site: the same silence
awaits any artifact, status message, or tool result assembled from a string that
can come back empty.

**Ask the endpoint which reasoning parameter a model takes; do not keep a
table.** Support turns on the *model*, not the provider: `reasoning_effort` is a
400 on `gpt-4o-mini` and mandatory on `gpt-5-pro`, and Google's docs list
`thinkingLevel` for the 2.5 generation while the field reports say those models
take only `thinkingBudget`. A model-name table is explicit and reportable and
goes stale with every release — the `TODO.md` entry describing the providers had
itself gone stale before it was implemented. So the parameter is sent, a refusal
is recognized from the 400 that names the field, and the request is retried once
without it. A 400 generated nothing, so the recovery costs a round trip and no
tokens.

Two details make it safe rather than clever. The refusal is remembered only after
the retry *succeeded*: a 400 naming the field can be about something else, and
remembering that would disable reasoning for the rest of the process over an
unrelated failure. And only a 400 counts — a 5xx that happens to name the field
is an outage, and treating it as a refusal would leave the model thinking at its
default long after the outage ended.

What this costs is that the plan is no longer known before the run.
`ReasoningPlan::Attempted` is that state, and a report has to be able to say
"sent, and the model has the last word" — which is why `unsupported()` now
answers only for the drops decided by selection. There is one of those left: a
token budget on OpenAI, whose Chat Completions API has no field for one at all.

**Gemini's `parameters` is OpenAPI, not JSON Schema, and an unknown keyword
is a 400.** (2026-09-07) A function declaration's `parameters` is a fixed
`Schema` object with about twenty fields. The API refuses anything else with
the same "Unknown name … Cannot find field" 400 it gives an unknown
`thinkingConfig` field, and does not ignore it. Every tool source produces
JSON Schema: `schemars` writes `$schema`, `$defs` and `additionalProperties`
on every struct, and strata's generator wrote `const` and `format`. The
rewrite lives in `a2a-llm`'s `schema::for_gemini`, applied by the provider,
because the provider is the one place that knows which model is on the other
end. A source that strips keywords itself is guessing at a table it does not
own.

Two rules keep it honest. A keyword with a faithful spelling is translated,
not dropped: a type array with `null` is `nullable`, a string `const` is an
`enum` of one, a local `$ref` is inlined where it is used. A keyword with no
spelling is dropped and named in `Sanitized::dropped`, because every drop
loosens the schema and the model may then produce an argument the tool's own
validator refuses. The retry-on-400 the reasoning field uses does not apply:
a 400 names one field per response, and a schema can carry many. The
`format` list is the one table here, kept because the API documents it and a
wrong value is a refusal rather than a stale default.

**A question with two calls open is refused, not guessed.** (2026-09-07)
A server can ask the client something while `tools/call` is open, and nothing
in that request names the call: MCP 2026-07-28 has no related-task metadata
on a server-to-client request. `ElicitationRouter` routes by the calls the
bridge has open. One open is unambiguous. Two is not, and the answer would
pause a task that never asked anything — so it refuses with an error naming
the count.

The alternative was serving one tool call at a time and saying so. That is
unambiguous by construction, and it makes a slow tool block every other call
through the same bridge. Refusing costs concurrency only in the case that is
actually ambiguous: two elicitating tools called at once.

Amended 2026-11-30: rmcp 3.6 refuses to send a server-to-client request to a
client at 2026-07-28, which removed them; a server pauses that client's call
with an `InputRequiredResult` instead. So the router sees only legacy
sessions, and the test client that exercises it opens with `serve()` rather
than discover. The ambiguity above is a legacy-revision problem now: the
revision that could have named the call dropped the request instead.

**An elicitation mid-call cannot be awaited in place.** (2026-09-07) The
answer arrives as a later `message/send` on the A2A task, which cannot happen
until `process_message` returns, which cannot happen while it is awaiting the
call. So the round is spawned and `call_mcp_tool_once` races it against the
elicitation. Dropping the call's future instead would cancel it —
`RequestCancelGuard` says so on the wire — which is the opposite of what a
question mid-call means.

The router is not on the bridge for the same reason `ProgressDispatcher` is
not: the bridge is built *from* a peer, so it cannot be the handler that peer
was served with. A consumer creates the router, gives it to its client
handler, and hands the same one to the bridge.

**A grace period, not an always-a-task rule.** (2026-09-07) SEP-2663 has no
per-call opt-in and no `tasks/result`, so a server that declares the tasks
extension decides for itself when a call stops blocking. Answering every call
with a task id would cost a second round trip on every quick tool, and every
client would have to grow a poll loop to use the bridge at all. So
`AgentToMcpBridge` waits `DEFAULT_TASK_GRACE` and answers with whichever comes
first, the result or the deadline. Five seconds is under every MCP client
timeout seen so far and over an ordinary agent turn.

A call that *finished* inside the grace without settling is a task too. An
agent that stopped to ask something has no result to return yet, and the
answer comes back through `tasks/update`.

**Only a task-mode call is spawned.** (2026-09-07) The blocking path still
awaits the call inside the request, because `TaskCancelGuard` cancels the A2A
task when the request future is dropped, and that only works while the call
*is* the request. A client that did not declare the extension therefore keeps
cancel-on-disconnect. A task-mode call gives it up deliberately: the task
outlives the request by design, and `tasks/cancel` is how it is stopped.

Amended 2026-12-25: rmcp never drops that future. It spawns each handler, and a
cancelled request or a closed connection only cancels the request's token. So
`while_wanted` watches the token and drops the call itself. Before that, the only
calls the guard cancelled were those that failed halfway.

`Drive` is what the two paths differ by — `InRequest` with the peer, the
progress token and whether the client can be elicited, or `AsTask` with the
peer. It is owned rather than borrowed from the `RequestContext` so the call
can be spawned. Everything else is one `call_skill`, which used to hold a
verbatim copy of the message loop per code path, and a copy is where a feature
lands on one path and not the other.

**A call returns for an authorization, a task goes on listening.** (2026-12-25)
An agent that needs one says so with `AuthRequired`, and may go on by itself when
the user has given it, without another message. So waiting looks right, and the
bridge did. But the user acts only when told to, and a call tells nobody anything
until it returns: it ran into the client's timeout, and the text saying where to
sign in was lost. A client that holds a task reads the state and the text with
`tasks/get`, so there the bridge keeps listening for the agent to go on.

The call does not raise an elicitation for it, as it does for `InputRequired`.
MCP forbids asking for a credential with a form, and the agent's text may do just
that.

**A question is named by the message that asks it.** (2026-12-25) The tasks
extension wants a key for each question that is not used for another while the
task lives. A counter is the obvious one, and somebody has to keep it: a bridge
forgets it at a restart, and two bridges in front of one agent count apart. The
A2A message that asks has an id of its own, and whoever reads the task finds the
same one. An agent that asks again under an id it has used gets what the fixed
key got, a client that takes the question for answered.

**A detached call has to write down what happened to it.** (2026-09-07) Two
holes, both from nobody waiting on the return value. The task id is handed to
the client before the agent has replied, so `tasks/get` had nothing to answer
with until the first reply — the cache is seeded with a `Submitted` task at
the moment the promise is made. And a failure after the response reached only
the spawned task's `Result`, leaving the task reading `Working` for as long as
the client cared to poll; it is written to the cache as `Failed` with its
reason instead.

**A message has one content channel, and it holds bytes.** (2026-09-07)
`ChatMessage::content` was `Option<String>`, so a caller holding a file could
send only its name. korps did exactly that, and a model asked to summarize an
attachment answered about nothing. The alternative was a second field,
`parts` beside `content`: non-breaking, and it makes every reader decide which
of the two a message means. `MessageContent` is the string or the parts
instead, so there is one place to look and the compiler finds every reader
that assumed prose.

Text stays a bare string on the wire (`#[serde(untagged)]`). That keeps
conversations stored before this readable, and it matters upstream too:
several small OpenAI-compatible servers take a string for `content` and
nothing else, so a text-only request must not become an array.

Bytes are held decoded, as `Vec<u8>`. Both providers want base64, and each
spells the envelope differently — Gemini's `inlineData` is bare base64,
OpenAI's `image_url` is a `data:` URL — so encoding is the provider's job and
the type stays the thing a caller has. `Debug` reports a byte count, because a
megabyte of PDF in a log is not a diagnostic.

**Only Gemini fetches a URI that is not an image.** (2026-09-07) Gemini takes
`fileData` for any MIME type. OpenAI fetches image URLs and has no field for
anything else, so `ContentPart::Uri` with a PDF becomes a text part naming the
file, and the provider logs it at warn. Naming it beats dropping it: the model
can say it cannot open the file, and a tool in the loop may be able to fetch
it. A caller that needs a PDF read by an OpenAI model sends the bytes.

**Asking a model to think is a request, never a guarantee.** `Reasoning::Off`
sends OpenRouter's `enabled: false`; a model with no way to turn reasoning off
may ignore it, and reasoning tokens are billed even when the text is not
returned. Verified accepted on `deepseek-v4-flash`, `minimax-m3`, and `glm-5.2`
on 2026-08-13 — which is evidence about those three models on that day, not a
property of the setting. Treat the config as "what we asked for" and the bill as
the source of truth.

**Reasoning text arrives when the model feels like it; the token count always
does.** (2026-09-03) Gemini via OpenRouter billed `reasoning_tokens` on every
one of korps' probe requests and returned `delta.reasoning` on about one in
nine, and no request parameter moved that ratio. The field is parsed correctly;
it is empty because the model chose not to summarise. A feature that waits for
the text — a "thinking…" indicator, a reasoning transcript — is a feature that
works one time in nine. Build on `TokenUsage::reasoning_tokens` instead, which
is the bill, and the bill is the source of truth (the entry above).

**A provider's stream can restate a fact, and a consumer must not count it.**
(2026-09-03) OpenRouter puts `finish_reason: "stop"` on the last content chunk
and again on the usage-only chunk that follows. The stream now drops a repeat
of the same reason, so `Finish` is emitted once — but the property to hold on
to is the one its doc states: `Finish` is a *fact* about the generation, not
the end of the stream, which ends when it ends. A consumer that breaks on it
loses the usage chunk and the tool-call flush that come after.

**An empty answer with a reason is an answer.** (2026-09-03) A Gemini candidate
cut at `MAX_TOKENS` before any content arrived — a reasoning model that spent
the whole budget thinking — carries a `finishReason` and no `content`. Reading
the content first turned it into `ProviderError("No content in response")`, the
same error as a truly empty response, and the one thing the caller could act on
(raise the output cap) was in the field that was never read. The order matters:
reason first, and a reason with no content is an empty `LlmResponse` with
`finish` set, the shape the OpenAI path already had. No reason and no content
is still the provider error, because then nothing in the response explains it.

**A proto3 `bool` makes the spec's default the one you have to write code for.**
`SendMessageConfiguration.return_immediately` defaults to `false`, and `false`
is the *demanding* branch — it obliges the server to block until the task
settles. So the request that exercises it is the empty one: a client that sends
no configuration at all, which is what every official SDK does. The field read
as an opt-*in* to blocking and was in fact an opt-*out*, which is why it sat
unimplemented while looking harmless. Whenever a proto3 scalar carries policy,
check which way the zero value points before deciding a field is optional —
and model it in Rust as an enum (`SendCompletion::{WhenSettled, WhenCreated}`),
never the bare `bool`, so the polarity cannot be misread at a call site.

**A "MUST wait" needs a bound, and the bound must return, not error.**
`send_message` gives up after 25s and returns the task *unsettled*. Returning an
error instead would deny the caller the one thing that makes the situation
recoverable — the task id — and `WORKING` is not a lie: the agent genuinely has
not finished.

**Making a call block is a change to everyone who already had their own
deadline.** Turning on the spec's blocking `SendMessage` quietly broke the two
callers that ran their own follow-up: agent-as-tool delegation polls to a
400ms deadline, and `a2acli send --no-wait` skips its poll loop — both now sat
behind the peer's 25s wait, because two nested waits do not compose, the longer
one just wins. The tell was a test going from 0.5s to 25.5s while still
passing. So a caller that manages its own completion must be able to say
`WhenCreated`, which is why the flag had to reach the client `Transport` port
and not just the server. Whenever you add blocking to a call, go find every
caller that already had a timeout and ask which one is supposed to be in charge.

**A server-side wait must expire before the client's request timeout.** The
first cut used 30s, which is exactly what `JsonRpcClient`, `HttpClient` and
`a2acli --timeout` all default to — a dead heat, in which a slow agent yields a
*transport error* rather than the unsettled task the bound exists to hand back.
The blocking wait had converted "agent is slow" into "connection failed", which
is strictly worse than the behaviour it replaced. Hence 25s: the server must
lose that race on purpose. Any pair of nested timeouts needs the inner one
strictly shorter, and the two here live in different crates, so the constant
carries the invariant in its doc comment.

**Test a timeout's *default* on tokio's virtual clock, not the wall clock.** The
one test that has to exercise the real 25s budget — rather than a short one
injected via `with_send_wait` — spent 25s of every CI run watching a timer
expire. `#[tokio::test(start_paused = true)]` advances the clock whenever
nothing is runnable, so the same assertion costs 0.06s; measure with
`tokio::time::Instant`, since the paused clock does not move `std`'s. Two
catches. It needs tokio's `test-util` feature, and *workspace feature
unification will hide a missing one*: `cargo test --workspace --all-features`
compiled it via another crate's dev-dep while `cargo test -p a2a-rs` did not, so
the crate that uses a dev-dep feature must name it itself. And a virtual clock
removes the lower bound for free — a wait that was skipped entirely reports 0s
and passes an upper-bound-only assertion — so assert both ends.

**`take_while`/`scan` cannot end a stream on its own last item.** Both decide to
stop only when the *next* item arrives — so terminating a subscription "after
the terminal event" with either one hangs on exactly the event it is supposed to
close on, because after a terminal state no next item ever arrives and the
broadcast receiver simply parks. The shape that works is `unfold` carrying the
inner stream in an `Option` and dropping it on the settling item: the next poll
ends without touching the inner stream, and the drop is also what releases the
subscription. The general form: "inclusive take" is not a combinator futures
gives you, and reaching for the exclusive one quietly inverts the bug.

**Distinguish "last piece of a thing" from "the thing is over".** The predicate
that ends a subscription cannot be the one that answers "is this final", because
an artifact's `last_chunk` marks the end of *that artifact* while the task keeps
working and may emit several more. The old `UpdateEvent::is_final` merged both
and would have truncated a streaming response mid-task had anything used it.
Name such predicates after the question the caller is actually asking
(`settles_task`), not after the field they happen to read.

**Subscribing to a finished task is an error, not an empty subscription.**
`a2a.proto` says `SubscribeToTask` returns `UnsupportedOperationError` on a
terminal task, and we answered with the snapshot plus an empty stream instead —
defensible in isolation (nothing further can ever be broadcast for it) and
wrong on the wire, because a subscription that opens and closes without an
event is indistinguishable from an agent that has not spoken yet. A caller that
only reads events, which is what subscribing is for, saw nothing at all.
Changed 2026-08-21. Two things fell out of it. The check stays conditional on
`from_event_id` being unset — resuming after a disconnect on a task that has
since finished is exactly when the replay buffer matters, so refusing there
would break the call that exists to recover. And `a2acli`'s wait now takes the
polling fallback whenever the task settled before the subscription opened,
which is why `poll_until_settled` reads before it sleeps: sleeping first
charged every fast agent an interval it did not need.

**An error answering a streaming call is not a stream, and status codes will
not tell you.** A JSON-RPC error is HTTP 200 with a JSON body, so a client that
gates only on `status().is_success()` hands it to its SSE reader, which finds
no frames and reports a subscription that ended. The caller sees silence and
exits 0 — the one response the server took care to explain is the one that gets
thrown away. Both CLIs did this: ours against the upstream agent, and the
official `a2acli` against a server with no streaming backend. Wherever a call
can answer either with a stream or with an error over the same 200, the content
type is the discriminator; and a response carrying none has to keep being read
as a stream, because reading a body to inspect it hangs on a stream that has
nothing to say yet.

**ProtoJSON omits an empty REQUIRED field, so the default value is off the
wire.** `AgentSkill.tags` is `REQUIRED` in `a2a.proto` and `SimpleAgentInfo`
built every skill with an empty one, so the served card had no `tags` key —
and the official `a2acli`, which models it as non-optional, refused the card.
It fetches the card before every call, so *every* subcommand failed with
"error decoding response body", which reads like a broken server rather than
one missing field. The class is wider than that field: any REQUIRED string,
list or message left at its default disappears the same way, and the failure
always lands on the consumer. Where a field is REQUIRED, make the API demand a
value rather than defaulting one — a builder that accepts no tags is a builder
that produces uncallable agents. `agent_card_required_fields_test` pins the
card's list.

**matchit cannot route the spec's `{id}:verb` paths, and the workaround has to
live in the handler.** `POST /tasks/{id=*}:cancel` and `GET
/tasks/{id=*}:subscribe` put the verb on the same segment as the parameter;
`{id}` already claims that segment, so the literal form conflicts with
`/tasks/{id}` and axum rejects it. Serving only the slash aliases
(`/tasks/{id}/cancel`) is not a substitute — official clients send the
canonical form, and it *matches* `/tasks/{id}`, so the failures are `405` on
cancel and, worse, a task returned as JSON to a subscriber waiting on an event
stream. The verb therefore arrives inside the captured id and is split off
there. A rewriting middleware would be tidier and does not work: axum layers
run after routing, and wrapping the router in an outer service stops it being a
`Router` that `merge` accepts.

**A stream that can only be closed by an event nobody will send stays open.**
`send_streaming_message` ended its stream on the settling update — correct for
an agent that works in the background, and a hang for one that finishes inside
`process_message`, which returns a `COMPLETED` task having broadcast nothing.
The subscription is a broadcast receiver: with the sender alive it parks
forever rather than ending. Whenever a stream's termination depends on an event
from elsewhere, ask what closes it when that elsewhere has already finished —
`subscribe` had the answer (short-circuit a terminal task) and the send path
did not.

**A `oneshot` test that lets the router own the adapter cannot prove a stream
ends.** The first version of the regression test for the hang above passed
without the fix. `rest_router(a)` moves the only `Arc`, so the router — and the
streaming handler, and its broadcast sender — drops when the response is
produced, which ends the receiver by itself. A served agent outlives its
responses. Hold the adapter across the body read (`rest_router(a.clone())`), or
the assertion is about the test's own drop order.

**A test that sleeps for a server to start has two bugs, and polling fixes one.**
`authenticated_principal_test` bound `127.0.0.1:8199` and slept 200ms; it failed
once under a full workspace run and passed alone. Either cause explains that —
the sleep being short under load, or another test binary holding the port — and
polling the socket only answers the first. Binding the listener in the test and
handing it to `HttpServer::serve_on` answers both: port 0 picks whatever is
free, `local_addr()` says which, and the kernel queues connections from the bind
onward, so a client can connect before the serve future is polled. There is no
readiness window left to wait out. A `free_port()` helper that binds and
releases is the same trap with a smaller window — the port is free when it is
read and can be taken before it is claimed.

**Retention measures idleness from writes, and a read does not count.**
`SqlxTaskStorage` gets its timestamps from `updated_at` columns, which a `SELECT`
does not touch; `InMemoryTaskStorage` had no timestamps at all and needed a map
of its own. Making that map bump on reads was tempting and would have made the
two stores disagree about what "idle" means — two retention policies wearing one
name. So both expire a context that is only ever read, and the rule is on
`RetentionPolicy` rather than in either adapter. The cost is real: a long-lived
`user:` fact that is read on every turn and rewritten never will expire. That is
the price of not recording reads, which is the thing worth not paying for.

**The price above is now optional, and the window is what makes it payable.**
(2026-08-25)

The entry above is unchanged as the default and as the reasoning: a read that
recorded itself would be a write per turn, and that is the cost worth refusing.
What `ReadRefresh` adds is that the refusal only has to be total if the refresh
is unconditional. A read refreshes a principal's `user:` bag only once the bag
is already older than a window, so however often it is read the extra writes are
one per principal per window — which is a different quantity from "one per turn",
and the only reason the knob exists.

It lives on the domain next to `RetentionPolicy`, for the reason quoted above:
two stores deciding separately what keeps a bag alive would be the same two
policies wearing one name. Both adapters read one value, in the two shapes they
can use — the SQL store binds `cutoff` into a statement, the in-memory store
asks `due` about a timestamp it is already holding. `halfway_through` derives
the window from the policy a sweep will run under, because two numbers that have
to stay in a fixed relation are one number and a mistake waiting.

Only the `user:` bucket. A context in use is written to by its own task history,
so its idleness maintains itself; the `user:` bag is the one that can be read
every turn for a week and written never. And the unit is the principal rather
than the key, matching `delete_user_state_idle_for` — refreshing one key at a
time would keep a bag that remembers somebody's city and not their name.

The SQL side writes blind — one conditional `UPDATE` rather than a read to
decide followed by a write. Not an optimization: `updated_at` is a
`timestamptz`, the `Any` driver decodes text, integers, floats, booleans and
bytes, and it converts a row whole, so selecting it alongside the bag would fail
every `load_state` on PostgreSQL. The `UPDATE` matches the primary key's
`(scope, scope_key)` prefix, usually touches nothing, and leaves no dead tuple
when it does not.

**SQLite's `foreign_keys` is a per-connection pragma, and the cascades depend on
it.** SQLite defaults it *off*, so `ON DELETE CASCADE` in `migrations/sqlite/` is
decoration until each connection says otherwise. It has been on all along —
sqlx's `SqliteConnectOptions` defaults it true and the `Any` driver inherits
that — but nothing in this repo said so, which made it a guarantee borrowed from
a dependency's default for a schema that cannot work without it. Set explicitly
in `after_connect` as of 2026-08-21, with a test that reads the pragma back off a
pooled connection and one that deletes a task and checks its history went too.
There is no other place to put it: the `Any` driver parses URLs itself and
rejects SQLite's own parameters, so `?foreign_keys=…` does not reach the driver
in either direction.

**A sweep counts what both stores can count.** `Swept::messages` first came off
`rows_affected` on the `task_history` delete, and the SQLite store reported three
where the in-memory store reported two — `task_history` holds status transitions
as well as messages, and the in-memory conversation log holds only messages. The
number was accurate about rows and useless for comparing the adapters. It is now
a `COUNT(*) … WHERE message IS NOT NULL` taken inside the sweep transaction,
which is the same predicate `load` reads the conversation by. Where two adapters
report a number under one name, the name has to be a quantity they both have.

**A sweep is global, so a test that sweeps needs a database to itself.** The
in-memory and SQLite cases get one for free — a fresh store is a fresh database.
PostgreSQL is a server, and eight cases sweeping one database delete each other's
contexts and then disagree about the counts. `retention_test.rs` creates a
database per case, named after the case, so a run reuses the same eight rather
than accumulating them and no case can drop one another is using. The
alternative — unique ids per case and assertions that count only their own rows —
was rejected because `Swept` counts what the sweep deleted, and the sweep does
not know whose rows they were.

**`EnvFilter::from_default_env()` enables nothing when `RUST_LOG` is unset.** It
made `korps run` start a server and print absolutely nothing. Any new binary needs
an explicit fallback filter.

**rustls ignores `SSL_CERT_FILE`, so a TLS-intercepting proxy breaks every
outbound call and nothing outside the binary can fix it.** With reqwest's
`rustls-tls` alone the trust anchors are the compiled-in webpki roots; the
environment variables every other tool honours (`SSL_CERT_FILE`,
`REQUESTS_CA_BUNDLE`) do nothing. Found in a Docker Sandbox that re-signed all
egress with a per-machine "Docker Sandboxes Proxy CA": every LLM call died as
`error sending request for url (...)` with no cause attached, indistinguishable
from the network being down, while `curl` in the same shell worked — which is the
tell, since curl reads the OS store. The workspace `reqwest` dependency now
enables `rustls-tls-native-roots` alongside `rustls-tls`; reqwest's two root
stores are **additive**, so webpki stays the floor and the OS store adds whatever
CA the operator installed.

**Superseded on 2026-09-03 by reqwest 0.13**, whose `rustls` feature verifies
through `rustls-platform-verifier`. The trust store is now the platform's — on
Linux the OS bundle, or `SSL_CERT_FILE` / `SSL_CERT_DIR` *instead of* it when
either is set, so the variable works and works the way curl's does. The
trade: there is no compiled-in webpki floor any more. A machine with no CA
bundle at all does not fall back to public roots, it fails to *build* the
client with "No CA certificates were loaded from the system" — and
`reqwest::Client::new()` unwraps that, which is why nothing in the workspace
calls it any more: every client comes through a fallible `http_client()`, and
the LLM providers, negotiation, the CLI and the SQL storage builder report the
failure. Proven by probe: a request through the new stack reached a public
host with the OS bundle, and the same binary failed at construction with
`SSL_CERT_FILE=/dev/null`. An image that ships an agent
ships `ca-certificates`; that is a one-line `Dockerfile` fact, where a
runtime fallback to webpki would have hidden a missing bundle until the first
MITM proxy. The ConnectRPC client is on its own stack (hyper-rustls through
`connectrpc`, `ring`, webpki roots only) and did not move — it still does not
see the OS store, which is the §5 knot in `TODO.md` from the other end.

Worth knowing how narrow the reproduction was: interception is a *policy*, not a
property of sandboxing. `sbx` v0.38 under the `balanced` policy tunnels allowed
hosts, so agents see real certificates and even the unfixed binary works; the
old bundled v0.12 plugin intercepted everything. The fix is not really about
Docker Sandboxes at all — a corporate MITM gateway is the common case, and it
fails the same way.

**A `Network error` variant that drops the source is a debugging dead end.**
The proxy-CA failure above reported only `error sending request for url (...)`.
`reqwest::Error`'s `Display` deliberately omits the source chain, so the
certificate error underneath was invisible; diagnosing it needed the *sandbox's*
network log to prove the request had reached the proxy at all. Anywhere a
`reqwest::Error` is wrapped, walk `std::error::Error::source()` into the message.

Fixed 2026-08-16 with a `describe_transport_error` in each crate that flattens
one into a string (`a2a_llm`, `a2a_rs::adapter::error`). Two copies rather than
one shared helper on purpose: `a2a-llm` does not depend on `a2a-rs` and should
not start doing so for eight lines. It takes
`&dyn Error` rather than `&reqwest::Error` so the SSE stream's
`EventStreamError` wrapper is covered by the same rule — a wrapper is exactly
where a cause chain gets lost.

Amended 2026-12-25: it is `describe_error` in `a2a-rs`, and used for what
`openidconnect` returns as well. A provider that could not be reached was
`Request failed`, and a token signed with an algorithm that is not accepted was
`Signature verification failed`.

**A ConnectRPC stream error is the end of the stream.** (2026-09-23)
From `connectrpc` 0.9, `ServerStream::message()` returns every terminal
outcome as an `Err`: a refusal in the END_STREAM envelope, a decode failure, a
dropped connection. It then returns the same `Err` on every later call. A loop
that yields an error and polls again never ends. `HttpClient::subscribe_to_task`
yields one error and stops, and `connectrpc_error_test` fails if it repeats.

---

## Release pipeline

release-plz is PR-driven on push to master. Merging the "chore: release" PR is
what ships; tags are an *output*, never pushed by hand.

- Each crate versions and tags **independently** (`{package}-v{version}`) and
  they have diverged — check the crate's own `Cargo.toml`, never assume a shared
  number. There is no umbrella `v*` tag; carrying both broke the changelog
  compare-links at 0.3.0, which is why `release-plz.toml` pins the tag template
  and uses the `release_link` variable.
- **Per-crate `CHANGELOG.md` files are generated** by release-plz from
  conventional commits. Do not hand-edit them.
- **The root `CHANGELOG.md` is hand-written.** It is the workspace-level record
  and the place to write prose about a change; that is where the `[Unreleased]`
  section lives.
- **The publish job runs on every push to master, with no commit-subject gate.**
  `release-plz release` is a no-op unless a crate's version is ahead of
  crates.io, so ordinary merges publish nothing and the merge button used for
  the release PR no longer matters. The gate this replaced tried to recognize
  the merged release PR by subject, and had to match both a squash merge
  (`chore: release`) and a merge commit (`Merge pull request #N from
  OWNER/release-plz-…`). On 2026-08-15 it skipped the publish twice: the bumps
  landed on master, crates.io stayed on the previous release, no tags were
  written, and the workflow still reported success. It also meant one transient
  network failure stranded the release until someone dispatched the job by hand.
  What actually prevents an uncontrolled publish is `guard-version-bump.yml`,
  which fails any PR editing a package `version = "…"` outside the release PR,
  plus branch protection requiring every change to arrive through a PR.
- **A skipped publish looks like release-plz re-proposing the same bump.**
  Version numbers come from the last *published* release, not from the
  `Cargo.toml` on master, so an unpublished bump makes every later push open a
  release PR proposing that identical bump again. If a release PR keeps
  reappearing with versions master already carries, check crates.io and the tags
  before merging it again — merging changes nothing. Now that the release job is
  ungated the next push to master retries the publish by itself; a manual
  `workflow_dispatch` of `Release-plz` forces it immediately.
- **The binary build is a dependent job, not a tag trigger.** `release-plz.yml`
  reads the release command's `releases` output (one object per published crate,
  each with `package_name`/`version`/`tag`), pulls the `a2acli` tag out of it,
  and calls `release-binaries.yml` as a reusable workflow in the same run. The
  old `on: push: tags: a2acli-v*` never fired — release-plz pushes that tag with
  `GITHUB_TOKEN`, and a token-pushed tag does not start a workflow — which is why
  every release used to need a manual dispatch. `workflow_dispatch` is still
  there for rebuilding assets on an existing tag.
- **CI on the release PR needs a real credential; nothing else does.** A PR
  opened with the default `GITHUB_TOKEN` starts no workflows, so release PRs ran
  with zero checks — the bumped versions and the regenerated `Cargo.lock` went
  in unverified. Both release-plz jobs now authenticate with the `RELEASE_TOKEN`
  secret, a PAT with Contents + Pull requests write, via
  `${{ secrets.RELEASE_TOKEN || secrets.GITHUB_TOKEN }}`. The fallback means
  removing the secret degrades the pipeline to bot-authored PRs rather than
  breaking it. If `release-pr` starts failing with a 403 on `POST /pulls`, the
  PAT lost Pull requests write or expired — that is the first thing to check.
