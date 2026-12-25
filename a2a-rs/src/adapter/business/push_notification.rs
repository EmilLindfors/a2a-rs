//! Delivery of push notifications to the webhooks set for a task.

// This module is already conditionally compiled with #[cfg(feature = "server")] in mod.rs

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use async_trait::async_trait;
use futures::StreamExt;
#[cfg(feature = "http-client")]
use reqwest::{
    Client, ClientBuilder,
    header::{AUTHORIZATION, HeaderMap, HeaderValue},
    redirect,
};
use tokio::sync::Mutex;

#[cfg(feature = "http-client")]
use super::public_address::{PublicAddresses, may_be_public};
#[cfg(feature = "http-client")]
use crate::adapter::error::{HttpClientError, describe_error};
#[cfg(feature = "http-client")]
use crate::domain::generated::StreamResponse;
use crate::domain::{
    A2AError, TaskArtifactUpdateEvent, TaskPushNotificationConfig, TaskStatusUpdateEvent,
};
use crate::port::AsyncPushNotifier;

/// Interface for a push notification sender
#[async_trait]
pub trait PushNotificationSender: Send + Sync {
    /// Refuse a webhook that this sender would not call.
    ///
    /// A store asks before it takes a webhook, so that the client hears of it. A
    /// sender that wraps another has to pass the question on.
    fn check(&self, _config: &TaskPushNotificationConfig) -> Result<(), A2AError> {
        Ok(())
    }

    /// Send a status update notification
    async fn send_status_update(
        &self,
        config: &TaskPushNotificationConfig,
        event: &TaskStatusUpdateEvent,
    ) -> Result<(), A2AError>;

    /// Send an artifact update notification
    async fn send_artifact_update(
        &self,
        config: &TaskPushNotificationConfig,
        event: &TaskArtifactUpdateEvent,
    ) -> Result<(), A2AError>;
}

/// How many webhooks of one task are called at a time. A client may set any
/// number of them, and each is a request this server makes.
const CALLS_AT_A_TIME: usize = 16;

/// Make one call to each webhook in `configs`.
///
/// One that fails does not keep the rest from being called. The first failure
/// is returned once they all have been.
pub(crate) async fn call_each<'a, F>(
    configs: &'a [TaskPushNotificationConfig],
    call: impl Fn(&'a TaskPushNotificationConfig) -> F,
) -> Result<(), A2AError>
where
    F: Future<Output = Result<(), A2AError>>,
{
    // A loop, because the compiler cannot prove the future of an iterator that
    // maps with a closure is `Send` inside an `async_trait` method.
    let mut calls = Vec::with_capacity(configs.len());
    for config in configs {
        let called = call(config);
        calls.push(async move { called.await.map_err(|error| (config, error)) });
    }
    let mut calls = futures::stream::iter(calls).buffer_unordered(CALLS_AT_A_TIME);

    let mut outcome = Ok(());
    while let Some(called) = calls.next().await {
        if let Err((_config, error)) = called {
            #[cfg(feature = "tracing")]
            tracing::warn!(
                task_id = %_config.task_id,
                config_id = %_config.id,
                url = %_config.url,
                error = %error,
                "push notification not delivered"
            );
            outcome = outcome.and(Err(error));
        }
    }
    outcome
}

/// HTTP-based push notification sender
#[cfg(feature = "http-client")]
pub struct HttpPushNotificationSender {
    /// HTTP client for sending notifications
    client: Client,
    /// Whether it calls webhooks on public addresses only. `client` sees to that
    /// for a name, and is not asked about an address.
    public_only: bool,
    /// Timeout in seconds
    timeout: u64,
    /// Maximum number of retries
    max_retries: u32,
    /// Backoff factor in milliseconds
    backoff_ms: u64,
}

#[cfg(feature = "http-client")]
impl Default for HttpPushNotificationSender {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(feature = "http-client")]
impl HttpPushNotificationSender {
    /// Create a push notification sender. It calls webhooks on public addresses
    /// only.
    ///
    /// A client names the URL, and the call comes from this machine. A webhook on
    /// `localhost` reaches what listens there for local callers, and one on a
    /// private address reaches the network around. The specification asks an agent
    /// to refuse both (§13.2). [`any_address`](Self::any_address) is the sender
    /// for development, and for agents that share a network and trust each other.
    ///
    /// A URL that says so itself is refused when the webhook is set. A name is
    /// looked up when it is called, and only its public addresses are connected
    /// to. For that to hold the calls are made directly, and not through a proxy
    /// that the environment names.
    ///
    /// # Panics
    ///
    /// If the HTTP client cannot be built — since reqwest 0.13, a machine with
    /// no CA bundle. `InMemoryTaskStorage::new` builds one of these, so that
    /// machine fails at storage construction; [`try_new`](Self::try_new) is
    /// the fallible form, and `SqlxStorageBuilder` uses it.
    pub fn new() -> Self {
        Self::try_new().expect("HTTP client")
    }

