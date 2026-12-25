//! The agent as a caller of its own stores, run against every store.
//!
//! An agent starts turns nobody asked for — a watch firing, a background job
//! waking it — and those turns share contexts with the clients that talk to it.
//! Before [`Caller::Agent`] existed they passed no principal, which the stores
//! read as an anonymous caller, so with authentication on the agent was either
//! refused its own context (a principal had claimed it first) or opened it to
//! every principal (the agent had claimed it first). These cases pin down both
//! directions, and that nothing a client can send reaches the agent's identity.
//!
//! Same shape as `context_state_test.rs`: generic bodies, each handed the
//! in-memory store, `SqlxTaskStorage` on SQLite and, when
//! `A2A_TEST_POSTGRES_URL` names a server, the same adapter on PostgreSQL. The
//! SQL adapter keeps its claim cache on, as it does by default, so a cached
//! answer that should have changed would show here.

// The authenticator that a client's principal comes from is the HTTP server's.
#![cfg(feature = "http-server")]

use a2a_rs::adapter::auth::{BearerTokenAuthenticator, Credential};
use a2a_rs::adapter::storage::InMemoryTaskStorage;
use a2a_rs::domain::{A2AError, Caller, ContextId, Remembered, RetentionPolicy, StateKey};
use a2a_rs::port::{
    AsyncContextOwnership, AsyncContextStateStore, AsyncConversationStore,
    AsyncConversationStoreExt, AsyncRetention, AuthContext, Authenticator, RequestContext,
};
use chrono::{TimeDelta, Utc};
use std::time::Duration;

/// Everything a store under test has to be able to do.
trait Store:
    AsyncConversationStore + AsyncContextStateStore + AsyncContextOwnership + AsyncRetention
{
}
impl<T> Store for T where
    T: AsyncConversationStore + AsyncContextStateStore + AsyncContextOwnership + AsyncRetention
{
}

fn cid(s: &str) -> ContextId {
    s.parse().unwrap()
}
fn key(raw: &str) -> StateKey {
    raw.parse().unwrap()
}

const ALICE: Caller<'static> = Caller::Principal("alice");
const BOB: Caller<'static> = Caller::Principal("bob");

/// Every store call a turn makes, as `caller`, succeeding or not.
///
/// One helper so "may use this context" means the same five operations in
/// every case: a refusal on any of them is the bug this file is about.
async fn uses(store: &dyn Store, context: &ContextId, caller: Caller<'_>) -> Result<(), A2AError> {
    let conversation = store.load(context, caller, None).await?;
    store.load_state(context, caller).await?;
    store.remember(context, caller, &key("seen"), "yes").await?;
    store.forget(context, caller, &key("scratch")).await?;
    store
        .compact_through(
            context,
            caller,
            &conversation,
            "a summary".to_string(),
            "test".to_string(),
        )
        .await?;
    Ok(())
}

/// Assert `caller` is refused on every operation, not only the first.
async fn refused(store: &dyn Store, context: &ContextId, caller: Caller<'_>) {
    let is_denied = |r: Result<(), A2AError>| matches!(r, Err(A2AError::ContextAccessDenied { ref context_id }) if context_id == context.as_str());
    assert!(
        is_denied(store.load(context, caller, None).await.map(drop)),
        "{caller:?} loaded {context}"
    );
    assert!(
        is_denied(store.load_state(context, caller).await.map(drop)),
        "{caller:?} loaded the state of {context}"
    );
    assert!(
        is_denied(
            store
                .remember(context, caller, &key("seen"), "yes")
                .await
                .map(drop)
        ),
        "{caller:?} wrote to {context}"
    );
    assert!(
        is_denied(store.forget(context, caller, &key("seen")).await.map(drop)),
        "{caller:?} forgot a key in {context}"
    );
}

// --------------------------------------------------------- the two directions

