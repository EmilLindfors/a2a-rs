//! Google's error details as the protobuf messages gRPC carries them in.
//!
//! What is in them is the domain's [`ErrorDetail`], which the other bindings
//! send as JSON. The messages are generated from the proto Google publishes.

use base64::{Engine, engine::general_purpose::STANDARD_NO_PAD};
use buffa::Message;
use connectrpc::error::ErrorDetail as WireDetail;

use crate::domain::{ErrorDetail, ErrorInfo, FieldViolation};

#[allow(clippy::all, dead_code, unused_imports)]
mod proto {
    include!(concat!(env!("OUT_DIR"), "/google.rpc.mod.rs"));
}

const ERROR_INFO: &str = "google.rpc.ErrorInfo";
const BAD_REQUEST: &str = "google.rpc.BadRequest";

/// A detail as a gRPC or Connect error carries it.
pub(super) fn encode(detail: &ErrorDetail) -> WireDetail {
    match detail {
        ErrorDetail::ErrorInfo(info) => WireDetail::from_message(
            ERROR_INFO,
            &proto::ErrorInfo {
                reason: info.reason.clone(),
                domain: info.domain.clone(),
                metadata: info.metadata.clone().into_iter().collect(),
                ..Default::default()
            },
        ),
        ErrorDetail::BadRequest { field_violations } => {
            let violation = |violation: &FieldViolation| proto::bad_request::FieldViolation {
                field: violation.field.clone(),
                description: violation.description.clone(),
                ..Default::default()
            };
            WireDetail::from_message(
                BAD_REQUEST,
                &proto::BadRequest {
                    field_violations: field_violations.iter().map(violation).collect(),
                    ..Default::default()
                },
            )
        }
    }
}

/// The detail an error carries, if it is one of the two the domain knows.
pub(super) fn decode(detail: &WireDetail) -> Option<ErrorDetail> {
    // gRPC names the type by a URL, and Connect without one.
    let (_, name) = detail
        .type_url
        .rsplit_once('/')
        .unwrap_or(("", &detail.type_url));
    let value = detail.value.as_deref()?.trim_end_matches('=');
    let bytes = STANDARD_NO_PAD.decode(value).ok()?;
    match name {
        ERROR_INFO => {
            let info = proto::ErrorInfo::decode_from_slice(&bytes).ok()?;
            Some(ErrorDetail::ErrorInfo(ErrorInfo {
                reason: info.reason,
                domain: info.domain,
                metadata: info.metadata.into_iter().collect(),
            }))
        }
        BAD_REQUEST => {
            let request = proto::BadRequest::decode_from_slice(&bytes).ok()?;
            let violations = request.field_violations.into_iter();
            Some(ErrorDetail::BadRequest {
                field_violations: violations
                    .map(|violation| FieldViolation::new(violation.field, violation.description))
                    .collect(),
            })
        }
        _ => None,
    }
}