    /// Create a push notification sender, reporting an HTTP client that will
    /// not build rather than panicking.
    pub fn try_new() -> Result<Self, A2AError> {
        let client = Client::builder().no_proxy().dns_resolver(PublicAddresses);
        Self::over(client, true)
    }

    /// Create a push notification sender that calls any address, this machine and
    /// its private network included.
    ///
    /// Whoever may send the agent a message can then have it make a `POST` to
    /// whatever it can reach. That is for development against `localhost`, and
    /// where every client is trusted with the network. It uses the proxy that the
    /// environment names.
    ///
    /// ```no_run
    /// use a2a_rs::adapter::{HttpPushNotificationSender, InMemoryTaskStorage};
    ///
    /// # fn main() -> Result<(), a2a_rs::A2AError> {
    /// let sender = HttpPushNotificationSender::any_address()?;
    /// let storage = InMemoryTaskStorage::with_push_sender(sender);
    /// # Ok(())
    /// # }
    /// ```
    pub fn any_address() -> Result<Self, A2AError> {
        Self::over(Client::builder(), false)
    }

    fn over(client: ClientBuilder, public_only: bool) -> Result<Self, A2AError> {
        // A redirect leads to an address that nobody has checked, and would be
        // given the token. Most of them also make a GET without a body of a POST.
        let client = client.redirect(redirect::Policy::none()).build();
        Ok(Self {
            client: client.map_err(HttpClientError::Reqwest)?,
            public_only,
            timeout: 30,      // Default timeout in seconds
            max_retries: 3,   // Default max retries
            backoff_ms: 1000, // Default backoff in milliseconds (1 second)
        })
    }

    /// Set the timeout for requests
    pub fn with_timeout(mut self, timeout: u64) -> Self {
        self.timeout = timeout;
        self
    }

    /// Set the maximum number of retries
    pub fn with_max_retries(mut self, max_retries: u32) -> Self {
        self.max_retries = max_retries;
        self
    }

    /// Set the backoff factor in milliseconds
    pub fn with_backoff_ms(mut self, backoff_ms: u64) -> Self {
        self.backoff_ms = backoff_ms;
        self
    }

    /// POST an update as the [`StreamResponse`] a stream of the task carries.
    ///
    /// A webhook that cannot be reached, or answers that something is wrong on
    /// its side, is tried again. One that refuses the request or sends it
    /// elsewhere is not.
    async fn post(
        &self,
        config: &TaskPushNotificationConfig,
        update: StreamResponse,
    ) -> Result<(), A2AError> {
        self.check(config)?;
        let headers = headers(config)?;
        let mut retries = 0;
        loop {
            let answer = self
                .client
                .post(&config.url)
                .headers(headers.clone())
                .json(&update)
                .timeout(std::time::Duration::from_secs(self.timeout))
                .send()
                .await;
            let (failure, refused) = match answer {
                Ok(answer) if answer.status().is_success() => {
                    #[cfg(feature = "tracing")]
                    tracing::debug!(url = %config.url, retries, "push notification delivered");
                    return Ok(());
                }
                Ok(answer) => {
                    let status = answer.status();
                    let (said, refused) = if status.is_redirection() {
                        ("a redirect is not followed".to_string(), true)
                    } else {
                        (excerpt(answer).await, status.is_client_error())
                    };
                    (
                        format!("Push notification failed with status {status}: {said}"),
                        refused,
                    )
                }
                Err(e) => (
                    format!("Failed to send push notification: {}", describe_error(&e)),
                    false,
                ),
            };
            if refused || retries >= self.max_retries {
                return Err(A2AError::Internal(failure));
            }

            let backoff = self.backoff_ms.saturating_mul(2u64.saturating_pow(retries));
            #[cfg(feature = "tracing")]
            tracing::debug!(url = %config.url, retries, backoff, failure, "will retry push notification");
            tokio::time::sleep(std::time::Duration::from_millis(backoff)).await;
            retries += 1;
        }
    }
}

