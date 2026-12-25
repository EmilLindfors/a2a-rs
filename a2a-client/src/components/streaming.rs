//! Server-Sent Events (SSE) streaming components

use a2a_rs::domain::A2AError;
use a2a_rs::{RetryPolicy, StreamEvent, StreamItem};
use axum::http::HeaderMap;
use axum::response::sse::{Event, KeepAlive, Sse};
use futures::{Stream, StreamExt};
use std::{convert::Infallible, sync::Arc};
use tracing::{error, warn};

use crate::WebA2AClient;

/// Stream a task's updates to a browser, from an Axum handler.
///
/// The browser gets these events, each with JSON for its data:
///
/// | Event | Data |
/// |---|---|
/// | `task-update` | The task. The first event is one, with where the task stands. |
/// | `task-status` | A status update. |
/// | `artifact` | An artifact, or a piece of one. |
/// | `task-error` | `code` and `message` of why nothing more can be said about the task. |
///
/// The first three are the protocol's own JSON, as the agent's `Task`,
/// `TaskStatusUpdateEvent` and `TaskArtifactUpdateEvent`. The `message` of the last
/// is the name of the error and no more. What went wrong in full is logged.
///
/// The updates are those of [`WebA2AClient::follow`], so a connection to the agent
/// that breaks is made again, and an agent without streaming will do: the browser
/// gets a `task-update` whenever the task has changed. The stream ends when the task
/// does, or with a `task-error`. An `EventSource` takes that for a lost connection
/// and opens the stream again, so a page has to close it when it has seen either.
///
/// A browser that lost its connection starts over with this one. Use
/// [`resume_sse_stream`] to have it go on.
pub fn create_sse_stream(
    client: Arc<WebA2AClient>,
    task_id: String,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    sse_stream(client, task_id, None)
}

/// As [`create_sse_stream`], for a browser that may be coming back.
///
/// Pass the headers of its request. An `EventSource` that lost its connection opens
/// another and names the last event it got in `Last-Event-ID`. The stream goes on
/// after that event if the agent can resume one, as an agent built with `a2a-rs`
/// can. Any other sends the task as it stands.
///
/// ```rust
/// use std::sync::Arc;
///
/// use a2a_client::{WebA2AClient, components::resume_sse_stream};
/// use axum::extract::{Path, State};
/// use axum::{Router, http::HeaderMap, response::IntoResponse, routing::get};
///
/// async fn stream(
///     State(client): State<Arc<WebA2AClient>>,
///     Path(task_id): Path<String>,
///     headers: HeaderMap,
/// ) -> impl IntoResponse {
///     resume_sse_stream(client, task_id, &headers)
/// }
///
/// let client = Arc::new(WebA2AClient::new_http("http://localhost:8080".to_string()));
/// let app: Router = Router::new()
///     .route("/stream/{task_id}", get(stream))
///     .with_state(client);
/// ```
pub fn resume_sse_stream(
    client: Arc<WebA2AClient>,
    task_id: String,
    headers: &HeaderMap,
) -> Sse<impl Stream<Item = Result<Event, Infallible>> + use<>> {
    let last_event_id = headers.get("last-event-id");
    let last_event_id = last_event_id.and_then(|id| id.to_str().ok()?.parse().ok());
    sse_stream(client, task_id, last_event_id)
}

fn sse_stream(
    client: Arc<WebA2AClient>,
    task_id: String,
    last_event_id: Option<u64>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let updates = client.follow(&task_id, last_event_id, RetryPolicy::default());
    let events = updates.filter_map(|update| async move { to_sse(update).map(Ok) });
    Sse::new(events).keep_alive(KeepAlive::default())
}

fn to_sse(update: Result<StreamEvent, A2AError>) -> Option<Event> {
    let (name, id, data) = match update {
        Ok(StreamEvent { event_id, item }) => match item {
            StreamItem::Task(task) => ("task-update", event_id, serde_json::to_string(&task)),
            StreamItem::StatusUpdate(update) => {
                ("task-status", event_id, serde_json::to_string(&update))
            }
            StreamItem::ArtifactUpdate(update) => {
                ("artifact", event_id, serde_json::to_string(&update))
            }
        },
        Err(e) => {
            warn!("Stream error (ending): {e}");
            let error = e.to_jsonrpc_error();
            let named = serde_json::json!({"code": error["code"], "message": error["message"]});
            ("task-error", None, Ok(named.to_string()))
        }
    };

    let data = data.map_err(|e| error!("Failed to serialize {name}: {e}"));
    let event = Event::default().event(name).data(data.ok()?);
    Some(match id {
        Some(id) => event.id(id.to_string()),
        None => event,
    })
}