/// The first direction: a client claimed the context, and the agent's own
/// turn in it used to be refused.
async fn the_agent_uses_a_context_a_principal_owns(store: &dyn Store) {
    let inbox = cid("inbox-owned");
    store
        .remember(&inbox, ALICE, &key("topic"), "retention")
        .await
        .unwrap();

    uses(store, &inbox, Caller::Agent)
        .await
        .expect("the agent is refused a context its client owns");

    // What the agent wrote is the owner's to read, and the claim did not move:
    // the agent's turn claims nothing.
    let bag = store.load_state(&inbox, ALICE).await.unwrap();
    assert_eq!(bag.get(&key("topic")), Some("retention"));
    assert_eq!(bag.get(&key("seen")), Some("yes"));
    assert!(
        store
            .load(&inbox, ALICE, None)
            .await
            .unwrap()
            .digest
            .is_some()
    );
    refused(store, &inbox, BOB).await;
}

/// The second direction: the agent opened the context first, and it used to
/// be open to every principal for good.
async fn a_context_the_agent_opened_goes_to_the_first_principal(store: &dyn Store) {
    let inbox = cid("inbox-agent-first");
    store
        .remember(&inbox, Caller::Agent, &key("topic"), "from a watch")
        .await
        .unwrap();
    uses(store, &inbox, Caller::Agent).await.unwrap();

    // Alice is first after the agent, so the context is hers — with what the
    // agent wrote in it.
    uses(store, &inbox, ALICE)
        .await
        .expect("the first principal is refused a context the agent opened");
    let bag = store.load_state(&inbox, ALICE).await.unwrap();
    assert_eq!(bag.get(&key("topic")), Some("from a watch"));

    // And nobody else's.
    refused(store, &inbox, BOB).await;
    refused(store, &inbox, Caller::Anonymous).await;

    // The agent keeps using it after the claim.
    uses(store, &inbox, Caller::Agent).await.unwrap();
}

/// The same with no authenticator: the first caller after the agent is
/// anonymous, and an anonymous claim is open, as it always was.
async fn an_agent_opened_context_an_anonymous_caller_claims_stays_open(store: &dyn Store) {
    let inbox = cid("inbox-anonymous");
    uses(store, &inbox, Caller::Agent).await.unwrap();
    uses(store, &inbox, Caller::Anonymous).await.unwrap();

    uses(store, &inbox, BOB).await.unwrap();
    uses(store, &inbox, Caller::Agent).await.unwrap();
}

/// Two principals racing for a context the agent opened: exactly one wins.
async fn one_principal_wins_a_context_the_agent_opened(store: &dyn Store) {
    let inbox = cid("inbox-race");
    uses(store, &inbox, Caller::Agent).await.unwrap();

    let (a, b) = tokio::join!(
        store.load(&inbox, ALICE, None),
        store.load(&inbox, BOB, None)
    );
    assert!(
        a.is_ok() != b.is_ok(),
        "one of two principals must be refused: alice {:?}, bob {:?}",
        a.map(drop),
        b.map(drop)
    );
}

// --------------------------------------------------- the agent is unreachable

/// No principal an authenticator can produce acts as the agent — including
/// the ones a reserved-name scheme would have set aside, and including one
/// named by a bearer token whose value is such a name.
async fn no_principal_acts_as_the_agent(store: &dyn Store) {
    let inbox = cid("inbox-impersonated");
    store
        .remember(&inbox, ALICE, &key("topic"), "private")
        .await
        .unwrap();

    for id in ["agent", "Agent", "", "korps.ledger", "korps.open-jobs"] {
        refused(store, &inbox, Caller::Principal(id)).await;
    }

    // Through the path a request takes: the authenticator names the principal
    // by the label its configuration gave the credential, never by the token a
    // client sends — not even when the label is a name set aside for the agent
    // or the token itself spells one.
    let authenticator = BearerTokenAuthenticator::new(vec![
        Credential::new("agent", "not-the-agent-token").unwrap(),
        Credential::new("client", "agent").unwrap(),
    ]);
    let labelled_agent = authenticator
        .authenticate(&AuthContext::new(
            "bearer".to_string(),
            "not-the-agent-token".to_string(),
        ))
        .await
        .unwrap();
    let request = RequestContext::anonymous()
        .with_context(inbox.as_str())
        .with_principal(labelled_agent);
    assert_eq!(request.caller(), Caller::Principal("agent"));
    refused(store, &inbox, request.caller()).await;

    let client = authenticator
        .authenticate(&AuthContext::new("bearer".to_string(), "agent".to_string()))
        .await
        .unwrap();
    assert_eq!(client.id, "client");
    let request = RequestContext::anonymous()
        .with_context(inbox.as_str())
        .with_principal(client);
    assert_eq!(request.caller(), Caller::Principal("client"));
    refused(store, &inbox, request.caller()).await;

    // And a request with no principal at all is anonymous, not the agent.
    assert_eq!(RequestContext::anonymous().caller(), Caller::Anonymous);
    refused(store, &inbox, RequestContext::anonymous().caller()).await;
}

