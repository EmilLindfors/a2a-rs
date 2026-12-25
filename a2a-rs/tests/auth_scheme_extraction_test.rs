//! The middleware reads the credential the authenticator says it takes.
//!
//! An `Authenticator` declares a security scheme — the port requires
//! `security_scheme()`, and the same value is what goes on the agent card — and
//! then refuses any context labelled with a different one. The middleware used
//! to extract with a hard-coded `BearerTokenExtractor` regardless, so three of
//! the five authenticators could not be reached through `with_auth` at all:
//! an API key, an OAuth2 access token and an OIDC ID token were each extracted
//! as `bearer` and refused by the authenticator that had just been configured
//! to accept them. A server wired that way answered 401 to every request,
//! valid credentials included, and looked from the outside exactly like a
//! client sending the wrong token.
//!
//! Each test here is the pair that catches it: the right credential is
//! accepted *and* a plausible wrong one is refused. Either alone passes on a
//! server that refuses everybody.

#![cfg(all(feature = "jsonrpc-server", feature = "http-server"))]

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{
    Request, Response, StatusCode,
    header::{CONTENT_TYPE, WWW_AUTHENTICATE},
};
use serde_json::json;
use tower::ServiceExt;

use a2a_rs::adapter::streaming::InMemoryStreamingHandler;
use a2a_rs::adapter::{
    ApiKeyAuthenticator, BearerTokenAuthenticator, Credential, InMemoryTaskStorage, JsonRpcAdapter,
    NoopAuthenticator, SimpleAgentInfo, jsonrpc_router, with_auth,
};
use a2a_rs::domain::{A2AError, Message, SecurityScheme, Task, TaskState, TaskStatus};
use a2a_rs::port::{
    AsyncMessageHandler, AuthContext, AuthPrincipal, Authenticator, RequestContext,
};

/// Records the caller of every call that reached it, so a test can tell "the
/// request was authenticated" from "the request was refused".
#[derive(Clone, Default)]
struct RecordingHandler {
    callers: Arc<Mutex<Vec<Option<String>>>>,
}

impl RecordingHandler {
    fn callers(&self) -> Vec<Option<String>> {
        self.callers.lock().expect("not poisoned").clone()
    }
}

#[async_trait]
impl AsyncMessageHandler for RecordingHandler {
    async fn process_message(
        &self,
        task_id: &str,
        _message: &Message,
        ctx: &RequestContext,
    ) -> Result<Task, A2AError> {
        self.callers
            .lock()
            .expect("not poisoned")
            .push(ctx.caller().principal().map(str::to_string));
        Ok(Task::builder()
            .id(task_id.to_string())
            .context_id("ctx-1".to_string())
            .status(TaskStatus::new(TaskState::Completed, None))
            .build())
    }
}

/// A router serving `handler` behind `authenticator`.
fn served(handler: RecordingHandler, authenticator: impl Authenticator + 'static) -> axum::Router {
    let storage = InMemoryTaskStorage::new();
    let adapter = Arc::new(
        JsonRpcAdapter::new(
            handler,
            storage.clone(),
            storage,
            SimpleAgentInfo::new("scheme-test".to_string(), "http://localhost".to_string()),
        )
        .with_streaming_handler(InMemoryStreamingHandler::new()),
    );
    with_auth(jsonrpc_router(adapter), authenticator)
}

/// A `SendMessage` carrying the given headers.
fn post(headers: &[(&str, &str)]) -> Request<Body> {
    post_to("/", headers)
}

fn post_to(uri: &str, headers: &[(&str, &str)]) -> Request<Body> {
    let body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "SendMessage",
        "params": {
            "message": {
                "messageId": "m1",
                "taskId": "t1",
                "contextId": "ctx-1",
                "role": "ROLE_USER",
                "parts": [{ "text": "hello" }],
            }
        }
    });
    let mut req = Request::post(uri).header(CONTENT_TYPE, "application/json");
    for (name, value) in headers {
        req = req.header(*name, *value);
    }
    req.body(Body::from(body.to_string())).expect("request")
}

