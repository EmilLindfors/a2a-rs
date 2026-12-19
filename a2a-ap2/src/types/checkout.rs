//! UCP Checkout types carried inside a merchant-signed `checkout_jwt`.
//!
//! AP2 is agnostic to the checkout object's contents, but defines constraint
//! evaluation against the Universal Commerce Protocol (UCP) Checkout shape.
//! Unknown properties are preserved in [`Checkout::extra`] so a checkout parsed
//! here round-trips through the crate without losing data.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::common::{Merchant, ProductItem};

/// A cost breakdown entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Total {
    /// Cost category (`subtotal`, `discount`, `tax`, `total`, ...).
    #[serde(rename = "type")]
    pub r#type: String,
    /// Optional display text for the entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_text: Option<String>,
    /// Signed amount in minor currency units.
    pub amount: i64,
}

/// A link associated with a checkout.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Link {
    /// Link type (e.g. `privacy_policy`).
    #[serde(rename = "type")]
    pub r#type: String,
    /// Destination URL.
    pub url: String,
    /// Optional human-readable title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

/// A line item in a UCP checkout.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineItem {
    /// Unique line-item identifier.
    pub id: String,
    /// Product details for the line item.
    pub item: ProductItem,
    /// Quantity being purchased.
    pub quantity: u32,
    /// Per-line-item totals breakdown.
    pub totals: Vec<Total>,
    /// Parent line-item identifier for nested structures.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
}

/// Checkout state indicating the current phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckoutStatus {
    /// Checkout is not yet complete.
    Incomplete,
    /// Requires user or agent escalation.
    RequiresEscalation,
    /// Ready to be completed.
    ReadyForComplete,
    /// Completion is in progress.
    CompleteInProgress,
    /// Checkout is complete.
    Completed,
    /// Checkout was canceled.
    Canceled,
}

/// UCP Checkout object (dev.ucp.shopping.checkout 2026-04-08).
///
/// The `merchant` field is an AP2 extension used for mandate binding.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Checkout {
    /// Unique identifier of the checkout session.
    pub id: String,
    /// The merchant associated with the checkout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merchant: Option<Merchant>,
    /// Line items in the checkout.
    pub line_items: Vec<LineItem>,
    /// Checkout state.
    pub status: CheckoutStatus,
    /// ISO 4217 three-letter currency code.
    pub currency: String,
    /// Pricing breakdown (subtotal, total, ...).
    pub totals: Vec<Total>,
    /// Associated links.
    pub links: Vec<Link>,
    /// Expiration timestamp, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    /// URL to continue the checkout, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continue_url: Option<String>,
    /// Additional UCP properties (buyer, messages, protocol extensions).
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checkout_roundtrip_preserves_extra_fields() {
        let json = serde_json::json!({
            "id": "chk_1",
            "merchant": {"id": "m-1", "name": "Shop"},
            "line_items": [{
                "id": "li_1",
                "item": {"id": "SKU-1", "title": "Widget", "price": 1000},
                "quantity": 2,
                "totals": [{"type": "total", "amount": 2000}]
            }],
            "status": "incomplete",
            "currency": "USD",
            "totals": [
                {"type": "subtotal", "amount": 2000},
                {"type": "total", "amount": 2000}
            ],
            "links": [{"type": "privacy_policy", "url": "https://example.com/privacy"}],
            "buyer": {"first_name": "Alice"},
            "expires_at": "2026-12-31T23:59:59Z"
        });
        let checkout: Checkout = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(checkout.status, CheckoutStatus::Incomplete);
        assert_eq!(checkout.line_items[0].item.id, "SKU-1");
        assert!(checkout.extra.contains_key("buyer"));
        let back = serde_json::to_value(&checkout).unwrap();
        assert_eq!(back, json);
    }

    #[test]
    fn all_checkout_statuses_serde() {
        for (wire, status) in [
            ("incomplete", CheckoutStatus::Incomplete),
            ("requires_escalation", CheckoutStatus::RequiresEscalation),
            ("ready_for_complete", CheckoutStatus::ReadyForComplete),
            ("complete_in_progress", CheckoutStatus::CompleteInProgress),
            ("completed", CheckoutStatus::Completed),
            ("canceled", CheckoutStatus::Canceled),
        ] {
            let parsed: CheckoutStatus =
                serde_json::from_value(serde_json::Value::String(wire.into())).unwrap();
            assert_eq!(parsed, status);
            let back = serde_json::to_value(status).unwrap();
            assert_eq!(back, wire);
        }
    }
}