/// The agent's turn has no user, so it neither sees a principal's `user:`
/// keys nor writes one.
async fn the_agent_has_no_user_bag(store: &dyn Store) {
    let inbox = cid("inbox-user-keys");
    store
        .remember(&inbox, ALICE, &key("user:tone"), "brief")
        .await
        .unwrap();
    store
        .remember(&inbox, ALICE, &key("topic"), "shared")
        .await
        .unwrap();

    let bag = store.load_state(&inbox, Caller::Agent).await.unwrap();
    assert_eq!(bag.get(&key("topic")), Some("shared"));
    assert_eq!(bag.get(&key("user:tone")), None);

    let err = store
        .remember(&inbox, Caller::Agent, &key("user:tone"), "chatty")
        .await
        .unwrap_err();
    assert!(matches!(err, A2AError::InvalidParams(_)), "{err:?}");
    // Alice's value is untouched.
    let bag = store.load_state(&inbox, ALICE).await.unwrap();
    assert_eq!(bag.get(&key("user:tone")), Some("brief"));
}

// ------------------------------------------------------------ claim_context

/// Claimed at startup, before anyone talks in it: the order stops mattering.
async fn the_agent_claims_a_context_for_a_principal(store: &dyn Store) {
    let inbox = cid("inbox-claimed");
    store.claim_context(&inbox, "bridge").await.unwrap();
    // Every startup claims again.
    store.claim_context(&inbox, "bridge").await.unwrap();

    // A stranger arriving before the bridge is refused rather than claiming.
    refused(store, &inbox, ALICE).await;
    uses(store, &inbox, Caller::Agent).await.unwrap();
    uses(store, &inbox, Caller::Principal("bridge"))
        .await
        .unwrap();

    // And it is never handed on.
    let err = store.claim_context(&inbox, "alice").await.unwrap_err();
    assert!(
        matches!(err, A2AError::ContextAccessDenied { .. }),
        "{err:?}"
    );
}

/// A principal that claimed the context itself keeps it when the agent claims
/// it for that same principal — and from then on the claim is the agent's to
/// keep through a sweep.
async fn claiming_a_context_its_principal_already_holds(store: &dyn Store) {
    let inbox = cid("inbox-bridge-first");
    uses(store, &inbox, Caller::Principal("bridge"))
        .await
        .unwrap();

    store.claim_context(&inbox, "bridge").await.unwrap();
    uses(store, &inbox, Caller::Principal("bridge"))
        .await
        .unwrap();
    refused(store, &inbox, ALICE).await;

    sweep_everything_idle(store).await;
    uses(store, &inbox, Caller::Agent).await.unwrap();
    refused(store, &inbox, ALICE).await;
}

async fn claiming_a_context_the_agent_opened(store: &dyn Store) {
    let inbox = cid("inbox-claimed-after-agent");
    uses(store, &inbox, Caller::Agent).await.unwrap();

    store.claim_context(&inbox, "bridge").await.unwrap();
    refused(store, &inbox, ALICE).await;
    uses(store, &inbox, Caller::Principal("bridge"))
        .await
        .unwrap();
}

