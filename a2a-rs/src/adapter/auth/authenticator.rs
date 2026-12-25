//! Authentication adapter implementations

use std::collections::HashMap;
#[cfg(feature = "http-server")]
use std::sync::Arc;

use async_trait::async_trait;
#[cfg(feature = "http-server")]
use axum::{
    extract::{Query, State},
    http::{HeaderMap, HeaderValue, Request, StatusCode, Uri, header},
    middleware::Next,
    response::{IntoResponse, Response},
};

#[cfg(not(feature = "http-server"))]
type HeaderMap = std::collections::HashMap<String, String>;

use crate::{
    adapter::auth::Credential,
    domain::{A2AError, core::agent::SecurityScheme},
    port::authenticator::{AuthContext, AuthContextExtractor, AuthPrincipal, Authenticator},
};

/// HTTP Bearer token authenticator
#[derive(Clone)]
pub struct BearerTokenAuthenticator {
    /// The accepted credentials, each naming the principal id it authenticates
    /// as
    credentials: Vec<Credential>,
    /// The security scheme configuration
    scheme: SecurityScheme,
}

impl BearerTokenAuthenticator {
    /// Create a new bearer token authenticator, accepting each credential as
    /// the principal id it names.
    pub fn new(credentials: Vec<Credential>) -> Self {
        Self {
            credentials,
            scheme: SecurityScheme::http(
                "bearer".to_string(),
                None,
                Some("Bearer token authentication".to_string()),
            ),
        }
    }

    /// Create with a specific bearer format
    pub fn with_format(credentials: Vec<Credential>, format: String) -> Self {
        Self {
            credentials,
            scheme: SecurityScheme::http(
                "bearer".to_string(),
                Some(format),
                Some("Bearer token authentication".to_string()),
            ),
        }
    }
}

#[async_trait]
impl Authenticator for BearerTokenAuthenticator {
    async fn authenticate(&self, context: &AuthContext) -> Result<AuthPrincipal, A2AError> {
        self.validate_context(context)?;

        match Credential::matching(&self.credentials, &context.credential) {
            Some(credential) => Ok(AuthPrincipal::new(
                credential.principal_id().to_string(),
                "bearer".to_string(),
            )),
            None => Err(A2AError::Internal(
                "Invalid authentication token".to_string(),
            )),
        }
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

/// HTTP context extractor for Bearer tokens
#[derive(Clone)]
pub struct BearerTokenExtractor;

#[async_trait]
impl AuthContextExtractor for BearerTokenExtractor {
    #[cfg(feature = "http-server")]
    async fn extract_from_headers(&self, headers: &HeaderMap) -> Option<AuthContext> {
        headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|h| h.to_str().ok())
            .and_then(|auth| {
                let parts: Vec<&str> = auth.splitn(2, ' ').collect();
                if parts.len() == 2 && parts[0].to_lowercase() == "bearer" {
                    Some(AuthContext::new("bearer".to_string(), parts[1].to_string()))
                } else {
                    None
                }
            })
    }

    #[cfg(not(feature = "http-server"))]
    async fn extract_from_headers(&self, headers: &HeaderMap) -> Option<AuthContext> {
        headers
            .get("authorization")
            .or_else(|| headers.get("Authorization"))
            .and_then(|auth| {
                let parts: Vec<&str> = auth.splitn(2, ' ').collect();
                if parts.len() == 2 && parts[0].to_lowercase() == "bearer" {
                    Some(AuthContext::new("bearer".to_string(), parts[1].to_string()))
                } else {
                    None
                }
            })
    }

    async fn extract_from_query(&self, _params: &HashMap<String, String>) -> Option<AuthContext> {
        // Bearer tokens are not typically passed in query parameters
        None
    }

    async fn extract_from_cookies(&self, _cookies: &str) -> Option<AuthContext> {
        // Bearer tokens are not typically passed in cookies
        None
    }
}

/// API Key authenticator
#[derive(Clone)]
pub struct ApiKeyAuthenticator {
    /// The accepted API keys, each naming the principal id it authenticates as
    credentials: Vec<Credential>,
    /// The security scheme configuration
    scheme: SecurityScheme,
}

impl ApiKeyAuthenticator {
    /// Create a new API key authenticator, accepting each credential as the
    /// principal id it names.
    pub fn new(credentials: Vec<Credential>, location: String, name: String) -> Self {
        Self {
            credentials,
            scheme: SecurityScheme::api_key(
                name,
                location,
                Some("API key authentication".to_string()),
            ),
        }
    }

