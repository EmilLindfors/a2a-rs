//! AP2 v0.2 checkout and payment receipts.
//!
//! Receipts are discriminated by the `status` field (`Success` or `Error`).
//! A receipt's `reference` binds it to the SHA-256 hash of the closed mandate
//! it concludes (see [`crate::closed_mandate_reference`]).

use serde::{Deserialize, Serialize};

/// The status of a receipt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ReceiptStatus {
    /// The action succeeded.
    Success,
    /// The action failed.
    Error,
}

/// Receipt supplying information about the final state of a checkout.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status")]
pub enum CheckoutReceipt {
    /// The checkout completed successfully.
    #[serde(rename = "Success")]
    Success {
        /// The issuer of the receipt.
        iss: String,
        /// Creation timestamp as Unix epoch seconds.
        iat: i64,
        /// Hash of the closed mandate this receipt is binding to.
        reference: String,
        /// A reference to the order for the checkout.
        order_id: String,
    },
    /// The checkout was rejected or failed.
    #[serde(rename = "Error")]
    Error {
        /// The issuer of the receipt.
        iss: String,
        /// Creation timestamp as Unix epoch seconds.
        iat: i64,
        /// Hash of the closed mandate this receipt is binding to.
        reference: String,
        /// A unique error code.
        error: String,
        /// A human-readable error description.
        error_description: String,
    },
}

impl CheckoutReceipt {
    /// Construct a successful checkout receipt.
    pub fn success(
        iss: impl Into<String>,
        iat: i64,
        reference: impl Into<String>,
        order_id: impl Into<String>,
    ) -> Self {
        Self::Success {
            iss: iss.into(),
            iat,
            reference: reference.into(),
            order_id: order_id.into(),
        }
    }

    /// Construct an error checkout receipt.
    pub fn error(
        iss: impl Into<String>,
        iat: i64,
        reference: impl Into<String>,
        error: impl Into<String>,
        error_description: impl Into<String>,
    ) -> Self {
        Self::Error {
            iss: iss.into(),
            iat,
            reference: reference.into(),
            error: error.into(),
            error_description: error_description.into(),
        }
    }

    /// The receipt status.
    pub fn status(&self) -> ReceiptStatus {
        match self {
            Self::Success { .. } => ReceiptStatus::Success,
            Self::Error { .. } => ReceiptStatus::Error,
        }
    }

    /// The receipt issuer.
    pub fn iss(&self) -> &str {
        match self {
            Self::Success { iss, .. } | Self::Error { iss, .. } => iss,
        }
    }

    /// Creation timestamp as Unix epoch seconds.
    pub fn iat(&self) -> i64 {
        match self {
            Self::Success { iat, .. } | Self::Error { iat, .. } => *iat,
        }
    }

    /// Hash of the closed mandate this receipt binds to.
    pub fn reference(&self) -> &str {
        match self {
            Self::Success { reference, .. } | Self::Error { reference, .. } => reference,
        }
    }
}

/// Receipt supplying information about the final state of a payment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status")]
pub enum PaymentReceipt {
    /// The payment succeeded.
    #[serde(rename = "Success")]
    Success {
        /// The issuer of the receipt.
        iss: String,
        /// Creation timestamp as Unix epoch seconds.
        iat: i64,
        /// Hash of the closed mandate this receipt is binding to.
        reference: String,
        /// A unique identifier for the payment.
        payment_id: String,
        /// Confirmation identifier at the PSP.
        psp_confirmation_id: String,
        /// Confirmation identifier at the payment network.
        network_confirmation_id: String,
    },
    /// The payment was rejected or failed.
    #[serde(rename = "Error")]
    Error {
        /// The issuer of the receipt.
        iss: String,
        /// Creation timestamp as Unix epoch seconds.
        iat: i64,
        /// Hash of the closed mandate this receipt is binding to.
        reference: String,
        /// A unique identifier for the payment.
        payment_id: String,
        /// A unique error code.
        error: String,
        /// A human-readable error description.
        error_description: String,
    },
}

