//! What happens to a task while a `Responder` is at work on it.
//!
//! A `Responder` is most of the agents there are: one `async fn` from a message
//! to a reply. It may take a minute, fail, or be asked to stop, and the task has
//! to say so to whoever reads it, not only to the client that sent the message.

#![cfg(feature = "server")]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use tokio::time::{Instant, sleep, timeout};

use a2a_rs::adapter::business::{Responder, ResponderMessageHandler};
use a2a_rs::adapter::{
    InMemoryStreamingHandler, InMemoryTaskStorage, NoopStreamingHandler, SimpleAgentInfo,
};
use a2a_rs::application::{SendOptions, TaskService};
use a2a_rs::domain::{A2AError, Caller, Message, SendCompletion, Task, TaskState};
use a2a_rs::port::{AsyncStreamingHandler, AsyncTaskLifecycle, RequestContext, UpdateEvent};

#[derive(Clone, Copy)]
enum Ends {
    WithAnAnswer,
    WithAnError,
    InAPanic,
}

/// Takes `takes` to do what it does.
struct Agent {
    takes: Duration,
    ends: Ends,
    /// Whether it was stopped halfway.
    stopped: Arc<AtomicBool>,
}

/// Says so when it is dropped with the work it is part of.
struct Halfway(Arc<AtomicBool>);

impl Drop for Halfway {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[async_trait]
impl Responder for Agent {
    async fn respond(&self, _: &Message, _: &Task) -> Result<(Message, TaskState), A2AError> {
        let halfway = Halfway(self.stopped.clone());
        sleep(self.takes).await;
        std::mem::forget(halfway);
        match self.ends {
            Ends::WithAnAnswer => Ok((
                Message::agent_text("1308 metres".to_string(), "reply".to_string()),
                TaskState::Completed,
            )),
            Ends::WithAnError => Err(A2AError::Internal("the sonar is broken".to_string())),
            Ends::InAPanic => panic!("a secret of the agent's"),
        }
    }
}

struct Server {
    storage: InMemoryTaskStorage,
    service: TaskService,
    stopped: Arc<AtomicBool>,
}

/// `heard` is the streaming backend the service listens on, if it is not the one
/// the agent speaks on.
fn server(takes: u64, ends: Ends, heard: Option<Arc<dyn AsyncStreamingHandler>>) -> Server {
    let storage = InMemoryTaskStorage::new();
    let streaming = InMemoryStreamingHandler::new();
    let stopped = Arc::new(AtomicBool::new(false));
    let handler = ResponderMessageHandler::new(
        storage.clone(),
        streaming.clone(),
        storage.push_notifier(),
        Agent {
            takes: Duration::from_secs(takes),
            ends,
            stopped: stopped.clone(),
        },
    );
    let service = TaskService::new(
        handler,
        storage.clone(),
        storage.clone(),
        SimpleAgentInfo::new("sounder".to_string(), "http://localhost".to_string()),
        heard.unwrap_or_else(|| Arc::new(streaming)),
        storage.push_notifier(),
    );
    Server {
        storage,
        service,
        stopped,
    }
}

impl Server {
    async fn send(&self, completion: SendCompletion) -> Result<Task, A2AError> {
        let options = SendOptions {
            completion,
            ..Default::default()
        };
        self.service
            .send_message(how_deep(), &RequestContext::anonymous(), options)
            .await
    }

    async fn task(&self) -> Task {
        self.storage
            .get(&"dive".parse().unwrap(), None)
            .await
            .unwrap()
    }

