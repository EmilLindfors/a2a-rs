# SQLx storage

`SqlxTaskStorage` keeps an agent's tasks, their history and artifacts, webhooks, stream events and
conversations in SQLite or PostgreSQL. It implements the same ports as `InMemoryTaskStorage` and
takes its place without another change to the agent.

## Setup

```bash
cargo add a2a-rs --features sqlite            # SQLite
cargo add a2a-rs --features postgres          # PostgreSQL
cargo add a2a-rs --features sqlite,postgres   # the URL decides, at runtime
```

| URL | Backend |
|---|---|
| `sqlite::memory:` | SQLite, one database per store, gone when it is dropped |
| `sqlite:tasks.db` | SQLite file, made if it is not there. `?mode=rw` wants it to be |
| `postgres://user:pass@host/db` | PostgreSQL |

MySQL is not supported. Its URLs are recognized only so that the error can say so.

```rust,no_run
use a2a_rs::adapter::storage::SqlxTaskStorage;
use a2a_rs::domain::TaskState;
use a2a_rs::port::AsyncTaskLifecycle;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let storage = SqlxTaskStorage::new("sqlite:tasks.db").await?;

    // An agent leaves this to its message handler. The ports can be used directly
    // as well.
    let (task, context) = ("task-1".parse()?, "context-1".parse()?);
    storage.create(&task, &context).await?;
    storage.update_status(&task, TaskState::Working, None).await?;

    // The task, with its ten most recent messages.
    let stored = storage.get(&task, Some(10)).await?;
    println!("{:?} since {:?}", stored.status.state, stored.status.timestamp);
    Ok(())
}
```

## Options

`SqlxTaskStorage::new` takes a URL and leaves the rest at its default. The builder has the rest:

```rust,no_run
use std::time::Duration;

use a2a_rs::adapter::HttpPushNotificationSender;
use a2a_rs::adapter::storage::SqlxTaskStorage;

# async fn open() -> Result<(), a2a_rs::A2AError> {
let storage = SqlxTaskStorage::builder("postgres://user:pass@localhost/a2a")
    .max_connections(20)
    .acquire_timeout(Duration::from_secs(10))
    .push_sender(HttpPushNotificationSender::any_address()?)
    .migrations(["CREATE TABLE IF NOT EXISTS my_agent (id TEXT PRIMARY KEY)"])
    .connect()
    .await?;
# Ok(())
# }
```

| Method | Default | What it sets |
|---|---|---|
| `max_connections` | 10 | The size of the pool. PostgreSQL shares its limit among all agents on the server |
| `acquire_timeout` | 30 s | How long a query waits for a free connection |
| `log_statements` | off | Logs every statement at `DEBUG` |
| `push_sender` | HTTP, with `http-client` | What calls webhooks. The default calls public addresses only, `any_address` also `localhost` and private ones |
| `migrations` | none | Your own SQL, run after the store's, in the dialect of the URL |
| `event_log_capacity` | 1024 per task | How many events a stream can resume over |
| `claim_cache` | 5 s | How long the owner of a context is remembered without asking the database |
| `read_refresh` | off | Has reading a caller's state count as using it, for retention |

`DatabaseConfig::from_env` reads the pool's settings from the environment, and
`SqlxStorageBuilder::from_config` starts a builder from them:

| Variable | Default |
|---|---|
| `DATABASE_URL` | required |
| `DATABASE_MAX_CONNECTIONS` | 10 |
| `DATABASE_TIMEOUT_SECONDS` | 30 |
| `DATABASE_ENABLE_LOGGING` | `false` |

## Schema

The store brings its schema up to date when it connects. Each migration checks what is there, so
they run on every start, on PostgreSQL under an advisory lock so that several agents can start at
once. An agent of an earlier version may go on using the database while others are replaced, except
where the changelog says otherwise.

| Table | What it holds |
|---|---|
| `tasks` | One row per task with its state, and a version that every write counts up |
| `task_history` | The messages of a task and the states it went through, in order |
| `task_artifacts` | Its artifacts |
| `task_events` | Its latest stream events, for a client that resumes |
| `push_notification_configs` | The webhooks of a task, with the credentials they are called with |
| `contexts` | Who a conversation belongs to |
| `context_digests` | Summaries of its older messages |
| `context_state` | What the agent remembers of a conversation or a caller |

The schema is written twice, in `migrations/sqlite/` and `migrations/postgres/`, because identity
columns, timestamp defaults and triggers differ. The queries are written once, and an internal
`Dialect` holds the few differences. JSON is stored as text on both: the store never queries into it.

## Retention

Nothing is deleted unless you say so. `AsyncRetention::sweep` deletes what has been idle for as long
as a policy says, and it is the agent that calls it, once a day for example:

```rust,no_run
use std::time::Duration;

use a2a_rs::adapter::storage::SqlxTaskStorage;
use a2a_rs::domain::RetentionPolicy;
use a2a_rs::port::AsyncRetention;

# async fn sweep(storage: SqlxTaskStorage) -> Result<(), a2a_rs::A2AError> {
const MONTH: Duration = Duration::from_secs(30 * 24 * 60 * 60);
let policy = RetentionPolicy::keep_everything().delete_contexts_idle_for(MONTH);
storage.sweep(&policy, chrono::Utc::now()).await?;
# Ok(())
# }
```

A context goes with its tasks, messages and state. One with a task that is still being worked on
stays.

## In production

- **Several processes** can share a database. A live stream carries only what its own process
  announces, though, so send the clients of a task to the process that works on it.
- **SQLite** has one writer at a time. For more than one busy agent, use PostgreSQL.
- **Webhook credentials** are stored as the client gave them. Guard the database accordingly.

## Examples and tests

```bash
cargo run -p a2a-rs --example sqlx_storage_demo --features sqlite
DATABASE_URL=sqlite:tasks.db cargo run -p a2a-rs --example sqlx_storage_demo --features sqlite
cargo run -p a2a-rs --example storage_comparison --features sqlite
```

The SQLite tests need nothing. The PostgreSQL ones need a server, and skip themselves without:

```bash
docker run --rm -e POSTGRES_PASSWORD=a2a -e POSTGRES_DB=a2a -p 5432:5432 postgres:17
A2A_TEST_POSTGRES_URL=postgres://postgres:a2a@localhost/a2a cargo test -p a2a-rs --features full
```
