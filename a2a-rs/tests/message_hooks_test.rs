//! What a handler can do with a message before it processes it.
//!
//! [`AsyncMessageHandler`] lets an agent check a message and change it first,
//! for a limit on its size or to take out what must not be stored. Nothing ever
//! called either, so an agent that had one ran without it and was not told.

use a2a_rs::adapter::streaming::InMemoryStreamingHandler;
use a2a_rs::adapter::{InMemoryTaskStorage, SimpleAgentInfo};
use a2a_rs::application::{SendOptions, TaskService};
use a2a_rs::domain::{
    A2AError, Caller, ListTasksParams, Message, Part, Task, TaskPushNotificationConfig, TaskState,
};
use a2a_rs::port::{
    AsyncMessageHandler, AsyncTaskLifecycle, AsyncTaskQuery, NoopPushNotifier, RequestContext,
};
use async_trait::async_trait;

/// Takes no message over ten characters, and stores none with a digit in it.
#[derive(Clone)]
struct Careful {
    storage: InMemoryTaskStorage,
}

fn text(message: &Message) -> &str {
    message.parts[0].get_text().unwrap()
}

#[async_trait]
impl AsyncMessageHandler for Careful {
    async fn validate_message(&self, message: &Message) -> Result<(), A2AError> {
        message.validate()?;
        if text(message).len() > 10 {
            return Err(A2AError::InvalidParams("too long".to_string()));
        }
        Ok(())
    }

    async fn transform_message(&self, mut message: Message) -> Result<Message, A2AError> {
        let hidden = text(&message).replace(|c: char| c.is_ascii_digit(), "#");
        message.parts = vec![Part::text(hidden)];
        Ok(message)
    }

    async fn process_message(
        &self,
        task_id: &str,
        message: &Message,
        ctx: &RequestContext,
    ) -> Result<Task, A2AError> {
        let id = task_id.parse()?;
        self.storage
            .create(&id, &ctx.context_id().unwrap().parse()?)
            .await?;
        self.storage
            .update_status(&id, TaskState::Completed, Some(message.clone()))
            .await
    }
}

fn agent() -> (InMemoryTaskStorage, TaskService) {
    let storage = InMemoryTaskStorage::new();
    let handler = Careful {
        storage: storage.clone(),
    };
    let info = SimpleAgentInfo::new("careful".to_string(), "http://localhost".to_string());
    let service = TaskService::new(
        handler,
        storage.clone(),
        storage.clone(),
        info,
        InMemoryStreamingHandler::new(),
        NoopPushNotifier,
    );
    (storage, service)
}

fn message(text: &str) -> Message {
    Message::user_text(text.to_string(), "m1".to_string())
}

/// The refusal comes before the task and its webhook are stored, so a client
/// that is told no is not left with a task that will never do anything.
#[tokio::test]
async fn a_message_the_handler_refuses_leaves_nothing_behind() {
    let (storage, service) = agent();
    let ctx = RequestContext::anonymous();
    let webhook = TaskPushNotificationConfig {
        url: "https://example.com/hook".to_string(),
        ..Default::default()
    };

    let options = SendOptions {
        push_config: Some(webhook.clone()),
        ..Default::default()
    };
    let sent = service
        .send_message(message("much too long to take"), &ctx, options)
        .await;
    assert!(matches!(sent, Err(A2AError::InvalidParams(why)) if why == "too long"));
    let streamed = service
        .send_streaming_message(message("much too long to take"), &ctx, Some(webhook), None)
        .await;
    assert!(matches!(streamed, Err(A2AError::InvalidParams(why)) if why == "too long"));

    let listed = storage
        .list(&ListTasksParams::default(), Caller::Agent)
        .await
        .unwrap();
    assert_eq!(listed.total_size, 0, "{:?}", listed.tasks);
}

/// What the handler makes of a message is what is processed and stored.
#[tokio::test]
async fn a_message_is_processed_as_the_handler_changed_it() {
    let (storage, service) = agent();
    let ctx = RequestContext::anonymous();

    let sent = service
        .send_message(message("pin 1234"), &ctx, SendOptions::default())
        .await
        .unwrap();
    let (streamed, _updates) = service
        .send_streaming_message(message("pin 5678"), &ctx, None, None)
        .await
        .unwrap();

    for task in [sent, streamed] {
        let stored = storage.get(&task.id.parse().unwrap(), None).await.unwrap();
        for task in [task, stored] {
            let said: Vec<_> = task.history.iter().map(text).collect();
            assert_eq!(said, ["pin ####"]);
        }
    }
}