/// A context a principal already owns is refused, whoever asks to claim it.
async fn claiming_a_context_another_principal_owns(store: &dyn Store) {
    let inbox = cid("inbox-claimed-by-alice");
    uses(store, &inbox, ALICE).await.unwrap();

    let err = store.claim_context(&inbox, "bridge").await.unwrap_err();
    assert!(
        matches!(err, A2AError::ContextAccessDenied { .. }),
        "{err:?}"
    );
    uses(store, &inbox, ALICE).await.unwrap();
    refused(store, &inbox, Caller::Principal("bridge")).await;
}

/// What an agent turn recorded before `Caller::Agent` existed looks like: an
/// open context. Claiming it is how the agent closes it — and the cache must
/// not keep the old answer.
async fn claiming_an_open_context_closes_it(store: &dyn Store) {
    let inbox = cid("inbox-legacy-open");
    uses(store, &inbox, Caller::Anonymous).await.unwrap();
    // Read as a stranger first, so a caching store has the open answer cached.
    uses(store, &inbox, ALICE).await.unwrap();

    store.claim_context(&inbox, "bridge").await.unwrap();
    refused(store, &inbox, ALICE).await;
    refused(store, &inbox, Caller::Anonymous).await;
    uses(store, &inbox, Caller::Principal("bridge"))
        .await
        .unwrap();
    uses(store, &inbox, Caller::Agent).await.unwrap();
}

// ---------------------------------------------------------- reserve_context

/// Where the agent keeps its own records: no caller gets in, whatever it is
/// called — including the reserved principal names this replaces, and one a
/// bearer token produces.
async fn a_reserved_context_refuses_every_caller(store: &dyn Store) {
    let index = cid("korps.open-jobs");
    store.reserve_context(&index).await.unwrap();
    // Every startup reserves again.
    store.reserve_context(&index).await.unwrap();

    uses(store, &index, Caller::Agent).await.unwrap();
    for caller in [
        Caller::Anonymous,
        BOB,
        Caller::Principal("korps.open-jobs"),
        Caller::Principal("agent"),
    ] {
        refused(store, &index, caller).await;
    }
    let credentials = vec![Credential::new("korps.open-jobs", "a-client-token").unwrap()];
    let principal = BearerTokenAuthenticator::new(credentials)
        .authenticate(&AuthContext::new(
            "bearer".to_string(),
            "a-client-token".to_string(),
        ))
        .await
        .unwrap();
    assert_eq!(principal.id, "korps.open-jobs");
    let request = RequestContext::anonymous()
        .with_context(index.as_str())
        .with_principal(principal);
    refused(store, &index, request.caller()).await;

    // Nor can it be handed to a principal afterwards.
    let err = store.claim_context(&index, "bridge").await.unwrap_err();
    assert!(
        matches!(err, A2AError::ContextAccessDenied { .. }),
        "{err:?}"
    );
    uses(store, &index, Caller::Agent).await.unwrap();
}

async fn reserving_a_context_the_agent_opened(store: &dyn Store) {
    let index = cid("index-after-agent");
    uses(store, &index, Caller::Agent).await.unwrap();

    store.reserve_context(&index).await.unwrap();
    refused(store, &index, ALICE).await;
    refused(store, &index, Caller::Anonymous).await;
    uses(store, &index, Caller::Agent).await.unwrap();
}

/// An open context is refused: whatever any caller wrote in it would become
/// the agent's own records the moment it was reserved.
async fn reserving_an_open_context_is_refused(store: &dyn Store) {
    let index = cid("index-open");
    store
        .remember(&index, Caller::Anonymous, &key("job-9"), "planted")
        .await
        .unwrap();
    uses(store, &index, ALICE).await.unwrap();

    let err = store.reserve_context(&index).await.unwrap_err();
    assert!(
        matches!(err, A2AError::ContextAccessDenied { .. }),
        "{err:?}"
    );
    // Still the open context it was, for everyone.
    uses(store, &index, ALICE).await.unwrap();
    uses(store, &index, Caller::Anonymous).await.unwrap();
}

