//! The wire mapping both client adapters need.
//!
//! ConnectRPC's `HttpClient` and the JSON-RPC `JsonRpcClient` speak the same
//! generated messages: they receive one [`StreamResponse`] union on a
//! subscription, to map to the protocol-neutral [`StreamItem`] the
//! [`Transport`](crate::port::Transport) port yields, and they send one
//! `ListTasksRequest`. Keeping both mappings here is what keeps the two clients
//! agreeing.

use crate::domain::generated::{StreamResponse, stream_response};
use crate::port::StreamItem;

/// Map a wire [`StreamResponse`] (tag-free field-presence union) onto the
/// protocol-neutral [`StreamItem`]. Returns `None` for an empty/unrecognized
/// payload.
pub fn stream_response_to_item(resp: StreamResponse) -> Option<StreamItem> {
    match resp.payload {
        Some(stream_response::Payload::Task(task)) => Some(StreamItem::Task(*task)),
        Some(stream_response::Payload::StatusUpdate(update)) => {
            Some(StreamItem::StatusUpdate((*update).into()))
        }
        Some(stream_response::Payload::ArtifactUpdate(update)) => {
            Some(StreamItem::ArtifactUpdate((*update).into()))
        }
        _ => None,
    }
}

/// The request that asks for `params`.
///
/// Fails on a parameter that cannot be read, rather than send the rest and
/// return tasks the caller had filtered out.
#[cfg(any(feature = "http-client", feature = "jsonrpc-client"))]
pub(super) fn list_tasks_request(
    params: &crate::domain::ListTasksParams,
) -> Result<crate::domain::generated::ListTasksRequest, crate::domain::A2AError> {
    let since = params.status_since()?;
    Ok(crate::domain::generated::ListTasksRequest {
        context_id: params.context_id.clone().unwrap_or_default(),
        status: ::buffa::EnumValue::from(params.status.unwrap_or_default()),
        page_size: params.page_size,
        page_token: params.page_token.clone().unwrap_or_default(),
        history_length: params.history_length,
        include_artifacts: params.include_artifacts,
        status_timestamp_after: since
            .map(|since| ::buffa_types::google::protobuf::Timestamp {
                seconds: since.timestamp(),
                nanos: since.timestamp_subsec_nanos() as i32,
                ..Default::default()
            })
            .into(),
        ..Default::default()
    })
}

#[cfg(all(test, any(feature = "http-client", feature = "jsonrpc-client")))]
mod tests {
    use super::*;
    use crate::domain::{A2AError, ListTasksParams};

    /// Both clients left the filter out when they could not read it, and
    /// returned every task as if that had been the question.
    #[test]
    fn a_time_filter_is_sent_or_refused_and_never_dropped() {
        let since = |text: &str| ListTasksParams {
            status_timestamp_after: Some(text.to_string()),
            ..Default::default()
        };

        let request = list_tasks_request(&since("2026-12-25T09:30:00.25+01:00")).unwrap();
        let sent = request.status_timestamp_after.as_option().unwrap();
        assert_eq!((sent.seconds, sent.nanos), (1_798_187_400, 250_000_000));

        assert!(matches!(
            list_tasks_request(&since("yesterday")),
            Err(A2AError::ValidationError { .. })
        ));
        assert!(
            list_tasks_request(&ListTasksParams::default())
                .unwrap()
                .status_timestamp_after
                .is_unset()
        );
    }
}
