//! Validation for AP2 v0.2 types.
//!
//! [`Validate`] checks structure and schema constraints for the typed AP2
//! models. Chain parsing and receipt verification call it automatically so
//! that invalid payloads cannot pass as verified mandates or receipts.

use crate::error::{Ap2Error, Result};

/// Trait for validating AP2 types.
pub trait Validate {
    /// Check this value for structural correctness.
    fn validate(&self) -> Result<()>;
}

use super::types::{
    AcceptableItem, Amount, CHECKOUT_MANDATE_VCT, Checkout, CheckoutConstraint, CheckoutMandate,
    CheckoutReceipt, Confirmation, JsonWebKey, LineItemRequirement, Merchant,
    OPEN_CHECKOUT_MANDATE_VCT, OPEN_PAYMENT_MANDATE_VCT, OpenCheckoutMandate, OpenPaymentMandate,
    PAYMENT_MANDATE_VCT, PaymentConstraint, PaymentInstrument, PaymentMandate, PaymentReceipt,
    Pisp, ProductItem,
};

fn validation(field: &str, message: impl Into<String>) -> Ap2Error {
    Ap2Error::ValidationError {
        field: field.to_string(),
        message: message.into(),
    }
}

fn check_currency(field: &str, currency: &str) -> Result<()> {
    if currency.len() != 3 || !currency.chars().all(|c| c.is_ascii_uppercase()) {
        return Err(validation(
            field,
            format!("must be a 3-letter ISO 4217 code, got {currency:?}"),
        ));
    }
    Ok(())
}

fn check_non_empty(field: &str, value: &str) -> Result<()> {
    if value.trim().is_empty() {
        return Err(Ap2Error::MissingField(field.to_string()));
    }
    Ok(())
}