impl PaymentReceipt {
    /// Construct a successful payment receipt.
    pub fn success(
        iss: impl Into<String>,
        iat: i64,
        reference: impl Into<String>,
        payment_id: impl Into<String>,
        psp_confirmation_id: impl Into<String>,
        network_confirmation_id: impl Into<String>,
    ) -> Self {
        Self::Success {
            iss: iss.into(),
            iat,
            reference: reference.into(),
            payment_id: payment_id.into(),
            psp_confirmation_id: psp_confirmation_id.into(),
            network_confirmation_id: network_confirmation_id.into(),
        }
    }

    /// Construct an error payment receipt.
    pub fn error(
        iss: impl Into<String>,
        iat: i64,
        reference: impl Into<String>,
        payment_id: impl Into<String>,
        error: impl Into<String>,
        error_description: impl Into<String>,
    ) -> Self {
        Self::Error {
            iss: iss.into(),
            iat,
            reference: reference.into(),
            payment_id: payment_id.into(),
            error: error.into(),
            error_description: error_description.into(),
        }
    }

    /// The receipt status.
    pub fn status(&self) -> ReceiptStatus {
        match self {
            Self::Success { .. } => ReceiptStatus::Success,
            Self::Error { .. } => ReceiptStatus::Error,
        }
    }

    /// The receipt issuer.
    pub fn iss(&self) -> &str {
        match self {
            Self::Success { iss, .. } | Self::Error { iss, .. } => iss,
        }
    }

    /// Creation timestamp as Unix epoch seconds.
    pub fn iat(&self) -> i64 {
        match self {
            Self::Success { iat, .. } | Self::Error { iat, .. } => *iat,
        }
    }

    /// Hash of the closed mandate this receipt binds to.
    pub fn reference(&self) -> &str {
        match self {
            Self::Success { reference, .. } | Self::Error { reference, .. } => reference,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checkout_receipt_success_and_error_roundtrip() {
        let success = CheckoutReceipt::success("merchant.com", 100, "ref", "order_1");
        let json = serde_json::to_value(&success).unwrap();
        assert_eq!(json["status"], "Success");
        assert_eq!(
            serde_json::from_value::<CheckoutReceipt>(json).unwrap(),
            success
        );
        assert_eq!(success.status(), ReceiptStatus::Success);
        assert_eq!(success.reference(), "ref");

        let err =
            CheckoutReceipt::error("merchant.com", 101, "ref", "cart_changed", "Price changed");
        let json = serde_json::to_value(&err).unwrap();
        assert_eq!(json["status"], "Error");
        assert_eq!(json["error"], "cart_changed");
        assert_eq!(
            serde_json::from_value::<CheckoutReceipt>(json).unwrap(),
            err
        );
        assert_eq!(err.status(), ReceiptStatus::Error);
    }

    #[test]
    fn payment_receipt_success_and_error_roundtrip() {
        let success = PaymentReceipt::success("psp.example", 200, "ref", "pay_1", "psp_1", "net_1");
        let json = serde_json::to_value(&success).unwrap();
        assert_eq!(json["status"], "Success");
        assert_eq!(json["psp_confirmation_id"], "psp_1");
        assert_eq!(
            serde_json::from_value::<PaymentReceipt>(json).unwrap(),
            success
        );

        let err = PaymentReceipt::error(
            "psp.example",
            201,
            "ref",
            "pay_1",
            "declined",
            "Card declined",
        );
        let json = serde_json::to_value(&err).unwrap();
        assert_eq!(json["status"], "Error");
        assert_eq!(serde_json::from_value::<PaymentReceipt>(json).unwrap(), err);
    }

    #[test]
    fn success_receipt_requires_success_fields() {
        let json = serde_json::json!({
            "status": "Success",
            "iss": "merchant.com",
            "iat": 1,
            "reference": "ref"
        });
        assert!(serde_json::from_value::<CheckoutReceipt>(json).is_err());
    }
}
