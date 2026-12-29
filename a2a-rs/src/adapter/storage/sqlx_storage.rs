//! SQLx-based task storage implementation.
//!
//! Persists tasks, history, push configs and conversations to SQLite or
//! PostgreSQL. The backend is chosen from the URL scheme at runtime, over sqlx's
//! `Any` driver, so both are served by one set of queries; the differences live
//! in one internal type, `Dialect`.

#[cfg(feature = "sqlx-storage")]
use async_trait::async_trait;
#[cfg(feature = "sqlx-storage")]
use serde_json;
#[cfg(feature = "sqlx-storage")]
use sqlx::{
    AnyPool, AssertSqlSafe, ConnectOptions, Row, SqlSafeStr, SqlStr,
    any::{AnyConnectOptions, AnyPoolOptions},
};
#[cfg(feature = "sqlx-storage")]
use std::{
    collections::HashMap,
    str::FromStr,
    time::{Duration, Instant},
};

#[cfg(feature = "sqlx-storage")]
use crate::adapter::business::push_notification::{PushNotificationSender, call_each};

#[cfg(feature = "sqlx-storage")]
#[cfg(feature = "http-client")]
use crate::adapter::business::push_notification::HttpPushNotificationSender;
#[cfg(feature = "sqlx-storage")]
#[cfg(not(feature = "http-client"))]
use crate::adapter::business::push_notification::NoopPushNotificationSender;

#[cfg(feature = "sqlx-storage")]
use crate::domain::{
    A2AError, Access, Artifact, Caller, ContextClaim, ContextId, ContextState, Conversation,
    Digest, ListTasksParams, ListTasksResult, Message, ReadRefresh, Remembered, RetentionPolicy,
    Seq, SequencedMessage, StateKey, StateScope, Swept, Task, TaskArtifactUpdateEvent, TaskId,
    TaskPushNotificationConfig, TaskState, TaskStateExt, TaskStatus, TaskStatusUpdateEvent,
    VersionedTask,
};
#[cfg(feature = "sqlx-storage")]
use crate::port::{
    AsyncContextOwnership, AsyncContextStateStore, AsyncConversationStore, AsyncEventLog,
    AsyncNotificationManager, AsyncPushNotifier, AsyncRetention, AsyncTaskArtifacts,
    AsyncTaskLifecycle, AsyncTaskQuery, AsyncTaskVersioning, Replay, SeqEvent, UpdateEvent,
    context_state::scope_key,
};

#[cfg(feature = "sqlx-storage")]
use std::sync::Arc;

#[cfg(feature = "sqlx-storage")]
/// SQLx-based task storage for persistent storage.
///
/// Persistence-only: streaming fan-out lives in
/// [`InMemoryStreamingHandler`](crate::adapter::InMemoryStreamingHandler) and
/// push-webhook delivery behind the [`AsyncPushNotifier`] port (handed out via
/// [`push_notifier`](Self::push_notifier)). The store still owns push-config
/// CRUD ([`AsyncNotificationManager`]) — that is config persistence.
pub struct SqlxTaskStorage {
    /// Database pool, over the driver the URL scheme selected.
    pool: AnyPool,
    /// Which SQL the queries are rendered in. Fixed at connect time from the
    /// same URL the pool was opened with.
    dialect: Dialect,
    /// What calls the webhooks stored here. See [`StoredWebhooks`].
    push_sender: Arc<dyn PushNotificationSender>,
    /// How many events per task the stream log keeps; `None` keeps all of them.
    event_log_capacity: Option<u64>,
    /// Whether a read of a principal's `user:` bag counts as keeping it alive.
    /// [`ReadRefresh::never`] by default, matching the in-memory store.
    read_refresh: ReadRefresh,
    /// The settled ownership answers this store has already read back, if it
    /// was given a window to remember them for. See [`ClaimCache`].
    ///
    /// Behind an `Arc` so a clone shares it. Two clones with a cache each would
    /// each hold entries the other's sweep evicted, which is the one way this
    /// could hold an answer the row no longer agrees with for longer than the
    /// TTL.
    claim_cache: Option<Arc<ClaimCache>>,
}

#[cfg(feature = "sqlx-storage")]
use super::database_config::DatabaseType;
#[cfg(feature = "sqlx-storage")]
use super::dialect::Dialect;
#[cfg(feature = "sqlx-storage")]
use super::page::{PagePosition, unknown_page_token};

/// The `status_state` spelling of a task state.
///
/// One copy. It was written out at five sites — three that update a task, one
/// that appends history, and the list filter — against a sixth match in
/// `row_to_task` that reads it back, and anything the writer spells differently
/// from the reader comes back as `TaskState::Unknown`.
#[cfg(feature = "sqlx-storage")]
fn state_str(state: TaskState) -> &'static str {
    match state {
        TaskState::Submitted => "submitted",
        TaskState::Working => "working",
        TaskState::InputRequired => "input-required",
        TaskState::Completed => "completed",
        TaskState::Canceled => "canceled",
        TaskState::Failed => "failed",
        TaskState::Rejected => "rejected",
        TaskState::AuthRequired => "auth-required",
        TaskState::Unknown => "unknown",
    }
}

/// What the message columns hold for a status carrying `message`.
///
/// `None` is an answer rather than an absence to skip: the message belongs to
/// the *current* status, so a transition carrying none has to clear what the
/// last one left. `Task::update_status` replaces the whole `TaskStatus`, and
/// this is the storage-side half of that.
#[cfg(feature = "sqlx-storage")]
fn message_json(message: Option<&Message>) -> Result<Option<String>, A2AError> {
    message
        .map(serde_json::to_string)
        .transpose()
        .map_err(|e| A2AError::DatabaseError(format!("Failed to serialize message: {e}")))
}

/// Read a time the dialect rendered with [`Dialect::status_at`].
#[cfg(feature = "sqlx-storage")]
fn parse_status_at(text: &str) -> Result<::buffa_types::google::protobuf::Timestamp, A2AError> {
    let at = chrono::DateTime::parse_from_rfc3339(text).map_err(|e| {
        A2AError::DatabaseError(format!("Failed to parse status time {text:?}: {e}"))
    })?;
    Ok(::buffa_types::google::protobuf::Timestamp {
        seconds: at.timestamp(),
        nanos: at.timestamp_subsec_nanos() as i32,
        ..Default::default()
    })
}

/// How many events per task [`SqlxTaskStorage`] keeps for stream resumption.
///
/// Four times what the in-memory log holds: rows are cheaper than process
/// memory, and the reason to persist the log at all is to cover a disconnection
/// long enough that the process may not be the same one afterwards.
#[cfg(feature = "sqlx-storage")]
pub const DEFAULT_EVENT_LOG_CAPACITY: u64 = 1024;

/// How long [`SqlxTaskStorage`] remembers a context's settled owner.
///
/// Seconds, not the process lifetime, and that is the whole design: the memo
/// exists to collapse the several ownership questions *one turn* asks, not to
/// stop asking across turns. See [`SqlxStorageBuilder::claim_cache`].
#[cfg(feature = "sqlx-storage")]
pub const DEFAULT_CLAIM_CACHE_TTL: Duration = Duration::from_secs(5);

/// How many contexts a [`ClaimCache`] holds before it starts over.
#[cfg(feature = "sqlx-storage")]
const CLAIM_CACHE_CAPACITY: usize = 1024;

/// The settled ownership answers this process has already read back.
///
/// A cache of an authorization input needs an argument, and this is it: no
/// caller can change the value cached. A claim is written once, by the first
/// caller that is not the agent, and a caller never reassigns it — `Open`
/// stays open and `Owner(x)` stays `x`. So a hit is not a second opinion about
/// who owns a context, it is the same answer read less often.
///
/// Two things *can* change a row. A retention sweep deletes it, after which a
/// different principal may claim the id afresh; and the agent may close an
/// `Open` context with [`AsyncContextOwnership::claim_context`], or make a
/// principal's own claim an assigned one. Four things bound those:
///
/// - Only settled answers go in. The absent row and the agent's unclaimed one
///   — the cases a caller has to act on by writing — are never cached, so the
///   claiming path is unchanged.
/// - This store evicts what it deletes or re-claims, so a sweep or a claim it
///   runs itself cannot leave a stale entry behind.
/// - A sweep or claim run by *another* replica cannot, which is what the TTL
///   is for. The window a sweep leaves needs that replica to sweep a context
///   idle for days, a different principal to re-claim the same id, and this
///   replica to serve a request against it — all within a few seconds.
/// - A claim only ever narrows `Open` to one owner, or turns `Owner(x)` into
///   `Assigned(x)`, which admits the same callers. So the window it leaves is
///   a context staying open a few seconds longer here than on the replica that
///   closed it — which is what it was until then everywhere. A reservation
///   leaves no window at all: it takes only an absent or unclaimed context,
///   and neither is ever cached.
///
/// Storing the claim rather than the verdict is what keeps one entry from
/// admitting the wrong caller: [`ContextClaim::access`] still runs per request.
#[cfg(feature = "sqlx-storage")]
struct ClaimCache {
    /// Cleared whole at [`CLAIM_CACHE_CAPACITY`] rather than evicted one at a
    /// time. A miss costs one `SELECT`, and for a memo measured in seconds that
    /// is not worth an LRU — or the dependency one would come with.
    entries: std::sync::Mutex<HashMap<String, (ContextClaim, Instant)>>,
    ttl: Duration,
}

#[cfg(feature = "sqlx-storage")]
impl ClaimCache {
    fn new(ttl: Duration) -> Self {
        Self {
            entries: std::sync::Mutex::new(HashMap::new()),
            ttl,
        }
    }

    /// What this process last read for `context_id`, if that was recent enough.
    ///
    /// A poisoned lock reads as a miss: the fallback is the `SELECT` this exists
    /// to skip, and failing a request over a cache is the wrong trade.
    fn get(&self, context_id: &str) -> Option<ContextClaim> {
        let entries = self.entries.lock().ok()?;
        let (claim, at) = entries.get(context_id)?;
        (at.elapsed() < self.ttl).then(|| claim.clone())
    }

    fn insert(&self, context_id: &str, claim: &ContextClaim) {
        let Ok(mut entries) = self.entries.lock() else {
            return;
        };
        if entries.len() >= CLAIM_CACHE_CAPACITY {
            entries.clear();
        }
        entries.insert(context_id.to_string(), (claim.clone(), Instant::now()));
    }

    fn forget(&self, context_id: &str) {
        if let Ok(mut entries) = self.entries.lock() {
            entries.remove(context_id);
        }
    }
}

/// How the pool is opened. Applied to both the main pool and the
/// one-connection migration pool, which connect to the same database.
#[cfg(feature = "sqlx-storage")]
struct PoolSettings {
    max_connections: u32,
    acquire_timeout: Duration,
    log_statements: bool,
}

#[cfg(feature = "sqlx-storage")]
impl Default for PoolSettings {
    /// sqlx's own pool defaults, so an unconfigured store is sized as it was
    /// before there was anything to configure. Statement logging is the one
    /// departure: sqlx logs every statement at `DEBUG` by default, and this
    /// crate makes that a choice (see [`SqlxStorageBuilder::log_statements`]).
    fn default() -> Self {
        Self {
            max_connections: 10,
            acquire_timeout: Duration::from_secs(30),
            log_statements: false,
        }
    }
}

#[cfg(feature = "sqlx-storage")]
impl PoolSettings {
    fn connect_options(&self, url: &str) -> Result<AnyConnectOptions, A2AError> {
        let options = AnyConnectOptions::from_str(url)
            .map_err(|e| A2AError::DatabaseError(format!("Invalid database URL '{url}': {e}")))?;

        Ok(if self.log_statements {
            options
        } else {
            options.disable_statement_logging()
        })
    }
}

/// Builds a [`SqlxTaskStorage`]: see [`SqlxTaskStorage::builder`].
#[cfg(feature = "sqlx-storage")]
pub struct SqlxStorageBuilder {
    url: String,
    pool: PoolSettings,
    push_sender: Option<Arc<dyn PushNotificationSender>>,
    additional_migrations: Vec<String>,
    event_log_capacity: Option<u64>,
    read_refresh: ReadRefresh,
    claim_cache_ttl: Option<Duration>,
}

#[cfg(feature = "sqlx-storage")]
impl SqlxStorageBuilder {
    /// Take the URL and the pool settings from a [`DatabaseConfig`](super::DatabaseConfig).
    pub fn from_config(config: &super::database_config::DatabaseConfig) -> Self {
        SqlxTaskStorage::builder(&config.url)
            .max_connections(config.max_connections)
            .acquire_timeout(Duration::from_secs(config.timeout_seconds))
            .log_statements(config.enable_logging)
    }

    /// Cap the connection pool. Defaults to 10, sqlx's own default.
    ///
    /// On PostgreSQL this is a share of a server-wide limit, so a fleet of
    /// agents against one server is the case worth setting it for.
    pub fn max_connections(mut self, max: u32) -> Self {
        self.pool.max_connections = max;
        self
    }

    /// How long a query waits for a free connection before failing. Defaults
    /// to 30 seconds, sqlx's own default.
    pub fn acquire_timeout(mut self, timeout: Duration) -> Self {
        self.pool.acquire_timeout = timeout;
        self
    }

    /// Log every statement the store executes, at `DEBUG` through the `log`
    /// crate (which `tracing-subscriber` bridges into tracing). Off by default.
    pub fn log_statements(mut self, log: bool) -> Self {
        self.pool.log_statements = log;
        self
    }

    /// Deliver push notifications through this sender rather than the default
    /// (HTTP with the `http-client` feature, a no-op without it).
    ///
    /// `HttpPushNotificationSender::any_address` is the one for webhooks on this
    /// machine or in its network, which the default refuses.
    pub fn push_sender(mut self, sender: impl PushNotificationSender + 'static) -> Self {
        self.push_sender = Some(Arc::new(sender));
        self
    }

    /// How many of a task's stream events to keep for resumption, past which
    /// the oldest are dropped as new ones arrive. Defaults to
    /// [`DEFAULT_EVENT_LOG_CAPACITY`].
    ///
    /// The cap is what bounds one task; a retention sweep is what bounds their
    /// number. A client disconnected for longer than this many events is told
    /// the log cannot cover it and resumes from the task snapshot instead, so
    /// raising it buys longer disconnections and costs rows.
    ///
    /// `None` keeps every event, which leaves the table growing with nothing but
    /// the sweep to reclaim it.
    pub fn event_log_capacity(mut self, capacity: Option<u64>) -> Self {
        self.event_log_capacity = capacity.map(|capacity| capacity.max(1));
        self
    }

    /// How long to remember a context's settled owner, past which it is read
    /// again. Defaults to [`DEFAULT_CLAIM_CACHE_TTL`]; `None` reads it every
    /// time.
    ///
    /// Ownership is checked on every conversation read, every state-bag read
    /// and every `remember`, so a turn asks it several times and gets the same
    /// answer — one that, once the context's row exists, can never change. This
    /// is what stops that costing a statement each.
    ///
    /// What the window buys back is a sweep run by *another* process. This
    /// store evicts what its own sweep deletes, but a second replica deleting a
    /// context that is then re-claimed by a different principal leaves this one
    /// admitting the old answer until the entry expires. Set `None` where that
    /// matters more than the statements — an audited store, or one whose
    /// contexts are swept aggressively enough to be recycled.
    pub fn claim_cache(mut self, ttl: Option<Duration>) -> Self {
        self.claim_cache_ttl = ttl;
        self
    }

