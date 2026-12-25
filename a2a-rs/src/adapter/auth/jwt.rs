//! JWT authentication implementation using jsonwebtoken crate

#[cfg(feature = "auth")]
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;

use async_trait::async_trait;

use crate::{
    domain::{A2AError, core::agent::SecurityScheme},
    port::authenticator::{AuthContext, AuthContextExtractor, AuthPrincipal, Authenticator},
};

/// The claims of a token to sign, such as one for a test.
///
/// A token does not need all of these to be accepted; see [`JwtAuthenticator`].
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
/// A token has to be signed with the key, name a subject (`sub`), and not have
/// expired (`exp`). It is refused before the time it says it is good from (`nbf`).
/// One that names an audience (`aud`) is refused unless
/// [`with_audience`](Self::with_audience) says that is this agent.
///
/// The principal's `issuer`, `audience`, `exp` and `iat` attributes are plain
/// values, but for an `audience` of more than one, which is a JSON list. Every
/// other claim reaches the principal as its JSON, as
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
            validation: validation(Algorithm::HS256),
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

        Ok(Self {
            decoding_key,
            validation: validation(Algorithm::RS256),
            scheme: SecurityScheme::http(
                "bearer".to_string(),
                Some("JWT".to_string()),
                Some("JWT Bearer token authentication with RSA".to_string()),
            ),
        })
    }

    /// Replace the rules a token is held to, any issuer and audience included.
    ///
    /// A new [`Validation`] ignores `nbf`, and lets a token through that leaves out
    /// a claim it has a value for, unless its `required_spec_claims` name the claim.
    pub fn with_validation(mut self, validation: Validation) -> Self {
        self.validation = validation;
        self
    }

    /// Accept only tokens that name this issuer.
    pub fn with_issuer(mut self, issuer: String) -> Self {
        self.validation.set_issuer(&[issuer]);
        self.require("iss")
    }

    /// Accept only tokens that name this audience, alone or among others.
    pub fn with_audience(mut self, audience: String) -> Self {
        self.validation.set_audience(&[audience]);
        self.require("aud")
    }

    /// Have a token refused for leaving `claim` out. What the claim should say is
    /// only compared with a claim that is there.
    fn require(mut self, claim: &str) -> Self {
        let required = &mut self.validation.required_spec_claims;
        required.insert(claim.to_string());
        self
    }
}

/// What a token is held to, unless
/// [`with_validation`](JwtAuthenticator::with_validation) says otherwise.
#[cfg(feature = "auth")]
fn validation(algorithm: Algorithm) -> Validation {
    let mut validation = Validation::new(algorithm);
    validation.validate_nbf = true;
    validation
}

/// The value of a claim: its text, or that of the only item in a list. A longer
/// list is its JSON.
#[cfg(feature = "auth")]
fn plain(claim: Value) -> String {
    match claim {
        Value::String(text) => text,
        Value::Array(mut items) if items.len() == 1 => plain(items.remove(0)),
        other => other.to_string(),
    }
}

