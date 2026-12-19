//! AP2 v0.2 mandate payloads and constraints.
//!
//! Closed mandates authorize one specific action; open mandates authorize a
//! class of future actions constrained by a list of constraint objects.
//! Mandates are carried as SD-JWT payloads (`delegate_payload` claim); these
//! structs are the decoded JSON payloads.

use serde::{Deserialize, Serialize};

use super::common::{Amount, Confirmation, Merchant, PaymentInstrument, Pisp, RiskData};

/// `vct` claim of a closed Checkout Mandate.
pub const CHECKOUT_MANDATE_VCT: &str = "mandate.checkout.1";
/// `vct` claim of an open Checkout Mandate.
pub const OPEN_CHECKOUT_MANDATE_VCT: &str = "mandate.checkout.open.1";
/// `vct` claim of a closed Payment Mandate.
pub const PAYMENT_MANDATE_VCT: &str = "mandate.payment.1";
/// `vct` claim of an open Payment Mandate.
pub const OPEN_PAYMENT_MANDATE_VCT: &str = "mandate.payment.open.1";

fn default_checkout_vct() -> String {
    CHECKOUT_MANDATE_VCT.to_string()
}

fn default_open_checkout_vct() -> String {
    OPEN_CHECKOUT_MANDATE_VCT.to_string()
}

fn default_payment_vct() -> String {
    PAYMENT_MANDATE_VCT.to_string()
}

fn default_open_payment_vct() -> String {
    OPEN_PAYMENT_MANDATE_VCT.to_string()
}

/// An item that may satisfy a line-item requirement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcceptableItem {
    /// Unique identifier for the item, often the SKU.
    pub id: String,
    /// Title of the item.
    pub title: String,
}

/// A line item that must be present in the checkout.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineItemRequirement {
    /// Identifier for the line-item requirement.
    pub id: String,
    /// Items acceptable for this requirement. An empty list acts as a
    /// wildcard in the upstream evaluator.
    pub acceptable_items: Vec<AcceptableItem>,
    /// Required quantity of matching items (positive).
    pub quantity: u32,
}

/// A constraint on a future checkout action.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum CheckoutConstraint {
    /// Constrains the set of merchants this mandate may be used with.
    #[serde(rename = "checkout.allowed_merchants")]
    AllowedMerchants {
        /// Allowed merchants.
        allowed: Vec<Merchant>,
    },
    /// Defines the sets of line items that must be present in the checkout.
    #[serde(rename = "checkout.line_items")]
    LineItems {
        /// Line-item requirements.
        items: Vec<LineItemRequirement>,
    },
}

/// A closed Checkout Mandate authorizing one particular checkout.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckoutMandate {
    /// Verifiable Credential Type claim. Must be [`CHECKOUT_MANDATE_VCT`].
    #[serde(default = "default_checkout_vct")]
    pub vct: String,
    /// Base64url-encoded merchant-signed JWT of the checkout payload.
    pub checkout_jwt: String,
    /// Base64url-encoded hash of `checkout_jwt`.
    pub checkout_hash: String,
    /// Creation timestamp as Unix epoch seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iat: Option<i64>,
    /// Expiration timestamp as Unix epoch seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exp: Option<i64>,
}

/// An open Checkout Mandate authorizing future checkout actions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpenCheckoutMandate {
    /// Verifiable Credential Type claim. Must be
    /// [`OPEN_CHECKOUT_MANDATE_VCT`].
    #[serde(default = "default_open_checkout_vct")]
    pub vct: String,
    /// Constraints the future checkout must satisfy.
    pub constraints: Vec<CheckoutConstraint>,
    /// Key-binding confirmation claim for the agent that may present the
    /// closed mandate.
    pub cnf: Confirmation,
    /// Creation timestamp as Unix epoch seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iat: Option<i64>,
    /// Expiration timestamp as Unix epoch seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exp: Option<i64>,
}

/// Frequency of allowed recurrences for an agent-recurrence constraint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RecurrenceFrequency {
    /// On demand.
    OnDemand,
    /// Daily.
    Daily,
    /// Weekly.
    Weekly,
    /// Every two weeks.
    Biweekly,
    /// Monthly.
    Monthly,
    /// Quarterly.
    Quarterly,
    /// Annually.
    Annually,
}

