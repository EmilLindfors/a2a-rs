use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::domain::core::{message::Artifact, task::TaskStatus};
use crate::domain::generated::{self, StreamResponse, stream_response::Payload};

/// Event for task status updates
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskStatusUpdateEvent {
    #[serde(rename = "taskId")]
    pub task_id: String,
    #[serde(rename = "contextId")]
    pub context_id: String,
    pub kind: String, // Always "status-update"
    pub status: TaskStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Map<String, Value>>,
}

/// Event for task artifact updates
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskArtifactUpdateEvent {
    #[serde(rename = "taskId")]
    pub task_id: String,
    #[serde(rename = "contextId")]
    pub context_id: String,
    pub kind: String, // Always "artifact-update"
    pub artifact: Artifact,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub append: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "lastChunk")]
    pub last_chunk: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Map<String, Value>>,
}

/// The update as a stream carries it, and as a webhook is sent it: the two are
/// one message in the protocol.
impl From<TaskStatusUpdateEvent> for StreamResponse {
    fn from(event: TaskStatusUpdateEvent) -> Self {
        let update = generated::TaskStatusUpdateEvent {
            task_id: event.task_id,
            context_id: event.context_id,
            status: ::buffa::MessageField::some(event.status),
            metadata: to_struct(event.metadata),
            ..Default::default()
        };
        StreamResponse {
            payload: Some(Payload::StatusUpdate(Box::new(update))),
            ..Default::default()
        }
    }
}

impl From<TaskArtifactUpdateEvent> for StreamResponse {
    fn from(event: TaskArtifactUpdateEvent) -> Self {
        let update = generated::TaskArtifactUpdateEvent {
            task_id: event.task_id,
            context_id: event.context_id,
            artifact: ::buffa::MessageField::some(event.artifact),
            append: event.append.unwrap_or(false),
            last_chunk: event.last_chunk.unwrap_or(false),
            metadata: to_struct(event.metadata),
            ..Default::default()
        };
        StreamResponse {
            payload: Some(Payload::ArtifactUpdate(Box::new(update))),
            ..Default::default()
        }
    }
}

fn to_struct(
    metadata: Option<Map<String, Value>>,
) -> ::buffa::MessageField<::buffa_types::google::protobuf::Struct> {
    metadata
        .and_then(|map| serde_json::from_value(Value::Object(map)).ok())
        .into()
}

impl From<generated::TaskStatusUpdateEvent> for TaskStatusUpdateEvent {
    fn from(event: generated::TaskStatusUpdateEvent) -> Self {
        let metadata = event.metadata.into_option().and_then(|s| {
            if let Ok(serde_json::Value::Object(map)) = serde_json::to_value(s) {
                Some(map)
            } else {
                None
            }
        });
        Self {
            task_id: event.task_id,
            context_id: event.context_id,
            kind: "status-update".to_string(),
            status: event.status.into_option().unwrap_or_default(),
            metadata,
        }
    }
}

impl From<generated::TaskArtifactUpdateEvent> for TaskArtifactUpdateEvent {
    fn from(event: generated::TaskArtifactUpdateEvent) -> Self {
        let metadata = event.metadata.into_option().and_then(|s| {
            if let Ok(serde_json::Value::Object(map)) = serde_json::to_value(s) {
                Some(map)
            } else {
                None
            }
        });
        Self {
            task_id: event.task_id,
            context_id: event.context_id,
            kind: "artifact-update".to_string(),
            artifact: event.artifact.into_option().unwrap_or_default(),
            append: Some(event.append),
            last_chunk: Some(event.last_chunk),
            metadata,
        }
    }
}