/// A principal's conversation is not where the agent's records go.
async fn reserving_a_principals_context_is_refused(store: &dyn Store) {
    let inbox = cid("index-owned");
    uses(store, &inbox, ALICE).await.unwrap();

    let err = store.reserve_context(&inbox).await.unwrap_err();
    assert!(
        matches!(err, A2AError::ContextAccessDenied { .. }),
        "{err:?}"
    );
    uses(store, &inbox, ALICE).await.unwrap();
    refused(store, &inbox, BOB).await;
}

// ------------------------------------------------------------------ retention

/// A context the agent opened ages like any other, and once swept its id is
/// free for whoever comes next.
async fn a_context_the_agent_opened_is_swept_when_idle(store: &dyn Store) {
    let inbox = cid("inbox-idle");
    assert_eq!(
        store
            .remember(&inbox, Caller::Agent, &key("topic"), "stale")
            .await
            .unwrap(),
        Remembered::Stored
    );

    let swept = store
        .sweep(
            &RetentionPolicy::keep_everything().delete_contexts_idle_for(Duration::from_secs(60)),
            Utc::now() + TimeDelta::days(30),
        )
        .await
        .unwrap();
    assert_eq!(swept.contexts, 1, "{swept:?}");

    uses(store, &inbox, BOB).await.unwrap();
    assert_eq!(
        store
            .load_state(&inbox, BOB)
            .await
            .unwrap()
            .get(&key("topic")),
        None
    );
    refused(store, &inbox, ALICE).await;
}

/// Sweep with a 60-second window as seen from a month ahead: every context
/// that can be swept is.
async fn sweep_everything_idle(store: &dyn Store) -> a2a_rs::domain::Swept {
    store
        .sweep(
            &RetentionPolicy::keep_everything().delete_contexts_idle_for(Duration::from_secs(60)),
            Utc::now() + TimeDelta::days(30),
        )
        .await
        .unwrap()
}

/// The reservation is the agent's for good. A sweep that deleted the row would
/// let the agent's next write reopen it unclaimed, and the first principal to
/// name it would read and rewrite the agent's records.
async fn a_reservation_outlives_a_sweep(store: &dyn Store) {
    let index = cid("korps.open-jobs-kept");
    store.reserve_context(&index).await.unwrap();
    store
        .remember(&index, Caller::Agent, &key("job-1"), "running")
        .await
        .unwrap();

    let swept = sweep_everything_idle(store).await;
    assert_eq!(swept.contexts, 0, "{swept:?}");
    assert_eq!(swept.state_keys, 0, "{swept:?}");

    store
        .remember(&index, Caller::Agent, &key("lease"), "held")
        .await
        .unwrap();
    for caller in [Caller::Principal("mallory"), Caller::Anonymous] {
        refused(store, &index, caller).await;
    }
    let state = store.load_state(&index, Caller::Agent).await.unwrap();
    assert_eq!(state.get(&key("job-1")), Some("running"));
    assert_eq!(state.get(&key("lease")), Some("held"));
}

/// A context the agent claimed for a principal is emptied by a sweep like any
/// other, and stays that principal's: the agent's next turn there must not
/// reopen it for whoever names it first.
async fn a_claim_the_agent_made_outlives_a_sweep(store: &dyn Store) {
    let inbox = cid("inbox-kept");
    store.claim_context(&inbox, "bridge").await.unwrap();
    store
        .remember(&inbox, Caller::Principal("bridge"), &key("topic"), "stale")
        .await
        .unwrap();

    let swept = sweep_everything_idle(store).await;
    assert_eq!(swept.contexts, 1, "{swept:?}");
    assert_eq!(swept.state_keys, 1, "{swept:?}");

    // Emptied once, there is nothing left to sweep.
    assert!(sweep_everything_idle(store).await.is_empty());

    uses(store, &inbox, Caller::Agent).await.unwrap();
    refused(store, &inbox, Caller::Principal("mallory")).await;
    let state = store
        .load_state(&inbox, Caller::Principal("bridge"))
        .await
        .unwrap();
    assert_eq!(state.get(&key("topic")), None);
}