/// What a server behind `authenticator` answers a request to `uri` with, and whom
/// it took the caller for.
async fn answer(
    authenticator: impl Authenticator + 'static,
    uri: &str,
    headers: &[(&str, &str)],
) -> (Response<Body>, Vec<Option<String>>) {
    let handler = RecordingHandler::default();
    let app = served(handler.clone(), authenticator);
    let response = app.oneshot(post_to(uri, headers)).await;
    (response.expect("router responds"), handler.callers())
}

// --- API key -----------------------------------------------------------------

/// The header the config names is the header that is read. This is the case
/// that was impossible before: the key never left `X-API-Key`, and the
/// `Authorization` header the middleware did read was empty.
#[tokio::test]
async fn an_api_key_in_its_own_header_authenticates() {
    let handler = RecordingHandler::default();
    let app = served(
        handler.clone(),
        ApiKeyAuthenticator::header(
            vec![Credential::new("alice", "k-alice").unwrap()],
            "X-API-Key".to_string(),
        ),
    );

    let response = app
        .oneshot(post(&[("x-api-key", "k-alice")]))
        .await
        .expect("router responds");

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        handler.callers(),
        vec![Some("alice".to_string())],
        "the key the middleware accepted has to reach the handler as the caller"
    );
}

/// And a wrong key in the right header is still refused, so the test above is
/// about the credential rather than about a server that accepts anything.
#[tokio::test]
async fn a_wrong_api_key_is_refused() {
    let handler = RecordingHandler::default();
    let app = served(
        handler.clone(),
        ApiKeyAuthenticator::header(
            vec![Credential::new("alice", "k-alice").unwrap()],
            "X-API-Key".to_string(),
        ),
    );

    let response = app
        .oneshot(post(&[("x-api-key", "k-mallory")]))
        .await
        .expect("router responds");

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert!(
        handler.callers().is_empty(),
        "the call must not be dispatched"
    );
}

/// An API key server does not accept a bearer token that happens to hold the
/// key. The scheme is part of the credential, not decoration.
#[tokio::test]
async fn an_api_key_server_refuses_a_bearer_token() {
    let handler = RecordingHandler::default();
    let app = served(
        handler.clone(),
        ApiKeyAuthenticator::header(
            vec![Credential::new("alice", "k-alice").unwrap()],
            "X-API-Key".to_string(),
        ),
    );

    let response = app
        .oneshot(post(&[("authorization", "Bearer k-alice")]))
        .await
        .expect("router responds");

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert!(
        handler.callers().is_empty(),
        "the call must not be dispatched"
    );
}

