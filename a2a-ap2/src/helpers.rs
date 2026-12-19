//! Helpers for carrying AP2 v0.2 artifacts in A2A messages and artifacts.
//!
//! In v0.2 mandates travel as opaque SD-JWT compact strings in `Part::Data`
//! values under the upstream well-known keys. Receipts are JSON objects under
//! `ap2.PaymentReceipt`.

use a2a_rs::{Artifact, Message, Part, Role};
use serde_json::{Map, Value};

use super::types::PaymentReceipt;
use crate::error::Result;

/// Data-part key for a checkout mandate SD-JWT chain.
pub const CHECKOUT_MANDATE_SD_JWT_DATA_KEY: &str = "ap2.mandates.CheckoutMandateSdJwt";
/// Data-part key for a payment mandate SD-JWT chain.
pub const PAYMENT_MANDATE_SD_JWT_DATA_KEY: &str = "ap2.mandates.PaymentMandateSdJwt";
/// Data-part key for a payment receipt object.
pub const PAYMENT_RECEIPT_DATA_KEY: &str = "ap2.PaymentReceipt";

fn data_part_from_map(data: Map<String, Value>) -> Result<Part> {
    let proto_val =
        serde_json::from_value::<::buffa_types::google::protobuf::Value>(Value::Object(data))?;
    Ok(Part::data(proto_val))
}

fn string_data_part(key: &str, value: &str) -> Result<Part> {
    let mut data = Map::new();
    data.insert(key.to_string(), Value::String(value.to_string()));
    data_part_from_map(data)
}

/// Wrap a checkout mandate SD-JWT chain in a `Part::Data`.
pub fn checkout_mandate_sd_jwt_to_part(sd_jwt: &str) -> Result<Part> {
    string_data_part(CHECKOUT_MANDATE_SD_JWT_DATA_KEY, sd_jwt)
}

/// Wrap a payment mandate SD-JWT chain in a `Part::Data`.
pub fn payment_mandate_sd_jwt_to_part(sd_jwt: &str) -> Result<Part> {
    string_data_part(PAYMENT_MANDATE_SD_JWT_DATA_KEY, sd_jwt)
}

/// Wrap a payment receipt in a `Part::Data`.
pub fn payment_receipt_to_part(receipt: &PaymentReceipt) -> Result<Part> {
    let mut data = Map::new();
    data.insert(
        PAYMENT_RECEIPT_DATA_KEY.to_string(),
        serde_json::to_value(receipt)?,
    );
    data_part_from_map(data)
}

fn data_value(part: &Part) -> Option<Value> {
    match &part.content {
        Some(a2a_rs::domain::generated::part::Content::Data(data)) => {
            serde_json::to_value(data).ok().map(normalize_proto_numbers)
        }
        _ => None,
    }
}

/// Protobuf `Value` has only a double number type, so `serde_json` round-trips
/// integral values like `1` as `1.0`. Restore integer representation before
/// deserializing typed payloads containing `i64` fields.
fn normalize_proto_numbers(value: Value) -> Value {
    match value {
        Value::Number(number) => {
            if let Some(f) = number.as_f64()
                && number.as_i64().is_none()
                && number.as_u64().is_none()
                && f.fract() == 0.0
                && f >= i64::MIN as f64
                && f <= i64::MAX as f64
            {
                return Value::Number(serde_json::Number::from(f as i64));
            }
            Value::Number(number)
        }
        Value::Array(items) => {
            Value::Array(items.into_iter().map(normalize_proto_numbers).collect())
        }
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(k, v)| (k, normalize_proto_numbers(v)))
                .collect(),
        ),
        other => other,
    }
}

fn extract_string(part: &Part, key: &str) -> Result<Option<String>> {
    let Some(value) = data_value(part) else {
        return Ok(None);
    };
    let Some(map) = value.as_object() else {
        return Ok(None);
    };
    let Some(field) = map.get(key) else {
        return Ok(None);
    };
    let Some(s) = field.as_str() else {
        return Ok(None);
    };
    Ok(Some(s.to_string()))
}

fn extract_typed<T: serde::de::DeserializeOwned>(part: &Part, key: &str) -> Result<Option<T>> {
    let Some(value) = data_value(part) else {
        return Ok(None);
    };
    let Some(map) = value.as_object() else {
        return Ok(None);
    };
    let Some(field) = map.get(key) else {
        return Ok(None);
    };
    let t = serde_json::from_value(field.clone())?;
    Ok(Some(t))
}

/// Extract a checkout mandate SD-JWT from a single part.
pub fn extract_checkout_mandate_sd_jwt(part: &Part) -> Result<Option<String>> {
    extract_string(part, CHECKOUT_MANDATE_SD_JWT_DATA_KEY)
}