    /// Let a read of a principal's `user:` bag count as keeping it alive.
    ///
    /// Off by default. See [`ReadRefresh`] for what it costs — one conditional
    /// `UPDATE` per `load_state`, writing at most once per principal per window
    /// — and [`ReadRefresh::halfway_through`] for wiring it from the
    /// [`RetentionPolicy`] a sweep will run under.
    pub fn read_refresh(mut self, read_refresh: ReadRefresh) -> Self {
        self.read_refresh = read_refresh;
        self
    }

    /// Run these statements after the framework's own migrations.
    ///
    /// The caller's own SQL, run verbatim, so it has to be written in the
    /// dialect the URL selects.
    pub fn migrations<S: AsRef<str>>(mut self, migrations: impl IntoIterator<Item = S>) -> Self {
        self.additional_migrations
            .extend(migrations.into_iter().map(|s| s.as_ref().to_string()));
        self
    }

    /// Open the pool, migrate, and hand back the store.
    pub async fn connect(self) -> Result<SqlxTaskStorage, A2AError> {
        if self.pool.max_connections == 0 {
            return Err(A2AError::DatabaseError(
                "max_connections must be greater than 0; a pool that hands out no connections \
                 fails every query"
                    .to_string(),
            ));
        }

        let (pool, dialect) = SqlxTaskStorage::connect(&self.url, &self.pool).await?;
        SqlxTaskStorage::run_additional_migrations(&pool, &self.additional_migrations).await?;

        let push_sender = match self.push_sender {
            Some(sender) => sender,
            #[cfg(feature = "http-client")]
            None => Arc::new(HttpPushNotificationSender::try_new()?),
            #[cfg(not(feature = "http-client"))]
            None => Arc::new(NoopPushNotificationSender),
        };

        Ok(SqlxTaskStorage {
            pool,
            dialect,
            push_sender,
            event_log_capacity: self.event_log_capacity,
            read_refresh: self.read_refresh,
            claim_cache: self
                .claim_cache_ttl
                .map(|ttl| Arc::new(ClaimCache::new(ttl))),
        })
    }
}

/// What `contexts.owner` holds for a claim: the principal, NULL for an open
/// context, and for the two states only this build understands — unclaimed
/// and reserved — a placeholder no principal can be.
///
/// The placeholder is for builds from before migration 009, which read
/// `owner` alone: to them NULL is open to everyone, so an unclaimed or
/// reserved row written with NULL would admit every caller while old and new
/// replicas run side by side, or after a rollback. A random value per row
/// makes them refuse everybody instead, since no authenticator will name a
/// principal it has never seen. This build ignores `owner` on those rows.
#[cfg(feature = "sqlx-storage")]
fn claim_owner(claim: &ContextClaim) -> Option<String> {
    match claim {
        ContextClaim::Owner(owner) | ContextClaim::Assigned(owner) => Some(owner.clone()),
        ContextClaim::Open => None,
        ContextClaim::Unclaimed | ContextClaim::Reserved => {
            Some(format!("a2a.unowned:{}", uuid::Uuid::new_v4()))
        }
    }
}

/// `contexts.claim` for a row the agent opened and nobody has claimed.
#[cfg(feature = "sqlx-storage")]
const CLAIM_UNCLAIMED: i64 = 0;
/// `contexts.claim` for a row a caller claimed: `owner` says who, or NULL for
/// open. What every row written before migration 009 is.
#[cfg(feature = "sqlx-storage")]
const CLAIM_BY_CALLER: i64 = 1;
/// `contexts.claim` for a row reserved for the agent.
#[cfg(feature = "sqlx-storage")]
const CLAIM_RESERVED: i64 = 2;
/// `contexts.claim` for a row the agent claimed for the principal in `owner`.
/// Kept, ownership and all, when a sweep empties it.
#[cfg(feature = "sqlx-storage")]
const CLAIM_ASSIGNED: i64 = 3;

/// What `contexts.claim` holds for a claim. Paired with [`claim_owner`]: the
/// two columns together are the claim.
#[cfg(feature = "sqlx-storage")]
fn claim_marker(claim: &ContextClaim) -> i64 {
    match claim {
        ContextClaim::Unclaimed => CLAIM_UNCLAIMED,
        ContextClaim::Open | ContextClaim::Owner(_) => CLAIM_BY_CALLER,
        ContextClaim::Reserved => CLAIM_RESERVED,
        ContextClaim::Assigned(_) => CLAIM_ASSIGNED,
    }
}

/// How many times [`AsyncContextOwnership`] writes a claim before giving up
/// on one a sweep keeps deleting under it.
#[cfg(feature = "sqlx-storage")]
const OWNERSHIP_ATTEMPTS: usize = 3;

#[cfg(feature = "sqlx-storage")]
fn context_access_denied(context_id: &str) -> A2AError {
    A2AError::ContextAccessDenied {
        context_id: context_id.to_string(),
    }
}

#[cfg(feature = "sqlx-storage")]
impl SqlxTaskStorage {
    /// Resolve the URL to a dialect, or say why it cannot be.
    ///
    /// Three ways this fails, and they need different answers: an unrecognized
    /// scheme, a recognized one with no adapter behind it (MySQL), and a
    /// recognized one whose driver was not compiled in.
    fn dialect_for(database_url: &str) -> Result<Dialect, A2AError> {
        let Some(database_type) = DatabaseType::from_url(database_url) else {
            return Err(A2AError::DatabaseError(format!(
                "Unrecognized database URL scheme in '{database_url}'. Expected sqlite: or \
                 postgres:, e.g. 'sqlite::memory:' or 'postgres://user:pass@localhost/a2a'"
            )));
        };

        let Some(dialect) = Dialect::of(database_type) else {
            return Err(A2AError::DatabaseError(format!(
                "{database_type} is not supported by SqlxTaskStorage. It stores tasks in SQLite \
                 or PostgreSQL; there is no {database_type} schema."
            )));
        };

        if !database_type.is_feature_enabled() {
            return Err(A2AError::DatabaseError(format!(
                "{database_type} detected from URL '{database_url}', but the '{}' feature is not \
                 enabled. Add `features = [\"{}\"]` to your a2a-rs dependency.",
                database_type.feature_name(),
                database_type.feature_name(),
            )));
        }

        Ok(dialect)
    }

    /// Say in a SQLite URL what the caller left out.
    ///
    /// A file that is not there yet is made, which SQLite does by itself and sqlx
    /// only for `mode=rwc`. A URL that names a mode keeps it.
    ///
    /// An in-memory database gets a name the whole pool can share.
    /// `sqlite::memory:` is an *anonymous* database, and sqlx names one by
    /// inventing `sqlx-in-memory-{n}` while parsing the URL. A typed
    /// `SqlitePool` parses once and every connection lands in the same one; the
    /// `Any` driver parses per connection, so a pool of ten would be ten empty
    /// databases and the second query would not see the first one's table.
    /// Pinning one name here keeps `sqlite::memory:` meaning what it means
    /// everywhere else — one database, private to this store.
    fn sqlite_url(database_url: &str) -> std::borrow::Cow<'_, str> {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

        let (path, parameters) = database_url.split_once('?').unwrap_or((database_url, ""));
        if !path.contains(":memory:") && !parameters.contains("mode=") {
            let separator = if parameters.is_empty() { "?" } else { "&" };
            let url = database_url.trim_end_matches('?');
            return std::borrow::Cow::Owned(format!("{url}{separator}mode=rwc"));
        }