    async fn stands(&self) -> (TaskState, String) {
        let task = self.task().await;
        (state(&task), said(&task))
    }
}

fn how_deep() -> Message {
    let mut message = Message::user_text("How deep is it?".to_string(), "ask".to_string());
    message.task_id = "dive".to_string();
    message
}

fn state(task: &Task) -> TaskState {
    task.status.state.as_known().expect("a state we know")
}

fn said(task: &Task) -> String {
    let message = task.status.message.as_option();
    message
        .and_then(|message| message.parts.first()?.get_text())
        .unwrap_or_default()
        .to_string()
}

/// The client hears of the error. Everyone else who reads the task has to see that
/// nobody is working on it any more.
#[tokio::test(start_paused = true)]
async fn an_agent_that_fails_ends_its_task() {
    for (ends, says) in [
        (Ends::WithAnError, "Internal error: the sonar is broken"),
        (
            Ends::InAPanic,
            "Internal error: the agent stopped unexpectedly",
        ),
    ] {
        let server = server(1, ends, None);
        let error = server.send(SendCompletion::WhenSettled).await.unwrap_err();
        assert!(matches!(error, A2AError::Internal(_)), "{error:?}");
        assert!(!error.to_string().contains("secret"), "{error}");
        let (state, said) = server.stands().await;
        assert_eq!((state, said.as_str()), (TaskState::Failed, says));
    }
}

/// A connection is not the work. The client may come back for the answer, or be
/// told of it by a webhook.
#[tokio::test(start_paused = true)]
async fn a_client_that_hangs_up_does_not_stop_the_agent() {
    let server = server(40, Ends::WithAnAnswer, None);
    let hung_up = timeout(
        Duration::from_secs(5),
        server.send(SendCompletion::WhenSettled),
    )
    .await;
    assert!(hung_up.is_err(), "{hung_up:?}");

    assert_eq!(server.stands().await.0, TaskState::Working);
    sleep(Duration::from_secs(40)).await;
    let expected = (TaskState::Completed, "1308 metres".to_string());
    assert_eq!(server.stands().await, expected);
}

/// The clients time out after 30 seconds, and one that does has no task to ask for.
#[tokio::test(start_paused = true)]
async fn a_slow_agent_does_not_keep_the_client_waiting_for_too_long() {
    let server = server(60, Ends::WithAnAnswer, None);
    let start = Instant::now();
    let task = server.send(SendCompletion::WhenSettled).await.unwrap();
    assert_eq!(start.elapsed().as_secs(), 25);
    assert_eq!(state(&task), TaskState::Working);

    sleep(Duration::from_secs(36)).await;
    assert_eq!(server.stands().await.0, TaskState::Completed);
}

/// The task a client is answered with has its message in it, on a server that
/// waits for nothing too. Before the agent has taken the message up there is no
/// task yet, or the one that the last message left.
#[tokio::test(start_paused = true)]
async fn an_answer_is_never_older_than_the_message() {
    let mut server = server(10, Ends::WithAnAnswer, None);
    server.service = server.service.with_send_wait(Duration::ZERO);
    for (sent, completion) in [
        (1, SendCompletion::WhenSettled),
        (2, SendCompletion::WhenSettled),
        (3, SendCompletion::WhenCreated),
    ] {
        let task = server.send(completion).await.unwrap();
        let asked = task.history.iter().filter(|said| said.message_id == "ask");
        assert_eq!(asked.count(), sent);
        sleep(Duration::from_secs(11)).await;
        // As if the agent had asked for more: a finished task takes no more.
        let id = "dive".parse().unwrap();
        server
            .storage
            .update_status(&id, TaskState::InputRequired, None)
            .await
            .unwrap();
    }
}

#[tokio::test(start_paused = true)]
async fn a_client_that_does_not_want_to_wait_does_not_have_to() {
    let server = server(10, Ends::WithAnAnswer, None);
    let start = Instant::now();
    let task = server.send(SendCompletion::WhenCreated).await.unwrap();
    assert_eq!(start.elapsed().as_secs(), 0);
    assert_eq!(state(&task), TaskState::Working);

    sleep(Duration::from_secs(11)).await;
    assert_eq!(server.stands().await.0, TaskState::Completed);
}

#[tokio::test(start_paused = true)]
async fn a_stream_opens_before_the_agent_is_done() {
    for (ends, last) in [
        (Ends::WithAnAnswer, TaskState::Completed),
        (Ends::WithAnError, TaskState::Failed),
    ] {
        let server = server(40, ends, None);
        let start = Instant::now();
        let (task, updates) = server
            .service
            .send_streaming_message(how_deep(), &RequestContext::anonymous(), None, None)
            .await
            .unwrap();
        assert_eq!(start.elapsed().as_secs(), 0);
        assert_eq!(state(&task), TaskState::Working);

        let updates = timeout(Duration::from_secs(41), updates.collect::<Vec<_>>());
        let states: Vec<_> = updates
            .await
            .expect("the stream ends with the task")
            .into_iter()
            .map(|update| match update.unwrap().event {
                UpdateEvent::StatusUpdate(update) => update.status.state.as_known().unwrap(),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(states, [TaskState::Working, last]);
        assert_eq!(start.elapsed().as_secs(), 40);
    }
}

/// An agent that is stopped costs nothing more, and has no last word.
#[tokio::test(start_paused = true)]
async fn a_cancelled_task_stays_cancelled() {
    let elsewhere: Arc<dyn AsyncStreamingHandler> = Arc::new(InMemoryStreamingHandler::new());
    for (heard, stops) in [(None, true), (Some(elsewhere), false)] {
        let server = server(20, Ends::WithAnAnswer, heard);
        let cancel = async {
            sleep(Duration::from_secs(5)).await;
            server
                .service
                .cancel(&"dive".parse().unwrap(), Caller::Anonymous)
                .await
        };
        let start = Instant::now();
        let (sent, cancelled) = tokio::join!(server.send(SendCompletion::WhenSettled), cancel);
        assert_eq!(state(&cancelled.unwrap()), TaskState::Canceled);
        assert_eq!(state(&sent.unwrap()), TaskState::Canceled);

        // An agent that did not hear of it goes on, for nothing.
        assert_eq!(server.stopped.load(Ordering::SeqCst), stops);
        assert_eq!(start.elapsed().as_secs(), if stops { 5 } else { 20 });
        sleep(Duration::from_secs(30)).await;
        assert_eq!(server.stands().await.0, TaskState::Canceled);
    }
}

/// A service that cannot hear the agent has only its return to go by. It waits for
/// that, and not for too long.
#[tokio::test(start_paused = true)]
async fn an_agent_that_is_not_heard_is_waited_for() {
    let backends: [Arc<dyn AsyncStreamingHandler>; 2] = [
        Arc::new(InMemoryStreamingHandler::new()),
        Arc::new(NoopStreamingHandler),
    ];
    for heard in backends {
        for (takes, completion, answered, expected) in [
            (10, SendCompletion::WhenCreated, 10, TaskState::Completed),
            (10, SendCompletion::WhenSettled, 10, TaskState::Completed),
            (60, SendCompletion::WhenSettled, 25, TaskState::Working),
        ] {
            let server = server(takes, Ends::WithAnAnswer, Some(heard.clone()));
            let start = Instant::now();
            let task = server.send(completion).await.unwrap();
            assert_eq!(start.elapsed().as_secs(), answered);
            assert_eq!(state(&task), expected);
        }
    }
}
