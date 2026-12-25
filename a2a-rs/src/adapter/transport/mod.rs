//! Transport protocol adapter implementations

#[cfg(feature = "client")]
pub mod codec;
#[cfg(any(feature = "server", feature = "http-client"))]
pub mod connect_wire;
#[cfg(feature = "server")]
pub mod connectrpc;
#[cfg(any(feature = "server", feature = "http-client"))]
mod google_rpc;
#[cfg(any(feature = "http-client", feature = "http-server"))]
pub mod http;
#[cfg(feature = "jsonrpc-server")]
pub mod jsonrpc;
#[cfg(feature = "jsonrpc-client")]
pub mod jsonrpc_client;
// Its error map is also what the ConnectRPC binding carries in its error detail,
// so it is built whenever either side of any transport is.
#[cfg(any(feature = "server", feature = "client"))]
pub mod jsonrpc_wire;
#[cfg(feature = "client")]
pub mod negotiation;
#[cfg(any(feature = "server", feature = "http-client"))]
mod resume;
#[cfg(feature = "client")]
pub mod retry;
#[cfg(any(
    feature = "http-client",
    feature = "jsonrpc-client",
    feature = "http-server",
    feature = "jsonrpc-server"
))]
mod version;

#[cfg(feature = "server")]
pub use connectrpc::ConnectRpcAdapter;
#[cfg(feature = "jsonrpc-server")]
pub use jsonrpc::{JsonRpcAdapter, jsonrpc_router, rest_router};
#[cfg(feature = "jsonrpc-client")]
pub use jsonrpc_client::JsonRpcClient;
#[cfg(feature = "client")]
pub use negotiation::{ClientConfig, TransportFactory, TransportNegotiator, default_registry};
#[cfg(feature = "client")]
pub use retry::{RetryingTransport, subscribe_resilient};
