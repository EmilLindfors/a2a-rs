//! Who a context belongs to, set by the agent rather than by whoever wrote first.

use async_trait::async_trait;

use crate::domain::{A2AError, ContextId};

/// Lets the agent decide who owns a context, instead of leaving it to whoever
/// uses it first.
///
/// The conversation and state-bag stores claim a context for the first caller
/// that is not the agent (see [`Caller`](crate::domain::Caller)). That is
/// enough when only one principal ever talks in a context, and it makes the
/// owner a matter of write order when the agent shares a well-known context —
/// an `inbox` — with one known client: whichever principal reaches it first
/// owns it. An agent that knows which principal it shares the context with
/// claims it for that principal at startup, and the order stops mattering.
///
/// A separate port from the two stores, though both adapters implement all
/// three: they share one record of who owns what, and this is a third way to
/// write it, not a third kind of data.
#[async_trait]
pub trait AsyncContextOwnership: Send + Sync {
    /// Make `principal` the owner of `context_id`.
    ///
    /// - A context nothing records yet, or one only the agent has used, is
    ///   claimed for `principal`.
    /// - A context `principal` already owns is left as it is: claiming at every
    ///   startup is the expected use.
    /// - A context another principal owns is refused with
    ///   [`A2AError::ContextAccessDenied`]. Ownership is never handed from one
    ///   principal to another — the first one has been told it was theirs.
    /// - A context an anonymous caller opened, which is open to everyone, is
    ///   claimed for `principal`. That narrows who may use it rather than
    ///   widening it, and it is the one way to close a context that an agent
    ///   turn opened to everyone before [`Caller::Agent`] existed, since such a
    ///   context is recorded exactly as an anonymous caller's is.
    ///
    /// [`Caller::Agent`]: crate::domain::Caller::Agent
    async fn claim_context(&self, context_id: &ContextId, principal: &str) -> Result<(), A2AError>;
}
