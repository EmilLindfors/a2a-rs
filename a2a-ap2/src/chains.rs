//! Typed wrappers for verified AP2 v0.2 payment and checkout mandate chains.

use serde_json::{Map, Value};

use crate::error::{Ap2Error, Result};

use super::constraints::{MandateContext, check_checkout_constraints, check_payment_constraints};
use super::crypto::{EcVerifyingKey, hash_b64url, verify_jwt};
use super::types::{
    Checkout, CheckoutMandate, OpenCheckoutMandate, OpenPaymentMandate, PaymentMandate,
};
use super::validation::Validate;

/// A verified payment mandate chain: open mandate + closed payment mandate.
#[derive(Debug, Clone, PartialEq)]
pub struct PaymentMandateChain {
    /// The open (root) payment mandate.
    pub open_mandate: OpenPaymentMandate,
    /// The closed (terminal) payment mandate.
    pub closed_mandate: PaymentMandate,
}

impl PaymentMandateChain {
    /// Parse exactly two verified payloads into a typed payment chain.
    ///
    /// Both mandates are validated against the AP2 schema rules.
    pub fn parse(payloads: &[Map<String, Value>]) -> Result<Self> {
        if payloads.len() != 2 {
            return Err(Ap2Error::TokenError(format!(
                "Payment mandate chain requires exactly 2 payloads, got {}",
                payloads.len()
            )));
        }
        let open_mandate: OpenPaymentMandate =
            serde_json::from_value(Value::Object(payloads[0].clone()))?;
        let closed_mandate: PaymentMandate =
            serde_json::from_value(Value::Object(payloads[1].clone()))?;
        open_mandate.validate()?;
        closed_mandate.validate()?;
        Ok(Self {
            open_mandate,
            closed_mandate,
        })
    }

    /// Verify the closed payment against the open mandate's constraints.
    pub fn verify(
        &self,
        expected_transaction_id: Option<&str>,
        expected_open_checkout_hash: Option<&str>,
        mandate_context: Option<&MandateContext>,
    ) -> Vec<String> {
        let mut violations = Vec::new();
        if let Err(err) = self.open_mandate.validate() {
            violations.push(format!("Open payment mandate validation failed: {err}"));
        }
        if let Err(err) = self.closed_mandate.validate() {
            violations.push(format!("Closed payment mandate validation failed: {err}"));
        }
        violations.extend(check_payment_constraints(
            &self.open_mandate,
            &self.closed_mandate,
            expected_open_checkout_hash,
            mandate_context,
        ));
        if let Some(expected) = expected_transaction_id
            && expected != self.closed_mandate.transaction_id
        {
            violations.push(format!(
                "Payment transaction_id mismatch: expected {expected}, got {}",
                self.closed_mandate.transaction_id
            ));
        }
        violations
    }
}

/// A verified checkout mandate chain: open mandate + closed checkout mandate.
#[derive(Debug, Clone, PartialEq)]
pub struct CheckoutMandateChain {
    /// The open (root) checkout mandate.
    pub open_mandate: OpenCheckoutMandate,
    /// The closed (terminal) checkout mandate.
    pub closed_mandate: CheckoutMandate,
}

impl CheckoutMandateChain {
    /// Parse exactly two verified payloads into a typed checkout chain.
    pub fn parse(payloads: &[Map<String, Value>]) -> Result<Self> {
        if payloads.len() != 2 {
            return Err(Ap2Error::TokenError(format!(
                "Checkout mandate chain requires exactly 2 payloads, got {}",
                payloads.len()
            )));
        }
        let open_mandate: OpenCheckoutMandate =
            serde_json::from_value(Value::Object(payloads[0].clone()))?;
        let closed_mandate: CheckoutMandate =
            serde_json::from_value(Value::Object(payloads[1].clone()))?;
        open_mandate.validate()?;
        closed_mandate.validate()?;
        Ok(Self {
            open_mandate,
            closed_mandate,
        })
    }