        let anonymous_memory = (path.contains(":memory:") || parameters.contains("mode=memory"))
            && !parameters.contains("cache=shared");
        if !anonymous_memory {
            return std::borrow::Cow::Borrowed(database_url);
        }

        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        std::borrow::Cow::Owned(format!(
            "sqlite:file:a2a-in-memory-{n}?mode=memory&cache=shared"
        ))
    }

    /// Pool options carrying whatever this backend has to be told on every
    /// connection.
    ///
    /// Only SQLite has anything: `foreign_keys` is a per-*connection* pragma
    /// that SQLite itself defaults to off, so a schema with `ON DELETE CASCADE`
    /// in it means nothing until each connection turns it on. The cascades do
    /// work today, because sqlx's `SqliteConnectOptions` defaults it on — but
    /// that is sqlx's default rather than this crate's, and the `Any` driver
    /// rejects SQLite's URL parameters, so there is nowhere else a caller or
    /// this adapter could say it. The migrations write the constraints; this is
    /// what makes them hold. PostgreSQL enforces its own without being asked,
    /// and would not accept a `PRAGMA`.
    fn pool_options(dialect: Dialect) -> AnyPoolOptions {
        match dialect {
            Dialect::Sqlite => AnyPoolOptions::new().after_connect(|conn, _meta| {
                Box::pin(async move {
                    sqlx::query("PRAGMA foreign_keys = ON")
                        .execute(conn)
                        .await?;
                    Ok(())
                })
            }),
            Dialect::Postgres => AnyPoolOptions::new(),
        }
    }

    /// Open the pool and bring the schema up to date.
    async fn connect(
        database_url: &str,
        settings: &PoolSettings,
    ) -> Result<(AnyPool, Dialect), A2AError> {
        let dialect = Self::dialect_for(database_url)?;

        // The `Any` driver dispatches on the URL scheme at runtime, and it
        // panics if no driver was registered. Guarded by a `Once` inside sqlx,
        // so every constructor can call it.
        sqlx::any::install_default_drivers();

        let url = match dialect {
            Dialect::Sqlite => Self::sqlite_url(database_url),
            Dialect::Postgres => std::borrow::Cow::Borrowed(database_url),
        };
        let pool = Self::pool_options(dialect)
            .max_connections(settings.max_connections)
            .acquire_timeout(settings.acquire_timeout)
            .connect_with(settings.connect_options(&url)?)
            .await
            .map_err(|e| A2AError::DatabaseError(format!("Failed to connect to database: {e}")))?;

        // The migrations get a pool of their own, capped at one connection, and
        // that cap is what makes the lock possible: an advisory lock belongs to
        // a session, and a one-connection pool *is* a session — reachable
        // through `&pool`, which is the only way to execute anything here (see
        // `run_base_migrations`). Opened after the main pool so an in-memory
        // SQLite database, which lives only as long as something is connected to
        // it, is already held open by the pool that will keep using it.
        let migrations = Self::pool_options(dialect)
            .max_connections(1)
            .acquire_timeout(settings.acquire_timeout)
            .connect_with(settings.connect_options(&url)?)
            .await
            .map_err(|e| {
                A2AError::DatabaseError(format!("Failed to open the migration connection: {e}"))
            })?;
        let migrated = Self::run_base_migrations(migrations.clone(), dialect).await;
        migrations.close().await;
        migrated?;

        Ok((pool, dialect))
    }

    /// Create a new SQLx task storage with the given database URL.
    ///
    /// The scheme picks the backend: `sqlite::memory:`, `sqlite:data.db`, or
    /// `postgres://user:pass@host/db`. Each needs its cargo feature (`sqlite`,
    /// `postgres`) compiled in, and the error says so when it is missing.
    ///
    /// Pool sizing, statement logging, a custom push sender and agent-specific
    /// migrations go through [`builder`](Self::builder).
    pub async fn new(database_url: &str) -> Result<Self, A2AError> {
        Self::builder(database_url).connect().await
    }

    /// Configure a store before opening it.
    ///
    /// ```no_run
    /// # use a2a_rs::adapter::storage::SqlxTaskStorage;
    /// # async fn f() -> Result<(), a2a_rs::domain::A2AError> {
    /// let storage = SqlxTaskStorage::builder("postgres://user:pass@localhost/a2a")
    ///     .max_connections(20)
    ///     .log_statements(true)
    ///     .connect()
    ///     .await?;
    /// # Ok(()) }
    /// ```
    pub fn builder(database_url: impl Into<String>) -> SqlxStorageBuilder {
        SqlxStorageBuilder {
            url: database_url.into(),
            pool: PoolSettings::default(),
            push_sender: None,
            additional_migrations: Vec::new(),
            event_log_capacity: Some(DEFAULT_EVENT_LOG_CAPACITY),
            read_refresh: ReadRefresh::never(),
            claim_cache_ttl: Some(DEFAULT_CLAIM_CACHE_TTL),
        }
    }

    /// Run base A2A framework migrations, in the dialect the URL selected.
    ///
    /// These re-run on every construction, so every file has to be idempotent —
    /// which is what the legacy-table probe and `tolerates_existing_column` are
    /// for. `raw_sql` rather than `query`: a migration file holds several
    /// statements, and PostgreSQL only accepts those unprepared.
    ///
    /// `pool` is the one-connection migration pool, so on PostgreSQL an
    /// advisory lock taken through it holds for everything that follows: a
    /// fleet starting together is the normal case for a shared database, and
    /// concurrent `CREATE TABLE IF NOT EXISTS` on related tables does not
    /// no-op — it deadlocks, or fails on the catalog's unique index.
    ///
    /// Everything runs through the pool and never on a borrowed connection.
    /// sqlx implements `Executor` for `&'c mut AnyConnection` at a single
    /// lifetime, so a future holding such a borrow cannot be proved `Send` by a
    /// caller that spawns — which `korps-fleet up` does for every agent — and the whole
    /// construction path would stop compiling for anyone who spawns it.
    ///
    /// Owned `AnyPool` here and in every helper below, cloned per call — it is
    /// an `Arc` inside. A borrowed parameter would make each of these futures
    /// generic over that lifetime, which is the same shape callers cannot prove.
    async fn run_base_migrations(pool: AnyPool, dialect: Dialect) -> Result<(), A2AError> {
        if let Some(lock) = dialect.migration_lock() {
            sqlx::raw_sql(lock).execute(&pool).await.map_err(|e| {
                A2AError::DatabaseError(format!("Failed to take the migration lock: {e}"))
            })?;
        }
        // No explicit unlock: the caller closes this pool, which ends the
        // session, which releases the lock. An unlock statement would be one
        // more thing to get wrong on the error path.

        let [initial, push_configs, rest @ ..] = dialect.migrations();

        Self::run_migration(pool.clone(), initial).await?;
        // Between 001 and 002: 001 may have just created the v0.2 table, and 002
        // creates the one that replaces it.
        Self::drop_legacy_push_configs(pool.clone(), dialect).await?;
        Self::run_migration(pool.clone(), push_configs).await?;
        Self::key_push_configs_by_task(pool.clone(), dialect).await?;
        for migration in rest {
            Self::run_migration(pool.clone(), migration).await?;
        }

        // The 004 backfill. Guarded by `context_id IS NULL` rather than run only
        // when the column was just added: that is idempotent on both backends,
        // and on an already-migrated database it matches nothing.
        sqlx::raw_sql(
            "UPDATE task_history SET context_id = \
             (SELECT context_id FROM tasks WHERE tasks.id = task_history.task_id) \
             WHERE context_id IS NULL",
        )
        .execute(&pool)
        .await
        .map_err(|e| A2AError::DatabaseError(format!("Migration 004 backfill failed: {e}")))?;

        // A status is a row in `task_history`, and a build that wrote a task and
        // its first row in two statements could stop between them. Such a task
        // would be missing from every listing. `updated_at` is the closest thing
        // to a time its status was set.
        sqlx::raw_sql(
            "INSERT INTO task_history (task_id, context_id, status_state, message, \"timestamp\") \
             SELECT id, context_id, status_state, status_message, updated_at FROM tasks \
             WHERE NOT EXISTS (SELECT 1 FROM task_history WHERE task_history.task_id = tasks.id)",
        )
        .execute(&pool)
        .await
        .map_err(|e| A2AError::DatabaseError(format!("Task history repair failed: {e}")))?;

        Self::drop_dead_context_state_column(pool.clone(), dialect).await;

        Ok(())
    }

    /// Drop `contexts.state`, which 005 created and nothing ever wrote.
    ///
    /// The state bag went to its own table in 006, so the column is dead on a
    /// database old enough to have it. Best effort on purpose: an unused column
    /// costs nothing, and `ALTER TABLE … DROP COLUMN` has enough conditions
    /// attached on SQLite that failing it must not stop an agent from starting.
    async fn drop_dead_context_state_column(pool: AnyPool, dialect: Dialect) {
        let probe = sqlx::query(dialect.dead_context_state_column_probe())
            .fetch_optional(&pool)
            .await;
        if !matches!(probe, Ok(Some(_))) {
            return;
        }

        if let Err(e) = sqlx::raw_sql("ALTER TABLE contexts DROP COLUMN state")
            .execute(&pool)
            .await
        {
            #[cfg(feature = "tracing")]
            tracing::debug!("left the unused contexts.state column in place: {e}");
            #[cfg(not(feature = "tracing"))]
            let _ = e;
        }
    }

    /// Run one migration file, once more if another process was running the
    /// same one.
    ///
    /// A shared database is the reason to run PostgreSQL at all, so several
    /// agents starting together is the normal case — and `CREATE TABLE IF NOT
    /// EXISTS` checks and creates in two steps, so the loser of that race sees
    /// the object appear in between and fails on the catalog's unique index
    /// rather than no-opping. By the retry the winner has finished and every
    /// statement in the file finds what it wanted already there.
    async fn run_migration(
        pool: AnyPool,
        migration: super::dialect::Migration,
    ) -> Result<(), A2AError> {
        let mut attempt = sqlx::raw_sql(migration.sql).execute(&pool).await;
        if attempt
            .as_ref()
            .err()
            .is_some_and(super::dialect::is_concurrent_ddl_conflict)
        {
            attempt = sqlx::raw_sql(migration.sql).execute(&pool).await;
        }

        match attempt {
            Ok(_) => Ok(()),
            // An `ALTER TABLE ADD COLUMN` this dialect cannot write
            // idempotently, run a second time. The column being there is the
            // outcome the migration wanted.
            Err(e)
                if migration.tolerates_existing_column
                    && e.to_string().contains("duplicate column name") =>
            {
                Ok(())
            }
            Err(e) => Err(A2AError::DatabaseError(format!(
                "Migration {} failed: {e}",
                migration.name
            ))),
        }
    }

    /// Drop the v0.2 push-config table, and only when it is still the v0.2 one.
    ///
    /// Migration 002 replaces that table, and it used to do the drop itself —
    /// but base migrations re-run on every startup, so every restart destroyed
    /// the push configs the agent had stored. The probe makes the drop happen
    /// once, on the database that actually needs it.
    async fn drop_legacy_push_configs(pool: AnyPool, dialect: Dialect) -> Result<(), A2AError> {
        let legacy = sqlx::query(dialect.legacy_push_config_probe())
            .fetch_optional(&pool)
            .await
            .map_err(|e| {
                A2AError::DatabaseError(format!("Failed to inspect push config table: {e}"))
            })?;

        if legacy.is_some() {
            sqlx::raw_sql("DROP TABLE IF EXISTS push_notification_configs")
                .execute(&pool)
                .await
                .map_err(|e| {
                    A2AError::DatabaseError(format!(
                        "Failed to drop the pre-v0.3 push config table: {e}"
                    ))
                })?;
        }
        Ok(())
    }

    /// Make a push config's id its own within its task, on a database where it
    /// still has to be unique across all of them.
    async fn key_push_configs_by_task(pool: AnyPool, dialect: Dialect) -> Result<(), A2AError> {
        let by_id = sqlx::query(dialect.push_config_key_probe())
            .fetch_optional(&pool)
            .await
            .map_err(|e| {
                A2AError::DatabaseError(format!("Failed to inspect the push config key: {e}"))
            })?;
        match by_id {
            Some(_) => Self::run_migration(pool, dialect.push_config_key()).await,
            None => Ok(()),
        }
    }

    /// Run additional migrations provided by the application
    async fn run_additional_migrations(
        pool: &AnyPool,
        migrations: &[String],
    ) -> Result<(), A2AError> {
        for (i, migration_sql) in migrations.iter().enumerate() {
            // The application's own migrations, which it ships as code.
            sqlx::raw_sql(AssertSqlSafe(migration_sql.as_str()))
                .execute(pool)
                .await
                .map_err(|e| {
                    A2AError::DatabaseError(format!("Additional migration {} failed: {}", i + 1, e))
                })?;
        }
        Ok(())
    }

    /// Render a query for this store's backend.
    ///
    /// Every query in this file goes through here, which is where `?` becomes
    /// `$1..$n` on PostgreSQL.
    ///
    /// It is also where the SQL is asserted safe for sqlx 0.9, which refuses a
    /// string it cannot see is a literal. What makes that true is a rule of
    /// this file rather than of this function: a query is assembled only from
    /// literals, the dialect's own fragments and integers, and every value a
    /// caller supplies is bound, never formatted in.
    fn sql(&self, sql: &str) -> SqlStr {
        AssertSqlSafe(self.dialect.bind_params(sql).into_owned()).into_sql_str()
    }

    /// The columns [`row_to_task`](Self::row_to_task) reads, spelled out rather
    /// than `SELECT *`.
    ///
    /// The table carries timestamps the `Any` driver cannot decode — it handles
    /// text, integers, floats, booleans and bytes — and a row is converted
    /// whole, so selecting a column nobody reads fails the query on PostgreSQL.
    fn task_columns(&self) -> String {
        format!(
            "tasks.id, tasks.context_id, tasks.status_state, tasks.status_message, \
             tasks.metadata, tasks.version, {}",
            self.dialect.status_at()
        )
    }

    /// One task's row, with the version it was read at.
    ///
    /// Both from one statement. A version read after its task would vouch for a
    /// write the caller never saw, and the conditional update that followed
    /// would be accepted and write over it: the lost update versioning exists
    /// to prevent.
    async fn read_task(&self, task_id: &str) -> Result<VersionedTask, A2AError> {
        let query = format!("SELECT {} FROM tasks WHERE id = ?", self.task_columns());
        let row = sqlx::query(self.sql(&query))
            .bind(task_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| A2AError::DatabaseError(format!("Failed to get task: {}", e)))?
            .ok_or_else(|| A2AError::TaskNotFound(task_id.to_string()))?;
        Self::row_to_versioned_task(&row)
    }

    /// Add what a task's own row does not hold: its artifacts and its history.
    async fn fill_task(
        &self,
        mut task: Task,
        history_length: Option<u32>,
    ) -> Result<Task, A2AError> {
        task.artifacts = self.load_artifacts(&task.id).await?;
        task.history = self.load_task_history(&task.id, history_length).await?;
        Ok(task)
    }

    fn row_to_versioned_task(row: &sqlx::any::AnyRow) -> Result<VersionedTask, A2AError> {
        let version: i64 = row
            .try_get("version")
            .map_err(|e| A2AError::DatabaseError(format!("Failed to get version: {}", e)))?;
        Ok(VersionedTask::new(Self::row_to_task(row)?, version as u64))
    }

    /// The push configs of a task in the order of their ids, or the one that is
    /// asked for.
    async fn push_configs(
        &self,
        task_id: &str,
        id: Option<&str>,
    ) -> Result<Vec<TaskPushNotificationConfig>, A2AError> {
        let failed =
            |e: sqlx::Error| A2AError::DatabaseError(format!("Failed to read push configs: {e}"));

        let all = self.sql(
            "SELECT id, url, token, authentication FROM push_notification_configs \
             WHERE task_id = ? ORDER BY id",
        );
        let one = self.sql(
            "SELECT id, url, token, authentication FROM push_notification_configs \
             WHERE task_id = ? AND id = ?",
        );
        let rows = match id {
            None => sqlx::query(all).bind(task_id),
            Some(id) => sqlx::query(one).bind(task_id).bind(id),
        }
        .fetch_all(&self.pool)
        .await
        .map_err(failed)?;

        let mut configs = Vec::with_capacity(rows.len());
        for row in rows {
            let id: String = row.try_get("id").map_err(failed)?;
            let token: Option<String> = row.try_get("token").map_err(failed)?;
            let authentication: Option<String> = row.try_get("authentication").map_err(failed)?;
            // Without its credentials the webhook would refuse every call, and
            // nothing would say why.
            let authentication = authentication
                .map(|json| serde_json::from_str(&json))
                .transpose()
                .map_err(|e| {
                    A2AError::DatabaseError(format!(
                        "Failed to parse the authentication of push config {id} of task \
                         {task_id}: {e}"
                    ))
                })?;
            configs.push(TaskPushNotificationConfig {
                id,
                task_id: task_id.to_string(),
                url: row.try_get("url").map_err(failed)?,
                token: token.unwrap_or_default(),
                authentication: ::buffa::MessageField::from(authentication),
                ..Default::default()
            });
        }
        Ok(configs)
    }

    /// A task as its own row holds it, which is without its artifacts and its
    /// history. [`fill_task`](Self::fill_task) adds those.
    fn row_to_task(row: &sqlx::any::AnyRow) -> Result<Task, A2AError> {
        let task_id: String = row
            .try_get("id")
            .map_err(|e| A2AError::DatabaseError(format!("Failed to get task_id: {}", e)))?;
        let context_id: String = row
            .try_get("context_id")
            .map_err(|e| A2AError::DatabaseError(format!("Failed to get context_id: {}", e)))?;
        let status_state: String = row
            .try_get("status_state")
            .map_err(|e| A2AError::DatabaseError(format!("Failed to get status_state: {}", e)))?;
        let status_message_json: Option<String> = row
            .try_get("status_message")
            .map_err(|e| A2AError::DatabaseError(format!("Failed to get status_message: {}", e)))?;
        let metadata_json: Option<String> = row
            .try_get("metadata")
            .map_err(|e| A2AError::DatabaseError(format!("Failed to get metadata: {}", e)))?;
        let status_at: Option<String> = row
            .try_get("status_at")
            .map_err(|e| A2AError::DatabaseError(format!("Failed to get status time: {}", e)))?;

        // Parse task state
        let state = match status_state.as_str() {
            "submitted" => TaskState::Submitted,
            "working" => TaskState::Working,
            "input-required" => TaskState::InputRequired,
            "completed" => TaskState::Completed,
            "canceled" => TaskState::Canceled,
            "failed" => TaskState::Failed,
            "rejected" => TaskState::Rejected,
            "auth-required" => TaskState::AuthRequired,
            "unknown" => TaskState::Unknown,
            _ => TaskState::Unknown,
        };

        // Named, because a listing reads many and fails on the first of these.
        let unreadable = |what: &str, e: serde_json::Error| {
            A2AError::DatabaseError(format!("Failed to parse the {what} of task {task_id}: {e}"))
        };
        let status_message: Option<Message> = status_message_json
            .map(|json| serde_json::from_str(&json))
            .transpose()
            .map_err(|e| unreadable("status message", e))?;
        let metadata: Option<::buffa_types::google::protobuf::Struct> = metadata_json
            .map(|json| serde_json::from_str(&json))
            .transpose()
            .map_err(|e| unreadable("metadata", e))?;

        let task_status = TaskStatus {
            state: ::buffa::EnumValue::from(state),
            message: status_message.into(),
            timestamp: status_at
                .as_deref()
                .map(parse_status_at)
                .transpose()?
                .into(),
            ..Default::default()
        };

        Ok(Task {
            id: task_id,
            context_id,
            status: ::buffa::MessageField::some(task_status),
            metadata: metadata.into(),
            ..Default::default()
        })
    }

    /// Load task history from database
    async fn load_task_history(
        &self,
        task_id: &str,
        limit: Option<u32>,
    ) -> Result<Vec<Message>, A2AError> {
        // Ordered by `id`, not `timestamp`: the timestamp default is
        // `datetime('now')`, which SQLite resolves to the second, so rows written
        // in the same second have no defined relative order. `id` is the
        // autoincrement insertion order and is what the conversation log means by
        // sequence.
        //
        // `message IS NOT NULL` is inside the query rather than a filter on the
        // rows, so `limit` counts messages. Filtering afterwards made
        // `history_length = 5` return fewer than five whenever a status
        // transition carried no message.
        let query_str = if let Some(limit) = limit {
            format!(
                "SELECT id, status_state, message FROM task_history \
                 WHERE task_id = ? AND message IS NOT NULL ORDER BY id DESC LIMIT {}",
                limit
            )
        } else {
            "SELECT id, status_state, message FROM task_history \
             WHERE task_id = ? AND message IS NOT NULL ORDER BY id DESC"
                .to_string()
        };

        let query_str = self.sql(&query_str);
        let rows = sqlx::query(query_str)
            .bind(task_id)
            .fetch_all(&self.pool)
            .await
            .map_err(|e| A2AError::DatabaseError(format!("Failed to load task history: {}", e)))?;

        let mut history = Vec::new();
        for row in rows {
            let message_json: Option<String> = row.try_get("message").map_err(|e| {
                A2AError::DatabaseError(format!("Failed to get message from history: {}", e))
            })?;

            if let Some(msg_str) = message_json {
                let message: Message = serde_json::from_str(&msg_str).map_err(|e| {
                    A2AError::DatabaseError(format!("Failed to parse message from history: {}", e))
                })?;
                history.push(message);
            }
        }

        // Reverse to get chronological order
        history.reverse();
        Ok(history)
    }

    /// Set a task's status, and append it to the task's history.
    ///
    /// One transaction, because a status is in both: `tasks` says what it is and
    /// the newest `task_history` row says when it was set. Written separately, a
    /// reader between the two — and every reader afterwards, if the process
    /// stopped there — would pair the new state with the last one's time, and
    /// the conversation would be missing a message the task carries.
    ///
    /// `expected` makes the write conditional on the stored version. `None` back
    /// is a task that is not there, or not at that version.
    ///
    /// What comes back otherwise is the task as this write left it, read before
    /// the transaction lets anybody else at the row. The caller announces that
    /// status, and one read afterwards could already be another writer's.
    async fn write_status(
        &self,
        task_id: &str,
        expected: Option<u64>,
        state: TaskState,
        message: Option<&Message>,
    ) -> Result<Option<VersionedTask>, A2AError> {
        let message = message_json(message)?;
        let failed =
            |e: sqlx::Error| A2AError::DatabaseError(format!("Failed to update task status: {e}"));

        let mut tx = self.pool.begin().await.map_err(failed)?;

        // `status_message` goes with the state: it used to be written only by
        // `create` and never again, so a completed task read back from here had
        // the state right and no message, while the in-memory store — and the
        // domain's own `Task::update_status` — carried the agent's reply.
        let sql = self.sql(match expected {
            Some(_) => {
                "UPDATE tasks SET status_state = ?, status_message = ?, version = version + 1 \
                 WHERE id = ? AND version = ?"
            }
            None => {
                "UPDATE tasks SET status_state = ?, status_message = ?, version = version + 1 \
                 WHERE id = ?"
            }
        });
        let mut update = sqlx::query(sql)
            .bind(state_str(state))
            .bind(message.as_deref())
            .bind(task_id);
        if let Some(expected) = expected {
            update = update.bind(expected as i64);
        }
        let updated = update.execute(&mut *tx).await.map_err(failed)?;
        if updated.rows_affected() == 0 {
            return Ok(None);
        }

        sqlx::query(self.dialect.insert_status())
            .bind(task_id)
            .bind(task_id)
            .bind(state_str(state))
            .bind(message.as_deref())
            .execute(&mut *tx)
            .await
            .map_err(failed)?;

        let written = format!("SELECT {} FROM tasks WHERE id = ?", self.task_columns());
        let written = sqlx::query(self.sql(&written))
            .bind(task_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(failed)?;

        tx.commit().await.map_err(failed)?;
        Self::row_to_versioned_task(&written).map(Some)
    }

    /// Claim `context_id` for `caller` if nobody holds it, then refuse a caller
    /// that is not the holder.
    ///
    /// A claim, once made, is never reassigned by a caller, so an existing
    /// claimed row is the whole answer and only its absence — or a row the
    /// agent opened without claiming — needs a write. That is why the read
    /// comes first: every turn after the one that claimed a context settles
    /// this in a single statement, on a path a handler takes twice a turn (the
    /// conversation and the state bag). The rule itself is
    /// [`ContextClaim::access`], shared with the in-memory adapter.
    async fn claim_or_check_context(
        &self,
        context_id: &str,
        caller: Caller<'_>,
    ) -> Result<(), A2AError> {
        let claim = match ContextClaim::access(self.read_claim(context_id).await?.as_ref(), caller)
        {
            Access::Admit => return Ok(()),
            Access::Deny => return Err(context_access_denied(context_id)),
            // The agent's row: one a digest can refer to and retention can
            // measure from, owned by nobody. A conflict is ignored, so the agent
            // arriving second leaves whatever claim is there alone.
            Access::Register => {
                return self
                    .insert_context(context_id, &ContextClaim::Unclaimed)
                    .await;
            }
            Access::Claim(claim) => claim,
        };

        // Nothing claims it. Both statements leave a claim already made alone:
        // the insert ignores a conflict, and the update only takes a row the
        // agent opened. Both run because either can be the one that applies —
        // the agent may open the context between this caller's read and its
        // insert.
        self.insert_context(context_id, &claim).await?;
        sqlx::query(
            self.sql("UPDATE contexts SET owner = ?, claim = 1 WHERE id = ? AND claim = 0"),
        )
        .bind(claim_owner(&claim))
        .bind(context_id)
        .execute(&self.pool)
        .await
        .map_err(|e| A2AError::DatabaseError(format!("Failed to claim context: {}", e)))?;

        // Read back rather than assuming the write was ours: two callers can
        // claim one context in the same instant, and the loser has to be
        // refused. `rows_affected` would settle it without this statement, and
        // would rest an access decision on how each driver counts an ignored
        // insert.
        match self.read_claim(context_id).await? {
            Some(landed) => match ContextClaim::access(Some(&landed), caller) {
                Access::Admit => Ok(()),
                // Still unclaimed after the update means somebody deleted and
                // reopened the row in between; refusing is the answer that
                // cannot hand a context to the wrong caller.
                Access::Deny | Access::Register | Access::Claim(_) => {
                    Err(context_access_denied(context_id))
                }
            },
            None => Ok(()),
        }
    }

    /// Insert a `contexts` row carrying `claim`, unless one is already there.
    async fn insert_context(&self, context_id: &str, claim: &ContextClaim) -> Result<(), A2AError> {
        let marker = claim_marker(claim);
        sqlx::query(self.dialect.insert_context_if_absent())
            .bind(context_id)
            .bind(claim_owner(claim))
            .bind(marker)
            .execute(&self.pool)
            .await
            .map_err(|e| A2AError::DatabaseError(format!("Failed to register context: {}", e)))?;
        Ok(())
    }

    /// Read the claim on a context, or `None` if it has no row yet.
    ///
    /// The one place the [`ClaimCache`] is consulted, which is what keeps it out
    /// of the claiming path's structure: `claim_or_check_context` still reads
    /// before it writes and still reads back afterwards rather than trusting
    /// `rows_affected`, and the read-back is what puts a newly claimed context
    /// in the cache. Only a settled answer is cached — `None` and
    /// [`ContextClaim::Unclaimed`] both mean the next caller has to write, and
    /// a decision nobody has made yet is not one to remember.
    async fn read_claim(&self, context_id: &str) -> Result<Option<ContextClaim>, A2AError> {
        if let Some(claim) = self.claim_cache.as_ref().and_then(|c| c.get(context_id)) {
            return Ok(Some(claim));
        }

        let sql = self.sql("SELECT owner, claim FROM contexts WHERE id = ?");
        let row = sqlx::query(sql)
            .bind(context_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| A2AError::DatabaseError(format!("Failed to read context owner: {}", e)))?;

        let Some(row) = row else {
            return Ok(None);
        };
        let owner: Option<String> = row
            .try_get("owner")
            .map_err(|e| A2AError::DatabaseError(format!("Failed to get context owner: {}", e)))?;
        let marker: i64 = row
            .try_get("claim")
            .map_err(|e| A2AError::DatabaseError(format!("Failed to get context claim: {}", e)))?;

        let claim = match (marker, owner) {
            (CLAIM_UNCLAIMED, _) => return Ok(Some(ContextClaim::Unclaimed)),
            (CLAIM_RESERVED, _) => ContextClaim::Reserved,
            (CLAIM_BY_CALLER, Some(owner)) => ContextClaim::Owner(owner),
            (CLAIM_BY_CALLER, None) => ContextClaim::Open,
            (CLAIM_ASSIGNED, Some(owner)) => ContextClaim::Assigned(owner),
            // A marker this build does not know — written by a newer one — or
            // an assigned row with nobody in it. Guessing would most likely
            // guess "open", so refuse every caller, the agent included, until
            // a build that knows the row reads it.
            (marker, _) => {
                return Err(A2AError::DatabaseError(format!(
                    "context {context_id} carries claim marker {marker}, which this build \
                     cannot read; refusing it rather than guessing who may use it"
                )));
            }
        };
        if let Some(cache) = self.claim_cache.as_ref() {
            cache.insert(context_id, &claim);
        }
        Ok(Some(claim))
    }

    /// Let this read count as keeping `principal`'s `user:` bag alive, if the
    /// store was configured to and the bag is old enough to need it.
    ///
    /// The one place a read writes, and it writes at most once per principal per
    /// window however often it is read — the whole point of
    /// [`ReadRefresh`] carrying a window rather than a flag. Off by default, so
    /// a store that was not told otherwise runs the statement never.
    ///
    /// The cutoff goes in through [`Dialect::format_timestamp`], the same way a
    /// sweep's does, so the two compare against `updated_at` identically.
    async fn refresh_user_state(&self, principal: &str) -> Result<(), A2AError> {
        let Some(cutoff) = self.read_refresh.cutoff(chrono::Utc::now()) else {
            return Ok(());
        };

        sqlx::query(self.dialect.refresh_user_state())
            .bind(principal)
            .bind(self.dialect.format_timestamp(cutoff))
            .execute(&self.pool)
            .await
            .map_err(|e| A2AError::DatabaseError(format!("Failed to refresh user state: {}", e)))?;
        Ok(())
    }

    /// What delivers task updates to the webhooks in this store, for wiring in
    /// at the composition edge.
    ///
    /// The webhooks are read from the database for every update. It makes no
    /// difference which process set one, or whether that process is still
    /// running, and one that is deleted is not called again.
    pub fn push_notifier(&self) -> Arc<dyn AsyncPushNotifier> {
        Arc::new(StoredWebhooks(self.clone()))
    }

    /// The connection cap the pool was opened with — what
    /// [`SqlxStorageBuilder::max_connections`] asked for, read back off the
    /// pool. On PostgreSQL this is the store's share of a server-wide limit.
    pub fn max_connections(&self) -> u32 {
        self.pool.options().get_max_connections()
    }
}

