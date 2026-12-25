//! One set of assertions, run against every storage backend.
//!
//! The adapters each had their own test file asserting what that adapter does,
//! which is exactly the shape that lets two implementations of one port drift
//! apart while both suites stay green. They did: until 2026-08-26 a completed
//! task read back from `SqlxTaskStorage` had no `status.message` at all —
//! `update_status` wrote `status_state` and left the message column holding
//! whatever `create` put there — while `InMemoryTaskStorage` carried the
//! agent's reply, as `Task::update_status` in the domain does. Found from
//! downstream, by pointing one agent at both backends and reading the two
//! answers side by side.
//!
//! So the assertions live once and the backends are the parameter. Anything
//! added here has to hold for all of them, which is the property the
//! `Any`-driver work was for and the one nothing was checking.

#[cfg(feature = "postgres")]
#[path = "common/postgres.rs"]
mod database;

use std::time::Duration;

use a2a_rs::domain::{A2AError, ListTasksParams, ListTasksResult, Message, Task, TaskState};
use a2a_rs::port::{AsyncTaskArtifacts, AsyncTaskLifecycle, AsyncTaskQuery, AsyncTaskVersioning};
use chrono::{DateTime, SubsecRound, TimeDelta, Utc};

fn tid(s: &str) -> a2a_rs::domain::TaskId {
    s.parse().unwrap()
}
fn cid(s: &str) -> a2a_rs::domain::ContextId {
    s.parse().unwrap()
}

fn agent_says(text: &str) -> Message {
    Message::agent_text(text.to_string(), uuid::Uuid::new_v4().to_string())
}