/// The headers that tell a webhook who is calling.
///
/// `authentication` is what the client asks the agent to authenticate with, and
/// `token` is the client's own, to recognise the task by. The token also goes
/// out as a bearer token when nothing else claims that header, which is the
/// only place receivers written for earlier versions look.
#[cfg(feature = "http-client")]
fn headers(config: &TaskPushNotificationConfig) -> Result<HeaderMap, A2AError> {
    let secret = |field: &str, value: &str| match HeaderValue::from_str(value) {
        Ok(mut value) => {
            value.set_sensitive(true);
            Ok(value)
        }
        Err(_) => Err(A2AError::ValidationError {
            field: field.to_string(),
            message: "cannot be sent in an HTTP header".to_string(),
        }),
    };

    let mut headers = HeaderMap::new();
    if !config.token.is_empty() {
        headers.insert("x-a2a-notification-token", secret("token", &config.token)?);
        let bearer = format!("Bearer {}", config.token);
        headers.insert(AUTHORIZATION, secret("token", &bearer)?);
    }
    if let Some(auth) = config.authentication.as_option()
        && !auth.scheme.is_empty()
        && !auth.credentials.is_empty()
    {
        // Scheme names are case-insensitive, and not every receiver knows it.
        let scheme = match auth.scheme.to_ascii_lowercase().as_str() {
            "basic" => "Basic",
            "bearer" => "Bearer",
            _ => &auth.scheme,
        };
        let credentials = format!("{scheme} {}", auth.credentials);
        headers.insert(AUTHORIZATION, secret("authentication", &credentials)?);
    }
    Ok(headers)
}

/// The start of what a webhook said when it did not accept an update. It is for
/// the log, and how much a webhook sends is not ours to decide.
#[cfg(feature = "http-client")]
async fn excerpt(mut answer: reqwest::Response) -> String {
    const ENOUGH: usize = 1024;
    let mut said = Vec::new();
    while said.len() < ENOUGH
        && let Ok(Some(chunk)) = answer.chunk().await
    {
        said.extend_from_slice(&chunk);
    }
    said.truncate(ENOUGH);
    String::from_utf8_lossy(&said).into_owned()
}

#[cfg(feature = "http-client")]
#[async_trait]
impl PushNotificationSender for HttpPushNotificationSender {
    fn check(&self, config: &TaskPushNotificationConfig) -> Result<(), A2AError> {
        let url = url::Url::parse(&config.url).ok();
        let host = url.as_ref().and_then(url::Url::host);
        if self.public_only && !host.is_some_and(may_be_public) {
            return Err(A2AError::ValidationError {
                field: "url".to_string(),
                message: "Webhook URL must lead to a public address".to_string(),
            });
        }
        Ok(())
    }

    async fn send_status_update(
        &self,
        config: &TaskPushNotificationConfig,
        event: &TaskStatusUpdateEvent,
    ) -> Result<(), A2AError> {
        self.post(config, event.clone().into()).await
    }

    async fn send_artifact_update(
        &self,
        config: &TaskPushNotificationConfig,
        event: &TaskArtifactUpdateEvent,
    ) -> Result<(), A2AError> {
        self.post(config, event.clone().into()).await
    }
}

/// No-op push notification sender that does nothing
#[derive(Default)]
pub struct NoopPushNotificationSender;

#[async_trait]
impl PushNotificationSender for NoopPushNotificationSender {
    async fn send_status_update(
        &self,
        _config: &TaskPushNotificationConfig,
        _event: &TaskStatusUpdateEvent,
    ) -> Result<(), A2AError> {
        // Do nothing - no-op implementation
        Ok(())
    }

    async fn send_artifact_update(
        &self,
        _config: &TaskPushNotificationConfig,
        _event: &TaskArtifactUpdateEvent,
    ) -> Result<(), A2AError> {
        // Do nothing - no-op implementation
        Ok(())
    }
}

/// The webhooks an in-memory store holds, and the sender that calls them.
pub struct PushNotificationRegistry {
    /// Sender for push notifications
    sender: Arc<dyn PushNotificationSender>,
    /// Task id, then config id. The configs of a task are kept in the order of
    /// their ids, which is the order SQL storage lists them in.
    registry: Arc<Mutex<HashMap<String, BTreeMap<String, TaskPushNotificationConfig>>>>,
}

impl PushNotificationRegistry {
    /// Create a new push notification registry
    pub fn new(sender: impl PushNotificationSender + 'static) -> Self {
        Self::from_shared(Arc::new(sender))
    }

