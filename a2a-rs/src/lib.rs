//! The [Agent2Agent (A2A) protocol](https://a2a-protocol.org/) 1.0: its types, a
//! client, a server, and the storage behind them.
//!
//! # Talk to an agent
//!
//! With the features `http-client` and `jsonrpc-client`, `auto_connect` reads the
//! agent's card and gives back a [`Transport`] for what the agent speaks.
//!
#![cfg_attr(feature = "http-client", doc = "```rust,no_run")]
#![cfg_attr(not(feature = "http-client"), doc = "```rust,ignore")]
//! use a2a_rs::domain::SendCompletion;
//! use a2a_rs::{Message, auto_connect};
//!
//! # async fn talk() -> Result<(), a2a_rs::A2AError> {
//! let agent = auto_connect("http://127.0.0.1:8080").await?;
//!
//! // Without a task id the agent makes a new task. `WhenSettled` waits until it
//! // has finished the task or needs something for it.
//! let message = Message::user_text("hello, agent".to_string(), "message-1".to_string());
//! let task = agent
//!     .send_task_message(None, &message, None, None, SendCompletion::WhenSettled)
//!     .await?;
//! println!("task {} is {:?}", task.id, task.status.state);
//! # Ok(())
//! # }
//! ```
//!
//! # Build an agent
//!
//! An agent's own logic can be one [`Responder`]: given a message and its task, it
//! returns a reply and the state the task ends in. [`ResponderMessageHandler`]
//! keeps the task around it, and `HttpServer`, with the feature `http-server`,
//! serves it.
//!
#![cfg_attr(feature = "http-server", doc = "```rust,no_run")]
#![cfg_attr(not(feature = "http-server"), doc = "```rust,ignore")]
//! use a2a_rs::adapter::business::{EchoResponder, ResponderMessageHandler};
//! use a2a_rs::adapter::{
//!     ConnectRpcAdapter, HttpServer, InMemoryStreamingHandler, InMemoryTaskStorage,
//!     SimpleAgentInfo,
//! };
//!
//! # async fn serve() -> Result<(), Box<dyn std::error::Error>> {
//! let storage = InMemoryTaskStorage::new();
//! let streaming = InMemoryStreamingHandler::new();
//! let handler = ResponderMessageHandler::new(
//!     storage.clone(),
//!     streaming.clone(),
//!     storage.push_notifier(),
//!     EchoResponder, // your own `Responder` here
//! );
//!
//! let card = SimpleAgentInfo::new("echo".to_string(), "http://127.0.0.1:8080".to_string())
//!     .with_streaming();
//! let service = ConnectRpcAdapter::new(handler, storage.clone(), storage.clone(), card.clone())
//!     .with_streaming_handler(streaming)
//!     .with_push_notifier(storage.push_notifier());
//!
//! HttpServer::new(service, card, "127.0.0.1:8080".to_string())
//!     .start()
//!     .await?;
//! # Ok(())
//! # }
//! ```
//!
//! [`Responder`]: adapter::business::Responder
//! [`ResponderMessageHandler`]: adapter::business::ResponderMessageHandler
//!
//! # Where things are
//!
//! - [`domain`]: the protocol's types and rules
//! - [`port`]: the traits an agent, its storage and its surroundings meet at
//! - [`application`]: what the server does for each call, whatever carries it
//! - [`adapter`]: the transports, storage, streaming and authentication
//!
//! The [README] has the feature flags, what to do before strangers can reach an
//! agent, and where this crate differs from the specification.
//!
//! [README]: https://github.com/EmilLindfors/a2a-rs/blob/master/a2a-rs/README.md

// Re-export key modules and types
pub mod adapter;
pub mod application;
pub mod domain;
pub mod port;
pub mod services;

#[cfg(feature = "tracing")]
pub mod observability;

// Public API exports
pub use domain::{
    A2AError, AgentCapabilities, AgentCard, AgentCardSignature, AgentExtension, AgentInterface,
    AgentProvider, AgentSkill, Artifact, AuthorizationCodeOAuthFlow, ClientCredentialsOAuthFlow,
    ContextId, DeleteTaskPushNotificationConfigParams, DeviceCodeOAuthFlow, ErrorDetail, ErrorInfo,
    FieldViolation, GetTaskPushNotificationConfigParams, ListTaskPushNotificationConfigsParams,
    ListTasksParams, ListTasksResult, Message, OAuthFlows, Part, PushConfigId,
    PushNotificationAuthenticationInfo, ReadRefresh, Result, RetentionPolicy, RetryPolicy, Role,
    SecurityScheme, Swept, Task, TaskArtifactUpdateEvent, TaskId, TaskIdParams,
    TaskPushNotificationConfig, TaskQueryParams, TaskState, TaskStatus, TaskStatusUpdateEvent,
    VersionedTask,
};

// Port traits for better separation of concerns
pub use port::{
    AsyncMessageHandler, AsyncNotificationManager, AsyncNotificationManagerExt, AsyncPushNotifier,
    AsyncRetention, AsyncStreamingHandler, AsyncTaskArtifacts, AsyncTaskLifecycle,
    AsyncTaskLifecycleExt, AsyncTaskQuery, AsyncTaskVersioning, CallContext, CallInterceptor,
    CallSide, NoopPushNotifier, RequestContext, SeqEvent, StreamEvent, StreamItem,
    StreamingSubscriber, Transport, UpdateEvent,
};

#[cfg(feature = "http-client")]
pub use adapter::HttpClient;

#[cfg(feature = "jsonrpc-client")]
pub use adapter::JsonRpcClient;

#[cfg(feature = "client")]
pub use adapter::{ClientConfig, TransportFactory, TransportNegotiator, default_registry};

#[cfg(feature = "client")]
pub use adapter::{RetryingTransport, subscribe_resilient};

#[cfg(any(feature = "http-client", feature = "jsonrpc-client"))]
pub use adapter::{
    auto_connect, auto_connect_with, connect, connect_with, fetch_agent_card, fetch_agent_card_with,
};

#[cfg(feature = "http-server")]
pub use adapter::HttpServer;

#[cfg(feature = "server")]
pub use adapter::{
    ConnectRpcAdapter, InMemoryStreamingHandler, InMemoryTaskStorage, NoopPushNotificationSender,
    NoopStreamingHandler, PushNotificationRegistry, PushNotificationSender, SimpleAgentInfo,
};

#[cfg(all(feature = "server", feature = "http-client"))]
pub use adapter::HttpPushNotificationSender;

pub use adapter::Credential;
#[cfg(feature = "http-server")]
pub use adapter::{ApiKeyAuthenticator, BearerTokenAuthenticator, NoopAuthenticator};
#[cfg(feature = "auth")]
pub use adapter::{JwtAuthenticator, OAuth2Authenticator, OpenIdConnectAuthenticator};
#[cfg(feature = "http-server")]
pub use port::Authenticator;

#[cfg(feature = "tracing")]
pub use adapter::LoggingInterceptor;

/// Compiles the examples of the README with the documentation tests.
#[cfg(all(doctest, feature = "http-client", feature = "http-server"))]
#[doc = include_str!("../README.md")]
struct Readme;

/// The same for the guide to SQL storage.
#[cfg(all(doctest, feature = "sqlite", feature = "http-client"))]
#[doc = include_str!("../docs/SQLx_Storage.md")]
struct StorageGuide;
