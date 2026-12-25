//! Converter between A2A Task/TaskStatus and MCP CallToolResult

use crate::converters::MessageConverter;
use crate::error::Result;
use a2a_rs::domain::{Message, Role, Task, TaskState, TaskStateExt};
use rmcp::model::{CallToolResult, ContentBlock};

/// Converts between A2A Task and MCP CallToolResult
pub struct TaskResultConverter;

impl TaskResultConverter {
    /// Convert A2A Task to MCP CallToolResult
    ///
    /// Extracts the agent's last message and any artifacts as the tool result.
    /// That message is the one in the task's status, or else the last one of the
    /// agent's in the history: an agent may put its answer in either. A task
    /// that has only artifacts is answered with those. What the user said is
    /// never part of the result.
    ///
    /// With an `output_schema` — the skill declared a structured result — a
    /// single data part in the agent's final message, or failing that in a
    /// single artifact, becomes the result's `structuredContent` beside the
    /// text; it is not validated against the schema here, which is the
    /// caller's to decide. Without one, a data part is text like everything
    /// else, as before.
    ///
    /// The last text names the task's context, the conversation a next call
    /// goes on in when it passes that `context_id`, and for a suspended task
    /// the `task_id` that answers it too. A model reads ids out of the answer
    /// it was given; there is no session to keep them in.
    pub fn task_to_result(
        task: &Task,
        output_schema: Option<&serde_json::Value>,
    ) -> Result<CallToolResult> {
        let is_suspended = task.status.state.is_interrupted();
        let in_status = Self::status_message(task);
        let in_history = task.history.iter().rev().find(|m| m.role == Role::Agent);

        // What the agent asks comes last, next to how to answer it, and after
        // whatever it said before that.
        let question = in_status.filter(|_| is_suspended);
        let answer = match question {
            Some(question) => in_history.filter(|m| m.message_id != question.message_id),
            None => in_status.or(in_history),
        };
        let mut content = match answer {
            Some(message) => MessageConverter::message_to_content(message)?,
            None => Vec::new(),
        };

        // Add artifacts as additional content if available
        for artifact in &task.artifacts {
            // Artifacts have parts, so convert each part
            for part in &artifact.parts {
                use a2a_rs::domain::generated::part;
                match &part.content {
                    Some(part::Content::Text(text)) => {
                        let artifact_text = if !artifact.name.is_empty() {
                            format!("Artifact '{}': {}", artifact.name, text)
                        } else {
                            format!("Artifact: {}", text)
                        };
                        content.push(ContentBlock::text(artifact_text));
                    }
                    Some(part::Content::Raw(_)) | Some(part::Content::Url(_)) => {
                        // A file artifact keeps its bytes; see
                        // `MessageConverter::part_to_content_block`.
                        let fallback = if artifact.name.is_empty() {
                            format!("artifact://{}", artifact.artifact_id)
                        } else {
                            artifact.name.clone()
                        };
                        if let Some(block) =
                            MessageConverter::part_to_content_block(part, &fallback)?
                        {
                            content.push(block);
                        }
                    }
                    Some(part::Content::Data(value)) => {
                        let data_json = serde_json::to_string_pretty(&value)?;
                        let artifact_data = if !artifact.name.is_empty() {
                            format!("Artifact '{}' data:\n{}", artifact.name, data_json)
                        } else {
                            format!("Artifact data:\n{}", data_json)
                        };
                        content.push(ContentBlock::text(artifact_data));
                    }
                    None => {}
                }
            }
        }

        use buffa::enumeration::EnumValue::Known;
        let failure = match task.status.state {
            Known(TaskState::Failed) => Some("The task failed."),
            Known(TaskState::Rejected) => Some("The agent rejected the task."),
            Known(TaskState::Canceled) => Some("The task was canceled."),
            _ => None,
        };
        if let Some(failure) = failure
            && content.is_empty()
        {
            content.push(ContentBlock::text(failure));
        }

        if is_suspended {
            if let Some(question) = question {
                content.extend(MessageConverter::message_to_content(question)?);
            }
            let ids = match Self::context(task) {
                Some(context) => {
                    format!("`task_id`: '{}' and `context_id`: '{context}',", task.id)
                }
                None => format!("`task_id`: '{}'", task.id),
            };
            content.push(ContentBlock::text(
                if task.status.state == TaskState::AuthRequired {
                    format!(
                        "\n\n[Task suspended awaiting authorization. Once the user has given it, please call this tool again with {ids} and say so in the `message` parameter.]"
                    )
                } else {
                    format!(
                        "\n\n[Task suspended awaiting input. To continue, please call this tool again with {ids} and provide the requested information in the `message` parameter.]"
                    )
                },
            ));
        } else if let Some(context) = Self::context(task) {
            content.push(ContentBlock::text(format!(
                "[To continue this conversation, call this tool again with `context_id`: '{context}'.]"
            )));
        }

        let mut result = if failure.is_some() {
            CallToolResult::error(content)
        } else {
            CallToolResult::success(content)
        };
        if output_schema.is_some() {
            result.structured_content = Self::single_data_value(task, answer);
        }
        Ok(result)
    }