    /// Verify the closed checkout against the open mandate's constraints.
    ///
    /// Verifies that the closed mandate and checkout pass schema validation,
    /// `checkout_hash` is the SHA-256 base64url hash of
    /// `closed_mandate.checkout_jwt`, `checkout_jwt` is signed by the merchant
    /// (`merchant_key`), the checkout satisfies every open-mandate constraint,
    /// and `checkout_hash` matches `expected_checkout_hash` when supplied.
    pub fn verify(
        &self,
        merchant_key: &EcVerifyingKey,
        expected_checkout_hash: Option<&str>,
    ) -> Vec<String> {
        self.verify_with_sd_alg(merchant_key, None, expected_checkout_hash)
    }

    /// Like [`Self::verify`], but hashes `checkout_jwt` with `sd_alg` (the
    /// `_sd_alg` of the mandate SD-JWT, defaulting to SHA-256).
    pub fn verify_with_sd_alg(
        &self,
        merchant_key: &EcVerifyingKey,
        sd_alg: Option<&str>,
        expected_checkout_hash: Option<&str>,
    ) -> Vec<String> {
        let mut violations = Vec::new();
        if let Err(err) = self.open_mandate.validate() {
            violations.push(format!("Open checkout mandate validation failed: {err}"));
        }
        if let Err(err) = self.closed_mandate.validate() {
            violations.push(format!("Closed checkout mandate validation failed: {err}"));
        }
        match hash_b64url(sd_alg, &self.closed_mandate.checkout_jwt) {
            Ok(computed) => {
                if computed != self.closed_mandate.checkout_hash {
                    violations.push(format!(
                        "Checkout checkout_hash mismatch: closed mandate has {}, but checkout_jwt hashes to {computed}",
                        self.closed_mandate.checkout_hash
                    ));
                }
            }
            Err(err) => violations.push(format!("Cannot compute checkout_hash: {err}")),
        }
        let checkout = match verify_jwt(&self.closed_mandate.checkout_jwt, merchant_key) {
            Ok(payload) => decode_checkout(Value::Object(payload)),
            Err(err) => Err(Ap2Error::TokenError(format!(
                "checkout_jwt signature verification failed: {err}"
            ))),
        };
        match checkout {
            Ok(checkout) => {
                violations.extend(check_checkout_constraints(&self.open_mandate, &checkout))
            }
            Err(err) => violations.push(err.to_string()),
        }
        if let Some(expected) = expected_checkout_hash
            && expected != self.closed_mandate.checkout_hash
        {
            violations.push(format!(
                "Checkout checkout_hash mismatch: expected {expected}, got {}",
                self.closed_mandate.checkout_hash
            ));
        }
        violations
    }

    /// Decode the UCP [`Checkout`] payload from a compact checkout JWT.
    ///
    /// This does **not** verify the JWT signature; use [`Self::verify`] for
    /// verification.
    pub fn extract_parsed_checkout_object(&self, checkout_jwt: &str) -> Result<Checkout> {
        let parts: Vec<&str> = checkout_jwt.split('.').collect();
        if parts.len() != 3 {
            return Err(Ap2Error::TokenError(
                "Malformed checkout_jwt: expected header.payload.signature".into(),
            ));
        }
        let bytes = super::crypto::b64url_decode(parts[1]).map_err(|e| {
            Ap2Error::TokenError(format!("Base64 decoding failed for checkout_jwt: {e}"))
        })?;
        let value: Value = serde_json::from_slice(&bytes).map_err(|e| {
            Ap2Error::TokenError(format!("Invalid JSON in checkout_jwt payload: {e}"))
        })?;
        decode_checkout(value)
    }
}

