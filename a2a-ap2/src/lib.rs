//! # a2a-ap2 — Agent Payments Protocol extension for A2A
//!
//! This crate implements the [AP2 (Agent Payments Protocol) v0.2](https://github.com/google-agentic-commerce/AP2)
//! as a companion library to `a2a-rs`. It provides:
//!
//! - Strongly-typed models for AP2 v0.2 mandates (closed and open Checkout
//!   and Payment Mandates), constraints, receipts, shared types, and UCP
//!   checkout objects
//! - ES256 key handling, compact JWTs, and SD-JWT / dSD-JWT delegation chains
//!   (`MandateClient`) with `cnf.jwk` key binding and selective disclosure
//! - Constraint evaluation for open mandates, including maximal-flow
//!   line-item matching
//! - Signed receipt creation and verification (`ReceiptClient`)
//! - A2A `Part::Data` helpers and `AgentExtension` builders using the AP2 v1
//!   extension URI and upstream data keys
//!
//! ## Quick Start
//!
//! ```rust
//! use a2a_ap2::{
//!     Amount, Ap2Role, EcSigningKey, MandateClient, Merchant, OpenPaymentMandate,
//!     PaymentConstraint, PaymentInstrument, PaymentMandate, VerifyOptions,
//!     ap2_extension,
//! };
//!
//! // Declare AP2 support in an agent card.
//! let ext = ap2_extension(vec![Ap2Role::ShoppingAgent], false);
//!
//! // Issue an open mandate binding a future agent key.
//! let user_key = EcSigningKey::from_scalar_bytes(&[1u8; 32], Some("user".into())).unwrap();
//! let agent_key = EcSigningKey::from_scalar_bytes(&[2u8; 32], Some("agent".into())).unwrap();
//! let client = MandateClient::new();
//!
//! let open = OpenPaymentMandate {
//!     vct: a2a_ap2::OPEN_PAYMENT_MANDATE_VCT.into(),
//!     constraints: vec![PaymentConstraint::AmountRange {
//!         currency: "USD".into(),
//!         max: 5000,
//!         min: None,
//!     }],
//!     cnf: agent_key.verifying_key().to_confirmation(),
//!     payee: None,
//!     payment_amount: None,
//!     payment_instrument: None,
//!     pisp: None,
//!     execution_date: None,
//!     risk_data: None,
//!     iat: None,
//!     exp: None,
//! };
//! let open_token = client.create(&open, &user_key, None).unwrap();
//!
//! // Present a closed payment mandate as a delegation hop.
//! let closed = PaymentMandate {
//!     vct: a2a_ap2::PAYMENT_MANDATE_VCT.into(),
//!     transaction_id: "tx_1".into(),
//!     payee: Merchant { id: "m-1".into(), name: "Shop".into(), website: None },
//!     pisp: None,
//!     payment_amount: Amount { amount: 2500, currency: "USD".into() },
//!     payment_instrument: PaymentInstrument {
//!         id: "card-1".into(),
//!         r#type: "card".into(),
//!         description: None,
//!     },
//!     execution_date: None,
//!     risk_data: None,
//!     iat: None,
//!     exp: None,
//! };
//! let chain = client
//!     .present(&agent_key, &open_token, &closed, "merchant", "nonce-1")
//!     .unwrap();
//! let payloads = client
//!     .verify_chain(&chain, &user_key.verifying_key(), &VerifyOptions::default())
//!     .unwrap();
//! assert_eq!(payloads.len(), 2);
//! ```

pub mod chains;
pub mod constraints;
pub mod crypto;
pub mod error;
pub mod extension;
pub mod helpers;
pub mod mandate;
pub mod receipts;
pub mod sdjwt;
pub mod types;
pub mod validation;

// AP2 v0.2 is the crate's only supported protocol generation, exposed at the
// crate root.
pub use chains::{CheckoutMandateChain, PaymentMandateChain};
pub use constraints::{
    MandateContext, check_checkout_constraints, check_payment_constraints,
    check_preset_payment_claims, evaluate_line_items_max_flow, merchant_matches,
};
pub use crypto::{
    EcSigningKey, EcVerifyingKey, b64url_decode, b64url_encode, compute_sha256_b64url, decode_jwt,
    hash_b64url, now_unix_seconds, sign_jwt, verify_jwt,
};
pub use error::{Ap2Error, Result};
pub use extension::{
    AP2_EXTENSION_URI, Ap2Role, EXTENSION_URI, ap2_extension, get_ap2_roles, has_ap2_role,
    supports_ap2, with_ap2,
};
pub use helpers::{
    CHECKOUT_MANDATE_SD_JWT_DATA_KEY, PAYMENT_MANDATE_SD_JWT_DATA_KEY, PAYMENT_RECEIPT_DATA_KEY,
    checkout_mandate_sd_jwt_artifact, checkout_mandate_sd_jwt_to_part,
    extract_checkout_mandate_sd_jwt, extract_payment_mandate_sd_jwt, extract_payment_receipt,
    find_checkout_mandate_sd_jwt, find_checkout_mandate_sd_jwt_in_parts,
    find_payment_mandate_sd_jwt, find_payment_mandate_sd_jwt_in_parts,
    find_payment_receipt_in_parts, payment_mandate_sd_jwt_message, payment_mandate_sd_jwt_to_part,
    payment_receipt_to_part,
};
pub use mandate::{MandateClient, PresentOptions, VerifiedMandate};
pub use receipts::ReceiptClient;
pub use sdjwt::{
    HashMode, ParsedToken, PublicKeyProvider, SdMetadata, TYP_KB_INTERMEDIATE, TYP_KB_TERMINAL,
    TYP_ROOT, VerifyOptions, closed_mandate_reference, compute_binding, compute_disclosure_digest,
    compute_issuer_jwt_hash, compute_sd_hash, get_closed_mandate_jwt, parse_chain, parse_token,
    verify_chain, verify_chain_with_options,
};
pub use types::*;
pub use validation::Validate;
