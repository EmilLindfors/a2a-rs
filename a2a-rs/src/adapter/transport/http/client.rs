//! HTTP client adapter for the A2A protocol using ConnectRPC

use async_trait::async_trait;
use connectrpc::client::CallOptions;
use futures::stream::Stream;
use reqwest::{
    Client,
    header::{HeaderMap, HeaderValue},
};
use std::{pin::Pin, sync::Arc, time::Duration};

#[cfg(feature = "tracing")]
use tracing::{debug, instrument};

use crate::{
    adapter::error::HttpClientError,
    adapter::transport::codec::{answered_task, list_tasks_request, stream_response_to_item},
    adapter::transport::version::VERSION_HEADER,
    domain::{
        A2AError, AgentCard, ListTasksParams, ListTasksResult, Message, PROTOCOL_VERSION,
        SendCompletion, Task, TaskPushNotificationConfig,
        generated::{
            A2aServiceClient, CancelTaskRequest, DeleteTaskPushNotificationConfigRequest,
            GetExtendedAgentCardRequest, GetTaskPushNotificationConfigRequest, GetTaskRequest,
            ListTaskPushNotificationConfigsRequest, SendMessageConfiguration, SendMessageRequest,
            SubscribeToTaskRequest,
        },
    },
    port::{StreamEvent, Transport},
};

use crate::adapter::transport::resume;

/// Map a wire error back onto the domain. See `connect_wire`: exact when the
/// server is a2a-rs, a category otherwise.
fn map_connect_err(err: connectrpc::ConnectError) -> A2AError {
    crate::adapter::transport::connect_wire::from_connect_error(err)
}

/// What every ConnectRPC client starts from, whatever carries its bytes.
///
/// A timeout set here would be the deadline of a whole stream too, and a
/// subscription lasts as long as its task. See [`HttpClient::one_answer`].
fn connect_config(uri: http::Uri) -> connectrpc::client::ClientConfig {
    connectrpc::client::ClientConfig::new(uri).with_default_header(VERSION_HEADER, PROTOCOL_VERSION)
}

/// HTTP client for interacting with the A2A protocol via ConnectRPC
///
/// Generic over the ConnectRPC transport so a caller that reaches the agent
/// over something other than a socket — an iroh QUIC stream, say — can supply
/// its own transport while keeping the request mapping and streaming resume
/// conventions here. `HttpClient` without a parameter is the ordinary
/// TCP/HTTP client built from a URL.
pub struct HttpClient<T = connectrpc::client::HttpClient> {
    /// Base URL of the A2A API
    base_url: String,
    /// reqwest Client for standard GET operations like agent card
    client: Client,
    /// ConnectRPC Client
    connect_client: A2aServiceClient<T>,
    /// Authorization token, if any
    auth_token: Option<String>,
    /// The tenant the agent's interface names, empty for none
    tenant: String,
    /// Timeout in seconds
    timeout: u64,
}

impl HttpClient<connectrpc::client::HttpClient> {
    /// Create a new HTTP client with the given base URL.
    ///
    /// # Panics
    ///
    /// If `base_url` is not a valid `http::Uri`, or the HTTP client cannot be
    /// built (since reqwest 0.13: a machine with no CA bundle). Use
    /// [`try_new`](Self::try_new) whenever the URL came from outside the
    /// program — a CLI flag, a config file, or an agent card — or the
    /// deployment is one to report on rather than abort.
    pub fn new(base_url: String) -> Self {
        Self::try_new(base_url).expect("Invalid base URL or HTTP client")
    }