/// The text of a task's status message, if it has one.
fn status_text(task: &a2a_rs::domain::Task) -> Option<String> {
    task.status.as_option()?.message.as_option().map(|message| {
        message
            .parts
            .iter()
            .filter_map(|part| match &part.content {
                Some(a2a_rs::domain::part::Content::Text(text)) => Some(text.clone()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join(" ")
    })
}

/// A settled task carries the message that settled it.
///
/// This is what a client reads to get the answer: `status.message` is where the
/// agent's reply belongs, and `history` is the transcript it is also appended
/// to. A backend that files it only under the second leaves every client that
/// reads the first with a completed task and nothing in it.
async fn a_completed_task_keeps_its_message(storage: &impl AsyncTaskLifecycle, label: &str) {
    let id = tid("11111111-1111-1111-1111-111111111111");
    storage.create(&id, &cid("ctx-parity")).await.unwrap();

    storage
        .update_status(&id, TaskState::Working, Some(agent_says("thinking")))
        .await
        .unwrap();
    storage
        .update_status(&id, TaskState::Completed, Some(agent_says("the answer")))
        .await
        .unwrap();

    let task = storage.get(&id, None).await.unwrap();
    assert_eq!(task.status.state, TaskState::Completed, "{label}");
    assert_eq!(
        status_text(&task).as_deref(),
        Some("the answer"),
        "{label}: a completed task must carry the message that completed it"
    );
}

/// ...and the message belongs to the *current* status, so a transition that
/// carries none clears the last one.
///
/// The alternative — leaving the previous message in place — attributes it to a
/// state it was never about, which reads as a stale answer rather than as an
/// absent one.
async fn a_status_with_no_message_clears_the_last(storage: &impl AsyncTaskLifecycle, label: &str) {
    let id = tid("22222222-2222-2222-2222-222222222222");
    storage.create(&id, &cid("ctx-parity")).await.unwrap();

    storage
        .update_status(&id, TaskState::Working, Some(agent_says("halfway")))
        .await
        .unwrap();
    storage
        .update_status(&id, TaskState::InputRequired, None)
        .await
        .unwrap();

    let task = storage.get(&id, None).await.unwrap();
    assert_eq!(task.status.state, TaskState::InputRequired, "{label}");
    assert_eq!(
        status_text(&task),
        None,
        "{label}: a status carrying no message must not keep the previous one"
    );
}

/// A canceled task says so in its status, not only in its history.
async fn a_canceled_task_says_why(storage: &impl AsyncTaskLifecycle, label: &str) {
    let id = tid("33333333-3333-3333-3333-333333333333");
    storage.create(&id, &cid("ctx-parity")).await.unwrap();
    storage
        .update_status(&id, TaskState::Working, None)
        .await
        .unwrap();

    storage.cancel(&id).await.unwrap();

    let task = storage.get(&id, None).await.unwrap();
    assert_eq!(task.status.state, TaskState::Canceled, "{label}");
    let text = status_text(&task)
        .unwrap_or_else(|| panic!("{label}: a canceled task must carry a cancellation message"));
    assert!(
        text.contains("canceled"),
        "{label}: the cancellation message should say so, got {text:?}"
    );
}

/// A text artifact with one part.
fn said(id: &str, text: &str) -> a2a_rs::domain::Artifact {
    a2a_rs::domain::Artifact {
        artifact_id: id.to_string(),
        name: id.to_string(),
        parts: vec![a2a_rs::domain::Part::text(text.to_string())],
        ..Default::default()
    }
}

/// The ids and first text of a task's artifacts, in order.
fn artifacts_of(task: &a2a_rs::domain::Task) -> Vec<(String, String)> {
    task.artifacts
        .iter()
        .map(|artifact| {
            let text = artifact
                .parts
                .iter()
                .find_map(|part| part.get_text())
                .unwrap_or_default();
            (artifact.artifact_id.clone(), text.to_string())
        })
        .collect()
}

/// A kept artifact is read back by `get`, and by `list` when it asks for
/// artifacts. One with a known id replaces the old one in its place, and each
/// write bumps the version. Nothing wrote an artifact before, so a client that
/// was not listening to the stream never saw one.
async fn a_kept_artifact_is_read_back<S>(storage: &S, label: &str)
where
    S: AsyncTaskLifecycle + AsyncTaskArtifacts + AsyncTaskQuery + AsyncTaskVersioning,
{
    let id = tid("kept-artifacts");
    storage.create(&id, &cid("kept-ctx")).await.unwrap();
    let created = storage.version(&id).await.unwrap();

    storage.put_artifact(&id, said("a", "one")).await.unwrap();
    storage.put_artifact(&id, said("b", "two")).await.unwrap();
    storage.put_artifact(&id, said("a", "uno")).await.unwrap();

    let expected = vec![
        ("a".to_string(), "uno".to_string()),
        ("b".to_string(), "two".to_string()),
    ];
    let task = storage.get(&id, None).await.unwrap();
    assert_eq!(artifacts_of(&task), expected, "[{label}] get");
    assert_eq!(
        storage.version(&id).await.unwrap(),
        created + 3,
        "[{label}] version"
    );

    let listed = |include| ListTasksParams {
        context_id: Some("kept-ctx".to_string()),
        include_artifacts: Some(include),
        ..Default::default()
    };
    let with = storage.list(&listed(true)).await.unwrap();
    assert_eq!(
        artifacts_of(&with.tasks[0]),
        expected,
        "[{label}] list with"
    );
    let without = storage.list(&listed(false)).await.unwrap();
    assert!(
        without.tasks[0].artifacts.is_empty(),
        "[{label}] list without"
    );

    let missing = storage
        .put_artifact(&tid("no-such-task"), said("a", "one"))
        .await;
    assert!(
        matches!(missing, Err(A2AError::TaskNotFound(_))),
        "[{label}] an unknown task: {missing:?}"
    );
}

/// When a task says its status was set.
fn set_at(task: &Task) -> DateTime<Utc> {
    task.status
        .timestamp_utc()
        .expect("a status says when it was set")
}

/// A status carries the time it was set, however long afterwards it is read and
/// whatever else is written to the task in the meantime.
///
/// `SqlxTaskStorage` stamped every task it read with the time of the read, so a
/// client polling a settled task saw its status time move forward on every
/// call, and nothing could ask when a task had finished (#146).
async fn a_status_keeps_the_time_it_was_set<S>(storage: &S, label: &str)
where
    S: AsyncTaskLifecycle + AsyncTaskArtifacts + AsyncTaskQuery + AsyncTaskVersioning,
{
    for (name, how) in [
        ("when-created", "create"),
        ("when-updated", "update_status"),
        ("when-checked", "update_status_checked"),
        ("when-canceled", "cancel"),
    ] {
        let id = tid(name);
        // To the millisecond, the coarsest clock of the three backends.
        let before = Utc::now().trunc_subsecs(3);
        let created = storage.create(&id, &cid(name)).await.unwrap();
        let set = match how {
            "create" => created,
            "update_status" => storage
                .update_status(&id, TaskState::Completed, Some(agent_says("done")))
                .await
                .unwrap(),
            "update_status_checked" => {
                let version = storage.version(&id).await.unwrap();
                storage
                    .update_status_checked(&id, version, TaskState::Working, None)
                    .await
                    .unwrap()
                    .task
            }
            _ => storage.cancel(&id).await.unwrap(),
        };
        let after = Utc::now();
        assert!(
            (before..=after).contains(&set_at(&set)),
            "[{label}] {how} set the status between {before} and {after}, not at {}",
            set_at(&set)
        );

        // Long enough that the time of a read cannot pass for the time it was
        // set. The artifact is a write that is not a status.
        tokio::time::sleep(Duration::from_millis(20)).await;
        storage.put_artifact(&id, said("a", "late")).await.unwrap();
        let read = storage.get(&id, None).await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        let read_again = storage.get(&id, None).await.unwrap();
        let listed = storage
            .list(&ListTasksParams {
                context_id: Some(name.to_string()),
                ..Default::default()
            })
            .await
            .unwrap();

        for (reader, task) in [
            ("get", &read),
            ("a second get", &read_again),
            ("list", &listed.tasks[0]),
        ] {
            assert_eq!(
                set_at(task),
                set_at(&set),
                "[{label}] {reader} after {how} must give the time the status was set"
            );
        }
    }
}

/// The loop `AsyncTaskVersioning` documents — read, decide, write at the version
/// read, try again on a conflict — loses no update however many callers run it
/// at once.
///
/// The SQL store read the task and then, in another statement, its version. A
/// write landing between the two paired an old task with the new version, so
/// the conditional update that followed was accepted and wrote over a change
/// its caller had never seen.
async fn a_versioned_write_loses_no_update<S>(storage: &S, label: &str)
where
    S: AsyncTaskLifecycle + AsyncTaskVersioning,
{
    const WRITERS: usize = 8;
    const EACH: usize = 5;

    let id = tid("counted");
    storage.create(&id, &cid("ctx-counted")).await.unwrap();

    let count_up = async || {
        for _ in 0..EACH {
            loop {
                let read = storage.get_versioned(&id, None).await.unwrap();
                let seen: usize = status_text(&read.task).map_or(0, |text| text.parse().unwrap());
                let next = agent_says(&(seen + 1).to_string());
                match storage
                    .update_status_checked(&id, read.version, TaskState::Working, Some(next))
                    .await
                {
                    Ok(_) => break,
                    Err(A2AError::VersionConflict { .. }) => continue,
                    Err(e) => panic!("[{label}] {e}"),
                }
            }
        }
    };
    futures::future::join_all((0..WRITERS).map(|_| count_up())).await;

    let task = storage.get(&id, None).await.unwrap();
    assert_eq!(
        status_text(&task),
        Some((WRITERS * EACH).to_string()),
        "[{label}] every increment has to be in the final count"
    );
}

/// A task that finishes while it is being canceled stays finished.
///
/// Whichever write lands first, the task ends up completed: a cancel that comes
/// second is refused, and one that comes first is written over. The SQL store
/// checked the state in one statement and wrote the cancellation in another
/// without looking again, so a completion between them was lost.
async fn a_cancel_does_not_undo_a_task_that_finished(
    storage: &impl AsyncTaskLifecycle,
    label: &str,
) {
    for round in 0..20 {
        let id = tid(&format!("race-{round}"));
        storage.create(&id, &cid("ctx-race")).await.unwrap();

        let (canceled, completed) = futures::join!(
            storage.cancel(&id),
            storage.update_status(&id, TaskState::Completed, Some(agent_says("done"))),
        );
        completed.unwrap();
        assert!(
            matches!(canceled, Ok(_) | Err(A2AError::TaskNotCancelable(_))),
            "[{label}] {canceled:?}"
        );

        let task = storage.get(&id, None).await.unwrap();
        assert_eq!(
            task.status.state,
            TaskState::Completed,
            "[{label}] the cancel wrote over a finished task"
        );
    }
}

/// A status write answers with the status it wrote, not with whatever another
/// writer has set by the time it looks. The answer is what gets announced to
/// streams and webhooks, so a status missing from it is never announced.
async fn a_write_answers_with_the_status_it_wrote(storage: &impl AsyncTaskLifecycle, label: &str) {
    let id = tid("announced");
    storage.create(&id, &cid("ctx-announced")).await.unwrap();

    let writes = (0..10).map(|n| {
        let text = format!("step {n}");
        let id = &id;
        async move {
            let written = storage
                .update_status(id, TaskState::Working, Some(agent_says(&text)))
                .await
                .unwrap();
            (text, status_text(&written))
        }
    });
    for (wrote, answered) in futures::future::join_all(writes).await {
        assert_eq!(answered, Some(wrote), "[{label}]");
    }
}

/// Long enough for the next status to carry a later time than the last one on
/// every backend. SQLite's clock, the coarsest, counts milliseconds.
async fn a_moment() {
    tokio::time::sleep(Duration::from_millis(3)).await;
}

fn in_context(context: &str) -> ListTasksParams {
    ListTasksParams {
        context_id: Some(context.to_string()),
        ..Default::default()
    }
}

fn ids(listed: &ListTasksResult) -> Vec<&str> {
    listed.tasks.iter().map(|task| task.id.as_str()).collect()
}

/// A listing puts the most recently set status first, and that is what moves a
/// task: a new status does, an artifact kept on it does not.
async fn a_listing_is_newest_status_first<S>(storage: &S, label: &str)
where
    S: AsyncTaskLifecycle + AsyncTaskQuery + AsyncTaskArtifacts,
{
    let context = "ctx-order";
    for id in ["order-a", "order-b", "order-c"] {
        storage.create(&tid(id), &cid(context)).await.unwrap();
        a_moment().await;
    }
    storage
        .update_status(&tid("order-a"), TaskState::Working, None)
        .await
        .unwrap();
    a_moment().await;
    storage
        .put_artifact(&tid("order-b"), said("report", "body"))
        .await
        .unwrap();

    let listed = storage.list(&in_context(context)).await.unwrap();
    assert_eq!(ids(&listed), ["order-a", "order-c", "order-b"], "[{label}]");
    assert_eq!(listed.total_size, 3, "[{label}]");
}

/// Paging returns every task that stays put exactly once, in order, while other
/// tasks are created and updated between the pages.
///
/// Both stores counted an offset from the front of the list. A task created
/// between two pages pushed the last one seen onto the next page again, and one
/// that moved to the front dropped another out of both.
async fn paging_returns_every_task_once<S>(storage: &S, label: &str)
where
    S: AsyncTaskLifecycle + AsyncTaskQuery,
{
    let context = "ctx-paging";
    let mut created = Vec::new();
    for n in 0..23 {
        let id = format!("paged-{n:02}");
        storage.create(&tid(&id), &cid(context)).await.unwrap();
        created.push(id);
    }
    // The order the store lists them in, whatever it does with equal times.
    let expected: Vec<String> = ids(&storage.list(&in_context(context)).await.unwrap())
        .into_iter()
        .map(str::to_string)
        .collect();
    assert_eq!(expected.len(), created.len(), "[{label}]");
    a_moment().await;

    let mut params = ListTasksParams {
        page_size: Some(5),
        ..in_context(context)
    };
    let mut seen: Vec<String> = Vec::new();
    let mut round = 0;
    loop {
        let page = storage.list(&params).await.unwrap();
        assert!(page.tasks.len() <= 5, "[{label}]");
        seen.extend(ids(&page).into_iter().map(str::to_string));
        if page.next_page_token.is_empty() {
            break;
        }
        params.page_token = Some(page.next_page_token);

        // A task that is new, and one already seen that moves to the front.
        storage
            .create(&tid(&format!("between-{round}")), &cid(context))
            .await
            .unwrap();
        storage
            .update_status(&tid(&seen[round]), TaskState::Working, None)
            .await
            .unwrap();
        round += 1;
        assert!(round < 20, "[{label}] paging has to end");
    }
    assert_eq!(seen, expected, "[{label}]");
}

/// `status_timestamp_after` includes the time it names, as `a2a.proto` says: a
/// client that asks again from the newest status it saw is not to miss another
/// one set at the same moment.
async fn a_time_filter_includes_its_own_time<S>(storage: &S, label: &str)
where
    S: AsyncTaskLifecycle + AsyncTaskQuery,
{
    let context = "ctx-since";
    let mut times = Vec::new();
    for id in ["since-a", "since-b", "since-c"] {
        let task = storage.create(&tid(id), &cid(context)).await.unwrap();
        times.push(set_at(&task));
        a_moment().await;
    }

    let since = |at: DateTime<Utc>| ListTasksParams {
        status_timestamp_after: Some(at.to_rfc3339()),
        ..in_context(context)
    };
    let listed = storage.list(&since(times[1])).await.unwrap();
    assert_eq!(ids(&listed), ["since-c", "since-b"], "[{label}]");
    assert_eq!(listed.total_size, 2, "[{label}]");

    let later = times[2] + TimeDelta::milliseconds(1);
    let listed = storage.list(&since(later)).await.unwrap();
    assert!(listed.tasks.is_empty(), "[{label}]");
    assert_eq!(listed.total_size, 0, "[{label}]");

    // What clients in languages with a zero time send for "from the start".
    let zero = "0001-01-01T00:00:00Z".parse().unwrap();
    let listed = storage.list(&since(zero)).await.unwrap();
    assert_eq!(listed.total_size, 3, "[{label}]");
}

/// A parameter that means nothing is refused rather than ignored. An ignored
/// filter answers a different question, and an ignored page token starts the
/// client over from the first page.
async fn a_listing_refuses_what_it_cannot_read<S>(storage: &S, label: &str)
where
    S: AsyncTaskLifecycle + AsyncTaskQuery,
{
    let id = tid("unreadable");
    storage.create(&id, &cid("ctx-unreadable")).await.unwrap();

    let page_token = |token: &str| ListTasksParams {
        page_token: Some(token.to_string()),
        ..Default::default()
    };
    let refused = [
        // Offsets, which is what a token was before 0.13.
        page_token("0"),
        page_token("50"),
        page_token("500"),
        page_token("-1"),
        page_token("2147483647"),
        page_token("nonsense"),
        // Well-formed base64 of something else.
        page_token("eWVzdGVyZGF5fHQtMQ"),
        ListTasksParams {
            status_timestamp_after: Some("yesterday".to_string()),
            ..Default::default()
        },
        ListTasksParams {
            history_length: Some(-1),
            ..Default::default()
        },
    ];
    for params in refused {
        let answer = storage.list(&params).await;
        assert!(
            matches!(answer, Err(A2AError::ValidationError { .. })),
            "[{label}] {params:?} gave {answer:?}"
        );
    }

    // proto3 has no difference between an empty token and none.
    let first = storage.list(&page_token("")).await.unwrap();
    assert!(!first.tasks.is_empty(), "[{label}]");
}

/// A listing carries a task's history and artifacts only when asked for them.
async fn a_listing_is_brief_unless_asked<S>(storage: &S, label: &str)
where
    S: AsyncTaskLifecycle + AsyncTaskQuery + AsyncTaskArtifacts,
{
    let context = "ctx-brief";
    let id = tid("brief");
    storage.create(&id, &cid(context)).await.unwrap();
    for step in ["one", "two", "three"] {
        storage
            .update_status(&id, TaskState::Working, Some(agent_says(step)))
            .await
            .unwrap();
    }
    storage
        .put_artifact(&id, said("report", "body"))
        .await
        .unwrap();

    let brief = storage.list(&in_context(context)).await.unwrap();
    assert!(brief.tasks[0].history.is_empty(), "[{label}]");
    assert!(brief.tasks[0].artifacts.is_empty(), "[{label}]");
    assert_eq!(
        status_text(&brief.tasks[0]),
        Some("three".to_string()),
        "[{label}] the status is part of the task either way"
    );

    let full = storage
        .list(&ListTasksParams {
            history_length: Some(2),
            include_artifacts: Some(true),
            ..in_context(context)
        })
        .await
        .unwrap();
    let texts: Vec<_> = full.tasks[0]
        .history
        .iter()
        .filter_map(|message| message.parts[0].get_text())
        .collect();
    assert_eq!(
        texts,
        ["two", "three"],
        "[{label}] the latest, oldest first"
    );
    assert_eq!(full.tasks[0].artifacts.len(), 1, "[{label}]");
}

/// Every case, against one backend, each with a store of its own. A backend
/// added later gets one call here and inherits the lot.
///
/// `$fresh` takes the case's name, and answers `None` when there is no such
/// backend to test, which is PostgreSQL without a server to run on.
macro_rules! parity_suite {
    ($backend:ident, $fresh:path) => {
        mod $backend {
            use super::*;

            parity_suite!(@cases $backend, $fresh:
                a_completed_task_keeps_its_message,
                a_status_with_no_message_clears_the_last,
                a_canceled_task_says_why,
                a_kept_artifact_is_read_back,
                a_status_keeps_the_time_it_was_set,
                a_versioned_write_loses_no_update,
                a_cancel_does_not_undo_a_task_that_finished,
                a_write_answers_with_the_status_it_wrote,
                a_listing_is_newest_status_first,
                paging_returns_every_task_once,
                a_time_filter_includes_its_own_time,
                a_listing_refuses_what_it_cannot_read,
                a_listing_is_brief_unless_asked,
            );
        }
    };
    (@cases $backend:ident, $fresh:path: $($case:ident),+ $(,)?) => {
        $(
            #[tokio::test]
            async fn $case() {
                if let Some(storage) = $fresh(stringify!($case)).await {
                    super::$case(&storage, stringify!($backend)).await;
                }
            }
        )+
    };
}

async fn in_memory(_case: &str) -> Option<a2a_rs::InMemoryTaskStorage> {
    Some(a2a_rs::InMemoryTaskStorage::new())
}

parity_suite!(in_memory_store, in_memory);

#[cfg(feature = "sqlx-storage")]
async fn sqlite(_case: &str) -> Option<a2a_rs::adapter::storage::SqlxTaskStorage> {
    Some(
        a2a_rs::adapter::storage::SqlxTaskStorage::new("sqlite::memory:")
            .await
            .unwrap(),
    )
}

#[cfg(feature = "sqlx-storage")]
parity_suite!(sqlite_store, sqlite);

/// Skipped unless `A2A_TEST_POSTGRES_URL` names a server. A database per case,
/// since several of these list everything there is.
#[cfg(feature = "postgres")]
async fn postgres(case: &str) -> Option<a2a_rs::adapter::storage::SqlxTaskStorage> {
    let url = database::fresh_database(&format!("a2a_parity_{case}")).await?;
    Some(
        a2a_rs::adapter::storage::SqlxTaskStorage::builder(url)
            .max_connections(4)
            .connect()
            .await
            .unwrap(),
    )
}

#[cfg(feature = "postgres")]
parity_suite!(postgres_store, postgres);
