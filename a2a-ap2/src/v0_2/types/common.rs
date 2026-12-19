//! Shared AP2 v0.2 value types.
//!
//! These mirror the JSON schemas under `code/sdk/schemas/ap2/types/` in the
//! upstream AP2 repository. Monetary amounts are integer minor units (cents,
//! pence, ...), matching the protocol's wire format; floats are never used
//! for money.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// An amount in integer minor units of an ISO 4217 currency.
///
/// For example `{ "amount": 27999, "currency": "USD" }` is `$279.99`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Amount {
    /// Amount in minor units, according to ISO 4217.
    pub amount: i64,
    /// Three-letter ISO 4217 alphabetic currency code.
    pub currency: String,
}

/// A merchant participating in an AP2 flow.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Merchant {
    /// Unique identifier for the merchant.
    pub id: String,
    /// Human-readable name of the merchant.
    pub name: String,
    /// Website belonging to the merchant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub website: Option<String>,
}

/// An instrument used to pay (card, bank account, ...).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaymentInstrument {
    /// Unique identifier for this instrument.
    pub id: String,
    /// String identifying this category of instrument (e.g. `"card"`).
    #[serde(rename = "type")]
    pub r#type: String,
    /// Description shown to the user for informational purposes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// A Payment Initiation Service Provider (PISP).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pisp {
    /// Legal name of the PISP.
    pub legal_name: String,
    /// Brand name of the PISP.
    pub brand_name: String,
    /// Domain name secured by the PISP's eIDAS QWAC certificate.
    pub domain_name: String,
}

/// A product item as carried in a UCP checkout line item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProductItem {
    /// Product identifier, often the SKU.
    pub id: String,
    /// Product title.
    pub title: String,
    /// Unit price in the currency's minor unit (non-negative).
    pub price: i64,
    /// Product image URI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_url: Option<String>,
}

/// Public key use for a JWK.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum KeyUse {
    /// Signature verification.
    Sig,
    /// Encryption.
    Enc,
}

/// Key operation for a JWK.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum KeyOperation {
    /// Sign.
    #[serde(rename = "sign")]
    Sign,
    /// Verify.
    #[serde(rename = "verify")]
    Verify,
    /// Encrypt.
    #[serde(rename = "encrypt")]
    Encrypt,
    /// Decrypt.
    #[serde(rename = "decrypt")]
    Decrypt,
    /// Wrap a key.
    #[serde(rename = "wrapKey")]
    WrapKey,
    /// Unwrap a key.
    #[serde(rename = "unwrapKey")]
    UnwrapKey,
    /// Derive a key.
    #[serde(rename = "deriveKey")]
    DeriveKey,
    /// Derive bits.
    #[serde(rename = "deriveBits")]
    DeriveBits,
}

/// An EC P-256 public key in JWK format (RFC 7517).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JsonWebKey {
    /// Key type. Always `"EC"`.
    pub kty: String,
    /// Curve name. Always `"P-256"`.
    #[serde(default = "default_p256")]
    pub crv: String,
    /// Base64url-encoded x coordinate (43 characters, 32 bytes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<String>,
    /// Base64url-encoded y coordinate (43 characters, 32 bytes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<String>,
    /// Public key use.
    #[serde(rename = "use", default, skip_serializing_if = "Option::is_none")]
    pub key_use: Option<KeyUse>,
    /// Intended key operations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_ops: Option<Vec<KeyOperation>>,
    /// Algorithm. Always `"ES256"`.
    #[serde(default = "default_es256")]
    pub alg: String,
    /// Key ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kid: Option<String>,
    /// URI pointing to an X.509 certificate or chain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x5u: Option<String>,
    /// X.509 certificate chain (base64 DER).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x5c: Option<Vec<String>>,
    /// X.509 SHA-1 thumbprint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x5t: Option<String>,
    /// X.509 SHA-256 thumbprint.
    #[serde(
        rename = "x5t#S256",
        alias = "x5t_S256",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub x5t_s256: Option<String>,
}

fn default_p256() -> String {
    "P-256".to_string()
}

fn default_es256() -> String {
    "ES256".to_string()
}

impl Default for JsonWebKey {
    fn default() -> Self {
        Self {
            kty: "EC".to_string(),
            crv: default_p256(),
            x: None,
            y: None,
            key_use: None,
            key_ops: None,
            alg: default_es256(),
            kid: None,
            x5u: None,
            x5c: None,
            x5t: None,
            x5t_s256: None,
        }
    }
}

/// An EC P-256 private JWK, with the `d` parameter alongside the public fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EcPrivateJwk {
    /// Public key parameters.
    #[serde(flatten)]
    pub public: JsonWebKey,
    /// Base64url-encoded private scalar `d` (43 characters, 32 bytes).
    pub d: String,
}

/// Confirmation claim defined in RFC 7800 section 3.1.
///
/// AP2 uses `cnf.jwk` to bind an open mandate to the agent key that may
/// present subsequent delegation hops.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Confirmation {
    /// The agent's public key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jwk: Option<JsonWebKey>,
    /// Any additional confirmation members defined by future extensions.
    #[serde(flatten)]
    pub additional: BTreeMap<String, Value>,
}

impl Confirmation {
    /// Build a confirmation binding to `jwk`.
    pub fn from_jwk(jwk: JsonWebKey) -> Self {
        Self {
            jwk: Some(jwk),
            additional: BTreeMap::new(),
        }
    }
}

/// Opaque map of risk signals collected by a trusted surface at mandate creation.
pub type RiskData = Map<String, Value>;