    /// What the agent says in the task's status.
    ///
    /// `None` for a message of the user's: an agent may set a task `Working` with
    /// the message it took up, and that is not something it said.
    pub(crate) fn status_message(task: &Task) -> Option<&Message> {
        let message = task.status.message.as_option()?;
        (message.role != Role::User).then_some(message)
    }

    /// The conversation `task` is in, if the agent named one.
    fn context(task: &Task) -> Option<&str> {
        Some(task.context_id.as_str()).filter(|id| !id.is_empty())
    }

    /// The one data part of `message`, or of the task's one artifact when the
    /// message has none. Two data parts is not "a structured result", it is
    /// two of them, and none is returned rather than the first.
    fn single_data_value(task: &Task, message: Option<&Message>) -> Option<serde_json::Value> {
        use a2a_rs::domain::generated::part;
        let data_parts = |parts: &[a2a_rs::domain::Part]| {
            let mut values = parts.iter().filter_map(|p| match &p.content {
                Some(part::Content::Data(value)) => serde_json::to_value(&**value).ok(),
                _ => None,
            });
            let first = values.next();
            match values.next() {
                Some(_) => None,
                None => first,
            }
        };
        message
            .and_then(|message| data_parts(&message.parts))
            .or_else(|| match task.artifacts.as_slice() {
                [artifact] => data_parts(&artifact.parts),
                _ => None,
            })
    }

    /// Create a simple success result from text
    pub fn success_from_text(text: impl Into<String>) -> CallToolResult {
        CallToolResult::success(vec![ContentBlock::text(text.into())])
    }

    /// Create a simple error result from text
    pub fn error_from_text(text: impl Into<String>) -> CallToolResult {
        CallToolResult::error(vec![ContentBlock::text(text.into())])
    }

    /// Convert MCP content to an A2A message that can be added to a task
    pub fn content_to_task_message(content: &[ContentBlock], role: Role) -> Result<Message> {
        MessageConverter::content_to_message(content, role)
    }

    /// Check if a task is in a final state
    pub fn is_task_final(task: &Task) -> bool {
        task.status
            .as_option()
            .map(|s| {
                matches!(
                    s.state,
                    buffa::enumeration::EnumValue::Known(TaskState::TASK_STATE_COMPLETED)
                        | buffa::enumeration::EnumValue::Known(TaskState::TASK_STATE_FAILED)
                        | buffa::enumeration::EnumValue::Known(TaskState::TASK_STATE_REJECTED)
                        | buffa::enumeration::EnumValue::Known(TaskState::TASK_STATE_CANCELED)
                )
            })
            .unwrap_or(false)
    }