    /// Create a new HTTP client, reporting an unusable base URL rather than
    /// panicking.
    ///
    /// `http::Uri` is stricter than the URL parsers callers tend to validate
    /// with: `reqwest::Url` accepts an IDN host like `http://münchen.de` and
    /// normalizes it to punycode, while `http::Uri` rejects the raw bytes. A
    /// caller that checked with the former and built with `new` would panic on
    /// a URL it had just declared valid.
    pub fn try_new(base_url: String) -> Result<Self, A2AError> {
        let (transport, config) = Self::transport_for(&base_url)?;
        Ok(Self {
            base_url,
            client: crate::adapter::error::http_client()?,
            connect_client: A2aServiceClient::new(transport, config),
            auth_token: None,
            tenant: String::new(),
            timeout: 30,
        })
    }

    /// Create a new HTTP client with authentication.
    ///
    /// # Panics
    ///
    /// As [`new`](Self::new); see [`try_with_auth`](Self::try_with_auth).
    pub fn with_auth(base_url: String, auth_token: String) -> Self {
        Self::try_with_auth(base_url, auth_token).expect("Invalid base URL or HTTP client")
    }

    /// Create an authenticated HTTP client, reporting an unusable base URL
    /// rather than panicking. See [`try_new`](Self::try_new).
    pub fn try_with_auth(base_url: String, auth_token: String) -> Result<Self, A2AError> {
        let (transport, config) = Self::transport_for(&base_url)?;
        let config = config.with_default_header("authorization", format!("Bearer {}", auth_token));
        Ok(Self {
            base_url,
            client: crate::adapter::error::http_client()?,
            connect_client: A2aServiceClient::new(transport, config),
            auth_token: Some(auth_token),
            tenant: String::new(),
            timeout: 30,
        })
    }

    /// The ConnectRPC transport and base config for `base_url`, TLS-enabled for
    /// `https`. Shared so the authenticated and anonymous constructors cannot
    /// drift on which scheme gets a TLS stack.
    fn transport_for(
        base_url: &str,
    ) -> Result<
        (
            connectrpc::client::HttpClient,
            connectrpc::client::ClientConfig,
        ),
        A2AError,
    > {
        let uri = base_url
            .parse::<http::Uri>()
            .map_err(|e| A2AError::InvalidParams(format!("invalid base url {base_url}: {e}")))?;

        let transport = if uri.scheme_str() == Some("https") {
            let _ = rustls::crypto::ring::default_provider().install_default();
            let mut root_store = rustls::RootCertStore::empty();
            root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            let tls_config = rustls::ClientConfig::builder()
                .with_root_certificates(root_store)
                .with_no_client_auth();
            connectrpc::client::HttpClient::with_tls(Arc::new(tls_config))
        } else {
            connectrpc::client::HttpClient::plaintext()
        };

        Ok((transport, connect_config(uri)))
    }
}