/// A constraint on a future payment action.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum PaymentConstraint {
    /// Conditions for reusing this mandate multiple times.
    #[serde(rename = "payment.agent_recurrence")]
    AgentRecurrence {
        /// Frequency of allowed recurrences.
        frequency: RecurrenceFrequency,
        /// Optional maximum number of occurrences.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_occurrences: Option<u32>,
    },
    /// Constrains the payee to one of a set of merchants.
    #[serde(rename = "payment.allowed_payees")]
    AllowedPayees {
        /// Allowed payees.
        allowed: Vec<Merchant>,
    },
    /// Constrains the payment instrument to one of a set of instruments.
    #[serde(rename = "payment.allowed_payment_instruments")]
    AllowedPaymentInstruments {
        /// Allowed payment instruments.
        allowed: Vec<PaymentInstrument>,
    },
    /// Constrains the PISP to one of a set of providers.
    #[serde(rename = "payment.allowed_pisps")]
    AllowedPisps {
        /// Allowed PISPs.
        allowed: Vec<Pisp>,
    },
    /// Constrains the amount to be within a range, in minor units.
    #[serde(rename = "payment.amount_range")]
    AmountRange {
        /// ISO 4217 three-letter currency code.
        currency: String,
        /// Maximum allowed amount in minor units.
        max: i64,
        /// Minimal allowed amount in minor units. If absent, there is no
        /// minimum.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        min: Option<i64>,
    },
    /// Maximum total amount that may be spent, used with recurrence.
    #[serde(rename = "payment.budget")]
    Budget {
        /// Maximum budget in major currency units (matching upstream schema).
        max: f64,
        /// ISO 4217 three-letter currency code.
        currency: String,
    },
    /// Constrains the valid time window for payment execution.
    #[serde(rename = "payment.execution_date")]
    ExecutionDate {
        /// Earliest valid execution date.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        not_before: Option<String>,
        /// Latest valid execution date.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        not_after: Option<String>,
    },
    /// Constrains the payment to a specific checkout reference.
    #[serde(rename = "payment.reference")]
    PaymentReference {
        /// Digest of the associated open Checkout Mandate.
        conditional_transaction_id: String,
    },
}

/// A closed Payment Mandate authorizing payment for one particular checkout.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PaymentMandate {
    /// Verifiable Credential Type claim. Must be [`PAYMENT_MANDATE_VCT`].
    #[serde(default = "default_payment_vct")]
    pub vct: String,
    /// Base64url-encoded hash of the checkout JWT, identifying the checkout
    /// associated with this payment.
    pub transaction_id: String,
    /// The merchant receiving the payment.
    pub payee: Merchant,
    /// The Payment Initiation Service Provider, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pisp: Option<Pisp>,
    /// Final amount confirmed by the user, in minor units.
    pub payment_amount: Amount,
    /// The payment instrument used.
    pub payment_instrument: PaymentInstrument,
    /// ISO 8601 date of execution; absent means immediate execution.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_date: Option<String>,
    /// Risk signals collected by the trusted surface at creation time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub risk_data: Option<RiskData>,
    /// Creation timestamp as Unix epoch seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iat: Option<i64>,
    /// Expiration timestamp as Unix epoch seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exp: Option<i64>,
}

