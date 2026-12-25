//! Authentication port - defines the interface for authentication in the domain

use async_trait::async_trait;
use std::collections::HashMap;

use crate::domain::{A2AError, core::agent::SecurityScheme};

/// Authentication context containing credentials and metadata
///
/// `Debug` redacts the credential: this is what an extractor hands to an
/// authenticator, and a log line about a failed authentication must not print
/// the live token or key it carried.
#[derive(Clone)]
pub struct AuthContext {
    /// The authentication scheme type (e.g., "bearer", "apikey", "oauth2")
    pub scheme_type: String,
    /// The credential value (token, api key, etc)
    pub credential: String,
    /// Additional context (e.g., location for API key, scopes for OAuth2)
    pub metadata: HashMap<String, String>,
}

impl AuthContext {
    /// Create a new authentication context
    pub fn new(scheme_type: String, credential: String) -> Self {
        Self {
            scheme_type,
            credential,
            metadata: HashMap::new(),
        }
    }

    /// Add metadata to the context
    pub fn with_metadata(mut self, key: String, value: String) -> Self {
        self.metadata.insert(key, value);
        self
    }

    /// Get a metadata value
    pub fn get_metadata(&self, key: &str) -> Option<&String> {
        self.metadata.get(key)
    }
}

impl std::fmt::Debug for AuthContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthContext")
            .field("scheme_type", &self.scheme_type)
            .field("credential", &"<redacted>")
            .field("metadata", &self.metadata)
            .finish()
    }
}

/// Port interface for authentication handlers
#[async_trait]
pub trait Authenticator: Send + Sync {
    /// Authenticate a request based on the provided context
    async fn authenticate(&self, context: &AuthContext) -> Result<AuthPrincipal, A2AError>;

    /// Get the security scheme configuration
    fn security_scheme(&self) -> &SecurityScheme;

    /// Validate that the context matches this authenticator's scheme
    fn validate_context(&self, context: &AuthContext) -> Result<(), A2AError>;
}

/// Represents an authenticated principal
#[derive(Debug, Clone)]
pub struct AuthPrincipal {
    /// Unique identifier for the authenticated entity
    pub id: String,
    /// The authentication scheme used
    pub scheme: String,
    /// Additional claims or attributes.
    ///
    /// Authenticators that carry token claims (JWT, OAuth2 introspection) put
    /// members they do not name themselves here as JSON text from
    /// `serde_json::to_string`, so a string claim is quoted and an array or
    /// object keeps its JSON shape. Attributes an authenticator names itself,
    /// such as `scope`, `client_id`, `exp`, `issuer`, `audience`, `iat`,
    /// `email` and `preferred_username`, hold plain values instead. An
    /// `audience` of more than one is a JSON array.
    pub attributes: HashMap<String, String>,
}

impl AuthPrincipal {
    /// Create a new authenticated principal
    pub fn new(id: String, scheme: String) -> Self {
        Self {
            id,
            scheme,
            attributes: HashMap::new(),
        }
    }

    /// Add an attribute to the principal.
    ///
    /// The value is stored as given. An authenticator keeping a claim it does
    /// not name itself encodes the claim as JSON first (see
    /// [`AuthPrincipal::attributes`]).
    pub fn with_attribute(mut self, key: String, value: String) -> Self {
        self.attributes.insert(key, value);
        self
    }
}

/// Port interface for authentication context extraction
#[async_trait]
pub trait AuthContextExtractor: Send + Sync {
    /// Extract authentication context from HTTP headers
    #[cfg(feature = "http-server")]
    async fn extract_from_headers(&self, headers: &axum::http::HeaderMap) -> Option<AuthContext>;

    /// Extract authentication context from headers (generic version)
    #[cfg(not(feature = "http-server"))]
    async fn extract_from_headers(
        &self,
        headers: &std::collections::HashMap<String, String>,
    ) -> Option<AuthContext>;

    /// Extract authentication context from query parameters
    async fn extract_from_query(&self, params: &HashMap<String, String>) -> Option<AuthContext>;

    /// Extract authentication context from cookies
    async fn extract_from_cookies(&self, cookies: &str) -> Option<AuthContext>;
}

/// Composite authenticator that tries multiple authentication methods
#[async_trait]
pub trait CompositeAuthenticator: Send + Sync {
    /// Try to authenticate using any available scheme
    async fn authenticate_any(&self, contexts: Vec<AuthContext>)
    -> Result<AuthPrincipal, A2AError>;

    /// Get all supported security schemes
    fn supported_schemes(&self) -> Vec<&SecurityScheme>;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A log line about a failed authentication must not carry the credential.
    #[test]
    fn debug_redacts_the_credential() {
        let context = AuthContext::new("bearer".to_string(), "s3cret-token".to_string());
        let rendered = format!("{context:?}");
        assert!(
            !rendered.contains("s3cret-token"),
            "token leaked: {rendered}"
        );
        assert!(rendered.contains("redacted"), "{rendered}");
        assert!(rendered.contains("bearer"), "{rendered}");
    }
}