    /// Create for header-based API key
    pub fn header(credentials: Vec<Credential>, header_name: String) -> Self {
        Self::new(credentials, "header".to_string(), header_name)
    }

    /// Create for query parameter-based API key
    ///
    /// A key in a URL ends up in access logs, proxies' among them, and in whatever
    /// else keeps URLs. Take it in a header if the clients can send one.
    pub fn query(credentials: Vec<Credential>, param_name: String) -> Self {
        Self::new(credentials, "query".to_string(), param_name)
    }

    /// Create for cookie-based API key
    pub fn cookie(credentials: Vec<Credential>, cookie_name: String) -> Self {
        Self::new(credentials, "cookie".to_string(), cookie_name)
    }
}

#[async_trait]
impl Authenticator for ApiKeyAuthenticator {
    async fn authenticate(&self, context: &AuthContext) -> Result<AuthPrincipal, A2AError> {
        self.validate_context(context)?;

        match Credential::matching(&self.credentials, &context.credential) {
            Some(credential) => Ok(AuthPrincipal::new(
                credential.principal_id().to_string(),
                "apikey".to_string(),
            )
            .with_attribute(
                "location".to_string(),
                context
                    .metadata
                    .get("location")
                    .unwrap_or(&String::new())
                    .clone(),
            )),
            None => Err(A2AError::Internal("Invalid API key".to_string())),
        }
    }

    fn security_scheme(&self) -> &SecurityScheme {
        &self.scheme
    }

    fn validate_context(&self, context: &AuthContext) -> Result<(), A2AError> {
        if context.scheme_type != "apikey" {
            return Err(A2AError::Internal(format!(
                "Invalid authentication scheme: expected 'apikey', got '{}'",
                context.scheme_type
            )));
        }
        Ok(())
    }
}

/// API Key context extractor
#[derive(Clone)]
pub struct ApiKeyExtractor {
    location: String,
    name: String,
}

impl ApiKeyExtractor {
    pub fn new(location: String, name: String) -> Self {
        Self { location, name }
    }
}

#[async_trait]
impl AuthContextExtractor for ApiKeyExtractor {
    #[cfg(feature = "http-server")]
    async fn extract_from_headers(&self, headers: &HeaderMap) -> Option<AuthContext> {
        if self.location != "header" {
            return None;
        }

        headers
            .get(axum::http::HeaderName::from_bytes(self.name.as_bytes()).ok()?)
            .and_then(|h| h.to_str().ok())
            .map(|value| {
                AuthContext::new("apikey".to_string(), value.to_string())
                    .with_metadata("location".to_string(), "header".to_string())
                    .with_metadata("name".to_string(), self.name.clone())
            })
    }

    #[cfg(not(feature = "http-server"))]
    async fn extract_from_headers(&self, headers: &HeaderMap) -> Option<AuthContext> {
        if self.location != "header" {
            return None;
        }

        headers.get(&self.name).map(|value| {
            AuthContext::new("apikey".to_string(), value.clone())
                .with_metadata("location".to_string(), "header".to_string())
                .with_metadata("name".to_string(), self.name.clone())
        })
    }

    async fn extract_from_query(&self, params: &HashMap<String, String>) -> Option<AuthContext> {
        if self.location != "query" {
            return None;
        }

        params.get(&self.name).map(|value| {
            AuthContext::new("apikey".to_string(), value.clone())
                .with_metadata("location".to_string(), "query".to_string())
                .with_metadata("name".to_string(), self.name.clone())
        })
    }