#[cfg(feature = "sqlx-storage")]
#[async_trait]
impl AsyncTaskLifecycle for SqlxTaskStorage {
    async fn create(&self, id: &TaskId, context_id: &ContextId) -> Result<Task, A2AError> {
        let task_id = id.as_str();
        let context_id = context_id.as_str();
        // Check if task already exists
        let exists_sql = self.sql("SELECT id FROM tasks WHERE id = ?");
        let existing = sqlx::query(exists_sql)
            .bind(task_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| {
                A2AError::DatabaseError(format!("Failed to check existing task: {}", e))
            })?;

        if existing.is_some() {
            return Err(A2AError::TaskNotFound(format!(
                "Task {} already exists",
                task_id
            )));
        }

        // Create new task
        let mut task = Task::new(task_id.to_string(), context_id.to_string());

        // Convert metadata and artifacts to JSON strings
        let metadata_json = task
            .metadata
            .as_option()
            .map(|m| serde_json::to_string(m).unwrap_or_default());
        let artifacts_json = serde_json::to_string(&task.artifacts).unwrap_or_default();

        // The task and its first history row together, for the reason
        // `write_status` gives.
        let failed =
            |e: sqlx::Error| A2AError::DatabaseError(format!("Failed to create task: {e}"));
        let mut tx = self.pool.begin().await.map_err(failed)?;

        let insert_sql = self.sql(
            "INSERT INTO tasks (id, context_id, status_state, metadata, artifacts) \
             VALUES (?, ?, ?, ?, ?)",
        );
        sqlx::query(insert_sql)
            .bind(&task.id)
            .bind(&task.context_id)
            .bind(state_str(TaskState::Submitted))
            .bind(metadata_json)
            .bind(artifacts_json)
            .execute(&mut *tx)
            .await
            .map_err(failed)?;

        let status_at: String = sqlx::query(self.dialect.insert_status())
            .bind(task_id)
            .bind(task_id)
            .bind(state_str(TaskState::Submitted))
            .bind(None::<String>)
            .fetch_one(&mut *tx)
            .await
            .and_then(|row| row.try_get("status_at"))
            .map_err(failed)?;

        tx.commit().await.map_err(failed)?;

        // The database's clock set the time, so it is the one the caller is
        // told: a later read has to agree with it.
        if let Some(status) = task.status.as_option_mut() {
            status.timestamp = ::buffa::MessageField::some(parse_status_at(&status_at)?);
        }
        Ok(task)
    }

    async fn update_status(
        &self,
        id: &TaskId,
        state: TaskState,
        message: Option<Message>,
    ) -> Result<Task, A2AError> {
        let task_id = id.as_str();
        // Persistence only: announcing the change to streaming subscribers is
        // the orchestration layer's job (see `TaskStatusBroadcast`), not a side
        // effect of the mutator.
        let written = self
            .write_status(task_id, None, state, message.as_ref())
            .await?
            .ok_or_else(|| A2AError::TaskNotFound(task_id.to_string()))?;
        self.fill_task(written.task, None).await
    }

    async fn exists(&self, id: &TaskId) -> Result<bool, A2AError> {
        let task_id = id.as_str();
        let sql = self.sql("SELECT id FROM tasks WHERE id = ?");
        let row = sqlx::query(sql)
            .bind(task_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| {
                A2AError::DatabaseError(format!("Failed to check task existence: {}", e))
            })?;

        Ok(row.is_some())
    }

    async fn authorize_context(
        &self,
        context_id: &ContextId,
        caller: Caller<'_>,
    ) -> Result<(), A2AError> {
        let claim = self.read_claim(context_id.as_str()).await?;
        if ContextClaim::admits(claim.as_ref(), caller) {
            return Ok(());
        }
        Err(context_access_denied(context_id.as_str()))
    }

    async fn enter_context(
        &self,
        context_id: &ContextId,
        caller: Caller<'_>,
    ) -> Result<(), A2AError> {
        let claim = self.read_claim(context_id.as_str()).await?;
        if ContextClaim::admits(claim.as_ref(), caller) {
            return Ok(());
        }
        if claim.is_none() {
            let sql = self.sql("SELECT id FROM tasks WHERE context_id = ? LIMIT 1");
            let task = sqlx::query(sql)
                .bind(context_id.as_str())
                .fetch_optional(&self.pool)
                .await
                .map_err(|e| {
                    A2AError::DatabaseError(format!("Failed to look for tasks in context: {e}"))
                })?;
            if task.is_some() {
                return Err(context_access_denied(context_id.as_str()));
            }
        }
        self.claim_or_check_context(context_id.as_str(), caller)
            .await
    }

    async fn get(&self, id: &TaskId, history_length: Option<u32>) -> Result<Task, A2AError> {
        let task = self.read_task(id.as_str()).await?.task;
        self.fill_task(task, history_length).await
    }

    async fn cancel(&self, id: &TaskId) -> Result<Task, A2AError> {
        let task_id = id.as_str();
        loop {
            let VersionedTask { task, version } = self.read_task(task_id).await?;

            // Anything that has not finished can be canceled — a queued
            // (`Submitted`) task most of all, and an `InputRequired` one, where
            // cancelling is how a client says "never mind". See
            // `TaskState::is_cancelable`.
            if !task.status.state.is_cancelable() {
                return Err(A2AError::TaskNotCancelable(format!(
                    "Task {} has already finished in state {:?} and cannot be canceled",
                    task_id, task.status.state
                )));
            }

            // Create a cancellation message
            let mut cancel_message = Message::agent_text(
                format!("Task {} canceled.", task_id),
                uuid::Uuid::new_v4().to_string(),
            );
            cancel_message.task_id = task_id.to_string();
            cancel_message.context_id = task.context_id;

            // Persistence only: the orchestration layer announces the
            // cancellation to streaming subscribers (see `TaskStatusBroadcast`).
            //
            // At the version just checked, so a task that finished in the
            // meantime stays finished: the write is refused, and the next look
            // at it says why it cannot be canceled.
            if let Some(canceled) = self
                .write_status(
                    task_id,
                    Some(version),
                    TaskState::Canceled,
                    Some(&cancel_message),
                )
                .await?
            {
                return self.fill_task(canceled.task, None).await;
            }
        }
    }
}

#[cfg(feature = "sqlx-storage")]
impl SqlxTaskStorage {
    /// Read the current stored version of a task, or `None` if it doesn't exist.
    async fn current_version(&self, task_id: &str) -> Result<Option<u64>, A2AError> {
        let sql = self.sql("SELECT version FROM tasks WHERE id = ?");
        let row = sqlx::query(sql)
            .bind(task_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| A2AError::DatabaseError(format!("Failed to read task version: {}", e)))?;
        match row {
            Some(row) => {
                let v: i64 = row.try_get("version").map_err(|e| {
                    A2AError::DatabaseError(format!("Failed to get version column: {}", e))
                })?;
                Ok(Some(v as u64))
            }
            None => Ok(None),
        }
    }
}

