//! Receipt creation and JWT verification for AP2 v0.2.

use serde::Serialize;
use serde_json::Value;

use crate::error::{Ap2Error, Result};

use super::crypto::{
    EcSigningKey, EcVerifyingKey, jose_header, now_unix_seconds, sign_jwt, verify_jwt,
};
use super::types::{CheckoutReceipt, PaymentMandate, PaymentReceipt};
use super::validation::Validate;

/// A client for creating and verifying AP2 receipts.
#[derive(Debug, Clone, Copy, Default)]
pub struct ReceiptClient;

impl ReceiptClient {
    /// Create a new receipt client.
    pub fn new() -> Self {
        Self
    }

    /// Build a successful [`PaymentReceipt`] for `mandate`.
    ///
    /// The issuer is inherited from the mandate's PISP domain when present,
    /// otherwise an empty string (matching the upstream SDK). Fresh payment
    /// and confirmation identifiers are generated.
    pub fn create_payment_receipt(
        &self,
        mandate: &PaymentMandate,
        reference: impl Into<String>,
    ) -> PaymentReceipt {
        let issuer = mandate
            .pisp
            .as_ref()
            .map(|p| p.domain_name.clone())
            .unwrap_or_default();
        let payment_id = uuid::Uuid::new_v4().to_string();
        PaymentReceipt::success(
            issuer,
            now_unix_seconds(),
            reference,
            payment_id.clone(),
            payment_id.clone(),
            payment_id,
        )
    }

    /// Build a successful [`CheckoutReceipt`].
    pub fn create_checkout_receipt(
        &self,
        merchant: impl Into<String>,
        reference: impl Into<String>,
        order_id: impl Into<String>,
    ) -> CheckoutReceipt {
        CheckoutReceipt::success(merchant, now_unix_seconds(), reference, order_id)
    }

