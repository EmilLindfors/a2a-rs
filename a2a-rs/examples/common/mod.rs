//! What the example agents have in common.

use std::time::Duration;

use a2a_rs::adapter::business::{EchoResponder, Responder};
use a2a_rs::domain::{A2AError, Message, Task, TaskState};

/// Echoes a message after a second, which leaves time to follow the task or to
/// cancel it.
pub struct SlowEcho;

#[async_trait::async_trait]
impl Responder for SlowEcho {
    async fn respond(
        &self,
        message: &Message,
        task: &Task,
    ) -> Result<(Message, TaskState), A2AError> {
        tokio::time::sleep(Duration::from_secs(1)).await;
        EchoResponder.respond(message, task).await
    }
}