/// The card names one of three places for a key, and that is where the server
/// looks. A key in another place is not a key.
#[tokio::test]
async fn an_api_key_is_read_where_the_card_says_it_is() {
    let keys = || vec![Credential::new("alice", "k alice").unwrap()];
    let name = || "key".to_string();
    let in_header = ("/", vec![("key", "k alice")]);
    let in_cookie = ("/", vec![("cookie", "a=b"), ("cookie", "c=d; key=k alice")]);
    let in_query = ("/?a=b&key=k%20alice", vec![]);
    let places = [&in_header, &in_cookie, &in_query];

    for read in 0..places.len() {
        for (sent, (uri, headers)) in places.iter().enumerate() {
            let authenticator = match read {
                0 => ApiKeyAuthenticator::header(keys(), name()),
                1 => ApiKeyAuthenticator::cookie(keys(), name()),
                _ => ApiKeyAuthenticator::query(keys(), name()),
            };
            let (response, callers) = answer(authenticator, uri, headers).await;
            let (status, caller) = if read == sent {
                (StatusCode::OK, vec![Some("alice".to_string())])
            } else {
                (StatusCode::UNAUTHORIZED, vec![])
            };
            assert_eq!(response.status(), status, "{read} {sent}");
            assert_eq!(callers, caller, "{read} {sent}");
        }
    }

    let wrong = [("cookie", "key=k-mallory")];
    let (response, _) = answer(ApiKeyAuthenticator::cookie(keys(), name()), "/", &wrong).await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let query = ApiKeyAuthenticator::query(keys(), name());
    let (response, _) = answer(query, "/?key=k-mallory", &[]).await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

// --- other HTTP schemes ------------------------------------------------------

/// An embedder's own authenticator, for HTTP Basic.
struct Basic(SecurityScheme);

#[async_trait]
impl Authenticator for Basic {
    async fn authenticate(&self, context: &AuthContext) -> Result<AuthPrincipal, A2AError> {
        self.validate_context(context)?;
        match context.credential.as_str() {
            "YWxpY2U6c2VjcmV0" => Ok(AuthPrincipal::new("alice".into(), "basic".into())),
            _ => Err(A2AError::Internal("who is that?".to_string())),
        }
    }

    fn security_scheme(&self) -> &SecurityScheme {
        &self.0
    }

    fn validate_context(&self, context: &AuthContext) -> Result<(), A2AError> {
        match context.scheme_type.as_str() {
            "basic" => Ok(()),
            other => Err(A2AError::Internal(format!("{other} is not basic"))),
        }
    }
}

/// `Authorization` says which scheme its credentials are for, and the server reads
/// the one it asks for.
#[tokio::test]
async fn an_http_scheme_is_read_whichever_it_is() {
    for (header, status) in [
        ("Basic YWxpY2U6c2VjcmV0", StatusCode::OK),
        ("basic YWxpY2U6c2VjcmV0", StatusCode::OK),
        ("Basic bm9ib2R5", StatusCode::UNAUTHORIZED),
        ("Bearer YWxpY2U6c2VjcmV0", StatusCode::UNAUTHORIZED),
    ] {
        let basic = Basic(SecurityScheme::http("Basic".to_string(), None, None));
        let (response, _) = answer(basic, "/", &[("authorization", header)]).await;
        assert_eq!(response.status(), status, "{header}");
    }
}

/// Nothing is asked for, so nothing has to be presented.
#[tokio::test]
async fn an_authenticator_that_allows_everyone_does() {
    for headers in [&[][..], &[("authorization", "Bearer whatever")]] {
        let (response, callers) = answer(NoopAuthenticator::new(), "/", headers).await;
        assert_eq!(response.status(), StatusCode::OK, "{headers:?}");
        assert_eq!(callers, [Some("anonymous".to_string())]);
    }
}

// --- what a refusal says -----------------------------------------------------

/// HTTP requires a 401 to say what would have been accepted (RFC 9110 §15.5.2), and
/// a client that holds a token is told that this one is of no use any more.
#[tokio::test]
async fn a_refusal_says_what_to_present() {
    let bearer = || BearerTokenAuthenticator::new(vec![Credential::new("a", "t-a").unwrap()]);
    let key = || {
        let keys = vec![Credential::new("a", "k-a").unwrap()];
        ApiKeyAuthenticator::header(keys, "x-api-key".to_string())
    };
    let basic = || Basic(SecurityScheme::http("Basic".to_string(), None, None));

    let challenge = |response: Response<Body>| {
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let challenge = response.headers().get(WWW_AUTHENTICATE);
        challenge.expect("a challenge").to_str().unwrap().to_owned()
    };
    let (response, _) = answer(bearer(), "/", &[]).await;
    assert_eq!(challenge(response), r#"Bearer realm="a2a""#);
    let (response, _) = answer(bearer(), "/", &[("authorization", "Bearer no")]).await;
    assert_eq!(
        challenge(response),
        r#"Bearer realm="a2a", error="invalid_token""#
    );
    for headers in [&[][..], &[("x-api-key", "no")]] {
        let (response, _) = answer(key(), "/", headers).await;
        assert_eq!(challenge(response), r#"ApiKey realm="a2a""#);
    }
    let (response, _) = answer(basic(), "/", &[]).await;
    assert_eq!(challenge(response), r#"Basic realm="a2a""#);
}

// --- bearer ------------------------------------------------------------------

/// The scheme that always worked, kept working: deriving the extractor must
/// not have moved the case everyone is already deployed on.
#[tokio::test]
async fn a_bearer_token_still_authenticates() {
    let handler = RecordingHandler::default();
    let app = served(
        handler.clone(),
        BearerTokenAuthenticator::new(vec![Credential::new("alice", "t-alice").unwrap()]),
    );

    let response = app
        .oneshot(post(&[("authorization", "Bearer t-alice")]))
        .await
        .expect("router responds");

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(handler.callers(), vec![Some("alice".to_string())]);
}

// --- OAuth2 ------------------------------------------------------------------

/// An OAuth2 access token reaches an `OAuth2Authenticator`.
///
/// `with_valid_tokens` stands in for an authorization server, which is what it
/// is for: what is under test is the extraction, not the introspection.
#[cfg(feature = "auth")]
#[tokio::test]
async fn an_oauth2_access_token_authenticates() {
    use a2a_rs::adapter::OAuth2Authenticator;
    use oauth2::{ClientId, ClientSecret, TokenUrl};

    let handler = RecordingHandler::default();
    let authenticator = OAuth2Authenticator::new_client_credentials(
        ClientId::new("client".to_string()),
        ClientSecret::new("secret".to_string()),
        TokenUrl::new("https://issuer.example.com/token".to_string()).expect("valid URL"),
        Default::default(),
    )
    .with_valid_tokens(vec![Credential::new("alice", "access-alice").unwrap()]);
    let app = served(handler.clone(), authenticator);

    let response = app
        .oneshot(post(&[("authorization", "Bearer access-alice")]))
        .await
        .expect("router responds");

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        handler.callers(),
        vec![Some("alice".to_string())],
        "an OAuth2 server with no introspection reports the configured principal id"
    );
}

/// A token in a URL is a token in every access log, so it is not looked for there
/// (RFC 6750 §2.3).
#[cfg(feature = "auth")]
#[tokio::test]
async fn an_oauth2_access_token_is_not_read_from_the_url() {
    use a2a_rs::adapter::OAuth2Authenticator;
    use oauth2::{ClientId, ClientSecret, TokenUrl};

    let authenticator = OAuth2Authenticator::new_client_credentials(
        ClientId::new("client".to_string()),
        ClientSecret::new("secret".to_string()),
        TokenUrl::new("https://issuer.example.com/token".to_string()).expect("valid URL"),
        Default::default(),
    )
    .with_valid_tokens(vec![Credential::new("alice", "access-alice").unwrap()]);
    let (response, callers) = answer(authenticator, "/?access_token=access-alice", &[]).await;

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert!(callers.is_empty());
}

/// And an unknown access token is refused, so the test above is about the
/// token rather than about a server that lets everyone in.
#[cfg(feature = "auth")]
#[tokio::test]
async fn an_unknown_oauth2_access_token_is_refused() {
    use a2a_rs::adapter::OAuth2Authenticator;
    use oauth2::{ClientId, ClientSecret, TokenUrl};

    let handler = RecordingHandler::default();
    let authenticator = OAuth2Authenticator::new_client_credentials(
        ClientId::new("client".to_string()),
        ClientSecret::new("secret".to_string()),
        TokenUrl::new("https://issuer.example.com/token".to_string()).expect("valid URL"),
        Default::default(),
    )
    .with_valid_tokens(vec![Credential::new("alice", "access-alice").unwrap()]);
    let app = served(handler.clone(), authenticator);

    let response = app
        .oneshot(post(&[("authorization", "Bearer access-mallory")]))
        .await
        .expect("router responds");

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert!(
        handler.callers().is_empty(),
        "the call must not be dispatched"
    );
}
