//! Who a context belongs to, set by the agent rather than by whoever wrote first.

use async_trait::async_trait;

use crate::domain::{A2AError, ContextId};

/// Lets the agent decide who owns a context, instead of leaving it to whoever
/// uses it first — a client it shares the context with, or itself.
///
/// The conversation and state-bag stores claim a context for the first caller
/// that is not the agent (see [`Caller`](crate::domain::Caller)). That is
/// enough when only one principal ever talks in a context, and it makes the
/// owner a matter of write order when the agent shares a well-known context —
/// an `inbox` — with one known client: whichever principal reaches it first
/// owns it. An agent that knows which principal it shares the context with
/// claims it for that principal at startup, and the order stops mattering.
///
/// The agent also keeps records of its own in the state bag — an index of open
/// jobs, leases on running turns — and the bag has no scan across contexts, so
/// they live in a context of their own. [`reserve_context`](Self::reserve_context)
/// makes that context the agent's alone. Filing them under a reserved
/// principal name instead does not hold: an authenticator that names the
/// caller by its credential can produce any name.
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
    /// - A context `principal` already owns is kept for it: claiming at every
    ///   startup is the expected use.
    /// - A context another principal owns, or one reserved for the agent, is
    ///   refused with [`A2AError::ContextAccessDenied`]. Ownership is never
    ///   handed from one principal to another — the first one has been told it
    ///   was theirs.
    /// - A context an anonymous caller opened, which is open to everyone, is
    ///   claimed for `principal`. That narrows who may use it rather than
    ///   widening it, and it is the one way to close a context that an agent
    ///   turn opened to everyone before [`Caller::Agent`] existed, since such a
    ///   context is recorded exactly as an anonymous caller's is.
    ///
    /// The claim outlives retention. A sweep deletes an idle claimed context's
    /// tasks, conversation and state, and keeps who owns it: otherwise the
    /// agent's next turn there would reopen it unclaimed, and the first caller
    /// to name it would take it until the agent next started.
    ///
    /// [`Caller::Agent`]: crate::domain::Caller::Agent
    async fn claim_context(&self, context_id: &ContextId, principal: &str) -> Result<(), A2AError>;

    /// Reserve `context_id` for the agent: from now on only
    /// [`Caller::Agent`] may use it, and every caller is refused with
    /// [`A2AError::ContextAccessDenied`], whatever principal it names.
    ///
    /// - A context nothing records yet, or one only the agent has used, is
    ///   reserved.
    /// - A context already reserved is left as it is: reserving at every
    ///   startup is the expected use.
    /// - A context a principal owns is refused. It holds that principal's
    ///   conversation, and the agent's records do not belong in it — reserve
    ///   a context of their own.
    /// - A context open to everyone is refused too. Any caller may have
    ///   written in it, and once reserved the agent would read that back as
    ///   its own records.
    ///
    /// Reserve before the first write, and name a context no caller would:
    /// until it is reserved it is an ordinary one, and a caller that names it
    /// first holds it, so that the reservation is refused.
    ///
    /// A reservation outlives retention: a sweep never deletes a reserved
    /// context or what is in it.
    ///
    /// [`Caller::Agent`]: crate::domain::Caller::Agent
    async fn reserve_context(&self, context_id: &ContextId) -> Result<(), A2AError>;
}