// ---------------------------------------------------------------- the stores

macro_rules! for_each_case {
    ($suite:ident, $fresh:path) => {
        mod $suite {
            use super::*;

            for_each_case!(@cases $fresh:
                the_agent_uses_a_context_a_principal_owns,
                a_context_the_agent_opened_goes_to_the_first_principal,
                an_agent_opened_context_an_anonymous_caller_claims_stays_open,
                one_principal_wins_a_context_the_agent_opened,
                no_principal_acts_as_the_agent,
                the_agent_has_no_user_bag,
                the_agent_claims_a_context_for_a_principal,
                claiming_a_context_its_principal_already_holds,
                claiming_a_context_the_agent_opened,
                claiming_a_context_another_principal_owns,
                claiming_an_open_context_closes_it,
                a_reserved_context_refuses_every_caller,
                reserving_a_context_the_agent_opened,
                reserving_an_open_context_is_refused,
                reserving_a_principals_context_is_refused,
                a_context_the_agent_opened_is_swept_when_idle,
                a_reservation_outlives_a_sweep,
                a_claim_the_agent_made_outlives_a_sweep,
            );
        }
    };
    (@cases $fresh:path: $($case:ident),+ $(,)?) => {
        $(
            #[tokio::test]
            async fn $case() {
                if let Some(store) = $fresh(stringify!($case)).await {
                    super::$case(&store).await;
                }
            }
        )+
    };
}

async fn in_memory(_case: &str) -> Option<InMemoryTaskStorage> {
    Some(InMemoryTaskStorage::new())
}

for_each_case!(in_memory_store, in_memory);

/// Two connections, so the race case can actually interleave. The adapter
/// gives `sqlite::memory:` one shared database across its connections.
#[cfg(feature = "sqlx-storage")]
async fn sqlite(_case: &str) -> Option<a2a_rs::adapter::storage::SqlxTaskStorage> {
    Some(
        a2a_rs::adapter::storage::SqlxTaskStorage::builder("sqlite::memory:")
            .max_connections(2)
            .connect()
            .await
            .unwrap(),
    )
}

#[cfg(feature = "sqlx-storage")]
for_each_case!(sqlite_store, sqlite);

/// The same cases against a real PostgreSQL server, skipped unless
/// `A2A_TEST_POSTGRES_URL` names one. A database per case: a sweep is global.
#[cfg(feature = "postgres")]
async fn postgres(case: &str) -> Option<a2a_rs::adapter::storage::SqlxTaskStorage> {
    let base = std::env::var("A2A_TEST_POSTGRES_URL")
        .ok()
        .filter(|url| !url.is_empty())?;

    let admin = sqlx::postgres::PgPool::connect(&base)
        .await
        .expect("A2A_TEST_POSTGRES_URL is set but unusable");

    let database = format!("a2a_agent_{case}");
    // Postgres folds unquoted names and caps them at 63 bytes; the case names
    // are long, so trim rather than let two cases share a truncated name.
    let database: String = database.chars().take(63).collect();
    for statement in [
        format!("DROP DATABASE IF EXISTS \"{database}\" WITH (FORCE)"),
        format!("CREATE DATABASE \"{database}\""),
    ] {
        // The database name is this file's own test-case name.
        sqlx::raw_sql(sqlx::AssertSqlSafe(statement.as_str()))
            .execute(&admin)
            .await
            .unwrap_or_else(|e| panic!("{statement}: {e}"));
    }
    admin.close().await;

    let url = {
        let mut url = url::Url::parse(&base).expect("A2A_TEST_POSTGRES_URL is not a URL");
        url.set_path(&database);
        url.to_string()
    };

    Some(
        a2a_rs::adapter::storage::SqlxTaskStorage::builder(url)
            .max_connections(2)
            .connect()
            .await
            .unwrap(),
    )
}

#[cfg(feature = "postgres")]
for_each_case!(postgres_store, postgres);