#[cfg(feature = "sqlx-storage")]
#[async_trait]
impl AsyncTaskVersioning for SqlxTaskStorage {
    async fn version(&self, id: &TaskId) -> Result<u64, A2AError> {
        self.current_version(id.as_str())
            .await?
            .ok_or_else(|| A2AError::TaskNotFound(id.as_str().to_string()))
    }

    async fn get_versioned(
        &self,
        id: &TaskId,
        history_length: Option<u32>,
    ) -> Result<VersionedTask, A2AError> {
        let VersionedTask { task, version } = self.read_task(id.as_str()).await?;
        let task = self.fill_task(task, history_length).await?;
        Ok(VersionedTask::new(task, version))
    }

    async fn update_status_checked(
        &self,
        id: &TaskId,
        expected: u64,
        state: TaskState,
        message: Option<Message>,
    ) -> Result<VersionedTask, A2AError> {
        let task_id = id.as_str();

        // Conditional update: both backends apply it atomically, so whether a
        // row matched tells us whether the version did, without a separate lock.
        let Some(VersionedTask { task, version }) = self
            .write_status(task_id, Some(expected), state, message.as_ref())
            .await?
        else {
            // No row matched: either the task is gone or the version moved on.
            return match self.current_version(task_id).await? {
                Some(actual) => Err(A2AError::VersionConflict {
                    id: task_id.to_string(),
                    expected,
                    actual,
                }),
                None => Err(A2AError::TaskNotFound(task_id.to_string())),
            };
        };

        let task = self.fill_task(task, None).await?;
        Ok(VersionedTask::new(task, version))
    }
}

#[cfg(feature = "sqlx-storage")]
#[async_trait]
impl AsyncTaskArtifacts for SqlxTaskStorage {
    async fn put_artifact(&self, id: &TaskId, artifact: Artifact) -> Result<(), A2AError> {
        let task_id = id.as_str();
        let sql = self.sql("UPDATE tasks SET version = version + 1 WHERE id = ?");
        let bumped = sqlx::query(sql)
            .bind(task_id)
            .execute(&self.pool)
            .await
            .map_err(|e| A2AError::DatabaseError(format!("Failed to bump task version: {e}")))?;
        if bumped.rows_affected() == 0 {
            return Err(A2AError::TaskNotFound(task_id.to_string()));
        }
        let body = serde_json::to_string(&artifact)
            .map_err(|e| A2AError::DatabaseError(format!("Failed to serialize artifact: {e}")))?;
        sqlx::query(self.dialect.upsert_task_artifact())
            .bind(task_id)
            .bind(&artifact.artifact_id)
            .bind(body)
            .bind(task_id)
            .execute(&self.pool)
            .await
            .map_err(|e| A2AError::DatabaseError(format!("Failed to write artifact: {e}")))?;
        Ok(())
    }
}

#[cfg(feature = "sqlx-storage")]
impl SqlxTaskStorage {
    /// A task's artifacts, in the order they were first written.
    async fn load_artifacts(&self, task_id: &str) -> Result<Vec<Artifact>, A2AError> {
        let sql =
            self.sql("SELECT body FROM task_artifacts WHERE task_id = ? ORDER BY seq, artifact_id");
        let rows = sqlx::query(sql)
            .bind(task_id)
            .fetch_all(&self.pool)
            .await
            .map_err(|e| A2AError::DatabaseError(format!("Failed to load artifacts: {e}")))?;
        rows.iter()
            .map(|row| {
                let body: String = row
                    .try_get("body")
                    .map_err(|e| A2AError::DatabaseError(format!("Failed to get artifact: {e}")))?;
                serde_json::from_str(&body)
                    .map_err(|e| A2AError::DatabaseError(format!("Failed to parse artifact: {e}")))
            })
            .collect()
    }
}

#[cfg(feature = "sqlx-storage")]
#[async_trait]
impl AsyncTaskQuery for SqlxTaskStorage {
    async fn list(
        &self,
        params: &ListTasksParams,
        caller: Caller<'_>,
    ) -> Result<ListTasksResult, A2AError> {
        let failed = |e: sqlx::Error| A2AError::DatabaseError(format!("Failed to list tasks: {e}"));

        let page_size = params.page_limit();
        let history_limit = params.history_limit()?;
        // A zero time is how some clients say "from the start". No status was
        // set before 1970, so it filters nothing out and is not worth the count.
        let since = params
            .status_since()?
            .filter(|since| *since > chrono::DateTime::UNIX_EPOCH);
        let after = PagePosition::requested(params)?;
        // The time goes into the query as text, and PostgreSQL fails the whole
        // statement over one it cannot read.
        if let Some(position) = &after
            && chrono::NaiveDateTime::parse_from_str(&position.at, "%Y-%m-%d %H:%M:%S%.f").is_err()
        {
            return Err(unknown_page_token());
        }

        let mut filters = String::from("WHERE 1 = 1");
        let mut values: Vec<String> = Vec::new();
        if let Some(context_id) = &params.context_id {
            filters += " AND tasks.context_id = ?";
            values.push(context_id.clone());
        }
        if let Some(state) = params.status {
            filters += " AND tasks.status_state = ?";
            values.push(state_str(state).to_string());
        }
        if let Some(since) = since {
            filters += " AND ";
            filters += self.dialect.status_since();
            values.push(self.dialect.format_status_since(since));
        }
        // Only what the caller may see. This is `ContextClaim::admits` in SQL,
        // so that the count and the pages agree with it; the tests hold the two
        // together. Each names the claims that admit rather than the ones that
        // do not, so a marker this build does not know stays hidden.
        match caller {
            Caller::Agent => {}
            Caller::Principal(owner) => {
                filters += " AND tasks.context_id IN (SELECT id FROM contexts \
                    WHERE (claim = 1 AND owner IS NULL) OR (claim IN (1, 3) AND owner = ?))";
                values.push(owner.to_string());
            }
            Caller::Anonymous => {
                filters += " AND NOT EXISTS (SELECT 1 FROM contexts \
                    WHERE contexts.id = tasks.context_id \
                    AND NOT (claim = 0 OR (claim = 1 AND owner IS NULL)))";
            }
        }
        // A status is a row in `task_history`, and the one a task has now is the
        // newest of its rows.
        let at_newest = |join: &str| {
            format!(
                "task_history AS latest {join} tasks ON tasks.id = latest.task_id \
                 AND NOT EXISTS (SELECT 1 FROM task_history AS later \
                 WHERE later.task_id = latest.task_id AND later.id > latest.id)"
            )
        };

        // Counted from `tasks` alone unless the filter is on the time: finding
        // the newest row of every task is work the count would do for nothing.
        let counted = since.map_or("tasks".to_string(), |_| at_newest("JOIN"));
        let count = format!("SELECT COUNT(*) AS count FROM {counted} {filters}");
        let mut count = sqlx::query(self.sql(&count));
        for value in &values {
            count = count.bind(value);
        }
        // Read as 64-bit: `COUNT(*)` is a bigint on PostgreSQL and an integer
        // wide enough to be one on SQLite, and the driver will not narrow it.
        let total: i64 = count
            .fetch_one(&self.pool)
            .await
            .and_then(|row| row.try_get("count"))
            .map_err(failed)?;

        if let Some(position) = after {
            filters += " AND ";
            filters += self.dialect.listed_after();
            values.extend([position.at, position.id]);
        }
        // One row more than the page holds says whether there is another page.
        let page = format!(
            "SELECT {}, {} FROM {} {filters} \
             ORDER BY latest.\"timestamp\" DESC, latest.task_id DESC LIMIT {}",
            self.task_columns(),
            self.dialect.listed_at(),
            at_newest(self.dialect.listing_join(total)),
            page_size + 1,
        );
        let mut page = sqlx::query(self.sql(&page));
        for value in &values {
            page = page.bind(value);
        }
        let mut rows = page.fetch_all(&self.pool).await.map_err(failed)?;

        let more = rows.len() > page_size as usize;
        rows.truncate(page_size as usize);
        let mut tasks = rows
            .iter()
            .map(Self::row_to_task)
            .collect::<Result<Vec<Task>, _>>()?;
        let next_page_token = match (rows.last(), tasks.last()) {
            (Some(row), Some(task)) if more => PagePosition {
                at: row.try_get("listed_at").map_err(failed)?,
                id: task.id.clone(),
            }
            .to_token(),
            _ => String::new(),
        };

        for task in &mut tasks {
            if history_limit > 0 {
                task.history = self
                    .load_task_history(&task.id, Some(history_limit))
                    .await?;
            }
            task.artifacts = match params.include_artifacts.unwrap_or(false) {
                true => self.load_artifacts(&task.id).await?,
                false => Vec::new(),
            };
        }

        Ok(ListTasksResult {
            tasks,
            total_size: total.try_into().unwrap_or(i32::MAX),
            page_size,
            next_page_token,
        })
    }
}

#[cfg(feature = "sqlx-storage")]
#[async_trait]
impl AsyncNotificationManager for SqlxTaskStorage {
    async fn get_config(
        &self,
        params: &crate::domain::GetTaskPushNotificationConfigParams,
    ) -> Result<TaskPushNotificationConfig, A2AError> {
        self.push_configs(&params.id, params.push_notification_config_id.as_deref())
            .await?
            .into_iter()
            .next()
            .ok_or_else(|| params.not_found())
    }

    async fn list_configs(
        &self,
        params: &crate::domain::ListTaskPushNotificationConfigsParams,
    ) -> Result<Vec<TaskPushNotificationConfig>, A2AError> {
        self.push_configs(&params.id, None).await
    }

    async fn delete_config(
        &self,
        params: &crate::domain::DeleteTaskPushNotificationConfigParams,
    ) -> Result<(), A2AError> {
        // Without an id, every config of the task goes.
        let all_for_task = self.sql("DELETE FROM push_notification_configs WHERE task_id = ?");
        let one = self.sql("DELETE FROM push_notification_configs WHERE task_id = ? AND id = ?");
        let query = if params.push_notification_config_id.is_empty() {
            sqlx::query(all_for_task).bind(&params.id)
        } else {
            sqlx::query(one)
                .bind(&params.id)
                .bind(&params.push_notification_config_id)
        };
        let _result = query
            .execute(&self.pool)
            .await
            .map_err(|e| A2AError::DatabaseError(format!("Failed to delete push config: {}", e)))?;

        // Idempotent - don't error if already deleted (v1.0.0 spec behavior)
        Ok(())
    }

    async fn set_config(
        &self,
        config: &TaskPushNotificationConfig,
    ) -> Result<TaskPushNotificationConfig, A2AError> {
        self.push_sender.check(config)?;
        let mut config = config.clone();
        if config.id.is_empty() {
            config.id = uuid::Uuid::new_v4().to_string();
        }
        let authentication = config
            .authentication
            .as_option()
            .map(serde_json::to_string)
            .transpose()?;

        let upsert = self.sql(
            "INSERT INTO push_notification_configs (id, task_id, url, token, authentication) \
             VALUES (?, ?, ?, ?, ?) ON CONFLICT (task_id, id) DO UPDATE SET \
             url = excluded.url, token = excluded.token, authentication = excluded.authentication",
        );
        sqlx::query(upsert)
            .bind(&config.id)
            .bind(&config.task_id)
            .bind(&config.url)
            .bind(&config.token)
            .bind(authentication)
            .execute(&self.pool)
            .await
            .map_err(|e| match e.as_database_error() {
                Some(refusal) if refusal.is_foreign_key_violation() => {
                    A2AError::TaskNotFound(config.task_id.clone())
                }
                _ => A2AError::DatabaseError(format!("Failed to set push config: {e}")),
            })?;
        Ok(config)
    }
}

/// Delivers to the webhooks a [`SqlxTaskStorage`] holds.
///
/// Kept apart from the store, which is persistence only, and handed out by
/// [`push_notifier`](SqlxTaskStorage::push_notifier).
#[cfg(feature = "sqlx-storage")]
struct StoredWebhooks(SqlxTaskStorage);

#[cfg(feature = "sqlx-storage")]
#[async_trait]
impl AsyncPushNotifier for StoredWebhooks {
    async fn notify_status(
        &self,
        task_id: &str,
        event: &TaskStatusUpdateEvent,
    ) -> Result<(), A2AError> {
        let configs = self.0.push_configs(task_id, None).await?;
        call_each(&configs, |config| {
            self.0.push_sender.send_status_update(config, event)
        })
        .await
    }

    async fn notify_artifact(
        &self,
        task_id: &str,
        event: &TaskArtifactUpdateEvent,
    ) -> Result<(), A2AError> {
        let configs = self.0.push_configs(task_id, None).await?;
        call_each(&configs, |config| {
            self.0.push_sender.send_artifact_update(config, event)
        })
        .await
    }
}

#[cfg(feature = "sqlx-storage")]
impl Clone for SqlxTaskStorage {
    fn clone(&self) -> Self {
        Self {
            pool: self.pool.clone(),
            dialect: self.dialect,
            push_sender: self.push_sender.clone(),
            event_log_capacity: self.event_log_capacity,
            read_refresh: self.read_refresh,
            claim_cache: self.claim_cache.clone(),
        }
    }
}

#[cfg(feature = "sqlx-storage")]
#[async_trait]
impl AsyncContextOwnership for SqlxTaskStorage {
    async fn claim_context(&self, context_id: &ContextId, principal: &str) -> Result<(), A2AError> {
        let context_id = context_id.as_str();
        let claim = ContextClaim::Assigned(principal.to_string());

        for _ in 0..OWNERSHIP_ATTEMPTS {
            // Insert, or take a row nobody owns — the agent's unclaimed one, or
            // an open one — or one this principal claimed itself, which
            // becomes assigned. A row another principal owns, or one reserved
            // for the agent, is left alone by both, and the read-back refuses
            // it.
            self.insert_context(context_id, &claim).await?;
            sqlx::query(self.sql(
                "UPDATE contexts SET owner = ?, claim = 3 WHERE id = ? \
                 AND (claim = 0 OR (claim = 1 AND (owner IS NULL OR owner = ?)))",
            ))
            .bind(principal)
            .bind(context_id)
            .bind(principal)
            .execute(&self.pool)
            .await
            .map_err(|e| A2AError::DatabaseError(format!("Failed to claim context: {}", e)))?;

            // The update may have closed an `Open` context this store had cached.
            if let Some(cache) = self.claim_cache.as_ref() {
                cache.forget(context_id);
            }
            match self.read_claim(context_id).await? {
                Some(ContextClaim::Assigned(owner)) if owner == principal => return Ok(()),
                Some(_) => return Err(context_access_denied(context_id)),
                // A sweep deleted the open row this claim was about to take,
                // between the insert and the read. Nothing holds the id, and
                // reporting success would leave it to the next caller: write
                // the claim again.
                None => continue,
            }
        }
        Err(A2AError::DatabaseError(format!(
            "context {context_id} was swept {OWNERSHIP_ATTEMPTS} times while being claimed"
        )))
    }