    /// Sign any serializable receipt payload as a compact ES256 JWT.
    pub fn sign_receipt<T: Serialize>(
        &self,
        receipt: &T,
        issuer_key: &EcSigningKey,
    ) -> Result<String> {
        let value = serde_json::to_value(receipt)?;
        let map = match value {
            Value::Object(map) => map,
            _ => {
                return Err(Ap2Error::SerializationError(serde_json::Error::io(
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "receipt payload must serialize to a JSON object",
                    ),
                )));
            }
        };
        let header = jose_header(None, issuer_key.kid());
        sign_jwt(&header, &map, issuer_key)
    }

    /// Verify a signed payment receipt JWT and optionally check that its
    /// `reference` is known to the caller's store.
    pub fn verify_payment_receipt(
        &self,
        receipt_jwt: &str,
        issuer_key: &EcVerifyingKey,
        has_reference_in_store: Option<&dyn Fn(&str) -> bool>,
    ) -> Result<PaymentReceipt> {
        let payload = verify_jwt(receipt_jwt, issuer_key)?;
        let receipt: PaymentReceipt = serde_json::from_value(Value::Object(payload))?;
        receipt.validate()?;
        if let Some(callback) = has_reference_in_store
            && !callback(receipt.reference())
        {
            return Err(Ap2Error::VerificationError(format!(
                "receipt_reference_not_found_in_store: reference '{}' does not match any known closed payment mandate",
                receipt.reference()
            )));
        }
        Ok(receipt)
    }

    /// Verify a signed checkout receipt JWT and optionally check that its
    /// `reference` is known to the caller's store.
    pub fn verify_checkout_receipt(
        &self,
        receipt_jwt: &str,
        issuer_key: &EcVerifyingKey,
        has_reference_in_store: Option<&dyn Fn(&str) -> bool>,
    ) -> Result<CheckoutReceipt> {
        let payload = verify_jwt(receipt_jwt, issuer_key)?;
        let receipt: CheckoutReceipt = serde_json::from_value(Value::Object(payload))?;
        receipt.validate()?;
        if let Some(callback) = has_reference_in_store
            && !callback(receipt.reference())
        {
            return Err(Ap2Error::VerificationError(format!(
                "receipt_reference_not_found_in_store: reference '{}' does not match any known closed checkout mandate",
                receipt.reference()
            )));
        }
        Ok(receipt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Amount, Merchant, PaymentInstrument, Pisp};

    fn key() -> EcSigningKey {
        EcSigningKey::from_scalar_bytes(&[7u8; 32], Some("issuer-1".into())).unwrap()
    }

    fn mandate(pisp: Option<Pisp>) -> PaymentMandate {
        PaymentMandate {
            vct: crate::types::PAYMENT_MANDATE_VCT.into(),
            transaction_id: "tx_receipt".into(),
            payee: Merchant {
                id: "m-1".into(),
                name: "Shop".into(),
                website: None,
            },
            pisp,
            payment_amount: Amount {
                amount: 100,
                currency: "USD".into(),
            },
            payment_instrument: PaymentInstrument {
                id: "pi-1".into(),
                r#type: "credit".into(),
                description: None,
            },
            execution_date: None,
            risk_data: None,
            iat: None,
            exp: None,
        }
    }

    #[test]
    fn create_payment_receipt_inherits_pisp_or_empty() {
        let client = ReceiptClient::new();
        let with_pisp = client.create_payment_receipt(
            &mandate(Some(Pisp {
                legal_name: "Example PISP Ltd.".into(),
                brand_name: "ExamplePay".into(),
                domain_name: "example.com".into(),
            })),
            "ref_1",
        );
        assert_eq!(with_pisp.iss(), "example.com");
        assert_eq!(with_pisp.reference(), "ref_1");
        assert_eq!(with_pisp.status(), crate::types::ReceiptStatus::Success);

        let no_pisp = client.create_payment_receipt(&mandate(None), "ref_2");
        assert_eq!(no_pisp.iss(), "");
    }

    #[test]
    fn create_checkout_receipt_fields() {
        let client = ReceiptClient::new();
        let receipt = client.create_checkout_receipt("merchant_id", "ref", "order_123");
        assert_eq!(receipt.iss(), "merchant_id");
        assert_eq!(receipt.reference(), "ref");
        match receipt {
            CheckoutReceipt::Success { order_id, .. } => assert_eq!(order_id, "order_123"),
            _ => panic!("expected success"),
        }
    }

    #[test]
    fn payment_receipt_sign_verify_and_reference_check() {
        let client = ReceiptClient::new();
        let signing = key();
        let verifying = signing.verifying_key();
        let receipt = PaymentReceipt::success(
            "issuer.com",
            100,
            "ref_123",
            "pid_123",
            "pid_123",
            "pid_123",
        );
        let jwt = client.sign_receipt(&receipt, &signing).unwrap();

        let verified = client
            .verify_payment_receipt(&jwt, &verifying, Some(&|r| r == "ref_123"))
            .unwrap();
        assert_eq!(verified, receipt);

        let err = client
            .verify_payment_receipt(&jwt, &verifying, Some(&|_| false))
            .unwrap_err();
        assert!(
            err.to_string()
                .contains("receipt_reference_not_found_in_store")
        );

        let wrong_key = EcSigningKey::from_scalar_bytes(&[8u8; 32], None)
            .unwrap()
            .verifying_key();
        assert!(
            client
                .verify_payment_receipt(&jwt, &wrong_key, None)
                .is_err()
        );
        assert!(
            client
                .verify_payment_receipt("not.a.jwt", &verifying, None)
                .is_err()
        );
    }

    #[test]
    fn checkout_receipt_sign_verify() {
        let client = ReceiptClient::new();
        let signing = key();
        let verifying = signing.verifying_key();
        let receipt = CheckoutReceipt::success("merchant.com", 100, "ref_456", "order_456");
        let jwt = client.sign_receipt(&receipt, &signing).unwrap();
        let verified = client
            .verify_checkout_receipt(&jwt, &verifying, Some(&|r| r == "ref_456"))
            .unwrap();
        assert_eq!(verified, receipt);
    }

    #[test]
    fn verify_rejects_receipt_missing_required_fields() {
        let client = ReceiptClient::new();
        let signing = key();
        let verifying = signing.verifying_key();
        let receipt = PaymentReceipt::success("issuer.com", 100, "", "pid", "psp", "net");
        let jwt = client.sign_receipt(&receipt, &signing).unwrap();
        assert!(
            client
                .verify_payment_receipt(&jwt, &verifying, None)
                .is_err()
        );
    }
}
