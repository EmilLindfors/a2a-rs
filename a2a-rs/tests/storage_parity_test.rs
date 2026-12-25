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

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use a2a_rs::PushNotificationSender;
use a2a_rs::domain::{
    A2AError, Caller, DeleteTaskPushNotificationConfigParams, GetTaskPushNotificationConfigParams,
    ListTaskPushNotificationConfigsParams, ListTasksParams, ListTasksResult, Message,
    RetentionPolicy, Task, TaskArtifactUpdateEvent, TaskPushNotificationConfig, TaskState,
    TaskStatus, TaskStatusUpdateEvent,
};
use a2a_rs::port::{
    AsyncConversationStore, AsyncNotificationManager, AsyncPushNotifier, AsyncRetention,
    AsyncTaskArtifacts, AsyncTaskLifecycle, AsyncTaskQuery, AsyncTaskVersioning,
};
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
    let with = storage.list(&listed(true), Caller::Agent).await.unwrap();
    assert_eq!(
        artifacts_of(&with.tasks[0]),
        expected,
        "[{label}] list with"
    );
    let without = storage.list(&listed(false), Caller::Agent).await.unwrap();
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
            .list(
                &ListTasksParams {
                    context_id: Some(name.to_string()),
                    ..Default::default()
                },
                Caller::Agent,
            )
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

/// What is said on a task is part of its context's conversation, however the
/// status that says it was set, and shows that the context is in use.
async fn a_status_is_part_of_the_conversation<S>(storage: &S, label: &str)
where
    S: AsyncTaskLifecycle + AsyncTaskVersioning + AsyncConversationStore + AsyncRetention,
{
    let context = cid("ctx-conversation");
    let (dive, swim) = (tid("dive"), tid("swim"));
    storage.create(&dive, &context).await.unwrap();
    storage.create(&swim, &context).await.unwrap();
    storage
        .update_status(&dive, TaskState::Working, Some(agent_says("diving")))
        .await
        .unwrap();
    storage.cancel(&swim).await.unwrap();

    a_moment().await;
    let before = Utc::now();
    a_moment().await;
    let version = storage.version(&dive).await.unwrap();
    let done = Some(agent_says("1308 metres"));
    storage
        .update_status_checked(&dive, version, TaskState::Completed, done)
        .await
        .unwrap();

    // Before the conversation is read, which would claim the context.
    let week = TimeDelta::days(7);
    let policy =
        RetentionPolicy::keep_everything().delete_contexts_idle_for(week.to_std().unwrap());
    let swept = storage.sweep(&policy, before + week).await.unwrap();
    assert_eq!(swept.contexts, 0, "[{label}] it was written to since");

    let conversation = storage.load(&context, Caller::Agent, None).await.unwrap();
    let said = conversation.tail.iter();
    let said: Vec<_> = said
        .map(|said| said.message.parts[0].get_text().unwrap())
        .collect();
    let expected = ["diving", "Task swim canceled.", "1308 metres"];
    assert_eq!(said, expected, "[{label}]");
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

    let listed = storage
        .list(&in_context(context), Caller::Agent)
        .await
        .unwrap();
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
    let expected: Vec<String> = ids(&storage
        .list(&in_context(context), Caller::Agent)
        .await
        .unwrap())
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
        let page = storage.list(&params, Caller::Agent).await.unwrap();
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
    let listed = storage.list(&since(times[1]), Caller::Agent).await.unwrap();
    assert_eq!(ids(&listed), ["since-c", "since-b"], "[{label}]");
    assert_eq!(listed.total_size, 2, "[{label}]");

    let later = times[2] + TimeDelta::milliseconds(1);
    let listed = storage.list(&since(later), Caller::Agent).await.unwrap();
    assert!(listed.tasks.is_empty(), "[{label}]");
    assert_eq!(listed.total_size, 0, "[{label}]");

    // What clients in languages with a zero time send for "from the start".
    let zero = "0001-01-01T00:00:00Z".parse().unwrap();
    let listed = storage.list(&since(zero), Caller::Agent).await.unwrap();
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
        // Offsets, which is what a token used to be.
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
        let answer = storage.list(&params, Caller::Agent).await;
        assert!(
            matches!(answer, Err(A2AError::ValidationError { .. })),
            "[{label}] {params:?} gave {answer:?}"
        );
    }

    // proto3 has no difference between an empty token and none.
    let first = storage.list(&page_token(""), Caller::Agent).await.unwrap();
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

    let brief = storage
        .list(&in_context(context), Caller::Agent)
        .await
        .unwrap();
    assert!(brief.tasks[0].history.is_empty(), "[{label}]");
    assert!(brief.tasks[0].artifacts.is_empty(), "[{label}]");
    assert_eq!(
        status_text(&brief.tasks[0]),
        Some("three".to_string()),
        "[{label}] the status is part of the task either way"
    );

    let full = storage
        .list(
            &ListTasksParams {
                history_length: Some(2),
                include_artifacts: Some(true),
                ..in_context(context)
            },
            Caller::Agent,
        )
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

