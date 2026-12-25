use thiserror::Error;

use crate::domain::error_details::{A2A_DOMAIN, DOMAIN, ErrorDetail, ErrorInfo, FieldViolation};

/// Convenience alias for results that fail with [`A2AError`].
///
/// Mirrors the `std::io::Result` / `serde_json::Result` convention so call
/// sites can write `Result<Task>` instead of `Result<Task, A2AError>`.
pub type Result<T, E = A2AError> = std::result::Result<T, E>;

/// Standard JSON-RPC error codes
pub const PARSE_ERROR: i32 = -32700;
pub const INVALID_REQUEST: i32 = -32600;
pub const METHOD_NOT_FOUND: i32 = -32601;
pub const INVALID_PARAMS: i32 = -32602;
pub const INTERNAL_ERROR: i32 = -32603;

/// A2A specific error codes
pub const TASK_NOT_FOUND: i32 = -32001;
pub const TASK_NOT_CANCELABLE: i32 = -32002;
pub const PUSH_NOTIFICATION_NOT_SUPPORTED: i32 = -32003;
pub const UNSUPPORTED_OPERATION: i32 = -32004;
pub const CONTENT_TYPE_NOT_SUPPORTED: i32 = -32005;
pub const INVALID_AGENT_RESPONSE: i32 = -32006;
pub const AUTHENTICATED_EXTENDED_CARD_NOT_CONFIGURED: i32 = -32007;
pub const EXTENSION_SUPPORT_REQUIRED: i32 = -32008;
pub const VERSION_NOT_SUPPORTED: i32 = -32009;

/// Custom application-specific error codes (outside spec range)
pub const DATABASE_ERROR: i32 = -32100;
/// Optimistic-concurrency version mismatch on a task mutation.
pub const VERSION_CONFLICT: i32 = -32101;
/// A caller asked for a conversation belonging to a different principal.
pub const CONTEXT_ACCESS_DENIED: i32 = -32102;

/// Error type for the A2A protocol operations
#[derive(Error, Debug)]
pub enum A2AError {
    #[error("JSON-RPC error: {code} - {message}")]
    JsonRpc {
        code: i32,
        message: String,
        data: Option<serde_json::Value>,
    },