    async fn extract_from_cookies(&self, cookies: &str) -> Option<AuthContext> {
        if self.location != "cookie" {
            return None;
        }

        // Simple cookie parsing - in production, use a proper cookie parser
        cookies
            .split(';')
            .map(|cookie| cookie.trim())
            .find_map(|cookie| {
                let parts: Vec<&str> = cookie.splitn(2, '=').collect();
                if parts.len() == 2 && parts[0] == self.name {
                    Some(
                        AuthContext::new("apikey".to_string(), parts[1].to_string())
                            .with_metadata("location".to_string(), "cookie".to_string())
                            .with_metadata("name".to_string(), self.name.clone()),
                    )
                } else {
                    None
                }
            })
    }
}

/// No-op authenticator that allows all requests
#[derive(Clone)]
pub struct NoopAuthenticator {
    scheme: SecurityScheme,
}

impl NoopAuthenticator {
    /// Create a new no-op authenticator
    pub fn new() -> Self {
        Self {
            scheme: SecurityScheme::http(
                "none".to_string(),
                None,
                Some("No authentication required".to_string()),
            ),
        }
    }
}

impl Default for NoopAuthenticator {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Authenticator for NoopAuthenticator {
    async fn authenticate(&self, _context: &AuthContext) -> Result<AuthPrincipal, A2AError> {
        Ok(AuthPrincipal::new(
            "anonymous".to_string(),
            "none".to_string(),
        ))
    }

    fn security_scheme(&self) -> &SecurityScheme {
        &self.scheme
    }

    fn validate_context(&self, _context: &AuthContext) -> Result<(), A2AError> {
        // No validation needed for no-op
        Ok(())
    }
}

#[cfg(feature = "http-server")]
mod http_auth {
    use super::*;

    use crate::domain::core::agent::security_scheme::Scheme;

    /// Authentication middleware state
    #[derive(Clone)]
    pub struct AuthState {
        /// The authenticator to use
        authenticator: Arc<dyn Authenticator>,
        /// Context extractors
        extractors: Vec<Arc<dyn AuthContextExtractor>>,
        /// Whether the credential is a query parameter. Nothing is looked for in a
        /// URL otherwise, an OAuth2 token included.
        in_query: bool,
    }

    impl AuthState {
        /// Create a new authentication state, reading credentials the way the
        /// authenticator's own security scheme says they arrive.
        pub fn new(authenticator: impl Authenticator + 'static) -> Self {
            let scheme = authenticator.security_scheme();
            let extractors = extractors_for(scheme);
            let in_query = matches!(
                &scheme.scheme,
                Some(Scheme::ApiKeySecurityScheme(api_key)) if api_key.location == "query"
            );
            Self {
                authenticator: Arc::new(authenticator),
                extractors,
                in_query,
            }
        }

        /// What a request presents: whatever the first extractor to find something
        /// has found. The rest are not consulted.
        async fn presented(&self, headers: &HeaderMap, uri: &Uri) -> Option<AuthContext> {
            let params = match self.in_query {
                true => Query::<HashMap<String, String>>::try_from_uri(uri).ok(),
                false => None,
            };
            for extractor in &self.extractors {
                if let Some(context) = extractor.extract_from_headers(headers).await {
                    return Some(context);
                }
                for cookies in headers.get_all(header::COOKIE) {
                    if let Ok(cookies) = cookies.to_str()
                        && let Some(context) = extractor.extract_from_cookies(cookies).await
                    {
                        return Some(context);
                    }
                }
                if let Some(Query(params)) = &params
                    && let Some(context) = extractor.extract_from_query(params).await
                {
                    return Some(context);
                }
            }
            None
        }
    }

    /// Reads `Authorization: <scheme> <credentials>` for the scheme it is given, and
    /// calls them by its name in lower case.
    struct HttpSchemeExtractor(String);

    #[async_trait]
    impl AuthContextExtractor for HttpSchemeExtractor {
        async fn extract_from_headers(&self, headers: &HeaderMap) -> Option<AuthContext> {
            let scheme = self.0.to_lowercase();
            // What `NoopAuthenticator` asks for, which everyone has.
            if scheme == "none" {
                return Some(AuthContext::new(scheme, String::new()));
            }
            let authorization = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
            let (presented, credentials) = authorization.split_once(' ')?;
            presented
                .eq_ignore_ascii_case(&scheme)
                .then(|| AuthContext::new(scheme, credentials.to_string()))
        }

        async fn extract_from_query(&self, _: &HashMap<String, String>) -> Option<AuthContext> {
            None
        }

        async fn extract_from_cookies(&self, _: &str) -> Option<AuthContext> {
            None
        }
    }

