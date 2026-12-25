//! The `A2AError` ⇄ `ConnectError` mapping for the ConnectRPC and gRPC bindings.
//!
//! Both have the same sixteen error codes and A2A has its own numbered set, and
//! no table from one to the other is invertible: the specification makes six of
//! the nine A2A errors a `FailedPrecondition`. So the A2A code does not
//! round-trip through the Connect code at all. The server attaches the same
//! JSON-RPC error object the JSON-RPC binding would have sent — code, message,
//! typed details — as a Connect error detail, and the client reads it back
//! through the JSON-RPC table. The Connect code is kept as the transport-level
//! category, for a client that is not ours.
//!
//! gRPC has no place for JSON in a detail. What the specification has a server
//! say there is Google's `ErrorInfo`, which names the error by its reason, so
//! that goes along too, and is what a client reads when it is all there is.
//!
//! One module for both directions, for the reason `jsonrpc_wire` is one: two
//! tables kept in step by hand are the bug this replaces.

use connectrpc::{ConnectError, ErrorCode};

use super::google_rpc;
use super::jsonrpc_wire::{JsonRpcError, a2a_to_jsonrpc, error_code, jsonrpc_to_a2a};
use crate::domain::error_details::{A2A_DOMAIN, DOMAIN};
use crate::domain::{A2AError, ErrorDetail};

/// The `type` of the Connect error detail carrying the A2A error object.
///
/// Connect names a detail by its protobuf message type. A2A's JSON-RPC error
/// is not a protobuf message, so this is a name in this crate's own namespace;
/// the detail's `debug` field carries the object as JSON and `value` is absent.
pub const A2A_ERROR_DETAIL_TYPE: &str = "a2a_rs.JsonRpcError";

/// The Connect category for an A2A error code.
///
/// For the protocol's own errors this is the specification's gRPC column (§5.4),
/// and the HTTP status that Connect gives each category is its HTTP column. So
/// the HTTP+JSON binding reads its statuses here too.
///
/// This is what a client that does not read the detail sees. It is lossy on
/// purpose and never read back by our own client when the detail is present.
pub fn connect_code(a2a_code: i32) -> ErrorCode {
    match a2a_code {
        error_code::TASK_NOT_FOUND => ErrorCode::NotFound,
        error_code::PARSE_ERROR
        | error_code::INVALID_REQUEST
        | error_code::INVALID_PARAMS
        | error_code::CONTENT_TYPE_NOT_SUPPORTED => ErrorCode::InvalidArgument,
        error_code::TASK_NOT_CANCELABLE
        | error_code::PUSH_NOTIFICATION_NOT_SUPPORTED
        | error_code::UNSUPPORTED_OPERATION
        | error_code::EXTENDED_CARD_NOT_CONFIGURED
        | error_code::EXTENSION_SUPPORT_REQUIRED
        | error_code::VERSION_NOT_SUPPORTED => ErrorCode::FailedPrecondition,
        error_code::METHOD_NOT_FOUND => ErrorCode::Unimplemented,
        error_code::VERSION_CONFLICT => ErrorCode::Aborted,
        // A context owned by someone else is a refusal, not a fault. As
        // `Internal` it reads as a server bug and invites a retry that will be
        // refused again.
        error_code::CONTEXT_ACCESS_DENIED => ErrorCode::PermissionDenied,
        _ => ErrorCode::Internal,
    }
}

/// Map a domain error onto the wire: the Connect category, the A2A error object
/// as a detail, and after it the error's [typed details](A2AError::error_details)
/// as gRPC has them. [`from_connect_error`] reverses this.
pub fn to_connect_error(err: &A2AError) -> ConnectError {
    let wire = a2a_to_jsonrpc(err);
    let detail = connectrpc::error::ErrorDetail {
        type_url: A2A_ERROR_DETAIL_TYPE.to_string(),
        value: None,
        debug: serde_json::to_value(&wire).ok(),
    };
    let mapped = ConnectError::new(connect_code(wire.code), wire.message).with_detail(detail);
    let details = err.error_details();
    details
        .iter()
        .map(google_rpc::encode)
        .fold(mapped, ConnectError::with_detail)
}

