//! A configured credential and the principal id it names.

use crate::domain::A2AError;

/// One credential an authenticator accepts and the principal id it names.
///
/// The secret is what a client presents; the principal id is what the stores
/// persist — a context's owner (`contexts.owner`) and the `scope_key` of
/// `user:` state. Naming the principal by the credential would write a live
/// bearer token or API key into the database and its backups, so the secret is
/// only compared on the way in and the id is what is stored.
///
/// Two credentials may share a principal id. That is how a token is rotated
/// without orphaning what the old one owned: keep both configured for the
/// overlap. If two credentials share a secret, the first configured is the one
/// consulted. A principal id is compared as a plain string against the ids of
/// other authenticators — a JWT or OIDC subject, or another static list's
/// label — so choose labels that will not collide.
///
/// # Upgrading from credential ids
///
/// Rows an older build wrote with the credential itself as owner
/// (`contexts.owner`) or `user:` scope key keep that raw string as their id.
/// No principal id configured here matches it, and nothing migrates it: in SQL
/// an old row cannot be told apart from a JWT or OIDC subject, which is an
/// arbitrary string too. Those contexts are refused to the new principal, and
/// also to [`AsyncContextOwnership::claim_context`], since ownership is never
/// taken from another id.
///
/// Nothing removes those rows on its own: retention is off by default and a
/// sweep runs only when its operator schedules one. A sweep with a context
/// idle window deletes a context a caller claimed (`claim = 1`) once idle, and
/// a sweep with a user-state window deletes idle `user:` rows. A context the
/// agent assigned with `claim_context` (`claim = 3`) keeps its owner row even
/// after a sweep, so a credential left in one stays until that row is rewritten
/// or deleted. Start those conversations in a fresh context, or rewrite the
/// rows where the mapping from old credential to principal id is known; and
/// rotate the old credentials, which were already in the pre-fix database.
///
/// [`AsyncContextOwnership::claim_context`]:
///     crate::port::AsyncContextOwnership::claim_context
#[derive(Clone)]
pub struct Credential {
    principal_id: String,
    secret: String,
}

impl Credential {
    /// A client presenting `secret` authenticates as `principal_id`.
    ///
    /// `principal_id` is never derived from `secret`. `Debug` prints the id
    /// and redacts the secret. An empty principal id, an empty secret, or a
    /// principal id equal to the secret is refused: the first two are
    /// misconfiguration, and the third would store the secret as the id.
    pub fn new(
        principal_id: impl Into<String>,
        secret: impl Into<String>,
    ) -> Result<Self, A2AError> {
        let principal_id = principal_id.into();
        let secret = secret.into();
        if principal_id.is_empty() {
            return Err(A2AError::Internal(
                "Credential principal id must not be empty".to_string(),
            ));
        }
        if secret.is_empty() {
            return Err(A2AError::Internal(
                "Credential secret must not be empty".to_string(),
            ));
        }
        if principal_id == secret {
            return Err(A2AError::Internal(
                "Credential principal id must not be its secret".to_string(),
            ));
        }
        Ok(Self {
            principal_id,
            secret,
        })
    }

    /// The non-secret principal id this credential authenticates as.
    #[must_use]
    pub fn principal_id(&self) -> &str {
        &self.principal_id
    }

    /// The credential in `credentials` whose secret is `presented`.
    ///
    /// How long it takes does not depend on how much of `presented` is right, which
    /// would let a caller work a secret out one character at a time.
    #[cfg(any(feature = "http-server", feature = "auth"))]
    pub(crate) fn matching<'a>(
        credentials: &'a [Credential],
        presented: &str,
    ) -> Option<&'a Credential> {
        use subtle::ConstantTimeEq;

        let presented = presented.as_bytes();
        credentials
            .iter()
            .find(|credential| credential.secret.as_bytes().ct_eq(presented).into())
    }
}

/// Redacts the secret: a derived `Debug` would print a live credential, which
/// is exactly what this type exists to keep out of places like logs.
impl std::fmt::Debug for Credential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let secret = if self.secret.is_empty() {
            "<empty>"
        } else {
            "<redacted>"
        };
        f.debug_struct("Credential")
            .field("principal_id", &self.principal_id)
            .field("secret", &secret)
            .finish()
    }
}
