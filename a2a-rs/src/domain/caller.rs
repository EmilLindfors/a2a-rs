//! Who a store is acting for.
//!
//! Pure data. The stores that compare it against a context's owner are the
//! [`AsyncConversationStore`] and [`AsyncContextStateStore`] ports; the
//! transports produce it through
//! [`RequestContext::caller`](crate::port::RequestContext::caller).
//!
//! [`AsyncConversationStore`]: crate::port::AsyncConversationStore
//! [`AsyncContextStateStore`]: crate::port::AsyncContextStateStore

/// Who a conversation or state-bag call is made for.
///
/// Three answers, because an agent has three kinds of turn and they need
/// different rules:
///
/// - [`Anonymous`](Self::Anonymous): a request to an agent that authenticates
///   nobody. There is no one to own a context, so one opened this way stays
///   open to every caller.
/// - [`Principal`](Self::Principal): a request an authenticator named. The
///   first one to use a context owns it, and nobody else may use it after.
/// - [`Agent`](Self::Agent): a turn the agent starts on its own — a watch firing,
///   a background job waking it — which serves no caller. It may use any
///   context, and claims none: a context it opens stays unclaimed until a
///   principal (or an anonymous caller) uses it. A context the agent keeps its
///   own records in is reserved for it instead, with
///   [`AsyncContextOwnership::reserve_context`](crate::port::AsyncContextOwnership::reserve_context).
///
/// The first two used to be one `Option<&str>`, with `None` standing for both
/// "this agent authenticates nobody" and "the agent itself". The ownership rule
/// is right for the first and wrong for the second, so whichever side wrote a
/// context first decided whether the agent was refused its own context or
/// opened it to everyone.
///
/// # Reaching the agent
///
/// Nothing on the wire produces [`Agent`](Self::Agent).
/// [`RequestContext::caller`](crate::port::RequestContext::caller) answers
/// [`Anonymous`](Self::Anonymous) or [`Principal`](Self::Principal) only, and a
/// principal's id is a string compared with other strings — no id an
/// authenticator can produce, whatever the credential, is the agent. That is
/// the difference from reserving a principal name: an authenticator that names
/// the caller by its credential can produce any string.
///
/// Code in the agent's own process constructs it, which is the point: that code
/// already holds the store.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Caller<'a> {
    /// A request to an agent that authenticates nobody.
    Anonymous,
    /// A request from the principal an authenticator named, by its id.
    Principal(&'a str),
    /// The agent itself, on a turn no caller started.
    Agent,
}

impl<'a> Caller<'a> {
    /// The principal's id, for a [`Principal`](Self::Principal) caller.
    ///
    /// `None` for the other two: neither names anybody a `user:` key could be
    /// filed under.
    pub fn principal(self) -> Option<&'a str> {
        match self {
            Self::Principal(id) => Some(id),
            Self::Anonymous | Self::Agent => None,
        }
    }

    /// Whether this is the agent acting on its own behalf.
    pub fn is_agent(self) -> bool {
        matches!(self, Self::Agent)
    }
}

/// The shape the stores took before [`Caller`] existed: a principal's id, or
/// `None` for an agent that authenticates nobody.
///
/// `None` is [`Caller::Anonymous`], never [`Caller::Agent`] — that is what it
/// meant on a request, and the agent is something a caller has to ask for by
/// name.
impl<'a> From<Option<&'a str>> for Caller<'a> {
    fn from(principal: Option<&'a str>) -> Self {
        match principal {
            Some(id) => Self::Principal(id),
            None => Self::Anonymous,
        }
    }
}

impl<'a> From<&'a str> for Caller<'a> {
    fn from(principal: &'a str) -> Self {
        Self::Principal(principal)
    }
}

/// Who may use a context, as a store records it.
///
/// Kept here rather than in each adapter so both decide access by the same
/// rule. The absence of any record is a fourth answer, spelled
/// `Option<ContextClaim>` by the callers of [`ContextClaim::access`].
#[cfg(feature = "server")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ContextClaim {
    /// Opened by the agent and not yet used by anybody else. The next caller
    /// that is not the agent claims it.
    Unclaimed,
    /// Claimed by an anonymous caller — an agent running without an
    /// authenticator. Open to everyone, for good.
    Open,
    /// Claimed by this principal. Only it, and the agent, may use the context.
    Owner(String),
    /// Claimed for this principal by the agent, with
    /// [`AsyncContextOwnership::claim_context`](crate::port::AsyncContextOwnership::claim_context).
    /// Admits the same callers as [`Owner`](Self::Owner); the difference is
    /// retention. A sweep deletes an idle assigned context's contents but keeps
    /// the claim, because the agent made it once, at startup, and would not
    /// make it again before the next caller arrived to take the id.
    Assigned(String),
    /// Reserved for the agent, by
    /// [`AsyncContextOwnership::reserve_context`](crate::port::AsyncContextOwnership::reserve_context):
    /// somewhere it keeps its own records. No caller may use it, whatever it is
    /// called. A sweep never touches it: the records are the agent's to keep.
    Reserved,
}

/// What a store has to do before serving a call, given the claim it read.
#[cfg(feature = "server")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Access {
    /// Serve it; nothing to write.
    Admit,
    /// Refuse it with [`A2AError::ContextAccessDenied`](crate::domain::A2AError::ContextAccessDenied).
    Deny,
    /// Nothing records the context and the agent is opening it: record it as
    /// [`ContextClaim::Unclaimed`], so it exists without belonging to anyone.
    Register,
    /// Nothing claims the context yet: write this claim, then read back what
    /// landed and decide again, since another caller may have claimed it in the
    /// same instant.
    Claim(ContextClaim),
}