/// Map a Connect or gRPC error back onto the domain.
///
/// With the A2A detail present this is exact: the variant the server produced
/// comes back, through [`jsonrpc_to_a2a`]. It is as exact when an `ErrorInfo`
/// names the error, which a gRPC server of any SDK has it do. Without either —
/// a server that says no more, or a transport-level failure the client library
/// raised itself — the Connect code is read as a category and the result is an
/// [`A2AError::JsonRpc`] carrying the nearest spec code.
pub fn from_connect_error(err: ConnectError) -> A2AError {
    if let Some(wire) = a2a_detail(&err) {
        return jsonrpc_to_a2a(&wire);
    }
    let details: Vec<_> = err.details.iter().filter_map(google_rpc::decode).collect();
    let data = (!details.is_empty()).then(|| serde_json::json!(details));
    if let Some(code) = details.iter().find_map(named_code) {
        return jsonrpc_to_a2a(&JsonRpcError {
            code,
            message: err.message.unwrap_or_default(),
            data,
        });
    }
    let code = match err.code {
        ErrorCode::NotFound => error_code::TASK_NOT_FOUND,
        ErrorCode::Unimplemented => error_code::METHOD_NOT_FOUND,
        ErrorCode::InvalidArgument => error_code::INVALID_PARAMS,
        // Six errors share this category. This is the one that says no more than
        // the category does: the request is fine, and not possible here.
        ErrorCode::FailedPrecondition => error_code::UNSUPPORTED_OPERATION,
        ErrorCode::PermissionDenied => error_code::CONTEXT_ACCESS_DENIED,
        _ => error_code::INTERNAL_ERROR,
    };
    A2AError::JsonRpc {
        code,
        message: err.message.unwrap_or_default(),
        data,
    }
}

/// The A2A code of the error a detail names, the inverse of
/// [`A2AError::reason_code`]. A reason in anyone else's domain is not one of
/// ours, whatever it is called.
fn named_code(detail: &ErrorDetail) -> Option<i32> {
    let ErrorDetail::ErrorInfo(info) = detail else {
        return None;
    };
    if ![A2A_DOMAIN, DOMAIN].contains(&info.domain.as_str()) {
        return None;
    }
    Some(match info.reason.as_str() {
        "PARSE_ERROR" => error_code::PARSE_ERROR,
        "INVALID_REQUEST" => error_code::INVALID_REQUEST,
        "INVALID_PARAMS" => error_code::INVALID_PARAMS,
        "METHOD_NOT_FOUND" => error_code::METHOD_NOT_FOUND,
        "INTERNAL_ERROR" | "IO_ERROR" => error_code::INTERNAL_ERROR,
        "TASK_NOT_FOUND" => error_code::TASK_NOT_FOUND,
        "TASK_NOT_CANCELABLE" => error_code::TASK_NOT_CANCELABLE,
        "PUSH_NOTIFICATION_NOT_SUPPORTED" => error_code::PUSH_NOTIFICATION_NOT_SUPPORTED,
        "UNSUPPORTED_OPERATION" => error_code::UNSUPPORTED_OPERATION,
        "CONTENT_TYPE_NOT_SUPPORTED" => error_code::CONTENT_TYPE_NOT_SUPPORTED,
        "INVALID_AGENT_RESPONSE" => error_code::INVALID_AGENT_RESPONSE,
        "EXTENDED_AGENT_CARD_NOT_CONFIGURED" => error_code::EXTENDED_CARD_NOT_CONFIGURED,
        "EXTENSION_SUPPORT_REQUIRED" => error_code::EXTENSION_SUPPORT_REQUIRED,
        "VERSION_NOT_SUPPORTED" => error_code::VERSION_NOT_SUPPORTED,
        "DATABASE_ERROR" => error_code::DATABASE_ERROR,
        "VERSION_CONFLICT" => error_code::VERSION_CONFLICT,
        "CONTEXT_ACCESS_DENIED" => error_code::CONTEXT_ACCESS_DENIED,
        // An agent's own error, which only its number says anything about.
        "JSON_RPC_ERROR" => info.metadata.get("code")?.parse().ok()?,
        _ => return None,
    })
}

