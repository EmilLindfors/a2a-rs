//! JWT authentication implementation using jsonwebtoken crate

#[cfg(feature = "auth")]
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

use async_trait::async_trait;

use crate::{
    domain::{A2AError, core::agent::SecurityScheme},
    port::authenticator::{AuthContext, AuthContextExtractor, AuthPrincipal, Authenticator},
};

/// JWT Claims structure
#[derive(Debug, Serialize, Deserialize)]
pub struct Claims {
    /// Subject (user ID)
    pub sub: String,
    /// Expiration time (Unix timestamp)
    pub exp: i64,
    /// Issued at (Unix timestamp)
    pub iat: i64,
    /// Issuer
    #[serde(skip_serializing_if = "Option::is_none")]
    pub iss: Option<String>,
    /// Audience
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aud: Option<String>,
    /// Additional claims
    #[serde(flatten)]
    pub additional: HashMap<String, serde_json::Value>,
}

/// JWT authenticator using the jsonwebtoken crate
///
/// The principal's `issuer`, `audience`, `exp` and `iat` attributes are plain
/// values; every other claim reaches the principal as its JSON, as
/// [`OAuth2Authenticator::with_introspection`](super::OAuth2Authenticator::with_introspection)
/// does for an introspection response's other members.
#[cfg(feature = "auth")]
#[derive(Clone)]
pub struct JwtAuthenticator {
    /// Decoding key for JWT verification
    decoding_key: DecodingKey,
    /// Validation rules
    validation: Validation,
    /// Security scheme configuration
    scheme: SecurityScheme,
}

#[cfg(feature = "auth")]
impl JwtAuthenticator {
    /// Create a new JWT authenticator with an HS256 secret.
    ///
    /// An empty secret is refused: every token signed with it would verify,
    /// so it is a misconfiguration rather than a key.
    pub fn new_with_secret(secret: &[u8]) -> Result<Self, A2AError> {
        let decoding_key = DecodingKey::from_secret(secret)
            .map_err(|e| A2AError::Internal(format!("Invalid HMAC secret: {}", e)))?;

        Ok(Self {
            decoding_key,
            validation: Validation::new(Algorithm::HS256),
            scheme: SecurityScheme::http(
                "bearer".to_string(),
                Some("JWT".to_string()),
                Some("JWT Bearer token authentication".to_string()),
            ),
        })
    }

    /// Create a new JWT authenticator with an RSA public key
    pub fn new_with_rsa_pem(pem: &[u8]) -> Result<Self, A2AError> {
        let decoding_key = DecodingKey::from_rsa_pem(pem)
            .map_err(|e| A2AError::Internal(format!("Invalid RSA PEM: {}", e)))?;

        let mut validation = Validation::new(Algorithm::RS256);
        validation.validate_exp = true;

        Ok(Self {
            decoding_key,
            validation,
            scheme: SecurityScheme::http(
                "bearer".to_string(),
                Some("JWT".to_string()),
                Some("JWT Bearer token authentication with RSA".to_string()),
            ),
        })
    }

    /// Create with custom validation rules
    pub fn with_validation(mut self, validation: Validation) -> Self {
        self.validation = validation;
        self
    }

    /// Set required issuer
    pub fn with_issuer(mut self, issuer: String) -> Self {
        self.validation.iss = Some(std::collections::HashSet::from([issuer]));
        self
    }

    /// Set required audience
    pub fn with_audience(mut self, audience: String) -> Self {
        self.validation.aud = Some(std::collections::HashSet::from([audience]));
        self
    }
}

#[cfg(feature = "auth")]
#[async_trait]
impl Authenticator for JwtAuthenticator {
    async fn authenticate(&self, context: &AuthContext) -> Result<AuthPrincipal, A2AError> {
        self.validate_context(context)?;

        let token = &context.credential;

        let token_data = decode::<Claims>(token, &self.decoding_key, &self.validation)
            .map_err(|e| A2AError::Internal(format!("JWT validation failed: {}", e)))?;

        let mut principal = AuthPrincipal::new(token_data.claims.sub, "jwt".to_string());

        // Add JWT claims as attributes
        if let Some(iss) = token_data.claims.iss {
            principal = principal.with_attribute("issuer".to_string(), iss);
        }
        if let Some(aud) = token_data.claims.aud {
            principal = principal.with_attribute("audience".to_string(), aud);
        }
        principal = principal.with_attribute("exp".to_string(), token_data.claims.exp.to_string());
        principal = principal.with_attribute("iat".to_string(), token_data.claims.iat.to_string());

        // Add additional claims
        for (key, value) in token_data.claims.additional {
            if let Ok(string_value) = serde_json::to_string(&value) {
                principal = principal.with_attribute(key, string_value);
            }
        }

        Ok(principal)
    }