/// What each webhook was sent, by its URL. There is one map for the whole run,
/// so a case names its webhooks after itself and the store it is given.
static SENT: Mutex<BTreeMap<String, Vec<String>>> = Mutex::new(BTreeMap::new());

fn sent_to(url: &str) -> Vec<String> {
    SENT.lock().unwrap().get(url).cloned().unwrap_or_default()
}

/// Records what it is asked to send, and fails for a webhook called `down`.
struct Recorder;

impl Recorder {
    fn record(config: &TaskPushNotificationConfig, what: String) -> Result<(), A2AError> {
        if config.url.ends_with("/down") {
            return Err(A2AError::Internal("the webhook is down".to_string()));
        }
        let mut sent = SENT.lock().unwrap();
        sent.entry(config.url.clone()).or_default().push(what);
        Ok(())
    }
}

#[async_trait::async_trait]
impl PushNotificationSender for Recorder {
    async fn send_status_update(
        &self,
        config: &TaskPushNotificationConfig,
        event: &TaskStatusUpdateEvent,
    ) -> Result<(), A2AError> {
        Self::record(
            config,
            format!("{}: {:?}", event.task_id, event.status.state),
        )
    }

    async fn send_artifact_update(
        &self,
        config: &TaskPushNotificationConfig,
        event: &TaskArtifactUpdateEvent,
    ) -> Result<(), A2AError> {
        let artifact = &event.artifact.artifact_id;
        Self::record(config, format!("{}: {artifact}", event.task_id))
    }
}

/// Both stores hand out what delivers to the webhooks they hold, each through a
/// method of its own.
trait Notifies {
    fn notifier(&self) -> Arc<dyn AsyncPushNotifier>;
}

impl Notifies for a2a_rs::InMemoryTaskStorage {
    fn notifier(&self) -> Arc<dyn AsyncPushNotifier> {
        self.push_notifier()
    }
}

#[cfg(feature = "sqlx-storage")]
impl Notifies for a2a_rs::adapter::storage::SqlxTaskStorage {
    fn notifier(&self) -> Arc<dyn AsyncPushNotifier> {
        self.push_notifier()
    }
}

fn webhook(task: &str, id: &str, url: &str) -> TaskPushNotificationConfig {
    TaskPushNotificationConfig {
        task_id: task.to_string(),
        id: id.to_string(),
        url: url.to_string(),
        ..Default::default()
    }
}

fn get_webhook(task: &str, id: Option<&str>) -> GetTaskPushNotificationConfigParams {
    GetTaskPushNotificationConfigParams {
        id: task.to_string(),
        push_notification_config_id: id.map(str::to_string),
        metadata: None,
    }
}

fn delete_webhook(task: &str, id: &str) -> DeleteTaskPushNotificationConfigParams {
    DeleteTaskPushNotificationConfigParams {
        id: task.to_string(),
        push_notification_config_id: id.to_string(),
        metadata: None,
    }
}

async fn webhooks_of(storage: &impl AsyncNotificationManager, task: &str) -> Vec<(String, String)> {
    let params = ListTaskPushNotificationConfigsParams {
        id: task.to_string(),
        metadata: None,
    };
    let configs = storage.list_configs(&params).await.unwrap();
    configs
        .into_iter()
        .map(|config| {
            assert_eq!(config.task_id, task);
            (config.id, config.url)
        })
        .collect()
}

