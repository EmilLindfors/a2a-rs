//! A client that resumes a stream the event log no longer covers has missed
//! updates, and the log says so. It says so of nobody else.
//!
//! The only test of its file, for the reason given in `auth_refusal_log_test.rs`.

#![cfg(all(feature = "server", feature = "tracing"))]

use std::io::Read;
use std::sync::Arc;

use a2a_rs::adapter::InMemoryStreamingHandler;
use a2a_rs::port::AsyncStreamingHandler;

#[tokio::test]
async fn only_a_client_that_missed_something_is_in_the_log() {
    let streaming = InMemoryStreamingHandler::new();
    let (mut log, writer) = std::io::pipe().unwrap();
    let writer = tracing_subscriber::fmt().with_writer(Arc::new(writer));
    let logging = tracing::subscriber::set_default(writer.finish());

    // The first subscription to a task, and the one every message is sent with.
    let _new = streaming.combined_update_stream("new", None).await.unwrap();
    // This process has never heard of the task, so event 7 is gone.
    let _back = streaming
        .combined_update_stream("resumed", Some(7))
        .await
        .unwrap();
    drop(logging);

    let mut said = String::new();
    log.read_to_string(&mut said).unwrap();
    assert!(said.contains("resumed"), "{said}");
    assert!(!said.contains("new"), "{said}");
}