/// An open Payment Mandate authorizing future payment actions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpenPaymentMandate {
    /// Verifiable Credential Type claim. Must be
    /// [`OPEN_PAYMENT_MANDATE_VCT`].
    #[serde(default = "default_open_payment_vct")]
    pub vct: String,
    /// Constraints the future payment must satisfy.
    pub constraints: Vec<PaymentConstraint>,
    /// Key-binding confirmation claim for the agent that may present the
    /// closed mandate.
    pub cnf: Confirmation,
    /// Optional pre-set payee.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payee: Option<Merchant>,
    /// Optional pre-set payment amount.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payment_amount: Option<Amount>,
    /// Optional pre-set payment instrument.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payment_instrument: Option<PaymentInstrument>,
    /// Optional pre-set PISP.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pisp: Option<Pisp>,
    /// Optional pre-set execution date.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_date: Option<String>,
    /// Risk signals collected by the trusted surface at creation time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub risk_data: Option<RiskData>,
    /// Creation timestamp as Unix epoch seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iat: Option<i64>,
    /// Expiration timestamp as Unix epoch seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exp: Option<i64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checkout_mandate_defaults_vct_and_roundtrips() {
        let json = serde_json::json!({
            "checkout_jwt": "a.b.c",
            "checkout_hash": "hash",
            "iat": 1_777_342_376
        });
        let mandate: CheckoutMandate = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(mandate.vct, CHECKOUT_MANDATE_VCT);
        let back = serde_json::to_value(&mandate).unwrap();
        assert_eq!(back["vct"], CHECKOUT_MANDATE_VCT);
        assert_eq!(back["checkout_jwt"], "a.b.c");
        assert!(back.get("exp").is_none());
    }

    #[test]
    fn open_checkout_constraints_tagged_serde() {
        let json = serde_json::json!({
            "constraints": [
                {
                    "type": "checkout.allowed_merchants",
                    "allowed": [{"id": "m-1", "name": "Shop", "website": "https://shop.example"}]
                },
                {
                    "type": "checkout.line_items",
                    "items": [{
                        "id": "line_1",
                        "acceptable_items": [{"id": "SKU-1", "title": "Widget"}],
                        "quantity": 2
                    }]
                }
            ],
            "cnf": {"jwk": {"kty": "EC", "crv": "P-256"}},
            "iat": 100,
            "exp": 200
        });
        let mandate: OpenCheckoutMandate = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(mandate.vct, OPEN_CHECKOUT_MANDATE_VCT);
        assert_eq!(mandate.constraints.len(), 2);
        assert!(matches!(
            mandate.constraints[0],
            CheckoutConstraint::AllowedMerchants { .. }
        ));
        let back = serde_json::to_value(&mandate).unwrap();
        assert_eq!(back["constraints"], json["constraints"]);
    }

    #[test]
    fn open_payment_all_constraint_variants_serde() {
        let constraints = serde_json::json!([
            {"type": "payment.agent_recurrence", "frequency": "MONTHLY", "max_occurrences": 12},
            {"type": "payment.allowed_payees", "allowed": [{"id": "m-1", "name": "Shop"}]},
            {
                "type": "payment.allowed_payment_instruments",
                "allowed": [{"id": "pi-1", "type": "card", "description": "Card ••••4242"}]
            },
            {
                "type": "payment.allowed_pisps",
                "allowed": [{
                    "legal_name": "Example Pay Ltd.",
                    "brand_name": "ExamplePay",
                    "domain_name": "examplepay.com"
                }]
            },
            {"type": "payment.amount_range", "currency": "USD", "max": 5000, "min": 0},
            {"type": "payment.budget", "max": 1000.0, "currency": "USD"},
            {"type": "payment.execution_date", "not_before": "2025-01-01", "not_after": "2025-12-31"},
            {"type": "payment.reference", "conditional_transaction_id": "digest"}
        ]);
        let mandate: OpenPaymentMandate = serde_json::from_value(serde_json::json!({
            "constraints": constraints,
            "cnf": {"jwk": {"kty": "EC", "crv": "P-256"}}
        }))
        .unwrap();
        assert_eq!(mandate.constraints.len(), 8);
        assert_eq!(mandate.vct, OPEN_PAYMENT_MANDATE_VCT);
        let back = serde_json::to_value(&mandate).unwrap();
        assert_eq!(back["constraints"], constraints);
    }

    #[test]
    fn payment_mandate_roundtrip() {
        let json = serde_json::json!({
            "vct": "mandate.payment.1",
            "transaction_id": "tx_1",
            "payee": {"id": "m-1", "name": "Shop"},
            "payment_amount": {"amount": 19900, "currency": "USD"},
            "payment_instrument": {"id": "stub", "type": "card", "description": "Card ••••4242"},
            "execution_date": "2025-06-01",
            "risk_data": {"score": 95},
            "iat": 100,
            "exp": 200
        });
        let mandate: PaymentMandate = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(mandate.payment_amount.amount, 19900);
        assert_eq!(mandate.payment_instrument.r#type, "card");
        let back = serde_json::to_value(&mandate).unwrap();
        assert_eq!(back, json);
    }

    #[test]
    fn open_mandate_cnf_keeps_unknown_members() {
        let json = serde_json::json!({
            "constraints": [],
            "cnf": {
                "jwk": {"kty": "EC", "crv": "P-256", "x": "a", "y": "b"},
                "kid": "key-1"
            }
        });
        let mandate: OpenPaymentMandate = serde_json::from_value(json.clone()).unwrap();
        assert!(mandate.cnf.jwk.is_some());
        assert!(mandate.cnf.additional.contains_key("kid"));
        let back = serde_json::to_value(&mandate).unwrap();
        assert_eq!(back["cnf"]["kid"], json["cnf"]["kid"]);
        assert_eq!(back["cnf"]["jwk"]["x"], "a");
        assert_eq!(back["cnf"]["jwk"]["y"], "b");
        assert_eq!(back["cnf"]["jwk"]["alg"], "ES256");
    }
}