    async fn reserve_context(&self, context_id: &ContextId) -> Result<(), A2AError> {
        let context_id = context_id.as_str();
        let reserved = ContextClaim::Reserved;

        for _ in 0..OWNERSHIP_ATTEMPTS {
            // The same shape as a claim: insert, or take a row only the agent
            // has used, then read back what landed. An open row is left alone —
            // any caller may have written in it, and the agent would take that
            // for its own records — and so is a principal's.
            self.insert_context(context_id, &reserved).await?;
            sqlx::query(
                self.sql("UPDATE contexts SET owner = ?, claim = 2 WHERE id = ? AND claim = 0"),
            )
            .bind(claim_owner(&reserved))
            .bind(context_id)
            .execute(&self.pool)
            .await
            .map_err(|e| A2AError::DatabaseError(format!("Failed to reserve context: {}", e)))?;

            // Nothing to evict: a reservation takes only an absent or unclaimed
            // row, and neither is ever cached.
            match self.read_claim(context_id).await? {
                Some(ContextClaim::Reserved) => return Ok(()),
                Some(_) => return Err(context_access_denied(context_id)),
                // A sweep deleted the unclaimed row between the insert and the
                // read. Reporting success would leave the id to the next caller
                // that names it: write the reservation again.
                None => continue,
            }
        }
        Err(A2AError::DatabaseError(format!(
            "context {context_id} was swept {OWNERSHIP_ATTEMPTS} times while being reserved"
        )))
    }
}

#[cfg(feature = "sqlx-storage")]
#[async_trait]
impl AsyncConversationStore for SqlxTaskStorage {
    async fn load(
        &self,
        context_id: &ContextId,
        caller: Caller<'_>,
        limit: Option<u32>,
    ) -> Result<Conversation, A2AError> {
        let context_id = context_id.as_str();
        // Claims on read: a handler loads history at the top of every turn, so
        // the first turn is what establishes who owns the conversation.
        // Claiming only on compaction would leave a context readable by anyone
        // until it first grew long enough to summarize.
        self.claim_or_check_context(context_id, caller).await?;

        // Highest watermark rather than newest row: two turns of one
        // conversation can compact concurrently and land out of order, and the
        // digest covering more is the one to read from.
        let digest_sql = self.sql(
            "SELECT covers_through_seq, summary, replaced_messages, model \
             FROM context_digests WHERE context_id = ? \
             ORDER BY covers_through_seq DESC LIMIT 1",
        );
        let digest_row = sqlx::query(digest_sql)
            .bind(context_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| {
                A2AError::DatabaseError(format!("Failed to load context digest: {}", e))
            })?;

        let digest = match digest_row {
            Some(row) => {
                let covers_through: i64 = row.try_get("covers_through_seq").map_err(|e| {
                    A2AError::DatabaseError(format!("Failed to get digest watermark: {}", e))
                })?;
                let summary: String = row.try_get("summary").map_err(|e| {
                    A2AError::DatabaseError(format!("Failed to get digest summary: {}", e))
                })?;
                let replaced_messages: i64 = row.try_get("replaced_messages").map_err(|e| {
                    A2AError::DatabaseError(format!("Failed to get digest message count: {}", e))
                })?;
                let model: String = row.try_get("model").map_err(|e| {
                    A2AError::DatabaseError(format!("Failed to get digest model: {}", e))
                })?;
                Some(Digest {
                    covers_through: Seq::new(covers_through.max(0) as u64),
                    summary,
                    replaced_messages: replaced_messages.max(0) as u32,
                    model,
                })
            }
            None => None,
        };

        let watermark = digest
            .as_ref()
            .map(|digest| digest.covers_through.get())
            .unwrap_or(0) as i64;

        // Ordered by `id`, which is the sequence number. Limiting keeps the
        // newest — the older end is what a summary stands in for, so dropping
        // the recent half would leave the model the least relevant part.
        // Hence DESC plus a reverse, rather than an offset the caller cannot
        // compute without first counting the rows.
        let query = match limit {
            Some(limit) => format!(
                "SELECT id, message FROM task_history \
                 WHERE context_id = ? AND id > ? AND message IS NOT NULL \
                 ORDER BY id DESC LIMIT {}",
                limit
            ),
            None => "SELECT id, message FROM task_history \
                     WHERE context_id = ? AND id > ? AND message IS NOT NULL \
                     ORDER BY id DESC"
                .to_string(),
        };
        let query = self.sql(&query);

        let rows = sqlx::query(query)
            .bind(context_id)
            .bind(watermark)
            .fetch_all(&self.pool)
            .await
            .map_err(|e| A2AError::DatabaseError(format!("Failed to load conversation: {}", e)))?;

        let mut tail = Vec::with_capacity(rows.len());
        for row in rows {
            let seq: i64 = row.try_get("id").map_err(|e| {
                A2AError::DatabaseError(format!("Failed to get history sequence: {}", e))
            })?;
            let message_json: String = row.try_get("message").map_err(|e| {
                A2AError::DatabaseError(format!("Failed to get history message: {}", e))
            })?;
            let message: Message = serde_json::from_str(&message_json).map_err(|e| {
                A2AError::DatabaseError(format!("Failed to parse history message: {}", e))
            })?;
            tail.push(SequencedMessage {
                seq: Seq::new(seq.max(0) as u64),
                message,
            });
        }
        tail.reverse();

        Ok(Conversation { digest, tail })
    }

    async fn compact(
        &self,
        context_id: &ContextId,
        caller: Caller<'_>,
        digest: Digest,
    ) -> Result<(), A2AError> {
        let context_id = context_id.as_str();
        self.claim_or_check_context(context_id, caller).await?;

        let sql = self.sql(
            "INSERT INTO context_digests \
             (context_id, covers_through_seq, summary, replaced_messages, model) \
             VALUES (?, ?, ?, ?, ?)",
        );
        sqlx::query(sql)
            .bind(context_id)
            .bind(digest.covers_through.get() as i64)
            .bind(&digest.summary)
            .bind(digest.replaced_messages as i64)
            .bind(&digest.model)
            .execute(&self.pool)
            .await
            .map_err(|e| {
                A2AError::DatabaseError(format!("Failed to append context digest: {}", e))
            })?;

        Ok(())
    }
}

/// How a stored scope is spelled in the `scope` column.
///
/// This adapter's encoding, not the domain's: [`StateScope`] carries the key
/// prefix a model writes, which is not the same string.
#[cfg(feature = "sqlx-storage")]
fn scope_column(scope: StateScope) -> Option<&'static str> {
    match scope {
        StateScope::User => Some("user"),
        StateScope::Context => Some("context"),
        // Never stored. That is the whole content of the scope.
        StateScope::Temp => None,
    }
}

#[cfg(feature = "sqlx-storage")]
#[async_trait]
impl AsyncContextStateStore for SqlxTaskStorage {
    async fn load_state(
        &self,
        context_id: &ContextId,
        caller: Caller<'_>,
    ) -> Result<ContextState, A2AError> {
        let context_id = context_id.as_str();
        // The same claim-then-check the conversation gets: a context id that
        // reads back what was remembered in it is a capability, and this store
        // is reached on the same turn as `load`.
        self.claim_or_check_context(context_id, caller).await?;

        // Both scopes in one round trip. With no principal — an anonymous
        // caller, or the agent's own turn — the second parameter binds NULL,
        // and `scope_key = NULL` matches nothing. That is the right answer,
        // since a `user:` key cannot have been written without one.
        let sql = self.sql(
            "SELECT scope, name, value FROM context_state \
             WHERE (scope = 'context' AND scope_key = ?) \
                OR (scope = 'user' AND scope_key = ?)",
        );
        let rows = sqlx::query(sql)
            .bind(context_id)
            .bind(caller.principal())
            .fetch_all(&self.pool)
            .await
            .map_err(|e| A2AError::DatabaseError(format!("Failed to load context state: {}", e)))?;

        let mut state = ContextState::new();
        for row in rows {
            let scope: String = row.try_get("scope").map_err(|e| {
                A2AError::DatabaseError(format!("Failed to get state scope: {}", e))
            })?;
            let name: String = row
                .try_get("name")
                .map_err(|e| A2AError::DatabaseError(format!("Failed to get state key: {}", e)))?;
            let value: String = row.try_get("value").map_err(|e| {
                A2AError::DatabaseError(format!("Failed to get state value: {}", e))
            })?;

            let scope = match scope.as_str() {
                "user" => StateScope::User,
                "context" => StateScope::Context,
                // A scope this build does not know. Skipped rather than guessed
                // at: filing it under the wrong scope would report a lifetime
                // the row does not have.
                _other => {
                    #[cfg(feature = "tracing")]
                    tracing::warn!("ignoring state row with unknown scope '{_other}'");
                    continue;
                }
            };
            match StateKey::scoped(scope, &name) {
                Ok(key) => state.insert(key, value),
                Err(_e) => {
                    #[cfg(feature = "tracing")]
                    tracing::warn!("ignoring unusable state key '{name}': {_e}");
                }
            }
        }

        if let Some(caller) = caller.principal() {
            self.refresh_user_state(caller).await?;
        }
        Ok(state)
    }

    async fn remember(
        &self,
        context_id: &ContextId,
        caller: Caller<'_>,
        key: &StateKey,
        value: &str,
    ) -> Result<Remembered, A2AError> {
        let context_id = context_id.as_str();
        self.claim_or_check_context(context_id, caller).await?;

        let (Some(scope_key), Some(scope)) = (
            scope_key(key.scope(), context_id, caller, key)?,
            scope_column(key.scope()),
        ) else {
            return Ok(Remembered::NotStored);
        };

        // Read and write in one transaction, holding the lock from the read on.
        // Without it a concurrent write landing between the two makes `previous`
        // name a value this call never overwrote — a report about somebody
        // else's write, wearing ours.
        //
        // Two statements rather than one because neither dialect will hand back
        // the old row: PostgreSQL 17's `RETURNING OLD.value` is too new to
        // require, and the `WITH prev AS (…) … RETURNING (SELECT …)` form it
        // would take on PostgreSQL has no SQLite spelling — `RETURNING` there
        // can only name the row that was modified.
        let mut tx = self
            .pool
            .begin_with(self.dialect.begin_read_then_write())
            .await
            .map_err(|e| {
                A2AError::DatabaseError(format!("Failed to open a state transaction: {}", e))
            })?;

        let previous: Option<String> = sqlx::query(self.dialect.read_context_state())
            .bind(scope)
            .bind(scope_key)
            .bind(key.name())
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| A2AError::DatabaseError(format!("Failed to read context state: {}", e)))?
            .map(|row| row.try_get("value"))
            .transpose()
            .map_err(|e| A2AError::DatabaseError(format!("Failed to read context state: {}", e)))?;

        sqlx::query(self.dialect.upsert_context_state())
            .bind(scope)
            .bind(scope_key)
            .bind(key.name())
            .bind(value)
            .execute(&mut *tx)
            .await
            .map_err(|e| {
                A2AError::DatabaseError(format!("Failed to write context state: {}", e))
            })?;

        tx.commit().await.map_err(|e| {
            A2AError::DatabaseError(format!("Failed to commit context state: {}", e))
        })?;

        Ok(match previous {
            None => Remembered::Stored,
            Some(previous) if previous == value => Remembered::Unchanged,
            Some(previous) => Remembered::Replaced { previous },
        })
    }

    async fn forget(
        &self,
        context_id: &ContextId,
        caller: Caller<'_>,
        key: &StateKey,
    ) -> Result<bool, A2AError> {
        let context_id = context_id.as_str();
        self.claim_or_check_context(context_id, caller).await?;

        let (Some(scope_key), Some(scope)) = (
            scope_key(key.scope(), context_id, caller, key)?,
            scope_column(key.scope()),
        ) else {
            return Ok(false);
        };

        let sql =
            self.sql("DELETE FROM context_state WHERE scope = ? AND scope_key = ? AND name = ?");
        let deleted = sqlx::query(sql)
            .bind(scope)
            .bind(scope_key)
            .bind(key.name())
            .execute(&self.pool)
            .await
            .map_err(|e| A2AError::DatabaseError(format!("Failed to drop context state: {}", e)))?;
        Ok(deleted.rows_affected() > 0)
    }
}

/// How an [`UpdateEvent`] variant is spelled in `task_events.kind`.
///
/// Written out rather than derived from the payload so the column stays
/// readable, and so a variant added later has to name itself here rather than
/// round-tripping as whichever variant happened to deserialize.
#[cfg(feature = "sqlx-storage")]
const KIND_STATUS: &str = "status-update";
#[cfg(feature = "sqlx-storage")]
const KIND_ARTIFACT: &str = "artifact-update";

#[cfg(feature = "sqlx-storage")]
#[async_trait]
impl AsyncEventLog for SqlxTaskStorage {
    async fn append(&self, task_id: &str, event: UpdateEvent) -> Result<SeqEvent, A2AError> {
        let (kind, payload) = match &event {
            UpdateEvent::StatusUpdate(update) => (KIND_STATUS, serde_json::to_string(update)),
            UpdateEvent::ArtifactUpdate(update) => (KIND_ARTIFACT, serde_json::to_string(update)),
        };
        let payload = payload.map_err(|e| {
            A2AError::DatabaseError(format!("Failed to serialize a stream event: {e}"))
        })?;

        let sql = self.dialect.insert_task_event();
        let id: i64 = sqlx::query(sql)
            .bind(task_id)
            .bind(kind)
            .bind(&payload)
            .bind(task_id)
            .fetch_one(&self.pool)
            .await
            .and_then(|row| row.try_get("id"))
            .map_err(|e| {
                A2AError::DatabaseError(format!("Failed to log a stream event for {task_id}: {e}"))
            })?;
        let id = id as u64;

        if let Some(capacity) = self.event_log_capacity
            && let Some(cutoff) = id.checked_sub(capacity)
        {
            let sql = self.sql("DELETE FROM task_events WHERE task_id = ? AND id <= ?");
            sqlx::query(sql)
                .bind(task_id)
                .bind(cutoff as i64)
                .execute(&self.pool)
                .await
                .map_err(|e| {
                    A2AError::DatabaseError(format!(
                        "Failed to trim the stream log for {task_id}: {e}"
                    ))
                })?;
        }

        Ok(SeqEvent::new(id, event))
    }

    async fn replay(&self, task_id: &str, from: u64) -> Result<Replay, A2AError> {
        // The oldest retained id is what says whether the tail below is the
        // remainder of the client's gap or a fragment of it, so it is read in
        // the same breath rather than inferred from the rows that come back.
        let sql = self.sql("SELECT MIN(id) AS oldest FROM task_events WHERE task_id = ?");
        let oldest: Option<i64> = sqlx::query(sql)
            .bind(task_id)
            .fetch_one(&self.pool)
            .await
            .and_then(|row| row.try_get("oldest"))
            .map_err(|e| {
                A2AError::DatabaseError(format!("Failed to read the stream log for {task_id}: {e}"))
            })?;

        let sql = self.sql(
            "SELECT id, kind, payload FROM task_events \
             WHERE task_id = ? AND id > ? ORDER BY id",
        );
        let rows = sqlx::query(sql)
            .bind(task_id)
            .bind(from as i64)
            .fetch_all(&self.pool)
            .await
            .map_err(|e| {
                A2AError::DatabaseError(format!("Failed to replay the log for {task_id}: {e}"))
            })?;

        let events = rows
            .iter()
            .map(Self::row_to_seq_event)
            .collect::<Result<Vec<_>, _>>()?;

        Ok(Replay::bounded_by(
            oldest.map(|oldest| oldest as u64),
            from,
            events,
        ))
    }