#[cfg(feature = "server")]
impl ContextClaim {
    /// The claim a caller that is not the agent writes on a context nobody
    /// holds. `None` for the agent, which claims nothing.
    pub(crate) fn for_caller(caller: Caller<'_>) -> Option<Self> {
        match caller {
            Caller::Anonymous => Some(Self::Open),
            Caller::Principal(id) => Some(Self::Owner(id.to_string())),
            Caller::Agent => None,
        }
    }

    /// The rule, in one place: what `caller` may do with a context whose
    /// recorded claim is `claim`.
    pub(crate) fn access(claim: Option<&Self>, caller: Caller<'_>) -> Access {
        match (claim, caller) {
            // The agent uses every context and claims none.
            (None, Caller::Agent) => Access::Register,
            (Some(_), Caller::Agent) => Access::Admit,
            // Nobody holds it: the caller does now.
            (None | Some(Self::Unclaimed), caller) => match Self::for_caller(caller) {
                Some(claim) => Access::Claim(claim),
                None => Access::Admit,
            },
            (Some(Self::Reserved), _) => Access::Deny,
            (Some(Self::Open), _) => Access::Admit,
            (Some(Self::Owner(owner) | Self::Assigned(owner)), Caller::Principal(id))
                if owner == id =>
            {
                Access::Admit
            }
            (Some(Self::Owner(_) | Self::Assigned(_)), _) => Access::Deny,
        }
    }

    /// Whether `caller` may see what is already in a context, given its
    /// recorded claim.
    ///
    /// The same rule as [`access`](Self::access), for a call that must not
    /// claim: a principal does not come to own a task by asking to read it, so
    /// a context nobody has claimed is hidden from every principal. An
    /// anonymous caller still sees one, since an agent that authenticates
    /// nobody records no owners.
    pub(crate) fn admits(claim: Option<&Self>, caller: Caller<'_>) -> bool {
        match Self::access(claim, caller) {
            Access::Admit | Access::Register => true,
            Access::Claim(claim) => claim == Self::Open,
            Access::Deny => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_principal_is_anonymous_and_never_the_agent() {
        assert_eq!(Caller::from(None), Caller::Anonymous);
        assert_eq!(Caller::from(Some("alice")), Caller::Principal("alice"));
        assert_eq!(Caller::from("alice"), Caller::Principal("alice"));
        assert!(!Caller::from(None).is_agent());
    }

    #[test]
    fn only_a_principal_names_somebody() {
        assert_eq!(Caller::Principal("alice").principal(), Some("alice"));
        assert_eq!(Caller::Anonymous.principal(), None);
        assert_eq!(Caller::Agent.principal(), None);
    }

    #[cfg(feature = "server")]
    mod access {
        use super::super::*;

        fn owner(id: &str) -> ContextClaim {
            ContextClaim::Owner(id.to_string())
        }

        #[test]
        fn the_agent_uses_any_context_and_claims_none() {
            for claim in [
                ContextClaim::Unclaimed,
                ContextClaim::Open,
                owner("alice"),
                ContextClaim::Assigned("alice".to_string()),
                ContextClaim::Reserved,
            ] {
                assert_eq!(
                    ContextClaim::access(Some(&claim), Caller::Agent),
                    Access::Admit
                );
            }
            assert_eq!(ContextClaim::access(None, Caller::Agent), Access::Register);
        }

        #[test]
        fn the_first_caller_that_is_not_the_agent_claims() {
            for claim in [None, Some(&ContextClaim::Unclaimed)] {
                assert_eq!(
                    ContextClaim::access(claim, Caller::Principal("alice")),
                    Access::Claim(owner("alice"))
                );
                assert_eq!(
                    ContextClaim::access(claim, Caller::Anonymous),
                    Access::Claim(ContextClaim::Open)
                );
            }
        }

        #[test]
        fn an_owned_context_admits_its_owner_only() {
            for claim in [owner("alice"), ContextClaim::Assigned("alice".to_string())] {
                assert_eq!(
                    ContextClaim::access(Some(&claim), Caller::Principal("alice")),
                    Access::Admit
                );
                assert_eq!(
                    ContextClaim::access(Some(&claim), Caller::Principal("bob")),
                    Access::Deny
                );
                assert_eq!(
                    ContextClaim::access(Some(&claim), Caller::Anonymous),
                    Access::Deny
                );
                assert_eq!(
                    ContextClaim::access(Some(&claim), Caller::Agent),
                    Access::Admit
                );
            }
        }

        #[test]
        fn a_reserved_context_admits_the_agent_only() {
            let claim = ContextClaim::Reserved;
            assert_eq!(
                ContextClaim::access(Some(&claim), Caller::Agent),
                Access::Admit
            );
            for caller in [Caller::Anonymous, Caller::Principal("korps.open-jobs")] {
                assert_eq!(ContextClaim::access(Some(&claim), caller), Access::Deny);
            }
        }

        #[test]
        fn an_open_context_admits_everyone() {
            for caller in [Caller::Anonymous, Caller::Principal("bob"), Caller::Agent] {
                assert_eq!(
                    ContextClaim::access(Some(&ContextClaim::Open), caller),
                    Access::Admit
                );
            }
        }
    }
}
