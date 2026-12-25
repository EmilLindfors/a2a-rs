//! An agent that cannot ask who is calling refuses everybody. The client is told no
//! more than that, so the reason has to be in the log.
//!
//! The only test of its file: `tracing` remembers for each call site whether anyone
//! is listening, and a test on another thread can have it remember that nobody is.

#![cfg(all(feature = "auth", feature = "http-server", feature = "tracing"))]

use std::io::Read;
use std::sync::Arc;

use a2a_rs::adapter::{OAuth2Authenticator, with_auth};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::{Router, routing};
use oauth2::{ClientId, ClientSecret, IntrospectionUrl, TokenUrl};
use tower::ServiceExt;

#[tokio::test]
async fn an_authorization_server_that_is_down_is_in_the_log() {
    let down = || async { (StatusCode::BAD_GATEWAY, "try again later") };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let issuer = format!("http://{}", listener.local_addr().unwrap());
    let server = Router::new().route("/introspect", routing::post(down));
    tokio::spawn(async move { axum::serve(listener, server).await.unwrap() });

    let authenticator = OAuth2Authenticator::new_client_credentials(
        ClientId::new("agent".to_string()),
        ClientSecret::new("agent-secret".to_string()),
        TokenUrl::new(format!("{issuer}/token")).unwrap(),
        Default::default(),
    )
    .with_introspection(IntrospectionUrl::new(format!("{issuer}/introspect")).unwrap())
    .unwrap();
    let agent = Router::new().route("/", routing::get(|| async { "come in" }));
    let agent = with_auth(agent, authenticator);

    let (mut log, writer) = std::io::pipe().unwrap();
    let writer = tracing_subscriber::fmt().with_writer(Arc::new(writer));
    let logging = tracing::subscriber::set_default(writer.finish());
    let request = Request::get("/").header("authorization", "Bearer live-token");
    let request = request.body(Body::empty()).unwrap();
    let response = agent.oneshot(request).await.unwrap();
    drop(logging);

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let mut said = String::new();
    log.read_to_string(&mut said).unwrap();
    assert!(said.contains("502"), "{said}");
    for secret in ["live-token", "agent-secret"] {
        assert!(!said.contains(secret), "{said}");
    }
}
