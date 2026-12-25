//! Adapters for the A2A protocol
//!
//! This module provides concrete implementations of the port interfaces,
//! organized by concern:
//!
//! - [`transport`]: ConnectRPC, gRPC, JSON-RPC 2.0 and HTTP+JSON, and choosing
//!   between them
//! - [`business`]: the agent card, message handling and webhook delivery
//! - [`storage`]: tasks and conversations in memory or in SQL
//! - `streaming`: a task's updates, handed to whoever follows it
//! - [`auth`]: checking who is calling
//! - [`interceptor`]: hooks around every call
//! - [`error`]: Error types for all adapters

pub mod auth;
pub mod business;
pub mod error;
pub mod interceptor;
pub mod storage;
#[cfg(feature = "server")]
pub mod streaming;
pub mod transport;

// Legacy re-exports for backward compatibility
// These will be removed in a future major version

// Client re-exports (from transport)
#[cfg(feature = "http-client")]
pub use transport::http::HttpClient;
#[cfg(feature = "jsonrpc-client")]
pub use transport::jsonrpc_client::JsonRpcClient;
#[cfg(feature = "client")]
pub use transport::negotiation::{
    ClientConfig, TransportFactory, TransportNegotiator, default_registry,
};
#[cfg(any(feature = "http-client", feature = "jsonrpc-client"))]
pub use transport::negotiation::{
    auto_connect, auto_connect_with, connect, connect_with, fetch_agent_card, fetch_agent_card_with,
};
#[cfg(feature = "client")]
pub use transport::retry::{RetryingTransport, subscribe_resilient};

// Server re-exports (from various modules)
pub use auth::Credential;
#[cfg(feature = "http-server")]
pub use auth::with_auth;
#[cfg(feature = "http-server")]
pub use auth::{ApiKeyAuthenticator, BearerTokenAuthenticator, NoopAuthenticator};
#[cfg(feature = "auth")]
pub use auth::{JwtAuthenticator, OAuth2Authenticator, OpenIdConnectAuthenticator};
#[cfg(all(feature = "server", feature = "http-client"))]
pub use business::HttpPushNotificationSender;
#[cfg(feature = "server")]
pub use business::SimpleAgentInfo;
#[cfg(feature = "server")]
pub use business::{NoopPushNotificationSender, PushNotificationRegistry, PushNotificationSender};
#[cfg(feature = "server")]
pub use storage::{InMemoryEventLog, InMemoryTaskStorage};
#[cfg(feature = "server")]
pub use streaming::{InMemoryStreamingHandler, StreamingFanout};
#[cfg(feature = "server")]
pub use transport::connectrpc::ConnectRpcAdapter;
#[cfg(feature = "server")]
pub use transport::connectrpc::NoopStreamingHandler;
#[cfg(feature = "http-server")]
pub use transport::http::HttpServer;
#[cfg(feature = "jsonrpc-server")]
pub use transport::jsonrpc::{JsonRpcAdapter, jsonrpc_router, rest_router};

// Interceptor re-exports
#[cfg(feature = "tracing")]
pub use interceptor::LoggingInterceptor;

// Error re-exports
#[cfg(any(feature = "http-client", feature = "jsonrpc-client"))]
pub use error::HttpClientError;
#[cfg(feature = "http-server")]
pub use error::HttpServerError;