    /// Create a registry over a sender that is already behind an `Arc`.
    pub fn from_shared(sender: Arc<dyn PushNotificationSender>) -> Self {
        Self {
            sender,
            registry: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Refuse a webhook that the sender would not call.
    pub(crate) fn check(&self, config: &TaskPushNotificationConfig) -> Result<(), A2AError> {
        self.sender.check(config)
    }

    /// Add a webhook to a task, or replace the one with the same id.
    ///
    /// Returned as it was stored, with an id if it had none.
    pub async fn register(
        &self,
        task_id: &str,
        mut config: TaskPushNotificationConfig,
    ) -> Result<TaskPushNotificationConfig, A2AError> {
        if config.id.is_empty() {
            config.id = uuid::Uuid::new_v4().to_string();
        }
        let mut registry = self.registry.lock().await;
        registry
            .entry(task_id.to_string())
            .or_default()
            .insert(config.id.clone(), config.clone());
        Ok(config)
    }

    /// Remove every webhook of a task.
    pub async fn unregister(&self, task_id: &str) -> Result<(), A2AError> {
        let mut registry = self.registry.lock().await;
        registry.remove(task_id);
        Ok(())
    }

    /// Remove one webhook of a task, if it has it.
    pub async fn unregister_config(&self, task_id: &str, config_id: &str) -> Result<(), A2AError> {
        let mut registry = self.registry.lock().await;
        if let Some(configs) = registry.get_mut(task_id) {
            configs.remove(config_id);
            if configs.is_empty() {
                registry.remove(task_id);
            }
        }
        Ok(())
    }

    /// Get the push notification configuration for a task: the first, if it has
    /// several.
    pub async fn get_config(
        &self,
        task_id: &str,
    ) -> Result<Option<TaskPushNotificationConfig>, A2AError> {
        Ok(self.configs(task_id).await?.into_iter().next())
    }

    /// Every webhook of a task, in the order of their ids.
    pub async fn configs(
        &self,
        task_id: &str,
    ) -> Result<Vec<TaskPushNotificationConfig>, A2AError> {
        let registry = self.registry.lock().await;
        let configs = registry.get(task_id);
        Ok(configs.map_or_else(Vec::new, |configs| configs.values().cloned().collect()))
    }

    /// Send a status update to every webhook of a task
    pub async fn send_status_update(
        &self,
        task_id: &str,
        event: &TaskStatusUpdateEvent,
    ) -> Result<(), A2AError> {
        let configs = self.configs(task_id).await?;
        call_each(&configs, |config| {
            self.sender.send_status_update(config, event)
        })
        .await
    }

    /// Send an artifact update to every webhook of a task
    pub async fn send_artifact_update(
        &self,
        task_id: &str,
        event: &TaskArtifactUpdateEvent,
    ) -> Result<(), A2AError> {
        let configs = self.configs(task_id).await?;
        call_each(&configs, |config| {
            self.sender.send_artifact_update(config, event)
        })
        .await
    }
}

/// The registry is the in-memory store's [`AsyncPushNotifier`]. The two trait
/// methods are exactly the inherent `send_*` methods.
#[async_trait]
impl AsyncPushNotifier for PushNotificationRegistry {
    async fn notify_status(
        &self,
        task_id: &str,
        event: &TaskStatusUpdateEvent,
    ) -> Result<(), A2AError> {
        self.send_status_update(task_id, event).await
    }

    async fn notify_artifact(
        &self,
        task_id: &str,
        event: &TaskArtifactUpdateEvent,
    ) -> Result<(), A2AError> {
        self.send_artifact_update(task_id, event).await
    }
}

#[cfg(all(test, feature = "http-client"))]
mod tests {
    use super::*;

    /// The client looks a name up when it connects, and gets public addresses only.
    #[tokio::test]
    async fn a_public_sender_connects_to_public_addresses_only() {
        let sender = HttpPushNotificationSender {
            // `check` knows `localhost` by its name, and nothing would be looked up.
            public_only: false,
            max_retries: 0,
            ..HttpPushNotificationSender::new()
        };
        let config = TaskPushNotificationConfig {
            url: "http://localhost:9/hook".to_string(),
            ..Default::default()
        };
        let sent = sender.post(&config, StreamResponse::default()).await;
        let why = sent.unwrap_err().to_string();
        assert!(why.contains("localhost has no public address"), "{why}");
    }
}