/// Extract a payment mandate SD-JWT from a single part.
pub fn extract_payment_mandate_sd_jwt(part: &Part) -> Result<Option<String>> {
    extract_string(part, PAYMENT_MANDATE_SD_JWT_DATA_KEY)
}

/// Extract a payment receipt from a single part.
pub fn extract_payment_receipt(part: &Part) -> Result<Option<PaymentReceipt>> {
    extract_typed(part, PAYMENT_RECEIPT_DATA_KEY)
}

fn find_string_in_parts(parts: &[Part], key: &str) -> Result<Option<String>> {
    for part in parts {
        if let Some(found) = extract_string(part, key)? {
            return Ok(Some(found));
        }
    }
    Ok(None)
}

/// Find the first checkout mandate SD-JWT in a slice of parts.
pub fn find_checkout_mandate_sd_jwt_in_parts(parts: &[Part]) -> Result<Option<String>> {
    find_string_in_parts(parts, CHECKOUT_MANDATE_SD_JWT_DATA_KEY)
}

/// Find the first payment mandate SD-JWT in a slice of parts.
pub fn find_payment_mandate_sd_jwt_in_parts(parts: &[Part]) -> Result<Option<String>> {
    find_string_in_parts(parts, PAYMENT_MANDATE_SD_JWT_DATA_KEY)
}

/// Find the first payment receipt in a slice of parts.
pub fn find_payment_receipt_in_parts(parts: &[Part]) -> Result<Option<PaymentReceipt>> {
    for part in parts {
        if let Some(found) = extract_payment_receipt(part)? {
            return Ok(Some(found));
        }
    }
    Ok(None)
}

/// Find a payment mandate SD-JWT in a message's parts.
pub fn find_payment_mandate_sd_jwt(message: &Message) -> Result<Option<String>> {
    find_payment_mandate_sd_jwt_in_parts(&message.parts)
}

/// Find a checkout mandate SD-JWT in an artifact's parts.
pub fn find_checkout_mandate_sd_jwt(artifact: &Artifact) -> Result<Option<String>> {
    find_checkout_mandate_sd_jwt_in_parts(&artifact.parts)
}

/// Create a user `Message` carrying a payment mandate SD-JWT.
pub fn payment_mandate_sd_jwt_message(sd_jwt: &str, message_id: String) -> Result<Message> {
    let part = payment_mandate_sd_jwt_to_part(sd_jwt)?;
    Ok(Message::builder()
        .role(Role::User)
        .parts(vec![part])
        .message_id(message_id)
        .extensions(vec![super::extension::EXTENSION_URI.to_string()])
        .build())
}

/// Create an `Artifact` carrying a checkout mandate SD-JWT.
pub fn checkout_mandate_sd_jwt_artifact(
    sd_jwt: &str,
    artifact_id: String,
    name: Option<String>,
) -> Result<Artifact> {
    let part = checkout_mandate_sd_jwt_to_part(sd_jwt)?;
    Ok(Artifact {
        artifact_id,
        name: name.unwrap_or_default(),
        description: String::new(),
        parts: vec![part],
        metadata: ::buffa::MessageField::none(),
        extensions: vec![super::extension::EXTENSION_URI.to_string()],
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mandate_sd_jwt_part_roundtrip() {
        let token = "header.payload.sig~disclosure~";
        let part = payment_mandate_sd_jwt_to_part(token).unwrap();
        assert_eq!(
            extract_payment_mandate_sd_jwt(&part).unwrap().as_deref(),
            Some(token)
        );
        assert!(extract_checkout_mandate_sd_jwt(&part).unwrap().is_none());

        let msg = payment_mandate_sd_jwt_message(token, "msg-1".into()).unwrap();
        assert_eq!(
            find_payment_mandate_sd_jwt(&msg).unwrap().as_deref(),
            Some(token)
        );
        assert_eq!(msg.extensions[0], super::super::extension::EXTENSION_URI);

        let art = checkout_mandate_sd_jwt_artifact(token, "art-1".into(), Some("Checkout".into()))
            .unwrap();
        assert_eq!(
            find_checkout_mandate_sd_jwt(&art).unwrap().as_deref(),
            Some(token)
        );
    }

    #[test]
    fn receipt_part_roundtrip() {
        let receipt = PaymentReceipt::success("psp", 1, "ref", "pay", "psp1", "net1");
        let part = payment_receipt_to_part(&receipt).unwrap();
        assert_eq!(
            extract_payment_receipt(&part).unwrap(),
            Some(receipt.clone())
        );
        assert_eq!(
            find_payment_receipt_in_parts(&[Part::text("hello".into()), part]).unwrap(),
            Some(receipt)
        );
    }

    #[test]
    fn text_part_extracts_none() {
        let part = Part::text("hello".into());
        assert!(extract_payment_mandate_sd_jwt(&part).unwrap().is_none());
        assert!(extract_payment_receipt(&part).unwrap().is_none());
    }
}