fn decode_checkout(value: Value) -> Result<Checkout> {
    let checkout: Checkout = serde_json::from_value(value).map_err(|e| {
        Ap2Error::TokenError(format!(
            "checkout_jwt payload failed schema validation: {e}"
        ))
    })?;
    checkout.validate().map_err(|e| {
        Ap2Error::TokenError(format!(
            "checkout_jwt payload failed schema validation: {e}"
        ))
    })?;
    Ok(checkout)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::constraints::MandateContext;
    use crate::types::{
        AcceptableItem, Amount, CheckoutConstraint, CheckoutStatus, Confirmation, JsonWebKey,
        LineItem, LineItemRequirement, Link, Merchant, OpenCheckoutMandate, PaymentConstraint,
        PaymentInstrument, ProductItem, Total,
    };

    fn cnf() -> Confirmation {
        Confirmation::from_jwk(JsonWebKey {
            x: Some("A".repeat(43)),
            y: Some("A".repeat(43)),
            ..JsonWebKey::default()
        })
    }

    fn merchant_key() -> crate::crypto::EcSigningKey {
        crate::crypto::EcSigningKey::from_scalar_bytes(&[9u8; 32], Some("merchant".into())).unwrap()
    }

    fn sign_checkout_jwt(checkout: &Value, key: &crate::crypto::EcSigningKey) -> String {
        let payload = serde_json::to_value(checkout)
            .unwrap()
            .as_object()
            .unwrap()
            .clone();
        let header = crate::crypto::jose_header(None, key.kid());
        crate::crypto::sign_jwt(&header, &payload, key).unwrap()
    }

    fn checkout_json(items: &[(&str, u32, i64)], merchant: Option<(&str, &str)>) -> Value {
        let subtotal: i64 = items.iter().map(|(_, q, p)| i64::from(*q) * p).sum();
        serde_json::json!({
            "id": "chk_test",
            "merchant": merchant.map(|(id, name)| serde_json::json!({"id": id, "name": name})),
            "line_items": items.iter().enumerate().map(|(i, (sku, qty, price))| serde_json::json!({
                "id": format!("li_{i}"),
                "item": {"id": sku, "title": sku, "price": price},
                "quantity": qty,
                "totals": []
            })).collect::<Vec<_>>(),
            "status": "incomplete",
            "currency": "USD",
            "totals": [
                {"type": "subtotal", "amount": subtotal},
                {"type": "total", "amount": subtotal}
            ],
            "links": [{"type": "privacy_policy", "url": "https://example.com/privacy"}]
        })
    }

    fn open_checkout(constraints: Vec<CheckoutConstraint>) -> OpenCheckoutMandate {
        OpenCheckoutMandate {
            vct: crate::types::OPEN_CHECKOUT_MANDATE_VCT.into(),
            constraints,
            cnf: cnf(),
            iat: None,
            exp: None,
        }
    }

    #[test]
    fn payment_chain_parse_requires_two_payloads() {
        assert!(PaymentMandateChain::parse(&[]).is_err());
        assert!(CheckoutMandateChain::parse(&[Map::new()]).is_err());
    }

    #[test]
    fn payment_chain_verify_constraints_and_transaction_id() {
        let open = OpenPaymentMandate {
            vct: crate::types::OPEN_PAYMENT_MANDATE_VCT.into(),
            constraints: vec![PaymentConstraint::AmountRange {
                currency: "USD".into(),
                max: 5000,
                min: None,
            }],
            cnf: cnf(),
            payee: None,
            payment_amount: None,
            payment_instrument: None,
            pisp: None,
            execution_date: None,
            risk_data: None,
            iat: None,
            exp: None,
        };
        let closed = PaymentMandate {
            vct: crate::types::PAYMENT_MANDATE_VCT.into(),
            transaction_id: "tx_actual".into(),
            payee: Merchant {
                id: "s-1".into(),
                name: "Shop".into(),
                website: None,
            },
            pisp: None,
            payment_amount: Amount {
                amount: 10000,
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
        };
        let payloads = [
            serde_json::to_value(&open)
                .unwrap()
                .as_object()
                .unwrap()
                .clone(),
            serde_json::to_value(&closed)
                .unwrap()
                .as_object()
                .unwrap()
                .clone(),
        ];
        let chain = PaymentMandateChain::parse(&payloads).unwrap();
        let violations = chain.verify(Some("tx_expected"), None, Some(&MandateContext::default()));
        assert!(violations.iter().any(|v| v.contains("exceeds maximum")));
        assert!(
            violations
                .iter()
                .any(|v| v.contains("Payment transaction_id mismatch"))
        );
    }

    #[test]
    fn checkout_chain_verify_and_extract() {
        let merchant = merchant_key();
        let merchant_pub = merchant.verifying_key();
        let checkout = checkout_json(&[("SKU-A", 2, 500)], Some(("m-1", "Good Store")));
        let checkout_jwt = sign_checkout_jwt(&checkout, &merchant);
        let open = open_checkout(vec![
            CheckoutConstraint::AllowedMerchants {
                allowed: vec![Merchant {
                    id: "m-1".into(),
                    name: "Good Store".into(),
                    website: None,
                }],
            },
            CheckoutConstraint::LineItems {
                items: vec![LineItemRequirement {
                    id: "req-1".into(),
                    acceptable_items: vec![AcceptableItem {
                        id: "SKU-A".into(),
                        title: "Widget".into(),
                    }],
                    quantity: 2,
                }],
            },
        ]);
        let checkout_hash = hash_b64url(None, &checkout_jwt).unwrap();
        let closed = CheckoutMandate {
            vct: crate::types::CHECKOUT_MANDATE_VCT.into(),
            checkout_jwt: checkout_jwt.clone(),
            checkout_hash: checkout_hash.clone(),
            iat: None,
            exp: None,
        };
        let payloads = [
            serde_json::to_value(&open)
                .unwrap()
                .as_object()
                .unwrap()
                .clone(),
            serde_json::to_value(&closed)
                .unwrap()
                .as_object()
                .unwrap()
                .clone(),
        ];
        let chain = CheckoutMandateChain::parse(&payloads).unwrap();
        assert!(chain.verify(&merchant_pub, None).is_empty());

        let v = chain.verify(&merchant_pub, Some("expected_hash"));
        assert!(
            v.iter()
                .any(|m| m.contains("Checkout checkout_hash mismatch"))
        );

        // A different key must not verify the merchant signature.
        let wrong_key = crate::crypto::EcSigningKey::from_scalar_bytes(&[8u8; 32], None)
            .unwrap()
            .verifying_key();
        let v = chain.verify(&wrong_key, None);
        assert!(
            v.iter()
                .any(|m| m.contains("checkout_jwt signature verification failed"))
        );

        let parsed = chain.extract_parsed_checkout_object(&checkout_jwt).unwrap();
        assert_eq!(parsed.id, "chk_test");
        assert_eq!(parsed.status, CheckoutStatus::Incomplete);
        assert_eq!(parsed.line_items[0].item.id, "SKU-A");
        assert_eq!(parsed.line_items[0].quantity, 2);

        // A checkout_hash that does not match the checkout_jwt is rejected.
        let bad_hash_chain = CheckoutMandateChain {
            open_mandate: open.clone(),
            closed_mandate: CheckoutMandate {
                checkout_jwt: checkout_jwt.clone(),
                checkout_hash: "wrong-hash".into(),
                ..closed.clone()
            },
        };
        let v = bad_hash_chain.verify(&merchant_pub, None);
        assert!(
            v.iter()
                .any(|m| m.contains("Checkout checkout_hash mismatch"))
        );

        // Wrong merchant triggers a constraint violation when the committed
        // checkout is signed by the merchant.
        let evil = checkout_json(&[], Some(("m-2", "Evil Store")));
        let evil_jwt = sign_checkout_jwt(&evil, &merchant);
        let evil_chain = CheckoutMandateChain {
            open_mandate: open.clone(),
            closed_mandate: CheckoutMandate {
                checkout_jwt: evil_jwt.clone(),
                checkout_hash: hash_b64url(None, &evil_jwt).unwrap(),
                ..closed.clone()
            },
        };
        let v = evil_chain.verify(&merchant_pub, None);
        assert!(v.iter().any(|m| m.contains("not in allowed list")));

        // A hash computed with a different _sd_alg is checked when given.
        let sha512_chain = CheckoutMandateChain {
            open_mandate: open,
            closed_mandate: CheckoutMandate {
                checkout_jwt: checkout_jwt.clone(),
                checkout_hash: hash_b64url(Some("sha-512"), &checkout_jwt).unwrap(),
                ..closed
            },
        };
        assert!(
            sha512_chain
                .verify(&merchant_pub, None)
                .iter()
                .any(|m| m.contains("Checkout checkout_hash mismatch"))
        );
        assert!(
            sha512_chain
                .verify_with_sd_alg(&merchant_pub, Some("sha-512"), None)
                .is_empty()
        );
    }

    #[test]
    fn checkout_with_bad_signature_is_rejected() {
        let open = open_checkout(vec![CheckoutConstraint::AllowedMerchants {
            allowed: vec![Merchant {
                id: "m-1".into(),
                name: "Good Store".into(),
                website: None,
            }],
        }]);
        let checkout = checkout_json(&[("SKU-A", 1, 500)], Some(("m-1", "Good Store")));
        let body = crate::crypto::b64url_encode(&serde_json::to_vec(&checkout).unwrap());
        let fake_jwt = format!(
            "{}.{body}.{}",
            crate::crypto::b64url_encode(br#"{"alg":"ES256"}"#),
            crate::crypto::b64url_encode(b"not-a-valid-signature")
        );
        let closed = CheckoutMandate {
            vct: crate::types::CHECKOUT_MANDATE_VCT.into(),
            checkout_jwt: fake_jwt.clone(),
            checkout_hash: hash_b64url(None, &fake_jwt).unwrap(),
            iat: None,
            exp: None,
        };
        let chain = CheckoutMandateChain {
            open_mandate: open,
            closed_mandate: closed,
        };
        let v = chain.verify(&merchant_key().verifying_key(), None);
        assert!(
            v.iter()
                .any(|m| m.contains("signature verification failed")),
            "expected signature failure, got {v:?}"
        );
    }

    #[test]
    fn checkout_with_zero_quantity_is_rejected() {
        let merchant = merchant_key();
        let mut checkout = checkout_json(&[("SKU-A", 1, 500)], Some(("m-1", "Good Store")));
        checkout["line_items"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({
                "id": "li_zero",
                "item": {"id": "SKU-Z", "title": "Zero", "price": 0},
                "quantity": 0,
                "totals": []
            }));
        let jwt = sign_checkout_jwt(&checkout, &merchant);
        let open = open_checkout(vec![CheckoutConstraint::AllowedMerchants {
            allowed: vec![Merchant {
                id: "m-1".into(),
                name: "Good Store".into(),
                website: None,
            }],
        }]);
        let closed = CheckoutMandate {
            vct: crate::types::CHECKOUT_MANDATE_VCT.into(),
            checkout_jwt: jwt.clone(),
            checkout_hash: hash_b64url(None, &jwt).unwrap(),
            iat: None,
            exp: None,
        };
        let chain = CheckoutMandateChain {
            open_mandate: open,
            closed_mandate: closed,
        };
        let v = chain.verify(&merchant.verifying_key(), None);
        assert!(
            v.iter().any(|m| m.contains("schema validation")),
            "expected validation failure, got {v:?}"
        );
    }

    // Ensure helper types remain constructible in tests.
    #[allow(dead_code)]
    fn _types_in_scope(_: LineItem, _: Link, _: ProductItem, _: Total) {}
}