    async fn discard(&self, task_id: &str) -> Result<(), A2AError> {
        let sql = self.sql("DELETE FROM task_events WHERE task_id = ?");
        sqlx::query(sql)
            .bind(task_id)
            .execute(&self.pool)
            .await
            .map_err(|e| {
                A2AError::DatabaseError(format!(
                    "Failed to discard the stream log for {task_id}: {e}"
                ))
            })?;
        Ok(())
    }
}

#[cfg(feature = "sqlx-storage")]
impl SqlxTaskStorage {
    /// Rebuild one logged event from its row.
    fn row_to_seq_event(row: &sqlx::any::AnyRow) -> Result<SeqEvent, A2AError> {
        let read = |column: &str| -> Result<String, A2AError> {
            row.try_get(column).map_err(|e| {
                A2AError::DatabaseError(format!("Failed to read stream event {column}: {e}"))
            })
        };
        let id: i64 = row
            .try_get("id")
            .map_err(|e| A2AError::DatabaseError(format!("Failed to read stream event id: {e}")))?;
        let kind = read("kind")?;
        let payload = read("payload")?;

        fn parse(what: &'static str) -> impl Fn(serde_json::Error) -> A2AError {
            move |e| A2AError::DatabaseError(format!("Failed to parse a logged {what}: {e}"))
        }
        let event = match kind.as_str() {
            KIND_STATUS => UpdateEvent::StatusUpdate(
                serde_json::from_str(&payload).map_err(parse("status update"))?,
            ),
            KIND_ARTIFACT => UpdateEvent::ArtifactUpdate(
                serde_json::from_str(&payload).map_err(parse("artifact update"))?,
            ),
            other => {
                return Err(A2AError::DatabaseError(format!(
                    "Unknown stream event kind {other:?} in task_events"
                )));
            }
        };

        Ok(SeqEvent::new(id as u64, event))
    }
}

#[cfg(feature = "sqlx-storage")]
#[async_trait]
impl AsyncRetention for SqlxTaskStorage {
    async fn sweep(
        &self,
        policy: &RetentionPolicy,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<Swept, A2AError> {
        let mut swept = Swept::default();

        if let Some(cutoff) = policy.context_cutoff(now) {
            for context_id in self.idle_contexts(cutoff).await? {
                swept += self.delete_context(&context_id).await?;
            }
        }

        if let Some(cutoff) = policy.user_state_cutoff(now) {
            for principal in self.idle_principals(cutoff).await? {
                swept.state_keys += self.delete_user_state(&principal).await?;
            }
        }

        Ok(swept)
    }
}

#[cfg(feature = "sqlx-storage")]
impl SqlxTaskStorage {
    /// Contexts nothing has written to since `cutoff`, skipping any that still
    /// hold an unfinished task.
    async fn idle_contexts(
        &self,
        cutoff: chrono::DateTime<chrono::Utc>,
    ) -> Result<Vec<String>, A2AError> {
        let rows = sqlx::query(self.dialect.idle_contexts())
            .bind(self.dialect.format_timestamp(cutoff))
            .fetch_all(&self.pool)
            .await
            .map_err(|e| A2AError::DatabaseError(format!("Failed to find idle contexts: {e}")))?;

        rows.iter()
            .map(|row| {
                row.try_get("ctx").map_err(|e| {
                    A2AError::DatabaseError(format!("Failed to read idle context id: {e}"))
                })
            })
            .collect()
    }

    /// Principals whose `user:`-scoped state has not been written since `cutoff`.
    async fn idle_principals(
        &self,
        cutoff: chrono::DateTime<chrono::Utc>,
    ) -> Result<Vec<String>, A2AError> {
        let rows = sqlx::query(self.dialect.idle_principals())
            .bind(self.dialect.format_timestamp(cutoff))
            .fetch_all(&self.pool)
            .await
            .map_err(|e| A2AError::DatabaseError(format!("Failed to find idle principals: {e}")))?;

        rows.iter()
            .map(|row| {
                row.try_get("scope_key").map_err(|e| {
                    A2AError::DatabaseError(format!("Failed to read idle principal: {e}"))
                })
            })
            .collect()
    }

    /// Delete one context and everything filed under it, in one transaction.
    ///
    /// Every table is named explicitly rather than left to the `ON DELETE
    /// CASCADE` clauses in the schema. The cascades do fire on both backends —
    /// PostgreSQL enforces its constraints unasked, and `pool_options` turns
    /// SQLite's `foreign_keys` pragma on — but only some of what a sweep
    /// deletes is reachable through them: `context_state` has no foreign key at
    /// all, since half its rows are keyed by principal rather than by context.
    /// The per-table counts in [`Swept`] need the statements anyway.
    ///
    /// Order follows the references: push configs, history, stream events and
    /// artifacts name a task, so they go before `tasks`.
    async fn delete_context(&self, context_id: &str) -> Result<Swept, A2AError> {
        let mut tx = self.pool.begin().await.map_err(|e| {
            A2AError::DatabaseError(format!("Failed to open a sweep transaction: {e}"))
        })?;

        let fail = |table: &str, e: sqlx::Error| {
            A2AError::DatabaseError(format!("Failed to sweep {table} for {context_id}: {e}"))
        };

        let sql = self.sql(
            "DELETE FROM push_notification_configs              WHERE task_id IN (SELECT id FROM tasks WHERE context_id = ?)",
        );
        sqlx::query(sql)
            .bind(context_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| fail("push configs", e))?;

        // `task_history` holds status transitions as well as messages, and only
        // the rows carrying a message are the conversation — the same
        // `message IS NOT NULL` that `load` reads by. Counted before the delete
        // so `Swept::messages` means the same quantity in both adapters, where
        // `rows_affected` would report a number the in-memory store has no
        // equivalent of.
        let sql = self.sql(
            "SELECT COUNT(*) AS count FROM task_history              WHERE message IS NOT NULL AND (context_id = ?              OR task_id IN (SELECT id FROM tasks WHERE context_id = ?))",
        );
        let messages: i64 = sqlx::query(sql)
            .bind(context_id)
            .bind(context_id)
            .fetch_one(&mut *tx)
            .await
            .and_then(|row| row.try_get("count"))
            .map_err(|e| fail("history", e))?;

        // The `OR` catches history written before migration 004 added
        // `context_id`, which the backfill only reaches for rows whose task
        // still exists.
        let sql = self.sql(
            "DELETE FROM task_history WHERE context_id = ?              OR task_id IN (SELECT id FROM tasks WHERE context_id = ?)",
        );
        sqlx::query(sql)
            .bind(context_id)
            .bind(context_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| fail("history", e))?;

        // Before `tasks`, which is what names them: `task_events` has no foreign
        // key, so nothing deletes these once the task rows are gone.
        let sql = self.sql(
            "DELETE FROM task_events              WHERE task_id IN (SELECT id FROM tasks WHERE context_id = ?)",
        );
        sqlx::query(sql)
            .bind(context_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| fail("stream events", e))?;

        let sql = self.sql(
            "DELETE FROM task_artifacts WHERE task_id IN (SELECT id FROM tasks WHERE context_id = ?)",
        );
        sqlx::query(sql)
            .bind(context_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| fail("artifacts", e))?;

        let sql = self.sql("DELETE FROM tasks WHERE context_id = ?");
        let tasks = sqlx::query(sql)
            .bind(context_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| fail("tasks", e))?;

        let sql = self.sql("DELETE FROM context_digests WHERE context_id = ?");
        let digests = sqlx::query(sql)
            .bind(context_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| fail("digests", e))?;

        let sql = self.sql("DELETE FROM context_state WHERE scope = 'context' AND scope_key = ?");
        let state_keys = sqlx::query(sql)
            .bind(context_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| fail("state", e))?;

        // Only a row a caller claimed or the agent merely opened. An assigned
        // row keeps its owner with its contents gone, and a reserved one is
        // never chosen as idle — the condition covers one reserved between
        // `idle_contexts` and here, which a plain delete would undo.
        let sql = self.sql("DELETE FROM contexts WHERE id = ? AND claim IN (0, 1)");
        sqlx::query(sql)
            .bind(context_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| fail("the context row", e))?;

        tx.commit().await.map_err(|e| {
            A2AError::DatabaseError(format!("Failed to commit the sweep of {context_id}: {e}"))
        })?;

        // After the commit, not before: a sweep that rolls back must not leave
        // this process re-reading an answer it still holds. The row may be
        // gone, or still there as an assigned one; either way, read it again.
        if let Some(cache) = self.claim_cache.as_ref() {
            cache.forget(context_id);
        }

        Ok(Swept {
            contexts: 1,
            tasks: tasks.rows_affected(),
            messages: messages.max(0) as u64,
            digests: digests.rows_affected(),
            state_keys: state_keys.rows_affected(),
        })
    }

    /// Delete every `user:`-scoped key one principal holds, returning how many.
    async fn delete_user_state(&self, principal: &str) -> Result<u64, A2AError> {
        let sql = self.sql("DELETE FROM context_state WHERE scope = 'user' AND scope_key = ?");
        let deleted = sqlx::query(sql)
            .bind(principal)
            .execute(&self.pool)
            .await
            .map_err(|e| {
                A2AError::DatabaseError(format!("Failed to sweep user state for {principal}: {e}"))
            })?;
        Ok(deleted.rows_affected())
    }
}

#[cfg(all(test, feature = "sqlx-storage"))]
mod tests {
    use super::*;

    /// Migration 006 drops `contexts.state`, which 005 created and nothing ever
    /// wrote. A database made by an older build still has it, and this is the
    /// path that clears it — on SQLite, where `ALTER TABLE … DROP COLUMN` has
    /// the most conditions attached and the drop is deliberately best effort.
    ///
    /// Inside the adapter rather than in `tests/`, because putting the column
    /// back needs the pool.
    #[tokio::test]
    async fn the_dead_state_column_is_dropped_on_the_next_start() {
        let dir = tempfile::tempdir().unwrap();
        let url = format!("sqlite:{}?mode=rwc", dir.path().join("a2a.db").display());

        let storage = SqlxTaskStorage::new(&url).await.unwrap();
        sqlx::raw_sql("ALTER TABLE contexts ADD COLUMN state TEXT NOT NULL DEFAULT '{}'")
            .execute(&storage.pool)
            .await
            .expect("put the pre-006 column back");
        assert!(has_state_column(&storage).await);
        drop(storage);

        let restarted = SqlxTaskStorage::new(&url).await.unwrap();
        assert!(
            !has_state_column(&restarted).await,
            "the unused column should be gone after the migration runs"
        );
    }

    /// The schema's `ON DELETE CASCADE` clauses are only worth anything while
    /// `foreign_keys` is on, and it is a per-connection pragma that SQLite
    /// itself defaults to off. Asserted against a pooled connection rather than
    /// a fresh one, since the pool is the only way anything here reaches the
    /// database.
    #[tokio::test]
    async fn sqlite_connections_enforce_foreign_keys() {
        let storage = SqlxTaskStorage::new("sqlite::memory:").await.unwrap();

        let on: i64 = sqlx::query("PRAGMA foreign_keys")
            .fetch_one(&storage.pool)
            .await
            .unwrap()
            .try_get(0)
            .unwrap();
        assert_eq!(on, 1);
    }

    /// The `Any` driver parses URLs itself and rejects SQLite's own parameters,
    /// so `foreign_keys` cannot be set — either way — through the one knob a
    /// caller of this adapter has. That is what leaves `after_connect` as the
    /// only place this crate can state it.
    #[tokio::test]
    async fn the_url_cannot_speak_for_foreign_keys() {
        let dir = tempfile::tempdir().unwrap();
        let url = format!(
            "sqlite:{}?mode=rwc&foreign_keys=off",
            dir.path().join("a2a.db").display()
        );

        let refused = SqlxTaskStorage::new(&url).await;
        assert!(
            refused.is_err(),
            "a SQLite-specific URL parameter should not reach the driver"
        );
    }

    /// What the pragma actually buys: deleting a task takes its history with it.
    /// This is the behaviour the retention sweep deliberately does not rely on,
    /// and it is worth knowing which of the two is true.
    #[tokio::test]
    async fn deleting_a_task_cascades_to_its_history() {
        let storage = SqlxTaskStorage::new("sqlite::memory:").await.unwrap();
        let (task, context) = (tid("task-cascade"), cid("ctx-cascade"));

        storage.create(&task, &context).await.unwrap();
        storage
            .update_status(&task, TaskState::Working, None)
            .await
            .unwrap();
        assert!(history_rows(&storage, "task-cascade").await > 0);

        sqlx::query("DELETE FROM tasks WHERE id = ?")
            .bind("task-cascade")
            .execute(&storage.pool)
            .await
            .unwrap();

        assert_eq!(
            history_rows(&storage, "task-cascade").await,
            0,
            "history should go with the task it references"
        );
    }

    async fn history_rows(storage: &SqlxTaskStorage, task_id: &str) -> i64 {
        sqlx::query("SELECT COUNT(*) AS count FROM task_history WHERE task_id = ?")
            .bind(task_id)
            .fetch_one(&storage.pool)
            .await
            .unwrap()
            .try_get("count")
            .unwrap()
    }

    fn tid(s: &str) -> TaskId {
        s.parse().unwrap()
    }
    fn cid(s: &str) -> ContextId {
        s.parse().unwrap()
    }

    async fn has_state_column(storage: &SqlxTaskStorage) -> bool {
        sqlx::query(storage.dialect.dead_context_state_column_probe())
            .fetch_optional(&storage.pool)
            .await
            .unwrap()
            .is_some()
    }

    /// A hit inside the window, a miss outside it. A zero window is what makes
    /// this assertable without sleeping: nothing is ever new enough.
    #[test]
    fn a_cached_claim_is_only_returned_inside_its_window() {
        let cache = ClaimCache::new(Duration::from_secs(60));
        cache.insert("ctx-1", &ContextClaim::Owner("alice".to_string()));
        assert!(matches!(
            cache.get("ctx-1"),
            Some(ContextClaim::Owner(owner)) if owner == "alice"
        ));

        let expired = ClaimCache::new(Duration::ZERO);
        expired.insert("ctx-1", &ContextClaim::Open);
        assert!(expired.get("ctx-1").is_none());
    }

    #[test]
    fn forgetting_a_context_drops_what_was_cached_for_it() {
        let cache = ClaimCache::new(Duration::from_secs(60));
        cache.insert("ctx-1", &ContextClaim::Open);
        cache.forget("ctx-1");
        assert!(cache.get("ctx-1").is_none());
    }

    /// Full means start over, which is a correctness-free choice: every entry
    /// is reconstructible with one `SELECT`.
    #[test]
    fn a_full_cache_starts_over_rather_than_growing() {
        let cache = ClaimCache::new(Duration::from_secs(60));
        for i in 0..=CLAIM_CACHE_CAPACITY {
            cache.insert(&format!("ctx-{i}"), &ContextClaim::Open);
        }
        assert!(cache.entries.lock().unwrap().len() <= CLAIM_CACHE_CAPACITY);
    }

