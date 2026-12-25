//! How a request over HTTP says which version of the protocol it is written in.

/// The header naming [`PROTOCOL_VERSION`](crate::domain::PROTOCOL_VERSION).
///
/// Our clients send it with every request, because an agent has to read a
/// request without it as version 0.3 (specification §3.6.2): one that speaks
/// only 1.0, such as an agent on the official Python SDK, refuses it.
pub(super) const VERSION_HEADER: &str = "a2a-version";