/// The A2A error object a Connect error carries, if it is one of ours.
fn a2a_detail(err: &ConnectError) -> Option<JsonRpcError> {
    err.details
        .iter()
        .filter(|d| d.type_url == A2A_ERROR_DETAIL_TYPE)
        .find_map(|d| serde_json::from_value(d.debug.clone()?).ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `err` as gRPC delivers it. A detail is bytes under a type URL there, and
    /// ours, which is JSON, arrives empty.
    fn over_grpc(mut err: ConnectError) -> ConnectError {
        for detail in &mut err.details {
            detail.type_url = format!("type.googleapis.com/{}", detail.type_url);
            detail.value.get_or_insert_default();
            detail.debug = None;
        }
        err
    }

    /// Every variant with a spec code comes back as itself, over Connect and
    /// over gRPC. The message is the error's `Display` text, prefixed, as on the
    /// JSON-RPC wire; what has to survive is the variant, so that is what is
    /// compared. Written as a list rather than a loop over variants so a new
    /// variant that lands in the catch-all shows up as a missing line here.
    #[test]
    fn every_spec_error_round_trips() {
        let cases = vec![
            A2AError::InvalidRequest("r".into()),
            A2AError::InvalidParams("p".into()),
            A2AError::MethodNotFound("m".into()),
            A2AError::Internal("i".into()),
            A2AError::TaskNotFound("t".into()),
            A2AError::TaskNotCancelable("c".into()),
            A2AError::PushNotificationNotSupported,
            A2AError::UnsupportedOperation("u".into()),
            A2AError::ContentTypeNotSupported("ct".into()),
            A2AError::InvalidAgentResponse("a".into()),
            A2AError::AuthenticatedExtendedCardNotConfigured,
            A2AError::ExtensionSupportRequired("e".into()),
            A2AError::VersionNotSupported("v".into()),
            A2AError::DatabaseError("d".into()),
            A2AError::VersionConflict {
                id: "t1".into(),
                expected: 3,
                actual: 4,
            },
            A2AError::ContextAccessDenied {
                context_id: "ctx-9".into(),
            },
            A2AError::JsonRpc {
                code: -32050,
                message: "out of credit".into(),
                data: None,
            },
        ];
        for err in cases {
            let sent = to_connect_error(&err);
            for wire in [sent.clone(), over_grpc(sent)] {
                let back = from_connect_error(wire);
                assert_eq!(
                    back.reason_code(),
                    err.reason_code(),
                    "{err:?} came back as {back:?}"
                );
                assert_eq!(
                    super::super::jsonrpc_wire::a2a_error_code(&back),
                    super::super::jsonrpc_wire::a2a_error_code(&err)
                );
            }
        }
    }

    /// The two variants with structured payloads keep them: the numbers a
    /// conflict names and the context a caller was refused.
    #[test]
    fn structured_payloads_survive() {
        let conflict = A2AError::VersionConflict {
            id: "t1".into(),
            expected: 3,
            actual: 4,
        };
        let denied = A2AError::ContextAccessDenied {
            context_id: "ctx-9".into(),
        };
        for as_delivered in [std::convert::identity, over_grpc] {
            assert!(matches!(
                from_connect_error(as_delivered(to_connect_error(&conflict))),
                A2AError::VersionConflict { id, expected: 3, actual: 4 } if id == "t1"
            ));
            assert!(matches!(
                from_connect_error(as_delivered(to_connect_error(&denied))),
                A2AError::ContextAccessDenied { context_id } if context_id == "ctx-9"
            ));
        }
    }

    /// The two refusals the issue named: a push refusal is not a server fault,
    /// and an unsupported operation is not a missing method. Two refusals of one
    /// category are still told apart.
    #[test]
    fn a_refusal_is_not_an_internal_error() {
        let push = to_connect_error(&A2AError::PushNotificationNotSupported);
        let unsupported = to_connect_error(&A2AError::UnsupportedOperation("no".into()));
        assert_eq!(push.code, ErrorCode::FailedPrecondition);
        assert_eq!(unsupported.code, push.code, "same Connect category");
        assert!(matches!(
            from_connect_error(push),
            A2AError::PushNotificationNotSupported
        ));
        assert!(matches!(
            from_connect_error(unsupported),
            A2AError::UnsupportedOperation(_)
        ));

        let method = to_connect_error(&A2AError::MethodNotFound("no".into()));
        assert_eq!(method.code, ErrorCode::Unimplemented);
        assert!(matches!(
            from_connect_error(method),
            A2AError::MethodNotFound(_)
        ));
    }

    /// §5.4's gRPC and HTTP columns. Connect's own status for a category is the
    /// one the specification has beside it, which is why one table serves both.
    #[test]
    fn the_categories_are_the_specifications() {
        for (code, category, http) in [
            (-32001, ErrorCode::NotFound, 404),
            (-32002, ErrorCode::FailedPrecondition, 400),
            (-32003, ErrorCode::FailedPrecondition, 400),
            (-32004, ErrorCode::FailedPrecondition, 400),
            (-32005, ErrorCode::InvalidArgument, 400),
            (-32006, ErrorCode::Internal, 500),
            (-32007, ErrorCode::FailedPrecondition, 400),
            (-32008, ErrorCode::FailedPrecondition, 400),
            (-32009, ErrorCode::FailedPrecondition, 400),
        ] {
            assert_eq!(connect_code(code), category, "{code}");
            assert_eq!(connect_code(code).http_status().as_u16(), http, "{code}");
        }
    }

    /// A validation error keeps its field. The message is the one the JSON-RPC
    /// binding sends, so both transports say the same thing.
    #[test]
    fn a_validation_error_names_the_field_on_the_wire() {
        let err = to_connect_error(&A2AError::ValidationError {
            field: "history_length".into(),
            message: "too large".into(),
        });
        assert_eq!(err.code, ErrorCode::InvalidArgument);
        assert_eq!(err.message.as_deref(), Some("history_length: too large"));
        assert!(matches!(
            from_connect_error(err),
            A2AError::InvalidParams(m) if m == "history_length: too large"
        ));
    }

    /// A Connect error with no detail — a foreign server, or the client library
    /// itself — falls back to the category and keeps the message.
    #[test]
    fn a_foreign_error_falls_back_to_the_category() {
        let err = ConnectError::new(ErrorCode::NotFound, "gone");
        assert!(matches!(
            from_connect_error(err),
            A2AError::JsonRpc { code, message, .. }
                if code == error_code::TASK_NOT_FOUND && message == "gone"
        ));
        let err = ConnectError::new(ErrorCode::Unavailable, "down");
        assert!(matches!(
            from_connect_error(err),
            A2AError::JsonRpc { code, .. } if code == error_code::INTERNAL_ERROR
        ));
    }

    /// Somebody else's reason is not one of ours, though it be spelled alike.
    /// The category decides, and what was said is passed on.
    #[test]
    fn a_reason_in_another_domain_is_not_ours() {
        let theirs = ErrorDetail::ErrorInfo(
            crate::domain::ErrorInfo::new("TASK_NOT_FOUND").with_domain("googleapis.com"),
        );
        let err = ConnectError::new(ErrorCode::Unavailable, "down")
            .with_detail(google_rpc::encode(&theirs));
        let A2AError::JsonRpc { code, data, .. } = from_connect_error(err) else {
            panic!("read as an error of the protocol's");
        };
        assert_eq!(code, error_code::INTERNAL_ERROR);
        assert_eq!(data.unwrap()[0]["domain"], "googleapis.com");
    }

    /// The detail is what a Connect client that is not ours sees in `details`.
    #[test]
    fn the_detail_is_the_json_rpc_error_object() {
        let err = to_connect_error(&A2AError::PushNotificationNotSupported);
        let detail = &err.details[0];
        assert_eq!(detail.type_url, A2A_ERROR_DETAIL_TYPE);
        let debug = detail.debug.as_ref().unwrap();
        assert_eq!(debug["code"], error_code::PUSH_NOTIFICATION_NOT_SUPPORTED);
        assert_eq!(
            debug["data"][0]["reason"],
            "PUSH_NOTIFICATION_NOT_SUPPORTED"
        );
    }
}