/// Check that a string is unpadded base64url (RFC 4648 §5).
fn is_base64url(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

impl Validate for Amount {
    fn validate(&self) -> Result<()> {
        check_currency("Amount.currency", &self.currency)?;
        if self.amount < 0 {
            return Err(validation("Amount.amount", "must be non-negative"));
        }
        Ok(())
    }
}

impl Validate for Merchant {
    fn validate(&self) -> Result<()> {
        check_non_empty("Merchant.name", &self.name)?;
        Ok(())
    }
}

impl Validate for PaymentInstrument {
    fn validate(&self) -> Result<()> {
        check_non_empty("PaymentInstrument.id", &self.id)?;
        check_non_empty("PaymentInstrument.type", &self.r#type)?;
        Ok(())
    }
}

impl Validate for Pisp {
    fn validate(&self) -> Result<()> {
        check_non_empty("Pisp.legal_name", &self.legal_name)?;
        check_non_empty("Pisp.brand_name", &self.brand_name)?;
        check_non_empty("Pisp.domain_name", &self.domain_name)?;
        Ok(())
    }
}

impl Validate for ProductItem {
    fn validate(&self) -> Result<()> {
        check_non_empty("ProductItem.id", &self.id)?;
        check_non_empty("ProductItem.title", &self.title)?;
        if self.price < 0 {
            return Err(validation("ProductItem.price", "must be non-negative"));
        }
        Ok(())
    }
}

impl Validate for JsonWebKey {
    fn validate(&self) -> Result<()> {
        if self.kty != "EC" {
            return Err(validation("JsonWebKey.kty", "must be \"EC\""));
        }
        if self.crv != "P-256" {
            return Err(validation("JsonWebKey.crv", "must be \"P-256\""));
        }
        if self.alg != "ES256" {
            return Err(validation("JsonWebKey.alg", "must be \"ES256\""));
        }
        for (field, coord) in [("JsonWebKey.x", &self.x), ("JsonWebKey.y", &self.y)] {
            if let Some(value) = coord
                && (value.len() != 43 || !is_base64url(value))
            {
                return Err(validation(
                    field,
                    "must be a 43-character base64url coordinate",
                ));
            }
        }
        if let Some(value) = &self.x5t_s256
            && value.is_empty()
        {
            return Err(validation("JsonWebKey.x5t#S256", "must not be empty"));
        }
        Ok(())
    }
}

impl Validate for Confirmation {
    fn validate(&self) -> Result<()> {
        let jwk = self
            .jwk
            .as_ref()
            .ok_or_else(|| Ap2Error::MissingField("Confirmation.jwk".into()))?;
        jwk.validate()
    }
}

impl Validate for AcceptableItem {
    fn validate(&self) -> Result<()> {
        check_non_empty("AcceptableItem.id", &self.id)?;
        check_non_empty("AcceptableItem.title", &self.title)?;
        Ok(())
    }
}

impl Validate for LineItemRequirement {
    fn validate(&self) -> Result<()> {
        check_non_empty("LineItemRequirement.id", &self.id)?;
        if self.quantity == 0 {
            return Err(validation(
                "LineItemRequirement.quantity",
                "must be positive",
            ));
        }
        for item in &self.acceptable_items {
            item.validate()?;
        }
        Ok(())
    }
}

impl Validate for CheckoutConstraint {
    fn validate(&self) -> Result<()> {
        match self {
            CheckoutConstraint::AllowedMerchants { allowed } => {
                for merchant in allowed {
                    merchant.validate()?;
                }
            }
            CheckoutConstraint::LineItems { items } => {
                if items.is_empty() {
                    return Err(validation(
                        "CheckoutConstraint.items",
                        "must contain at least one requirement",
                    ));
                }
                for item in items {
                    item.validate()?;
                }
            }
        }
        Ok(())
    }
}

impl Validate for PaymentConstraint {
    fn validate(&self) -> Result<()> {
        match self {
            PaymentConstraint::AgentRecurrence {
                max_occurrences, ..
            } => {
                if *max_occurrences == Some(0) {
                    return Err(validation(
                        "PaymentConstraint.max_occurrences",
                        "must be positive",
                    ));
                }
            }
            PaymentConstraint::AllowedPayees { allowed } => {
                for merchant in allowed {
                    merchant.validate()?;
                }
            }
            PaymentConstraint::AllowedPaymentInstruments { allowed } => {
                for instrument in allowed {
                    instrument.validate()?;
                }
            }
            PaymentConstraint::AllowedPisps { allowed } => {
                for pisp in allowed {
                    pisp.validate()?;
                }
            }
            PaymentConstraint::AmountRange {
                currency, max, min, ..
            } => {
                check_currency("PaymentConstraint.currency", currency)?;
                if let Some(min) = min
                    && min > max
                {
                    return Err(validation(
                        "PaymentConstraint.min",
                        "must not be greater than max",
                    ));
                }
            }
            PaymentConstraint::Budget { max, currency, .. } => {
                check_currency("PaymentConstraint.currency", currency)?;
                if !max.is_finite() || *max < 0.0 {
                    return Err(validation(
                        "PaymentConstraint.max",
                        "must be a finite non-negative number",
                    ));
                }
            }
            PaymentConstraint::ExecutionDate {
                not_before,
                not_after,
            } => {
                if let (Some(before), Some(after)) = (not_before, not_after)
                    && before > after
                {
                    return Err(validation(
                        "PaymentConstraint.not_before",
                        "must not be after not_after",
                    ));
                }
            }
            PaymentConstraint::PaymentReference {
                conditional_transaction_id,
            } => {
                check_non_empty(
                    "PaymentConstraint.conditional_transaction_id",
                    conditional_transaction_id,
                )?;
            }
        }
        Ok(())
    }
}

impl Validate for CheckoutMandate {
    fn validate(&self) -> Result<()> {
        if self.vct != CHECKOUT_MANDATE_VCT {
            return Err(validation(
                "CheckoutMandate.vct",
                "must be mandate.checkout.1",
            ));
        }
        check_non_empty("CheckoutMandate.checkout_jwt", &self.checkout_jwt)?;
        check_non_empty("CheckoutMandate.checkout_hash", &self.checkout_hash)?;
        Ok(())
    }
}

impl Validate for OpenCheckoutMandate {
    fn validate(&self) -> Result<()> {
        if self.vct != OPEN_CHECKOUT_MANDATE_VCT {
            return Err(validation(
                "OpenCheckoutMandate.vct",
                "must be mandate.checkout.open.1",
            ));
        }
        self.cnf.validate()?;
        for constraint in &self.constraints {
            constraint.validate()?;
        }
        Ok(())
    }
}

impl Validate for PaymentMandate {
    fn validate(&self) -> Result<()> {
        if self.vct != PAYMENT_MANDATE_VCT {
            return Err(validation(
                "PaymentMandate.vct",
                "must be mandate.payment.1",
            ));
        }
        check_non_empty("PaymentMandate.transaction_id", &self.transaction_id)?;
        self.payee.validate()?;
        if let Some(pisp) = &self.pisp {
            pisp.validate()?;
        }
        self.payment_amount.validate()?;
        self.payment_instrument.validate()?;
        if let Some(date) = &self.execution_date {
            check_non_empty("PaymentMandate.execution_date", date)?;
        }
        Ok(())
    }
}

impl Validate for OpenPaymentMandate {
    fn validate(&self) -> Result<()> {
        if self.vct != OPEN_PAYMENT_MANDATE_VCT {
            return Err(validation(
                "OpenPaymentMandate.vct",
                "must be mandate.payment.open.1",
            ));
        }
        self.cnf.validate()?;
        for constraint in &self.constraints {
            constraint.validate()?;
        }
        if let Some(payee) = &self.payee {
            payee.validate()?;
        }
        if let Some(amount) = &self.payment_amount {
            amount.validate()?;
        }
        if let Some(instrument) = &self.payment_instrument {
            instrument.validate()?;
        }
        if let Some(pisp) = &self.pisp {
            pisp.validate()?;
        }
        Ok(())
    }
}

impl Validate for CheckoutReceipt {
    fn validate(&self) -> Result<()> {
        check_non_empty("CheckoutReceipt.reference", self.reference())?;
        match self {
            CheckoutReceipt::Success { order_id, .. } => {
                check_non_empty("CheckoutReceipt.order_id", order_id)
            }
            CheckoutReceipt::Error {
                error,
                error_description,
                ..
            } => {
                check_non_empty("CheckoutReceipt.error", error)?;
                check_non_empty("CheckoutReceipt.error_description", error_description)
            }
        }
    }
}

impl Validate for PaymentReceipt {
    fn validate(&self) -> Result<()> {
        check_non_empty("PaymentReceipt.reference", self.reference())?;
        match self {
            PaymentReceipt::Success {
                payment_id,
                psp_confirmation_id,
                network_confirmation_id,
                ..
            } => {
                check_non_empty("PaymentReceipt.payment_id", payment_id)?;
                check_non_empty("PaymentReceipt.psp_confirmation_id", psp_confirmation_id)?;
                check_non_empty(
                    "PaymentReceipt.network_confirmation_id",
                    network_confirmation_id,
                )
            }
            PaymentReceipt::Error {
                payment_id,
                error,
                error_description,
                ..
            } => {
                check_non_empty("PaymentReceipt.payment_id", payment_id)?;
                check_non_empty("PaymentReceipt.error", error)?;
                check_non_empty("PaymentReceipt.error_description", error_description)
            }
        }
    }
}

impl Validate for Checkout {
    fn validate(&self) -> Result<()> {
        check_non_empty("Checkout.id", &self.id)?;
        check_currency("Checkout.currency", &self.currency)?;
        if let Some(merchant) = &self.merchant {
            merchant.validate()?;
        }
        for line_item in &self.line_items {
            line_item.item.validate()?;
            if line_item.quantity == 0 {
                return Err(validation("LineItem.quantity", "must be positive"));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Confirmation, JsonWebKey, PaymentInstrument};

    fn valid_jwk() -> JsonWebKey {
        JsonWebKey {
            x: Some("A".repeat(43)),
            y: Some("A".repeat(43)),
            ..JsonWebKey::default()
        }
    }

    #[test]
    fn amount_currency_validation() {
        let ok = Amount {
            amount: 100,
            currency: "USD".into(),
        };
        assert!(ok.validate().is_ok());
        let bad = Amount {
            amount: 100,
            currency: "usd".into(),
        };
        assert!(bad.validate().is_err());
        let negative = Amount {
            amount: -1,
            currency: "USD".into(),
        };
        assert!(negative.validate().is_err());
    }

    #[test]
    fn jwk_validation() {
        assert!(valid_jwk().validate().is_ok());
        let bad_kty = JsonWebKey {
            kty: "RSA".into(),
            ..JsonWebKey::default()
        };
        assert!(bad_kty.validate().is_err());
        let bad_x = JsonWebKey {
            x: Some("short".into()),
            ..JsonWebKey::default()
        };
        assert!(bad_x.validate().is_err());
    }

    #[test]
    fn open_payment_requires_cnf_jwk() {
        let mandate = OpenPaymentMandate {
            vct: OPEN_PAYMENT_MANDATE_VCT.into(),
            constraints: vec![],
            cnf: Confirmation::default(),
            payee: None,
            payment_amount: None,
            payment_instrument: None,
            pisp: None,
            execution_date: None,
            risk_data: None,
            iat: None,
            exp: None,
        };
        assert!(mandate.validate().is_err());
    }

    #[test]
    fn payment_mandate_vct_and_fields() {
        let mut mandate = PaymentMandate {
            vct: PAYMENT_MANDATE_VCT.into(),
            transaction_id: "tx_1".into(),
            payee: Merchant {
                id: "m-1".into(),
                name: "Shop".into(),
                website: None,
            },
            pisp: None,
            payment_amount: Amount {
                amount: 1000,
                currency: "USD".into(),
            },
            payment_instrument: PaymentInstrument {
                id: "pi-1".into(),
                r#type: "card".into(),
                description: None,
            },
            execution_date: None,
            risk_data: None,
            iat: None,
            exp: None,
        };
        assert!(mandate.validate().is_ok());
        mandate.vct = "wrong".into();
        assert!(mandate.validate().is_err());
    }

    #[test]
    fn constraint_ranges_validate() {
        let bad_range = PaymentConstraint::AmountRange {
            currency: "USD".into(),
            max: 100,
            min: Some(200),
        };
        assert!(bad_range.validate().is_err());
        let bad_date = PaymentConstraint::ExecutionDate {
            not_before: Some("2025-12-31".into()),
            not_after: Some("2025-01-01".into()),
        };
        assert!(bad_date.validate().is_err());
        let ok_date = PaymentConstraint::ExecutionDate {
            not_before: Some("2025-01-01".into()),
            not_after: Some("2025-12-31".into()),
        };
        assert!(ok_date.validate().is_ok());
    }
}