    /// The extractor that reads the credential `scheme` describes.
    ///
    /// Derived rather than assumed, and that is the whole of it: every
    /// [`Authenticator`] declares its scheme — `security_scheme()` is required
    /// by the port, and the same value goes on the agent card — and every one
    /// of them refuses a context labelled with any other scheme. Hard-coding
    /// [`BearerTokenExtractor`] here therefore made three of the five
    /// authenticators unreachable: an API key, an OAuth2 access token and an
    /// OIDC ID token were each extracted as `bearer` and then refused by the
    /// authenticator that had just been wired up to accept them, so a server
    /// configured with one answered 401 to every request — the valid
    /// credentials included. Only `bearer` and JWT worked, because those are
    /// the two that expect what the bearer extractor produces.
    ///
    /// What the card advertises is now what the server reads.
    fn extractors_for(scheme: &SecurityScheme) -> Vec<Arc<dyn AuthContextExtractor>> {
        match &scheme.scheme {
            Some(Scheme::ApiKeySecurityScheme(api_key)) => vec![Arc::new(ApiKeyExtractor::new(
                api_key.location.clone(),
                api_key.name.clone(),
            ))],
            // An OAuth2 access token and an OIDC ID token both arrive in an
            // `Authorization: Bearer` header and are both labelled `oauth2` —
            // which is what `OpenIdConnectAuthenticator::validate_context`
            // already accepts alongside its own name.
            #[cfg(feature = "auth")]
            Some(Scheme::Oauth2SecurityScheme(_) | Scheme::OpenIdConnectSecurityScheme(_)) => {
                vec![Arc::new(crate::adapter::auth::OAuth2Extractor)]
            }
            // Bearer, JWT in a bearer header, and whatever scheme an embedder's
            // own authenticator takes. One that declares some other scheme and
            // reads a bearer token all the same still gets it.
            Some(Scheme::HttpAuthSecurityScheme(http)) => vec![
                Arc::new(HttpSchemeExtractor(http.scheme.clone())),
                Arc::new(BearerTokenExtractor),
            ],
            // mTLS — where the credential is not in a header this middleware
            // reads at all — and any scheme added later.
            _ => vec![Arc::new(BearerTokenExtractor)],
        }
    }

