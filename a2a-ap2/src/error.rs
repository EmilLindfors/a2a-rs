/// Errors specific to the AP2 (Agent Payments Protocol) extension.
#[derive(Debug, thiserror::Error)]
pub enum Ap2Error {
    /// A required field is missing or empty.
    #[error("missing required field: {0}")]
    MissingField(String),

    /// A field value failed validation.
    #[error("validation error in `{field}`: {message}")]
    ValidationError { field: String, message: String },

    /// Failed to serialize or deserialize an AP2 type.
    #[error("serialization error: {0}")]
    SerializationError(#[from] serde_json::Error),

    /// Attempted to extract an AP2 type from a non-data part.
    #[error("extraction error: {0}")]
    ExtractionError(String),

    /// A cryptographic operation (signing, verification, key handling) failed.
    #[error("crypto error: {0}")]
    CryptoError(String),

    /// A mandate token (JWT, SD-JWT, or chain) is malformed or invalid.
    #[error("token error: {0}")]
    TokenError(String),

    /// Mandate or receipt verification succeeded structurally but rejected the
    /// presented artifact (constraint violation, reference mismatch, ...).
    #[error("verification error: {0}")]
    VerificationError(String),
}

/// Convenience alias for `Result<T, Ap2Error>`.
pub type Result<T> = std::result::Result<T, Ap2Error>;