fn status_event(task: &str, state: TaskState) -> TaskStatusUpdateEvent {
    TaskStatusUpdateEvent {
        task_id: task.to_string(),
        context_id: "ctx-webhooks".to_string(),
        kind: "status-update".to_string(),
        status: TaskStatus::new(state, None),
        metadata: None,
    }
}

fn artifact_event(task: &str, artifact: &str) -> TaskArtifactUpdateEvent {
    TaskArtifactUpdateEvent {
        task_id: task.to_string(),
        context_id: "ctx-webhooks".to_string(),
        kind: "artifact-update".to_string(),
        artifact: said(artifact, "body"),
        append: None,
        last_chunk: None,
        metadata: None,
    }
}

/// Every webhook set for a task is sent every update of it, until it is
/// deleted. One that cannot be reached does not keep the others from hearing.
///
/// Both stores delivered to the last webhook set and to no other. The SQL store
/// went on delivering to one that had been deleted.
async fn every_webhook_of_a_task_is_told<S>(storage: &S, label: &str)
where
    S: AsyncTaskLifecycle + AsyncNotificationManager + Notifies,
{
    let url = |name: &str| format!("https://{label}.example/told/{name}");
    for task in ["told", "untold"] {
        storage.create(&tid(task), &cid("ctx-told")).await.unwrap();
    }
    for (task, name) in [
        ("told", "a"),
        ("told", "down"),
        ("told", "z"),
        ("untold", "other"),
    ] {
        storage
            .set_config(&webhook(task, name, &url(name)))
            .await
            .unwrap();
    }

    let notifier = storage.notifier();
    let failed = notifier
        .notify_status("told", &status_event("told", TaskState::Working))
        .await;
    assert!(failed.is_err(), "[{label}] one of them could not be told");
    let failed = notifier
        .notify_artifact("told", &artifact_event("told", "report"))
        .await;
    assert!(failed.is_err(), "[{label}] one of them could not be told");

    storage
        .delete_config(&delete_webhook("told", "a"))
        .await
        .unwrap();
    storage
        .delete_config(&delete_webhook("told", "down"))
        .await
        .unwrap();
    notifier
        .notify_status("told", &status_event("told", TaskState::Completed))
        .await
        .unwrap();

    let before = [
        "told: TASK_STATE_WORKING".to_string(),
        "told: report".to_string(),
    ];
    assert_eq!(sent_to(&url("a")), before, "[{label}] deleted since");
    assert_eq!(
        sent_to(&url("z")),
        [&before[..], &["told: TASK_STATE_COMPLETED".to_string()]].concat(),
        "[{label}]"
    );
    assert!(
        sent_to(&url("other")).is_empty(),
        "[{label}] another task's"
    );

    storage
        .delete_config(&delete_webhook("told", ""))
        .await
        .unwrap();
    assert!(webhooks_of(storage, "told").await.is_empty(), "[{label}]");
}

/// A webhook's id is its own within its task. Two clients that both call theirs
/// `main` do not meet: in SQL storage the second one set took the row of the
/// first, which was never called again.
async fn a_webhook_is_named_within_its_task<S>(storage: &S, label: &str)
where
    S: AsyncTaskLifecycle + AsyncNotificationManager,
{
    let url = |name: &str| format!("https://{label}.example/named/{name}");
    for task in ["named-1", "named-2"] {
        storage.create(&tid(task), &cid("ctx-named")).await.unwrap();
        storage
            .set_config(&webhook(task, "main", &url(task)))
            .await
            .unwrap();
    }
    for task in ["named-1", "named-2"] {
        let expected = ("main".to_string(), url(task));
        assert_eq!(webhooks_of(storage, task).await, [expected], "[{label}]");
        let read = storage
            .get_config(&get_webhook(task, Some("main")))
            .await
            .unwrap();
        assert_eq!((read.id, read.url), ("main".to_string(), url(task)));
    }

    // Set again, it is replaced. Deleted, it is gone from its own task only.
    storage
        .set_config(&webhook("named-1", "main", &url("moved")))
        .await
        .unwrap();
    let moved = ("main".to_string(), url("moved"));
    assert_eq!(webhooks_of(storage, "named-1").await, [moved], "[{label}]");
    storage
        .delete_config(&delete_webhook("named-1", "main"))
        .await
        .unwrap();
    assert!(webhooks_of(storage, "named-1").await.is_empty());
    assert_eq!(webhooks_of(storage, "named-2").await.len(), 1, "[{label}]");
}