    /// What a refusal says to present, in the terms of `scheme`. HTTP requires a 401
    /// to have such a challenge (RFC 9110 §15.5.2).
    fn challenge(scheme: &SecurityScheme, was_presented: bool) -> HeaderValue {
        let named = match &scheme.scheme {
            // No name is registered for this one.
            Some(Scheme::ApiKeySecurityScheme(_)) => "ApiKey",
            Some(Scheme::HttpAuthSecurityScheme(http)) => http.scheme.as_str(),
            _ => "Bearer",
        };
        let challenge = if !named.eq_ignore_ascii_case("bearer") {
            HeaderValue::try_from(format!("{named} realm=\"a2a\"")).ok()
        } else if was_presented {
            // The client is not to try it again (RFC 6750 §3.1).
            Some(HeaderValue::from_static(
                r#"Bearer realm="a2a", error="invalid_token""#,
            ))
        } else {
            None
        };
        challenge.unwrap_or(HeaderValue::from_static(r#"Bearer realm="a2a""#))
    }

    /// Authentication middleware for Axum.
    ///
    /// On success the [`AuthPrincipal`] is inserted into the request extensions,
    /// which is how it reaches the transport adapter and from there the message
    /// handler. Dropping it here is what made every caller look identical to a
    /// handler keeping per-caller state.
    pub async fn http_auth_middleware(
        State(state): State<AuthState>,
        mut req: Request<axum::body::Body>,
        next: Next,
    ) -> Response {
        let presented = state.presented(req.headers(), req.uri()).await;
        if let Some(context) = &presented {
            match state.authenticator.authenticate(context).await {
                Ok(principal) => {
                    req.extensions_mut().insert(principal);
                    return next.run(req).await;
                }
                // The client is not told why. It may be the authorization server
                // that did not answer, and only the operator can do something
                // about that.
                Err(_error) => {
                    #[cfg(feature = "tracing")]
                    tracing::warn!(error = %_error, "refused the credentials of a request");
                }
            }
        }

        // Credentials were presented and rejected, or none were presented at all.
        // Both are 401.
        let scheme = state.authenticator.security_scheme();
        let challenge = challenge(scheme, presented.is_some());
        let headers = [(header::WWW_AUTHENTICATE, challenge)];
        (StatusCode::UNAUTHORIZED, headers).into_response()
    }

    /// Helper function to apply authentication middleware to a router
    pub fn with_auth<R>(router: R, authenticator: impl Authenticator + 'static) -> axum::Router
    where
        R: Into<axum::Router>,
    {
        let auth_state = AuthState::new(authenticator);
        let router = router.into();

        router.layer(axum::middleware::from_fn_with_state(
            auth_state,
            http_auth_middleware,
        ))
    }
}

#[cfg(feature = "http-server")]
pub use http_auth::with_auth;

#[cfg(test)]
mod tests {
    use super::*;

    fn presenting(scheme: &str, credential: &str) -> AuthContext {
        AuthContext::new(scheme.to_string(), credential.to_string())
    }

    #[tokio::test]
    async fn a_bearer_token_authenticates_as_its_principal_id() {
        let authenticator = BearerTokenAuthenticator::new(vec![
            Credential::new("alice", "alice-token").unwrap(),
            Credential::new("bob", "bob-token").unwrap(),
        ]);

        let alice = authenticator
            .authenticate(&presenting("bearer", "alice-token"))
            .await
            .unwrap();
        assert_eq!(alice.id, "alice");
        assert_ne!(alice.id, "alice-token", "the secret must not be the id");

        let bob = authenticator
            .authenticate(&presenting("bearer", "bob-token"))
            .await
            .unwrap();
        assert_eq!(bob.id, "bob");

        assert!(
            authenticator
                .authenticate(&presenting("bearer", "wrong-token"))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn an_api_key_authenticates_as_its_principal_id() {
        let authenticator = ApiKeyAuthenticator::header(
            vec![
                Credential::new("alice", "k-alice").unwrap(),
                Credential::new("bob", "k-bob").unwrap(),
            ],
            "X-API-Key".to_string(),
        );

        let alice = authenticator
            .authenticate(&presenting("apikey", "k-alice"))
            .await
            .unwrap();
        assert_eq!(alice.id, "alice");
        assert_ne!(alice.id, "k-alice", "the key must not be the id");

        let bob = authenticator
            .authenticate(&presenting("apikey", "k-bob"))
            .await
            .unwrap();
        assert_eq!(bob.id, "bob");

        assert!(
            authenticator
                .authenticate(&presenting("apikey", "wrong-key"))
                .await
                .is_err()
        );
    }

    /// Two secrets under one principal id: configure both during a rotation
    /// and contexts owned by the principal survive it.
    #[tokio::test]
    async fn two_secrets_may_name_one_principal() {
        let authenticator = BearerTokenAuthenticator::new(vec![
            Credential::new("alice", "old-token").unwrap(),
            Credential::new("alice", "new-token").unwrap(),
        ]);

        for secret in ["old-token", "new-token"] {
            let principal = authenticator
                .authenticate(&presenting("bearer", secret))
                .await
                .unwrap();
            assert_eq!(principal.id, "alice");
        }
    }

    /// A token that happens to spell a reserved name is still an ordinary
    /// secret, and the configured label is the id.
    #[tokio::test]
    async fn a_secret_does_not_choose_the_principal_id() {
        let authenticator = BearerTokenAuthenticator::new(vec![
            Credential::new("client", "korps.open-jobs").unwrap(),
        ]);

        let principal = authenticator
            .authenticate(&presenting("bearer", "korps.open-jobs"))
            .await
            .unwrap();
        assert_eq!(principal.id, "client");
        assert_ne!(principal.id, "korps.open-jobs");
    }

    #[test]
    fn credential_refuses_an_empty_or_self_naming_value() {
        assert!(Credential::new("alice", "").is_err());
        assert!(Credential::new("", "alice-token").is_err());
        assert!(Credential::new("same", "same").is_err());
        assert!(Credential::new("alice", "alice-token").is_ok());
    }

    #[test]
    fn credential_debug_redacts_the_secret() {
        let credential = Credential::new("alice", "s3cret-token").unwrap();
        assert_eq!(credential.principal_id(), "alice");

        let rendered = format!("{credential:?}");
        assert!(
            !rendered.contains("s3cret-token"),
            "token leaked: {rendered}"
        );
        assert!(rendered.contains("alice"), "{rendered}");
        assert!(rendered.contains("redacted"), "{rendered}");
    }
}
