//! How a request over HTTP says which version of the protocol it is written in.

/// The header naming [`PROTOCOL_VERSION`](crate::domain::PROTOCOL_VERSION).
///
/// Our clients send it with every request, because an agent has to read a
/// request without it as version 0.3 (specification §3.6.2): one that speaks
/// only 1.0, such as an agent on the official Python SDK, refuses it.
pub(super) const VERSION_HEADER: &str = "a2a-version";

/// Refuse a request written in a version of the protocol this server does not
/// speak.
///
/// A client that cannot set a header may name the version in the query, under
/// the same name. Only `Major.Minor` counts, wherever it is named.
///
/// A request that names no version is read as one in ours, and not as 0.3. The
/// clients of every earlier release of this crate leave it out and speak 1.0,
/// and so does anyone with a `curl` command.
#[cfg(any(feature = "http-server", feature = "jsonrpc-server"))]
pub(super) fn check_version(
    headers: &http::HeaderMap,
    query: Option<&str>,
) -> Result<(), crate::domain::A2AError> {
    use crate::domain::{A2AError, PROTOCOL_VERSION};

    let in_header = headers
        .get(VERSION_HEADER)
        .map(|value| String::from_utf8_lossy(value.as_bytes()));
    let in_query = || {
        url::form_urlencoded::parse(query.unwrap_or_default().as_bytes())
            .find(|(name, _)| name.eq_ignore_ascii_case(VERSION_HEADER))
            .map(|(_, value)| value)
    };
    let Some(named) = in_header.or_else(in_query) else {
        return Ok(());
    };
    let named = named.trim();
    if named.is_empty() || named.split('.').take(2).eq(PROTOCOL_VERSION.split('.')) {
        return Ok(());
    }
    Err(A2AError::VersionNotSupported(format!(
        "{named}, this agent speaks {PROTOCOL_VERSION}"
    )))
}