    /// Check if a task completed successfully
    pub fn is_task_successful(task: &Task) -> bool {
        task.status
            .as_option()
            .map(|s| {
                s.state == buffa::enumeration::EnumValue::Known(TaskState::TASK_STATE_COMPLETED)
            })
            .unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a2a_rs::domain::{Artifact, Part, Role, TaskStatus};

    #[test]
    fn test_task_to_result_success() {
        let task = Task::builder()
            .id("task-1".to_string())
            .context_id("ctx-1".to_string())
            .status(TaskStatus::new(TaskState::TASK_STATE_COMPLETED, None))
            .history(vec![
                Message::builder()
                    .role(Role::Agent)
                    .parts(vec![Part::text("Result text".to_string())])
                    .message_id("msg-1".to_string())
                    .build(),
            ])
            .artifacts(vec![Artifact {
                artifact_id: "art-1".to_string(),
                name: "Test Artifact".to_string(),
                description: String::new(),
                parts: vec![Part::text("Additional artifact".to_string())],
                metadata: None.into(),
                extensions: Vec::new(),
                ..Default::default()
            }])
            .build();

        let result = TaskResultConverter::task_to_result(&task, None).unwrap();
        assert!(!result.is_error.unwrap_or(false));
        assert!(result.content.len() >= 2); // Message + artifact
    }

    /// A file artifact reaches the client as the file, not as a line naming
    /// it.
    #[test]
    fn a_file_artifact_is_an_embedded_resource() {
        let task = Task::builder()
            .id("task-4".to_string())
            .context_id("ctx-4".to_string())
            .status(TaskStatus::new(TaskState::TASK_STATE_COMPLETED, None))
            .history(vec![
                Message::builder()
                    .role(Role::Agent)
                    .parts(vec![Part::text("here is the model".to_string())])
                    .message_id("msg-4".to_string())
                    .build(),
            ])
            .artifacts(vec![Artifact {
                artifact_id: "art-4".to_string(),
                name: "semantic".to_string(),
                description: String::new(),
                parts: vec![Part::file_from_bytes(
                    b"[model]\nname = \"lice\"".to_vec(),
                    Some("semantic.toml".to_string()),
                    Some("application/toml".to_string()),
                )],
                metadata: None.into(),
                extensions: Vec::new(),
                ..Default::default()
            }])
            .build();

        let result = TaskResultConverter::task_to_result(&task, None).unwrap();
        let ContentBlock::Resource(embedded) = &result.content[1] else {
            panic!("expected an embedded resource, got {:?}", result.content[1]);
        };
        assert_eq!(
            embedded.resource,
            rmcp::model::ResourceContents::text("[model]\nname = \"lice\"", "semantic.toml")
                .with_mime_type("application/toml")
        );
    }

    #[test]
    fn test_task_to_result_error() {
        let task = Task::builder()
            .id("task-2".to_string())
            .context_id("ctx-2".to_string())
            .status(TaskStatus::new(TaskState::TASK_STATE_FAILED, None))
            .history(vec![
                Message::builder()
                    .role(Role::Agent)
                    .parts(vec![Part::text("Error details".to_string())])
                    .message_id("msg-2".to_string())
                    .build(),
            ])
            .build();

        let result = TaskResultConverter::task_to_result(&task, None).unwrap();
        assert!(result.is_error.unwrap_or(false));
    }

    fn message(role: Role, text: &str) -> Message {
        Message::builder()
            .role(role)
            .parts(vec![Part::text(text.to_string())])
            .message_id(text.to_string())
            .build()
    }

    /// The texts of the result for a task the user started by asking "depth?",
    /// and whether it is an error.
    fn result_of(
        state: TaskState,
        status: Option<Message>,
        said: &[Message],
        artifact: Option<&str>,
    ) -> (Vec<String>, bool) {
        let mut history = vec![message(Role::User, "depth?")];
        history.extend_from_slice(said);
        let artifacts = artifact.map(|text| Artifact {
            artifact_id: "a".to_string(),
            parts: vec![Part::text(text.to_string())],
            ..Default::default()
        });
        let task = Task::builder()
            .id("t".to_string())
            .context_id(String::new())
            .status(TaskStatus::new(state, status))
            .history(history)
            .artifacts(artifacts.into_iter().collect())
            .build();
        let result = TaskResultConverter::task_to_result(&task, None).unwrap();
        let texts = result.content.iter().filter_map(|c| c.as_text());
        (
            texts.map(|c| c.text.trim().to_string()).collect(),
            result.is_error.unwrap_or(false),
        )
    }

    /// The answer is what the agent said last, wherever it put it. An agent that
    /// answered with its status, or with an artifact, had the caller's question
    /// returned as the result.
    #[test]
    fn a_result_is_what_the_agent_said() {
        let agent = |text| message(Role::Agent, text);
        let note = [agent("diving")];

        let (texts, error) = result_of(TaskState::Completed, Some(agent("1308 m")), &[], None);
        assert_eq!((texts, error), (vec!["1308 m".to_string()], false));
        let (texts, _) = result_of(TaskState::Completed, Some(agent("1308 m")), &note, None);
        assert_eq!(texts, ["1308 m"]);
        let (texts, _) = result_of(TaskState::Completed, None, &[], Some("1308 m"));
        assert_eq!(texts, ["Artifact: 1308 m"]);

        // Nothing of the agent's yet, and then nothing at all.
        let taken_up = Some(message(Role::User, "depth?"));
        assert_eq!(
            result_of(TaskState::Working, taken_up, &[], None),
            (Vec::new(), false)
        );
        let (texts, error) = result_of(TaskState::Failed, None, &[], None);
        assert_eq!((texts, error), (vec!["The task failed.".to_string()], true));
        let (texts, error) = result_of(TaskState::Canceled, Some(agent("no boat")), &[], None);
        assert_eq!((texts, error), (vec!["no boat".to_string()], true));
    }

    /// A task that waits is answered with what the agent said and what it asks,
    /// each once.
    #[test]
    fn a_suspended_result_ends_with_the_question() {
        let agent = |text| message(Role::Agent, text);
        let (note, question) = (agent("found two"), agent("which one?"));

        let states = [TaskState::InputRequired, TaskState::AuthRequired];
        for (state, said) in states
            .into_iter()
            .flat_map(|state| [(state, vec![note.clone()]), (state, vec![question.clone()])])
        {
            let (texts, error) = result_of(state, Some(question.clone()), &said, Some("a map"));
            let expected: &[&str] = match said[0].message_id == question.message_id {
                true => &["Artifact: a map", "which one?"],
                false => &["found two", "Artifact: a map", "which one?"],
            };
            assert_eq!(texts[..texts.len() - 1], *expected);
            let how = texts.last().unwrap();
            assert!(how.starts_with("[Task suspended") && how.contains("`task_id`: 't'"));
            assert!(!error);
        }
    }

    #[test]
    fn test_is_task_final() {
        let completed = Task::builder()
            .id("1".to_string())
            .context_id("ctx-1".to_string())
            .status(TaskStatus::new(TaskState::TASK_STATE_COMPLETED, None))
            .build();
        assert!(TaskResultConverter::is_task_final(&completed));

        let working = Task::builder()
            .id("2".to_string())
            .context_id("ctx-2".to_string())
            .status(TaskStatus::new(TaskState::TASK_STATE_WORKING, None))
            .build();
        assert!(!TaskResultConverter::is_task_final(&working));
    }

    /// A skill that declared an output schema answers with a data part, and
    /// that value is the result's `structuredContent` — beside the text, not
    /// instead of it.
    #[test]
    fn a_declared_structured_result_is_kept_as_structure() {
        let value: ::buffa_types::google::protobuf::Value =
            serde_json::from_value(serde_json::json!({"rows": [1, 2, 3]})).unwrap();
        let task = Task::builder()
            .id("task-3".to_string())
            .context_id("ctx-3".to_string())
            .status(TaskStatus::new(TaskState::TASK_STATE_COMPLETED, None))
            .history(vec![
                Message::builder()
                    .role(Role::Agent)
                    .parts(vec![Part::text("3 rows".to_string()), Part::data(value)])
                    .message_id("msg-3".to_string())
                    .build(),
            ])
            .build();

        let schema = serde_json::json!({"type": "object"});
        let typed = TaskResultConverter::task_to_result(&task, Some(&schema)).unwrap();
        // Numbers come back as doubles: `google.protobuf.Value` has no integer.
        assert_eq!(
            typed.structured_content,
            Some(serde_json::json!({"rows": [1.0, 2.0, 3.0]}))
        );
        assert_eq!(
            typed.content.len(),
            3,
            "the text and the data are still content, and the context is named"
        );
        assert!(
            typed.content[2]
                .as_text()
                .is_some_and(|t| t.text.contains("`context_id`: 'ctx-3'")),
            "{:?}",
            typed.content[2]
        );

        // Without a declared schema the data is text like everything else.
        let untyped = TaskResultConverter::task_to_result(&task, None).unwrap();
        assert_eq!(untyped.structured_content, None);
    }
}