    /// The cache is actually consulted, shown the only way that cannot be
    /// mistaken for something else: change the row underneath it.
    ///
    /// This is also the staleness window written down as a test. Nothing in the
    /// store can reassign an owner — that is what makes caching the answer
    /// sound — so the tampering here stands in for another replica sweeping the
    /// context and a different principal claiming the id afresh.
    #[tokio::test]
    async fn a_cached_owner_outlives_a_row_changed_behind_the_store() {
        let dir = tempfile::tempdir().unwrap();
        let url = format!("sqlite:{}?mode=rwc", dir.path().join("a2a.db").display());
        let storage = SqlxTaskStorage::builder(&url)
            .max_connections(1)
            .claim_cache(Some(Duration::from_secs(60)))
            .connect()
            .await
            .unwrap();

        let context = cid("ctx-cached");
        storage
            .load_state(&context, Caller::Principal("alice"))
            .await
            .unwrap();

        sqlx::raw_sql("UPDATE contexts SET owner = 'bob' WHERE id = 'ctx-cached'")
            .execute(&storage.pool)
            .await
            .unwrap();

        storage
            .load_state(&context, Caller::Principal("alice"))
            .await
            .expect("the claim alice opened is still the cached one");

        // Closed before the second store opens: two pools writing one SQLite
        // file is a lock fight this test has no reason to pick.
        drop(storage);

        let uncached = SqlxTaskStorage::builder(&url)
            .max_connections(1)
            .claim_cache(None)
            .connect()
            .await
            .unwrap();
        assert!(
            matches!(
                uncached
                    .load_state(&context, Caller::Principal("alice"))
                    .await,
                Err(A2AError::ContextAccessDenied { .. })
            ),
            "a store that reads every time sees the row as it now is"
        );
    }

    /// A database from before migration 009 has no `claim` column, and every
    /// row in it was written by a claim. Reopened, an unowned row must still be
    /// open and an owned one still owned — the agent is admitted to both, and
    /// claiming the open one is how it is closed.
    #[tokio::test]
    async fn rows_from_before_the_claim_column_keep_their_meaning() {
        let dir = tempfile::tempdir().unwrap();
        let url = format!("sqlite:{}?mode=rwc", dir.path().join("a2a.db").display());
        let open = |url: String| async move {
            SqlxTaskStorage::builder(url)
                .max_connections(1)
                .connect()
                .await
                .unwrap()
        };

        // Wind the schema back to 008 and write what an older build wrote.
        let storage = open(url.clone()).await;
        sqlx::raw_sql(
            "ALTER TABLE contexts DROP COLUMN claim; \
             INSERT INTO contexts (id, owner) VALUES ('legacy-open', NULL); \
             INSERT INTO contexts (id, owner) VALUES ('legacy-owned', 'alice');",
        )
        .execute(&storage.pool)
        .await
        .unwrap();
        drop(storage);

        let storage = open(url.clone()).await;
        let (legacy_open, legacy_owned) = (cid("legacy-open"), cid("legacy-owned"));
        for caller in [Caller::Anonymous, Caller::Principal("bob"), Caller::Agent] {
            storage.load_state(&legacy_open, caller).await.unwrap();
        }
        storage
            .load_state(&legacy_owned, Caller::Principal("alice"))
            .await
            .unwrap();
        storage
            .load_state(&legacy_owned, Caller::Agent)
            .await
            .unwrap();
        assert!(matches!(
            storage
                .load_state(&legacy_owned, Caller::Principal("bob"))
                .await,
            Err(A2AError::ContextAccessDenied { .. })
        ));

        // A context an older build filed under a reserved principal name is
        // that principal's, so it cannot be reserved: the agent's records move
        // to a context of their own.
        let legacy_index = cid("legacy-index");
        sqlx::raw_sql(
            "INSERT INTO contexts (id, owner) VALUES ('legacy-index', 'korps.open-jobs')",
        )
        .execute(&storage.pool)
        .await
        .unwrap();
        assert!(matches!(
            storage.reserve_context(&legacy_index).await,
            Err(A2AError::ContextAccessDenied { .. })
        ));

        storage.claim_context(&legacy_open, "bridge").await.unwrap();
        assert!(matches!(
            storage
                .load_state(&legacy_open, Caller::Principal("bob"))
                .await,
            Err(A2AError::ContextAccessDenied { .. })
        ));
        drop(storage);

        // And a database that already has the column opens again: SQLite
        // cannot add it idempotently, so 009 re-runs into a duplicate column.
        let storage = open(url).await;
        storage
            .load_state(&legacy_open, Caller::Principal("bridge"))
            .await
            .unwrap();
    }

    /// A build from before migration 009 reads `owner` alone, and NULL there is
    /// open to everyone. The rows only this build understands — unclaimed and
    /// reserved — must not look open to it: each carries a placeholder owner
    /// that no principal is, distinct per row, so an old replica refuses every
    /// caller rather than admitting them all.
    #[tokio::test]
    async fn an_older_build_sees_no_open_context_where_there_is_none() {
        let storage = SqlxTaskStorage::new("sqlite::memory:").await.unwrap();
        let (unclaimed, reserved, other) = (cid("ctx-agent"), cid("ctx-index"), cid("ctx-other"));
        storage.load_state(&unclaimed, Caller::Agent).await.unwrap();
        storage.reserve_context(&reserved).await.unwrap();
        storage.load_state(&other, Caller::Agent).await.unwrap();

        let owner = |id: &'static str| {
            let pool = storage.pool.clone();
            async move {
                sqlx::query("SELECT owner FROM contexts WHERE id = ?")
                    .bind(id)
                    .fetch_one(&pool)
                    .await
                    .unwrap()
                    .try_get::<Option<String>, _>("owner")
                    .unwrap()
                    .expect("an unclaimed or reserved row has no NULL owner")
            }
        };
        let (a, b, c) = (
            owner("ctx-agent").await,
            owner("ctx-index").await,
            owner("ctx-other").await,
        );
        assert!(a.starts_with("a2a.unowned:"), "{a}");
        assert!(a != b && a != c && b != c, "placeholders are per row");

        // And this build still reads them by `claim`, not by that owner.
        storage
            .load_state(&unclaimed, Caller::Principal("alice"))
            .await
            .unwrap();
        assert!(matches!(
            storage.load_state(&reserved, Caller::Principal(&b)).await,
            Err(A2AError::ContextAccessDenied { .. })
        ));
    }

    /// A marker this build does not know is a row written by a newer one.
    /// Guessing would most likely guess "open"; refuse instead, the agent too.
    #[tokio::test]
    async fn an_unknown_claim_marker_is_refused_rather_than_read_as_open() {
        let storage = SqlxTaskStorage::new("sqlite::memory:").await.unwrap();
        sqlx::raw_sql("INSERT INTO contexts (id, owner, claim) VALUES ('ctx-future', NULL, 7)")
            .execute(&storage.pool)
            .await
            .unwrap();

        let context = cid("ctx-future");
        for caller in [Caller::Anonymous, Caller::Principal("alice"), Caller::Agent] {
            assert!(
                matches!(
                    storage.load_state(&context, caller).await,
                    Err(A2AError::DatabaseError(_))
                ),
                "{caller:?} was let into a context this build cannot read"
            );
        }
        assert!(storage.reserve_context(&context).await.is_err());
        assert!(storage.claim_context(&context, "alice").await.is_err());

        // Nor does a sweep take it for idle.
        let policy =
            RetentionPolicy::keep_everything().delete_contexts_idle_for(Duration::from_secs(60));
        let later = chrono::Utc::now() + chrono::TimeDelta::days(30);
        assert!(storage.sweep(&policy, later).await.unwrap().is_empty());
    }

    /// The other half of `ReadRefresh`, which needs a bag older than the window
    /// and no port lets a caller write one. Ageing the row directly is the only
    /// way, and having the pool is why this lives here rather than in
    /// `tests/context_state_test.rs`.
    ///
    /// Asserted through a sweep rather than by reading `updated_at` back: the
    /// `Any` driver cannot decode a `timestamptz`, which is the same constraint
    /// that makes the refresh write blind in the first place. A sweep at the
    /// real `now` is the store's own answer to "how old is this bag".
    #[tokio::test]
    async fn a_read_refreshes_a_bag_that_is_old_enough() {
        let day = Duration::from_secs(24 * 60 * 60);
        let storage = SqlxTaskStorage::builder("sqlite::memory:")
            .max_connections(1)
            .read_refresh(ReadRefresh::after(day))
            .connect()
            .await
            .unwrap();

        let context = cid("ctx-refresh");
        let name = StateKey::scoped(StateScope::User, "name").unwrap();
        storage
            .remember(&context, Caller::Principal("alice"), &name, "Emil")
            .await
            .unwrap();
        age_the_bag(&storage, "alice").await;

        storage
            .load_state(&context, Caller::Principal("alice"))
            .await
            .unwrap();

        let policy = RetentionPolicy::keep_everything().delete_user_state_idle_for(day);
        let swept = storage.sweep(&policy, chrono::Utc::now()).await.unwrap();
        assert_eq!(
            swept.state_keys, 0,
            "the read moved the bag out of the sweep's reach"
        );
    }

    /// The same bag, the same read, and no refresh configured: it is swept,
    /// which is what makes the case above about the refresh and not about the
    /// sweep.
    #[tokio::test]
    async fn without_a_refresh_the_same_read_leaves_the_bag_sweepable() {
        let day = Duration::from_secs(24 * 60 * 60);
        let storage = SqlxTaskStorage::builder("sqlite::memory:")
            .max_connections(1)
            .connect()
            .await
            .unwrap();

        let context = cid("ctx-no-refresh");
        let name = StateKey::scoped(StateScope::User, "name").unwrap();
        storage
            .remember(&context, Caller::Principal("alice"), &name, "Emil")
            .await
            .unwrap();
        age_the_bag(&storage, "alice").await;

        storage
            .load_state(&context, Caller::Principal("alice"))
            .await
            .unwrap();

        let policy = RetentionPolicy::keep_everything().delete_user_state_idle_for(day);
        let swept = storage.sweep(&policy, chrono::Utc::now()).await.unwrap();
        assert_eq!(swept.state_keys, 1);
    }

    /// Put a principal's bag a week into the past, which is the one thing the
    /// port cannot do.
    async fn age_the_bag(storage: &SqlxTaskStorage, principal: &str) {
        let sql = storage
            .sql("UPDATE context_state SET updated_at = ? WHERE scope = 'user' AND scope_key = ?");
        let long_ago = storage
            .dialect
            .format_timestamp(chrono::Utc::now() - chrono::TimeDelta::days(7));
        sqlx::query(sql)
            .bind(long_ago)
            .bind(principal)
            .execute(&storage.pool)
            .await
            .unwrap();
    }

    /// The one thing that can invalidate a cached claim is deletion, so the
    /// sweep has to evict — otherwise a swept id stays owned by a principal
    /// whose row is gone, and the caller who re-opens it is refused their own
    /// context.
    #[tokio::test]
    async fn a_swept_context_leaves_nothing_cached() {
        let storage = SqlxTaskStorage::builder("sqlite::memory:")
            .max_connections(1)
            .claim_cache(Some(Duration::from_secs(60)))
            .connect()
            .await
            .unwrap();

        let context = cid("ctx-swept");
        storage
            .load_state(&context, Caller::Principal("alice"))
            .await
            .unwrap();

        let policy =
            RetentionPolicy::keep_everything().delete_contexts_idle_for(Duration::from_secs(60));
        let swept = storage
            .sweep(&policy, chrono::Utc::now() + chrono::TimeDelta::days(30))
            .await
            .unwrap();
        assert_eq!(swept.contexts, 1);

        storage
            .load_state(&context, Caller::Principal("bob"))
            .await
            .expect("nobody holds a context that was swept");
    }

    /// A bearer token or API key is a credential, not an identity: the two
    /// columns that persist a principal — `contexts.owner` and a `user:` row's
    /// `context_state.scope_key` — must hold the id its authenticator
    /// assigned, never the secret the client presented.
    #[cfg(all(feature = "http-server", feature = "sqlite"))]
    #[tokio::test]
    async fn authenticated_credentials_are_not_persisted_as_owner_or_scope_key() {
        use crate::adapter::auth::{ApiKeyAuthenticator, BearerTokenAuthenticator, Credential};
        use crate::port::{AuthContext, Authenticator, RequestContext};

        let storage = SqlxTaskStorage::builder("sqlite::memory:")
            .max_connections(1)
            .connect()
            .await
            .unwrap();

        // A credential that would accept an empty API key, or store the secret
        // as its id, cannot be built in the first place.
        assert!(Credential::new("alice", "").is_err());
        assert!(Credential::new("", "token").is_err());
        assert!(Credential::new("same", "same").is_err());

        let bearer = BearerTokenAuthenticator::new(vec![
            Credential::new("bearer-alice", "bearer-s3cret").unwrap(),
        ]);
        let api_key = ApiKeyAuthenticator::header(
            vec![Credential::new("key-bob", "api-key-s3cret").unwrap()],
            "X-API-Key".to_string(),
        );

        let cases: [(&dyn Authenticator, &str, &str, &str, &str); 2] = [
            (
                &bearer,
                "bearer",
                "bearer-s3cret",
                "bearer-alice",
                "ctx-bearer",
            ),
            (
                &api_key,
                "apikey",
                "api-key-s3cret",
                "key-bob",
                "ctx-apikey",
            ),
        ];
        let user_key = StateKey::scoped(StateScope::User, "tone").unwrap();
        for (authenticator, scheme, secret, principal_id, context) in cases {
            let principal = authenticator
                .authenticate(&AuthContext::new(scheme.to_string(), secret.to_string()))
                .await
                .unwrap();
            assert_eq!(principal.id, principal_id);
            assert_ne!(principal.id, secret);

            let request = RequestContext::anonymous()
                .with_context(context)
                .with_principal(principal);
            let caller = request.caller();
            let context_id = cid(context);
            storage.load(&context_id, caller, None).await.unwrap();
            storage
                .remember(&context_id, caller, &user_key, "brief")
                .await
                .unwrap();
        }

        let owners = sqlx::query("SELECT id, owner FROM contexts ORDER BY id")
            .fetch_all(&storage.pool)
            .await
            .unwrap();
        let persisted_owners: Vec<(String, String)> = owners
            .iter()
            .map(|row| {
                let id: String = row.try_get("id").unwrap();
                let owner: Option<String> = row.try_get("owner").unwrap();
                (id, owner.unwrap())
            })
            .collect();
        assert_eq!(
            persisted_owners,
            vec![
                ("ctx-apikey".to_string(), "key-bob".to_string()),
                ("ctx-bearer".to_string(), "bearer-alice".to_string()),
            ]
        );

        let scope_keys = sqlx::query(
            "SELECT scope_key FROM context_state WHERE scope = 'user' ORDER BY scope_key",
        )
        .fetch_all(&storage.pool)
        .await
        .unwrap();
        let persisted_scope_keys: Vec<String> = scope_keys
            .iter()
            .map(|row| row.try_get::<String, _>("scope_key").unwrap())
            .collect();
        assert_eq!(
            persisted_scope_keys,
            vec!["bearer-alice".to_string(), "key-bob".to_string()]
        );

        let dumped = format!("{persisted_owners:?} {persisted_scope_keys:?}");
        for secret in ["bearer-s3cret", "api-key-s3cret"] {
            assert!(
                !dumped.contains(secret),
                "the database persisted the credential {secret}: {dumped}"
            );
        }
    }
}