    fn security_scheme(&self) -> &SecurityScheme {
        &self.scheme
    }

    fn validate_context(&self, context: &AuthContext) -> Result<(), A2AError> {
        if context.scheme_type != "bearer" {
            return Err(A2AError::Internal(format!(
                "Invalid authentication scheme: expected 'bearer', got '{}'",
                context.scheme_type
            )));
        }
        Ok(())
    }
}

/// JWT extractor for Bearer tokens
#[derive(Clone)]
pub struct JwtExtractor;

#[async_trait]
impl AuthContextExtractor for JwtExtractor {
    #[cfg(feature = "http-server")]
    async fn extract_from_headers(&self, headers: &axum::http::HeaderMap) -> Option<AuthContext> {
        headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|h| h.to_str().ok())
            .and_then(|auth| {
                let parts: Vec<&str> = auth.splitn(2, ' ').collect();
                if parts.len() == 2 && parts[0].to_lowercase() == "bearer" {
                    Some(
                        AuthContext::new("bearer".to_string(), parts[1].to_string())
                            .with_metadata("format".to_string(), "JWT".to_string()),
                    )
                } else {
                    None
                }
            })
    }

    #[cfg(not(feature = "http-server"))]
    async fn extract_from_headers(&self, headers: &HashMap<String, String>) -> Option<AuthContext> {
        headers
            .get("authorization")
            .or_else(|| headers.get("Authorization"))
            .and_then(|auth| {
                let parts: Vec<&str> = auth.splitn(2, ' ').collect();
                if parts.len() == 2 && parts[0].to_lowercase() == "bearer" {
                    Some(
                        AuthContext::new("bearer".to_string(), parts[1].to_string())
                            .with_metadata("format".to_string(), "JWT".to_string()),
                    )
                } else {
                    None
                }
            })
    }

    async fn extract_from_query(&self, _params: &HashMap<String, String>) -> Option<AuthContext> {
        // JWTs are typically not passed in query parameters for security reasons
        None
    }

    async fn extract_from_cookies(&self, _cookies: &str) -> Option<AuthContext> {
        // JWTs can be passed in cookies, but we'll keep this simple for now
        None
    }
}

#[cfg(not(feature = "auth"))]
/// Placeholder when auth feature is not enabled
pub struct JwtAuthenticator;

#[cfg(not(feature = "auth"))]
impl JwtAuthenticator {
    pub fn new_with_secret(_secret: &[u8]) -> Result<Self, A2AError> {
        compile_error!("JWT authentication requires the 'auth' feature");
    }
}

#[cfg(all(test, feature = "auth"))]
mod tests {
    use super::*;
    use jsonwebtoken::{EncodingKey, Header, encode};

    const SECRET: &[u8] = b"a-secret-long-enough-for-hs256-to-be-honest";

    fn token(secret: &[u8], exp_offset: i64) -> String {
        let now = chrono::Utc::now().timestamp();
        let claims = Claims {
            sub: "agent-7".to_string(),
            exp: now + exp_offset,
            iat: now,
            iss: Some("tests".to_string()),
            aud: None,
            additional: HashMap::new(),
        };
        encode(
            &Header::new(Algorithm::HS256),
            &claims,
            &EncodingKey::from_secret(secret).unwrap(),
        )
        .unwrap()
    }

    fn bearer(token: String) -> AuthContext {
        AuthContext::new("bearer".to_string(), token)
    }

    #[tokio::test]
    async fn a_token_signed_with_the_secret_names_its_subject() {
        let auth = JwtAuthenticator::new_with_secret(SECRET).unwrap();
        let principal = auth
            .authenticate(&bearer(token(SECRET, 300)))
            .await
            .unwrap();
        assert_eq!(principal.id, "agent-7");
        assert_eq!(
            principal.attributes.get("issuer").map(String::as_str),
            Some("tests")
        );
    }

    #[tokio::test]
    async fn a_token_signed_with_another_secret_is_refused() {
        let auth = JwtAuthenticator::new_with_secret(SECRET).unwrap();
        let forged = token(b"some-other-secret-of-a-decent-length", 300);
        assert!(auth.authenticate(&bearer(forged)).await.is_err());
    }

    #[tokio::test]
    async fn an_expired_token_is_refused() {
        let auth = JwtAuthenticator::new_with_secret(SECRET).unwrap();
        // Past the default 60-second leeway.
        assert!(
            auth.authenticate(&bearer(token(SECRET, -600)))
                .await
                .is_err()
        );
    }

    #[test]
    fn an_empty_secret_is_refused() {
        assert!(JwtAuthenticator::new_with_secret(b"").is_err());
    }
}