/// A webhook set without an id is given one, and it is the id to ask for and
/// delete it by.
async fn a_webhook_without_an_id_is_given_one<S>(storage: &S, label: &str)
where
    S: AsyncTaskLifecycle + AsyncNotificationManager,
{
    let url = |name: &str| format!("https://{label}.example/unnamed/{name}");
    storage
        .create(&tid("unnamed"), &cid("ctx-unnamed"))
        .await
        .unwrap();
    let first = storage
        .set_config(&webhook("unnamed", "", &url("first")))
        .await
        .unwrap();
    let second = storage
        .set_config(&webhook("unnamed", "", &url("second")))
        .await
        .unwrap();
    assert!(!first.id.is_empty(), "[{label}]");
    assert_ne!(first.id, second.id, "[{label}]");
    assert_eq!(webhooks_of(storage, "unnamed").await.len(), 2, "[{label}]");

    let read = storage
        .get_config(&get_webhook("unnamed", Some(&first.id)))
        .await
        .unwrap();
    assert_eq!(read, first, "[{label}]");
    storage
        .delete_config(&delete_webhook("unnamed", &first.id))
        .await
        .unwrap();
    let left = [(second.id, second.url)];
    assert_eq!(webhooks_of(storage, "unnamed").await, left, "[{label}]");
}

/// A webhook is set for a task that exists, and one that is not there is not
/// found. SQL storage reported the first as a failed foreign key, the in-memory
/// store the second as an agent that does not do push notifications at all.
async fn a_webhook_that_is_not_there_is_not_found<S>(storage: &S, label: &str)
where
    S: AsyncTaskLifecycle + AsyncNotificationManager,
{
    let url = format!("https://{label}.example/absent");
    let refused = storage.set_config(&webhook("nobody", "main", &url)).await;
    assert!(
        matches!(refused, Err(A2AError::TaskNotFound(_))),
        "[{label}] {refused:?}"
    );

    storage
        .create(&tid("bare"), &cid("ctx-absent"))
        .await
        .unwrap();
    for id in [None, Some("main")] {
        let missing = storage.get_config(&get_webhook("bare", id)).await;
        assert!(
            matches!(missing, Err(A2AError::TaskNotFound(_))),
            "[{label}] {missing:?}"
        );
    }
    storage
        .delete_config(&delete_webhook("bare", "main"))
        .await
        .expect("deleting what is not there is not an error");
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
                a_status_is_part_of_the_conversation,
                a_listing_is_newest_status_first,
                paging_returns_every_task_once,
                a_time_filter_includes_its_own_time,
                a_listing_refuses_what_it_cannot_read,
                a_listing_is_brief_unless_asked,
                every_webhook_of_a_task_is_told,
                a_webhook_is_named_within_its_task,
                a_webhook_without_an_id_is_given_one,
                a_webhook_that_is_not_there_is_not_found,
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
    Some(a2a_rs::InMemoryTaskStorage::with_push_sender(Recorder))
}

parity_suite!(in_memory_store, in_memory);

#[cfg(feature = "sqlx-storage")]
async fn sqlite(_case: &str) -> Option<a2a_rs::adapter::storage::SqlxTaskStorage> {
    Some(
        a2a_rs::adapter::storage::SqlxTaskStorage::builder("sqlite::memory:")
            .push_sender(Recorder)
            .connect()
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
            .push_sender(Recorder)
            .connect()
            .await
            .unwrap(),
    )
}

#[cfg(feature = "postgres")]
parity_suite!(postgres_store, postgres);