    #[error("JSON parse error: {0}")]
    JsonParse(#[from] serde_json::Error),

    #[error("Invalid request: {0}")]
    InvalidRequest(String),

    #[error("Invalid parameters: {0}")]
    InvalidParams(String),

    #[error("Method not found: {0}")]
    MethodNotFound(String),

    #[error("Task not found: {0}")]
    TaskNotFound(String),

    #[error("Task not cancelable: {0}")]
    TaskNotCancelable(String),

    #[error("Push notification not supported")]
    PushNotificationNotSupported,

    #[error("Unsupported operation: {0}")]
    UnsupportedOperation(String),

    #[error("Content type not supported: {0}")]
    ContentTypeNotSupported(String),

    #[error("Invalid agent response: {0}")]
    InvalidAgentResponse(String),

    #[error("Authenticated extended card not configured")]
    AuthenticatedExtendedCardNotConfigured,

    /// The agent card marks an extension as required, and the client did not
    /// say that it supports it.
    #[error("Extension support required: {0}")]
    ExtensionSupportRequired(String),

    /// The request is written in a version of the protocol the agent does not
    /// speak.
    #[error("Protocol version not supported: {0}")]
    VersionNotSupported(String),

    #[error("Internal error: {0}")]
    Internal(String),

    #[error("Validation error in {field}: {message}")]
    ValidationError { field: String, message: String },

    #[error("Version conflict for task {id}: expected {expected}, found {actual}")]
    VersionConflict {
        id: String,
        expected: u64,
        actual: u64,
    },

    #[error("Database error: {0}")]
    DatabaseError(String),

    /// The caller does not own this conversation.
    ///
    /// A `context_id` groups the tasks of one conversation, and reading it back
    /// as prompt history means anyone holding the id can read what was said in
    /// it. This is the refusal for a principal that is not the one that started
    /// the context.
    #[error("context {context_id} belongs to another principal")]
    ContextAccessDenied { context_id: String },

    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
}

impl A2AError {
    /// Convert an A2AError to a JSON-RPC error value
    pub fn to_jsonrpc_error(&self) -> serde_json::Value {
        let (code, message) = match self {
            A2AError::JsonParse(_) => (PARSE_ERROR, "Invalid JSON payload"),
            A2AError::InvalidRequest(_) => (INVALID_REQUEST, "Request payload validation error"),
            A2AError::MethodNotFound(_) => (METHOD_NOT_FOUND, "Method not found"),
            A2AError::InvalidParams(_) => (INVALID_PARAMS, "Invalid parameters"),
            A2AError::TaskNotFound(_) => (TASK_NOT_FOUND, "Task not found"),
            A2AError::TaskNotCancelable(_) => (TASK_NOT_CANCELABLE, "Task cannot be canceled"),
            A2AError::PushNotificationNotSupported => (
                PUSH_NOTIFICATION_NOT_SUPPORTED,
                "Push Notification is not supported",
            ),
            A2AError::UnsupportedOperation(_) => {
                (UNSUPPORTED_OPERATION, "This operation is not supported")
            }
            A2AError::ContentTypeNotSupported(_) => {
                (CONTENT_TYPE_NOT_SUPPORTED, "Incompatible content types")
            }
            A2AError::InvalidAgentResponse(_) => (INVALID_AGENT_RESPONSE, "Invalid agent response"),
            A2AError::AuthenticatedExtendedCardNotConfigured => (
                AUTHENTICATED_EXTENDED_CARD_NOT_CONFIGURED,
                "Authenticated Extended Card is not configured",
            ),
            A2AError::ExtensionSupportRequired(_) => {
                (EXTENSION_SUPPORT_REQUIRED, "Extension support required")
            }
            A2AError::VersionNotSupported(_) => (VERSION_NOT_SUPPORTED, "Version not supported"),
            A2AError::ValidationError { .. } => (INVALID_PARAMS, "Validation error"),
            A2AError::VersionConflict { .. } => (VERSION_CONFLICT, "Task version conflict"),
            A2AError::DatabaseError(_) => (DATABASE_ERROR, "Database error"),
            A2AError::ContextAccessDenied { .. } => (
                CONTEXT_ACCESS_DENIED,
                "Context belongs to another principal",
            ),
            A2AError::Internal(_) => (INTERNAL_ERROR, "Internal error"),
            _ => (INTERNAL_ERROR, "Internal error"),
        };

        serde_json::json!({
            "code": code,
            "message": message,
            "data": null,
        })
    }

    /// Stable, machine-readable reason code for this error
    /// (`SCREAMING_SNAKE_CASE`, used as the `ErrorInfo.reason` on the wire).
    ///
    /// On the HTTP+JSON binding this is all that tells a client of another SDK
    /// one refusal from the next, since most of them are the same HTTP status.
    /// So where the specification names the error, this is its name, and for
    /// JSON-RPC's own errors it is the name the official SDKs use.
    pub fn reason_code(&self) -> &'static str {
        match self {
            A2AError::JsonRpc { .. } => "JSON_RPC_ERROR",
            A2AError::JsonParse(_) => "PARSE_ERROR",
            A2AError::InvalidRequest(_) => "INVALID_REQUEST",
            A2AError::InvalidParams(_) | A2AError::ValidationError { .. } => "INVALID_PARAMS",
            A2AError::MethodNotFound(_) => "METHOD_NOT_FOUND",
            A2AError::TaskNotFound(_) => "TASK_NOT_FOUND",
            A2AError::TaskNotCancelable(_) => "TASK_NOT_CANCELABLE",
            A2AError::PushNotificationNotSupported => "PUSH_NOTIFICATION_NOT_SUPPORTED",
            A2AError::UnsupportedOperation(_) => "UNSUPPORTED_OPERATION",
            A2AError::ContentTypeNotSupported(_) => "CONTENT_TYPE_NOT_SUPPORTED",
            A2AError::InvalidAgentResponse(_) => "INVALID_AGENT_RESPONSE",
            A2AError::AuthenticatedExtendedCardNotConfigured => {
                "EXTENDED_AGENT_CARD_NOT_CONFIGURED"
            }
            A2AError::ExtensionSupportRequired(_) => "EXTENSION_SUPPORT_REQUIRED",
            A2AError::VersionNotSupported(_) => "VERSION_NOT_SUPPORTED",
            A2AError::Internal(_) => "INTERNAL_ERROR",
            A2AError::VersionConflict { .. } => "VERSION_CONFLICT",
            A2AError::DatabaseError(_) => "DATABASE_ERROR",
            A2AError::ContextAccessDenied { .. } => "CONTEXT_ACCESS_DENIED",
            A2AError::Io(_) => "IO_ERROR",
        }
    }

