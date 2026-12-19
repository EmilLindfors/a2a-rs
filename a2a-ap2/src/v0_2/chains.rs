//! Typed wrappers for verified AP2 v0.2 payment and checkout mandate chains.

use serde_json::{Map, Value};

use crate::error::{Ap2Error, Result};

use super::constraints::{MandateContext, check_checkout_constraints, check_payment_constraints};
use super::types::{
    Checkout, CheckoutMandate, OpenCheckoutMandate, OpenPaymentMandate, PaymentMandate,
};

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
        let mut violations = check_payment_constraints(
            &self.open_mandate,
            &self.closed_mandate,
            expected_open_checkout_hash,
            mandate_context,
        );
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
        Ok(Self {
            open_mandate,
            closed_mandate,
        })
    }

    /// Verify the closed checkout against the open mandate's constraints and
    /// an optional expected `checkout_hash`.
    pub fn verify(
        &self,
        expected_checkout_hash: Option<&str>,
        checkout_jwt: Option<&str>,
    ) -> Vec<String> {
        let Some(checkout_jwt) = checkout_jwt else {
            return vec!["checkout_jwt is required to verify checkout constraints.".into()];
        };
        let checkout = match self.extract_parsed_checkout_object(checkout_jwt) {
            Ok(checkout) => checkout,
            Err(err) => return vec![err.to_string()],
        };
        let mut violations = check_checkout_constraints(&self.open_mandate, &checkout);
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
        serde_json::from_value(value).map_err(|e| {
            Ap2Error::TokenError(format!(
                "checkout_jwt payload failed schema validation: {e}"
            ))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::v0_2::constraints::MandateContext;
    use crate::v0_2::types::{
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

    fn fake_checkout_jwt(checkout: &Value) -> String {
        let body = crate::v0_2::crypto::b64url_encode(&serde_json::to_vec(checkout).unwrap());
        format!("hdr.{body}.sig")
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
            vct: crate::v0_2::types::OPEN_CHECKOUT_MANDATE_VCT.into(),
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
            vct: crate::v0_2::types::OPEN_PAYMENT_MANDATE_VCT.into(),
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
            vct: crate::v0_2::types::PAYMENT_MANDATE_VCT.into(),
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
        let checkout = checkout_json(&[("SKU-A", 2, 500)], Some(("m-1", "Good Store")));
        let checkout_jwt = fake_checkout_jwt(&checkout);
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
        let closed = CheckoutMandate {
            vct: crate::v0_2::types::CHECKOUT_MANDATE_VCT.into(),
            checkout_jwt: checkout_jwt.clone(),
            checkout_hash: "actual_hash".into(),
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
        assert!(chain.verify(None, Some(&checkout_jwt)).is_empty());

        let v = chain.verify(Some("expected_hash"), Some(&checkout_jwt));
        assert!(
            v.iter()
                .any(|m| m.contains("Checkout checkout_hash mismatch"))
        );

        let v = chain.verify(None, None);
        assert!(v[0].contains("checkout_jwt is required"));

        let parsed = chain.extract_parsed_checkout_object(&checkout_jwt).unwrap();
        assert_eq!(parsed.id, "chk_test");
        assert_eq!(parsed.status, CheckoutStatus::Incomplete);
        assert_eq!(parsed.line_items[0].item.id, "SKU-A");
        assert_eq!(parsed.line_items[0].quantity, 2);

        // Wrong merchant triggers a constraint violation.
        let evil = checkout_json(&[], Some(("m-2", "Evil Store")));
        let evil_jwt = fake_checkout_jwt(&evil);
        let v = chain.verify(None, Some(&evil_jwt));
        assert!(v.iter().any(|m| m.contains("not in allowed list")));
    }

    // Ensure helper types remain constructible in tests.
    #[allow(dead_code)]
    fn _types_in_scope(_: LineItem, _: Link, _: ProductItem, _: Total) {}
}