/// The webhooks a build from before migration 010 stored, whose id was the
/// whole key, are kept and called. After it another task can have one of the
/// same name.
///
/// Called by any store on the database, whichever set the webhook, and by none
/// once any of them deleted it. Each used to call only those it had been given
/// itself, so a restarted agent called nobody.
#[cfg(feature = "sqlx-storage")]
async fn webhooks_belong_to_the_database(url: &str, label: &str, old_table: &'static str) {
    let open = async || {
        a2a_rs::adapter::storage::SqlxTaskStorage::builder(url)
            .max_connections(4)
            .push_sender(Recorder)
            .connect()
            .await
            .unwrap()
    };
    let hook = |name: &str| format!("https://{label}.example/kept/{name}");

    let first = open().await;
    for task in ["old", "new"] {
        first.create(&tid(task), &cid("ctx-kept")).await.unwrap();
    }
    let raw = sqlx::AnyPool::connect(url).await.unwrap();
    for statement in ["DROP TABLE push_notification_configs", old_table] {
        sqlx::raw_sql(statement).execute(&raw).await.unwrap();
    }
    // The placeholder is the one thing the two dialects spell apart, and both
    // read this one.
    sqlx::query(
        "INSERT INTO push_notification_configs (id, task_id, url, token, authentication) \
         VALUES ('main', 'old', $1, 'mine', '{\"scheme\":\"Bearer\",\"credentials\":\"c\"}')",
    )
    .bind(hook("old"))
    .execute(&raw)
    .await
    .unwrap();

    // Opened twice, since the migrations run each time.
    open().await;
    let second = open().await;
    let kept = first
        .get_config(&get_webhook("old", Some("main")))
        .await
        .unwrap();
    assert_eq!((kept.url, kept.token), (hook("old"), "mine".to_string()));
    let authentication = kept.authentication.as_option().unwrap();
    assert_eq!(authentication.scheme, "Bearer", "[{label}]");
    assert_eq!(authentication.credentials, "c", "[{label}]");

    first
        .set_config(&webhook("new", "main", &hook("new")))
        .await
        .unwrap();
    for state in [TaskState::Working, TaskState::Completed] {
        for task in ["old", "new"] {
            let event = status_event(task, state);
            second.notifier().notify_status(task, &event).await.unwrap();
        }
        first
            .delete_config(&delete_webhook("new", "main"))
            .await
            .unwrap();
    }
    assert_eq!(
        sent_to(&hook("old")),
        ["old: TASK_STATE_WORKING", "old: TASK_STATE_COMPLETED"],
        "[{label}]"
    );
    assert_eq!(
        sent_to(&hook("new")),
        ["new: TASK_STATE_WORKING"],
        "[{label}] deleted since"
    );
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn webhooks_belong_to_the_sqlite_database() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite:{}?mode=rwc", dir.path().join("a2a.db").display());
    let old_table = include_str!("../migrations/sqlite/002_v030_push_configs.sql");
    webhooks_belong_to_the_database(&url, "sqlite", old_table).await;

    // The statement an older build sets a webhook with, as one does while both
    // run or after going back to it.
    let raw = sqlx::AnyPool::connect(&url).await.unwrap();
    sqlx::raw_sql(
        "INSERT OR REPLACE INTO push_notification_configs (id, task_id, url) \
         VALUES ('main', 'old', 'https://moved.example'), ('main', 'new', 'https://new.example')",
    )
    .execute(&raw)
    .await
    .unwrap();
    let storage = a2a_rs::adapter::storage::SqlxTaskStorage::new(&url)
        .await
        .unwrap();
    for (task, url) in [
        ("old", "https://moved.example"),
        ("new", "https://new.example"),
    ] {
        let expected = ("main".to_string(), url.to_string());
        assert_eq!(webhooks_of(&storage, task).await, [expected]);
    }
}

#[cfg(feature = "postgres")]
#[tokio::test]
async fn webhooks_belong_to_the_postgres_database() {
    let Some(url) = database::fresh_database("a2a_webhooks").await else {
        return;
    };
    let old_table = include_str!("../migrations/postgres/002_v030_push_configs.sql");
    webhooks_belong_to_the_database(&url, "postgres", old_table).await;
}