impl<T> HttpClient<T>
where
    T: connectrpc::client::ClientTransport,
    T::ResponseBody: Unpin,
    <T::ResponseBody as connectrpc::http_body::Body>::Error: std::fmt::Display,
{
    /// Build a client whose ConnectRPC calls go over a transport the caller
    /// supplies, for an endpoint reached by something other than HTTP over
    /// TCP. `base_uri` supplies the authority and path prefix the RPCs are
    /// addressed from; the transport decides where the bytes go.
    pub fn with_connect_transport(
        transport: T,
        base_uri: http::Uri,
        auth_token: Option<String>,
    ) -> Result<Self, A2AError> {
        let base_url = base_uri.to_string();
        let mut config = connect_config(base_uri);
        if let Some(token) = &auth_token {
            config = config.with_default_header("authorization", format!("Bearer {token}"));
        }
        Ok(Self {
            base_url,
            client: crate::adapter::error::http_client()?,
            connect_client: A2aServiceClient::new(transport, config),
            auth_token,
            tenant: String::new(),
            timeout: 30,
        })
    }

    /// Set the timeout for requests, in seconds. A subscription has to be
    /// answered in that time, and then lasts as long as its task.
    pub fn with_timeout(mut self, timeout: u64) -> Self {
        self.timeout = timeout;
        self
    }

    /// The options of a call that has one answer, which is to come in time.
    fn one_answer(&self) -> CallOptions {
        CallOptions::default().with_timeout(Duration::from_secs(self.timeout))
    }

    /// Send `tenant` with every request, as an agent card's interface asks for
    /// by naming one: it is how several agents are served at one URL. Empty
    /// sends none. A client negotiated from a card has it set already.
    pub fn with_tenant(mut self, tenant: impl Into<String>) -> Self {
        self.tenant = tenant.into();
        self
    }

    /// Get the headers for a request (used for reqwest)
    fn get_headers(&self) -> Result<HeaderMap, A2AError> {
        let mut headers = HeaderMap::new();
        headers.insert(
            reqwest::header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        headers.insert(VERSION_HEADER, HeaderValue::from_static(PROTOCOL_VERSION));

        if let Some(token) = &self.auth_token {
            let auth_value = HeaderValue::from_str(&format!("Bearer {}", token)).map_err(|e| {
                A2AError::Internal(format!("Invalid auth token for HTTP header: {}", e))
            })?;
            headers.insert(reqwest::header::AUTHORIZATION, auth_value);
        }

        Ok(headers)
    }

    /// Get the base URL of the client
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Fetch the agent card from the agent's `/agent-card` endpoint (plain HTTP GET)
    pub async fn get_agent_card(&self) -> Result<AgentCard, A2AError> {
        let url = if self.base_url.ends_with('/') {
            format!("{}agent-card", self.base_url)
        } else {
            match reqwest::Url::parse(&self.base_url) {
                Ok(parsed) => {
                    if !parsed.path().ends_with('/') {
                        match parsed.join("/agent-card") {
                            Ok(resolved) => resolved.to_string(),
                            Err(_) => format!("{}/agent-card", self.base_url),
                        }
                    } else {
                        match parsed.join("agent-card") {
                            Ok(resolved) => resolved.to_string(),
                            Err(_) => format!("{}/agent-card", self.base_url),
                        }
                    }
                }
                Err(_) => format!("{}/agent-card", self.base_url),
            }
        };

        #[cfg(feature = "tracing")]
        debug!("Fetching agent card from URL: {}", url);

        let response = self
            .client
            .get(&url)
            .headers(self.get_headers()?)
            .timeout(Duration::from_secs(self.timeout))
            .send()
            .await
            .map_err(HttpClientError::Reqwest)?;

        if response.status().is_success() {
            let card: AgentCard = response.json().await.map_err(|e| {
                A2AError::Internal(format!("Failed to parse agent card JSON: {}", e))
            })?;
            Ok(card)
        } else {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            Err(HttpClientError::Response {
                status: status.as_u16(),
                message: body,
            }
            .into())
        }
    }

    /// Fetch the extended agent card using ConnectRPC. `tenant` stands in for
    /// the client's own when it is given.
    pub async fn get_extended_agent_card(
        &self,
        tenant: Option<String>,
    ) -> Result<AgentCard, A2AError> {
        let request = GetExtendedAgentCardRequest {
            tenant: tenant.unwrap_or_else(|| self.tenant.clone()),
            ..Default::default()
        };
        let response = self
            .connect_client
            .get_extended_agent_card_with_options(request, self.one_answer())
            .await
            .map_err(map_connect_err)?;
        Ok(response.into_owned())
    }
}

#[async_trait]
impl<T> Transport for HttpClient<T>
where
    T: connectrpc::client::ClientTransport,
    T::ResponseBody: Unpin,
    <T::ResponseBody as connectrpc::http_body::Body>::Error: std::fmt::Display,
{
    fn protocol(&self) -> &str {
        "CONNECTRPC"
    }

    #[cfg_attr(
        feature = "tracing",
        instrument(skip(self, message), fields(task_id, context_id, history_length))
    )]
    async fn send_task_message(
        &self,
        task_id: Option<&str>,
        message: &Message,
        context_id: Option<&str>,
        history_length: Option<u32>,
        completion: SendCompletion,
    ) -> Result<Task, A2AError> {
        let mut msg = message.clone();
        // Left empty when the caller passed `None`: the wire treats an absent
        // task id as "server assigns one".
        if let Some(id) = task_id {
            msg.task_id = id.to_string();
        }
        if let Some(sid) = context_id {
            msg.context_id = sid.to_string();
        }

        let config = SendMessageConfiguration {
            history_length: history_length.map(|l| l as i32),
            return_immediately: completion.return_immediately(),
            ..Default::default()
        };

        let request = SendMessageRequest {
            tenant: self.tenant.clone(),
            message: ::buffa::MessageField::some(msg),
            configuration: ::buffa::MessageField::some(config),
            ..Default::default()
        };

        let response = self
            .connect_client
            .send_message_with_options(request, self.one_answer())
            .await
            .map_err(map_connect_err)?;
        answered_task(response.into_owned())
    }

    #[cfg_attr(
        feature = "tracing",
        instrument(skip(self), fields(task_id, history_length))
    )]
    async fn get_task(&self, task_id: &str, history_length: Option<u32>) -> Result<Task, A2AError> {
        let request = GetTaskRequest {
            tenant: self.tenant.clone(),
            id: task_id.to_string(),
            history_length: history_length.map(|l| l as i32),
            ..Default::default()
        };
        let response = self
            .connect_client
            .get_task_with_options(request, self.one_answer())
            .await
            .map_err(map_connect_err)?;
        Ok(response.into_owned())
    }

    #[cfg_attr(feature = "tracing", instrument(skip(self), fields(task_id)))]
    async fn cancel_task(&self, task_id: &str) -> Result<Task, A2AError> {
        let request = CancelTaskRequest {
            tenant: self.tenant.clone(),
            id: task_id.to_string(),
            ..Default::default()
        };
        let response = self
            .connect_client
            .cancel_task_with_options(request, self.one_answer())
            .await
            .map_err(map_connect_err)?;
        Ok(response.into_owned())
    }

    async fn set_task_push_notification(
        &self,
        config: &TaskPushNotificationConfig,
    ) -> Result<TaskPushNotificationConfig, A2AError> {
        let mut request = config.clone();
        if !self.tenant.is_empty() {
            request.tenant = self.tenant.clone();
        }
        let response = self
            .connect_client
            .create_task_push_notification_config_with_options(request, self.one_answer())
            .await
            .map_err(map_connect_err)?;
        Ok(response.into_owned())
    }

    async fn get_task_push_notification(
        &self,
        task_id: &str,
    ) -> Result<TaskPushNotificationConfig, A2AError> {
        let request = ListTaskPushNotificationConfigsRequest {
            tenant: self.tenant.clone(),
            task_id: task_id.to_string(),
            ..Default::default()
        };
        let response = self
            .connect_client
            .list_task_push_notification_configs_with_options(request, self.one_answer())
            .await
            .map_err(map_connect_err)?;
        let configs = response.into_owned().configs;
        if let Some(config) = configs.into_iter().next() {
            Ok(config)
        } else {
            Err(A2AError::TaskNotFound(format!(
                "No push notification config found for task {}",
                task_id
            )))
        }
    }

    #[cfg_attr(feature = "tracing", instrument(skip(self, params)))]
    async fn list_tasks(&self, params: &ListTasksParams) -> Result<ListTasksResult, A2AError> {
        let mut request = list_tasks_request(params)?;
        request.tenant = self.tenant.clone();
        let response = self
            .connect_client
            .list_tasks_with_options(request, self.one_answer())
            .await
            .map_err(map_connect_err)?;
        let owned = response.into_owned();
        Ok(ListTasksResult {
            tasks: owned.tasks,
            total_size: owned.total_size,
            page_size: owned.page_size,
            next_page_token: owned.next_page_token,
        })
    }

    async fn list_push_notification_configs(
        &self,
        task_id: &str,
    ) -> Result<Vec<TaskPushNotificationConfig>, A2AError> {
        let request = ListTaskPushNotificationConfigsRequest {
            tenant: self.tenant.clone(),
            task_id: task_id.to_string(),
            ..Default::default()
        };
        let response = self
            .connect_client
            .list_task_push_notification_configs_with_options(request, self.one_answer())
            .await
            .map_err(map_connect_err)?;
        Ok(response.into_owned().configs)
    }

    async fn get_push_notification_config(
        &self,
        task_id: &str,
        config_id: &str,
    ) -> Result<TaskPushNotificationConfig, A2AError> {
        let request = GetTaskPushNotificationConfigRequest {
            tenant: self.tenant.clone(),
            task_id: task_id.to_string(),
            id: config_id.to_string(),
            ..Default::default()
        };
        let response = self
            .connect_client
            .get_task_push_notification_config_with_options(request, self.one_answer())
            .await
            .map_err(map_connect_err)?;
        Ok(response.into_owned())
    }

    async fn delete_push_notification_config(
        &self,
        task_id: &str,
        config_id: &str,
    ) -> Result<(), A2AError> {
        let request = DeleteTaskPushNotificationConfigRequest {
            tenant: self.tenant.clone(),
            task_id: task_id.to_string(),
            id: config_id.to_string(),
            ..Default::default()
        };
        self.connect_client
            .delete_task_push_notification_config_with_options(request, self.one_answer())
            .await
            .map_err(map_connect_err)?;
        Ok(())
    }

    async fn subscribe_to_task(
        &self,
        task_id: &str,
        _history_length: Option<u32>,
        last_event_id: Option<&str>,
    ) -> Result<Pin<Box<dyn Stream<Item = Result<StreamEvent, A2AError>> + Send>>, A2AError> {
        let request = SubscribeToTaskRequest {
            tenant: self.tenant.clone(),
            id: task_id.to_string(),
            ..Default::default()
        };

        // ConnectRPC has no SSE `id:` field, so ids ride in the update's
        // metadata — but only for a client that asks, since that changes the
        // payload. See the `resume` module.
        let mut options = CallOptions::default().with_header(resume::EVENT_IDS_HEADER, "1");
        if let Some(id) = last_event_id {
            options = options
                .try_with_header("last-event-id", id)
                .map_err(map_connect_err)?;
        }

        let opening = self
            .connect_client
            .subscribe_to_task_with_options(request, options);
        let stream = tokio::time::timeout(Duration::from_secs(self.timeout), opening)
            .await
            .map_err(|_| HttpClientError::Timeout)?
            .map_err(map_connect_err)?;

        // A Connect streaming call answers HTTP 200 before the handler has
        // run, so a server that refuses the subscription outright says so in
        // the END_STREAM envelope. `ServerStream::message()` returns that
        // error as an `Err`, and every `Err` from it is terminal: it replays
        // the same error on each later call. So an `Err` is yielded once and
        // ends the stream, or a refusal would repeat forever.
        let mapped = futures::stream::unfold((stream, false), |(mut s, ended)| async move {
            if ended {
                return None;
            }
            match s.message().await {
                Ok(Some(view)) => {
                    let resp = view.to_owned_message();
                    if let Some(mut item) = stream_response_to_item(resp) {
                        let event_id = resume::take_event_id(&mut item);
                        Some((Ok(StreamEvent::new(event_id, item)), (s, false)))
                    } else {
                        Some((
                            Err(A2AError::Internal(
                                "Empty or unhandled stream response payload".to_string(),
                            )),
                            (s, false),
                        ))
                    }
                }
                Ok(None) => None,
                Err(e) => Some((Err(map_connect_err(e)), (s, true))),
            }
        });

        Ok(Box::pin(mapped))
    }
}