#[cfg(feature = "auth")]
#[async_trait]
impl Authenticator for JwtAuthenticator {
    async fn authenticate(&self, context: &AuthContext) -> Result<AuthPrincipal, A2AError> {
        self.validate_context(context)?;

        let token = &context.credential;

        let decoded = decode::<HashMap<String, Value>>(token, &self.decoding_key, &self.validation)
            .map_err(|e| A2AError::Internal(format!("JWT validation failed: {}", e)))?;
        let mut claims = decoded.claims;

        let subject = match claims.remove("sub") {
            Some(Value::String(subject)) if !subject.is_empty() => subject,
            _ => {
                return Err(A2AError::Internal(
                    "JWT validation failed: the token names no subject (`sub`)".to_string(),
                ));
            }
        };
        let named = [("issuer", "iss"), ("audience", "aud")].map(|(attribute, claim)| {
            let value = claims.remove(claim).filter(|value| !value.is_null());
            (attribute, value)
        });

        let mut principal = AuthPrincipal::new(subject, "jwt".to_string());
        for (claim, value) in claims {
            principal = principal.with_attribute(claim, value.to_string());
        }
        // Last, so that no claim that goes by one of these names stands for it.
        for (attribute, value) in named {
            if let Some(value) = value {
                principal = principal.with_attribute(attribute.to_string(), plain(value));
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
    use serde_json::json;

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

    /// A token with `claims` besides a subject and an hour to live. A `null` takes
    /// one of those out.
    fn claiming(claims: serde_json::Value) -> AuthContext {
        let mut all = json!({
            "sub": "agent-7",
            "exp": chrono::Utc::now().timestamp() + 3600,
        });
        for (name, value) in claims.as_object().unwrap() {
            all[name] = value.clone();
        }
        all.as_object_mut()
            .unwrap()
            .retain(|_, value| !value.is_null());
        let key = EncodingKey::from_secret(SECRET).unwrap();
        bearer(encode(&Header::new(Algorithm::HS256), &all, &key).unwrap())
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

    /// A key may sign for more than one issuer and more than one service. A token
    /// that does not say whom it is from, or for, is not from or for this one.
    #[tokio::test]
    async fn a_required_issuer_and_audience_have_to_be_named() {
        let auth = JwtAuthenticator::new_with_secret(SECRET)
            .unwrap()
            .with_issuer("https://issuer".to_string())
            .with_audience("my-agent".to_string());
        for (claims, accepted) in [
            (json!({"iss": "https://issuer", "aud": "my-agent"}), true),
            (json!({}), false),
            (json!({"iss": "https://issuer"}), false),
            (json!({"aud": "my-agent"}), false),
            (json!({"iss": "https://other", "aud": "my-agent"}), false),
            (json!({"iss": "https://issuer", "aud": "other"}), false),
        ] {
            let answer = auth.authenticate(&claiming(claims.clone())).await;
            assert_eq!(answer.is_ok(), accepted, "{claims}: {answer:?}");
        }
    }

    /// `aud` is a list "in the general case" (RFC 7519 §4.1.3).
    #[tokio::test]
    async fn a_token_may_be_for_several_audiences() {
        let auth = JwtAuthenticator::new_with_secret(SECRET)
            .unwrap()
            .with_audience("my-agent".to_string());
        for (aud, kept) in [
            (json!("my-agent"), Some("my-agent")),
            (json!(["my-agent"]), Some("my-agent")),
            (json!(["my-agent", "b"]), Some(r#"["my-agent","b"]"#)),
            (json!(["b"]), None),
            (json!([]), None),
        ] {
            let answer = auth.authenticate(&claiming(json!({"aud": aud}))).await;
            let audience = answer.ok().map(|p| p.attributes["audience"].clone());
            assert_eq!(audience.as_deref(), kept, "{aud}");
        }
    }

    /// "The current date/time MUST be after or equal to the not-before date/time"
    /// (RFC 7519 §4.1.5).
    #[tokio::test]
    async fn a_token_is_not_accepted_before_its_time() {
        let auth = JwtAuthenticator::new_with_secret(SECRET).unwrap();
        let now = chrono::Utc::now().timestamp();
        for (nbf, accepted) in [(now + 1800, false), (now - 1800, true)] {
            let answer = auth.authenticate(&claiming(json!({"nbf": nbf}))).await;
            assert_eq!(answer.is_ok(), accepted, "{answer:?}");
        }
    }

    /// Who is calling and until when is all an agent needs to know. The other
    /// claims are optional, and a time may have a fraction (RFC 7519 §2).
    #[tokio::test]
    async fn a_token_needs_a_subject_and_an_end_and_no_more() {
        let auth = JwtAuthenticator::new_with_secret(SECRET).unwrap();
        for (claims, accepted) in [
            (json!({}), true),
            (json!({"exp": 4102444800.5, "iat": 1000000000.25}), true),
            (json!({"sub": null}), false),
            (json!({"sub": ""}), false),
            (json!({"sub": 7}), false),
            (json!({"exp": null}), false),
        ] {
            let answer = auth.authenticate(&claiming(claims.clone())).await;
            assert_eq!(answer.is_ok(), accepted, "{claims}: {answer:?}");
        }
    }

    /// The attributes a handler may already read keep their form.
    #[tokio::test]
    async fn claims_reach_the_principal() {
        let auth = JwtAuthenticator::new_with_secret(SECRET).unwrap();
        let claims = json!({
            "iss": "tests", "exp": 4102444800i64, "iat": 1000000000, "jti": "one", "groups": ["a"],
        });
        let principal = auth.authenticate(&claiming(claims)).await.unwrap();
        let expected = [
            ("issuer", "tests"),
            ("exp", "4102444800"),
            ("iat", "1000000000"),
            ("jti", r#""one""#),
            ("groups", r#"["a"]"#),
        ];
        let expected = expected.map(|(name, value)| (name.to_string(), value.to_string()));
        assert_eq!(principal.attributes, HashMap::from(expected));
    }

    #[test]
    fn an_empty_secret_is_refused() {
        assert!(JwtAuthenticator::new_with_secret(b"").is_err());
    }
}