    /// The namespace [`reason_code`](Self::reason_code) belongs to: the
    /// protocol's, or this crate's for what only this crate has a name for.
    pub fn reason_domain(&self) -> &'static str {
        match self {
            A2AError::InvalidRequest(_)
            | A2AError::InvalidParams(_)
            | A2AError::ValidationError { .. }
            | A2AError::MethodNotFound(_)
            | A2AError::Internal(_)
            | A2AError::TaskNotFound(_)
            | A2AError::TaskNotCancelable(_)
            | A2AError::PushNotificationNotSupported
            | A2AError::UnsupportedOperation(_)
            | A2AError::ContentTypeNotSupported(_)
            | A2AError::InvalidAgentResponse(_)
            | A2AError::AuthenticatedExtendedCardNotConfigured
            | A2AError::ExtensionSupportRequired(_)
            | A2AError::VersionNotSupported(_) => A2A_DOMAIN,
            A2AError::JsonRpc { .. }
            | A2AError::JsonParse(_)
            | A2AError::VersionConflict { .. }
            | A2AError::DatabaseError(_)
            | A2AError::ContextAccessDenied { .. }
            | A2AError::Io(_) => DOMAIN,
        }
    }

    /// Typed details, for `error.data` over JSON-RPC and `error.details` over
    /// HTTP+JSON.
    ///
    /// Validation failures surface as a Google-RPC `BadRequest` with field
    /// violations; version conflicts attach the expected/actual versions as
    /// `ErrorInfo` metadata; every other variant carries at least its stable
    /// [`reason_code`](Self::reason_code) as an `ErrorInfo`, so a client can
    /// branch on a machine code instead of parsing the message string.
    pub fn error_details(&self) -> Vec<ErrorDetail> {
        let info = ErrorInfo::new(self.reason_code()).with_domain(self.reason_domain());
        match self {
            A2AError::ValidationError { field, message } => vec![
                ErrorDetail::BadRequest {
                    field_violations: vec![FieldViolation::new(field, message)],
                },
                ErrorDetail::ErrorInfo(info),
            ],
            // On a binding without numbers, this is where an agent's own is.
            A2AError::JsonRpc { code, .. } => vec![ErrorDetail::ErrorInfo(
                info.with_metadata("code", code.to_string()),
            )],
            A2AError::VersionConflict {
                id,
                expected,
                actual,
            } => vec![ErrorDetail::ErrorInfo(
                info.with_metadata("task_id", id)
                    .with_metadata("expected", expected.to_string())
                    .with_metadata("actual", actual.to_string()),
            )],
            // The context a caller was refused is the one fact it needs to act
            // on the refusal, and the message is prose; carry it as metadata so
            // a client can rebuild the typed variant.
            A2AError::ContextAccessDenied { context_id } => vec![ErrorDetail::ErrorInfo(
                info.with_metadata("context_id", context_id),
            )],
            _ => vec![ErrorDetail::ErrorInfo(info)],
        }
    }
}
