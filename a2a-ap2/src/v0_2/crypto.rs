//! Cryptographic primitives for AP2 v0.2: base64url, hashing, P-256 keys, and
//! compact ES256 JWTs.

use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use p256::ecdsa::signature::{Signer, Verifier};
use p256::ecdsa::{Signature, SigningKey, VerifyingKey};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256, Sha384, Sha512};

use crate::error::{Ap2Error, Result};

use super::types::{Confirmation, EcPrivateJwk, JsonWebKey};

/// Encode bytes as unpadded base64url (RFC 4648 §5).
pub fn b64url_encode(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Decode an unpadded base64url string.
pub fn b64url_decode(value: &str) -> Result<Vec<u8>> {
    URL_SAFE_NO_PAD
        .decode(value)
        .map_err(|e| Ap2Error::TokenError(format!("invalid base64url: {e}")))
}

/// Return the base64url-encoded SHA-256 digest of `data`'s UTF-8 bytes.
pub fn compute_sha256_b64url(data: &str) -> String {
    b64url_encode(&Sha256::digest(data.as_bytes()))
}

/// Hash `data` with the named SD-JWT algorithm and base64url-encode the digest.
///
/// Supported values are `"sha-256"`, `"sha-384"`, and `"sha-512"`. `None`
/// defaults to SHA-256, as required by the AP2 specification.
pub fn hash_b64url(sd_alg: Option<&str>, data: &str) -> Result<String> {
    let bytes = data.as_bytes();
    let digest: Vec<u8> = match sd_alg.unwrap_or("sha-256") {
        "sha-256" => Sha256::digest(bytes).to_vec(),
        "sha-384" => Sha384::digest(bytes).to_vec(),
        "sha-512" => Sha512::digest(bytes).to_vec(),
        other => {
            return Err(Ap2Error::TokenError(format!(
                "unsupported _sd_alg: {other}"
            )));
        }
    };
    Ok(b64url_encode(&digest))
}

/// Current Unix timestamp in seconds.
pub fn now_unix_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// An EC P-256 signing key with an optional JWT `kid`.
#[derive(Clone)]
pub struct EcSigningKey {
    key: SigningKey,
    kid: Option<String>,
}

impl std::fmt::Debug for EcSigningKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EcSigningKey")
            .field("kid", &self.kid)
            .finish_non_exhaustive()
    }
}

impl EcSigningKey {
    /// Build a signing key from a 32-byte big-endian private scalar.
    pub fn from_scalar_bytes(bytes: &[u8], kid: Option<String>) -> Result<Self> {
        if bytes.len() != 32 {
            return Err(Ap2Error::CryptoError(format!(
                "P-256 private scalar must be 32 bytes, got {}",
                bytes.len()
            )));
        }
        let key = SigningKey::from_slice(bytes)
            .map_err(|_| Ap2Error::CryptoError("invalid P-256 private scalar".into()))?;
        Ok(Self { key, kid })
    }

    /// Build a signing key from a private JWK.
    pub fn from_jwk(jwk: &EcPrivateJwk) -> Result<Self> {
        let d = b64url_decode(&jwk.d)?;
        let signing = Self::from_scalar_bytes(&d, jwk.public.kid.clone())?;
        let derived = signing.verifying_key().to_jwk();
        if (jwk.public.x.is_some() || jwk.public.y.is_some())
            && (jwk.public.x != derived.x || jwk.public.y != derived.y)
        {
            return Err(Ap2Error::CryptoError(
                "private JWK public coordinates do not match d".into(),
            ));
        }
        Ok(signing)
    }

    /// The corresponding verifying key.
    pub fn verifying_key(&self) -> EcVerifyingKey {
        EcVerifyingKey {
            key: *self.key.verifying_key(),
        }
    }

    /// Export the private key as a JWK.
    pub fn to_jwk(&self) -> EcPrivateJwk {
        let mut public = self.verifying_key().to_jwk();
        public.kid = self.kid.clone();
        EcPrivateJwk {
            public,
            d: b64url_encode(&self.key.to_bytes()),
        }
    }

    /// The key identifier included in JWT headers when set.
    pub fn kid(&self) -> Option<&str> {
        self.kid.as_deref()
    }

    pub(crate) fn sign_es256(&self, signing_input: &[u8]) -> Result<Vec<u8>> {
        let signature: Signature = self.key.sign(signing_input);
        Ok(signature.to_bytes().to_vec())
    }
}

/// An EC P-256 verifying (public) key.
#[derive(Clone)]
pub struct EcVerifyingKey {
    key: VerifyingKey,
}

impl std::fmt::Debug for EcVerifyingKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EcVerifyingKey").finish_non_exhaustive()
    }
}

impl EcVerifyingKey {
    /// Parse a verifying key from a public JWK.
    pub fn from_jwk(jwk: &JsonWebKey) -> Result<Self> {
        if jwk.kty != "EC" {
            return Err(Ap2Error::CryptoError(format!(
                "unsupported JWK key type: {}",
                jwk.kty
            )));
        }
        if jwk.crv != "P-256" {
            return Err(Ap2Error::CryptoError(format!(
                "unsupported JWK curve: {}",
                jwk.crv
            )));
        }
        if jwk.alg != "ES256" {
            return Err(Ap2Error::CryptoError(format!(
                "unsupported JWK algorithm: {}",
                jwk.alg
            )));
        }
        let (Some(x), Some(y)) = (&jwk.x, &jwk.y) else {
            return Err(Ap2Error::CryptoError(
                "JWK is missing x or y coordinate".into(),
            ));
        };
        let x = b64url_decode(x)?;
        let y = b64url_decode(y)?;
        if x.len() != 32 || y.len() != 32 {
            return Err(Ap2Error::CryptoError(
                "P-256 JWK coordinates must each be 32 bytes".into(),
            ));
        }
        let mut sec1 = Vec::with_capacity(65);
        sec1.push(0x04);
        sec1.extend_from_slice(&x);
        sec1.extend_from_slice(&y);
        Self::from_sec1_bytes(&sec1)
    }

    /// Parse a verifying key from a SEC1-encoded point.
    pub fn from_sec1_bytes(bytes: &[u8]) -> Result<Self> {
        let key = VerifyingKey::from_sec1_bytes(bytes)
            .map_err(|_| Ap2Error::CryptoError("invalid P-256 public key".into()))?;
        Ok(Self { key })
    }

    /// Export as a public JWK.
    pub fn to_jwk(&self) -> JsonWebKey {
        let sec1 = self.key.to_sec1_bytes();
        let mut jwk = JsonWebKey::default();
        if sec1.len() == 65 && sec1[0] == 0x04 {
            jwk.x = Some(b64url_encode(&sec1[1..33]));
            jwk.y = Some(b64url_encode(&sec1[33..65]));
        }
        jwk
    }

    /// Build a `cnf` confirmation claim binding to this key.
    pub fn to_confirmation(&self) -> Confirmation {
        Confirmation::from_jwk(self.to_jwk())
    }

    pub(crate) fn verify_es256(&self, signing_input: &[u8], signature: &[u8]) -> Result<()> {
        let signature = Signature::from_slice(signature)
            .map_err(|_| Ap2Error::CryptoError("invalid ES256 signature encoding".into()))?;
        self.key
            .verify(signing_input, &signature)
            .map_err(|_| Ap2Error::CryptoError("ES256 signature verification failed".into()))
    }
}

/// A decoded compact JWT (header and payload, signature not yet verified).
#[derive(Debug, Clone)]
pub struct DecodedJwt {
    /// Decoded JOSE header.
    pub header: Map<String, Value>,
    /// Decoded JWT payload.
    pub payload: Map<String, Value>,
    /// The `base64url(header).base64url(payload)` signing input.
    pub signing_input: String,
    /// The signature bytes decoded from the third segment.
    pub signature: Vec<u8>,
}

/// Parse a compact JWT without verifying its signature.
pub fn decode_jwt(token: &str) -> Result<DecodedJwt> {
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() != 3 {
        return Err(Ap2Error::TokenError(
            "malformed JWT: expected header.payload.signature".into(),
        ));
    }
    let header = decode_jwt_json_segment(parts[0], "header")?;
    let payload = decode_jwt_json_segment(parts[1], "payload")?;
    let signature = b64url_decode(parts[2])?;
    Ok(DecodedJwt {
        header,
        payload,
        signing_input: format!("{}.{}", parts[0], parts[1]),
        signature,
    })
}

/// Decode one base64url-encoded JWT JSON object segment.
pub(crate) fn decode_jwt_json_segment(segment: &str, name: &str) -> Result<Map<String, Value>> {
    let bytes = b64url_decode(segment)?;
    let value: Value = serde_json::from_slice(&bytes)
        .map_err(|e| Ap2Error::TokenError(format!("cannot parse JWT {name}: {e}")))?;
    match value {
        Value::Object(map) => Ok(map),
        _ => Err(Ap2Error::TokenError(format!(
            "JWT {name} must decode to a JSON object"
        ))),
    }
}

/// Sign `payload` as a compact ES256 JWT.
///
/// The header defaults `alg` to `"ES256"` if absent; any other algorithm is
/// rejected.
pub fn sign_jwt(
    header: &Map<String, Value>,
    payload: &Map<String, Value>,
    key: &EcSigningKey,
) -> Result<String> {
    let mut header = header.clone();
    match header.get("alg").and_then(Value::as_str) {
        Some("ES256") => {}
        Some(other) => {
            return Err(Ap2Error::CryptoError(format!(
                "unsupported signing algorithm: {other}"
            )));
        }
        None => {
            header.insert("alg".into(), Value::String("ES256".into()));
        }
    }
    let header_json = serde_json::to_vec(&Value::Object(header))?;
    let payload_json = serde_json::to_vec(&Value::Object(payload.clone()))?;
    let signing_input = format!(
        "{}.{}",
        b64url_encode(&header_json),
        b64url_encode(&payload_json)
    );
    let signature = key.sign_es256(signing_input.as_bytes())?;
    Ok(format!("{signing_input}.{}", b64url_encode(&signature)))
}

/// Verify a compact ES256 JWT and return its payload.
pub fn verify_jwt(token: &str, key: &EcVerifyingKey) -> Result<Map<String, Value>> {
    let decoded = decode_jwt(token)?;
    match decoded.header.get("alg").and_then(Value::as_str) {
        Some("ES256") => {}
        Some(other) => {
            return Err(Ap2Error::CryptoError(format!(
                "unsupported JWT algorithm: {other}"
            )));
        }
        None => {
            return Err(Ap2Error::TokenError("JWT header is missing alg".into()));
        }
    }
    key.verify_es256(decoded.signing_input.as_bytes(), &decoded.signature)?;
    Ok(decoded.payload)
}

/// Verify a compact ES256 JWT and return its decoded header and payload.
pub fn verify_jwt_decoded(token: &str, key: &EcVerifyingKey) -> Result<DecodedJwt> {
    let decoded = decode_jwt(token)?;
    match decoded.header.get("alg").and_then(Value::as_str) {
        Some("ES256") => {}
        Some(other) => {
            return Err(Ap2Error::CryptoError(format!(
                "unsupported JWT algorithm: {other}"
            )));
        }
        None => return Err(Ap2Error::TokenError("JWT header is missing alg".into())),
    }
    key.verify_es256(decoded.signing_input.as_bytes(), &decoded.signature)?;
    Ok(decoded)
}

/// Build a JOSE header map with `alg: ES256`, optional `typ`, and optional `kid`.
pub(crate) fn jose_header(typ: Option<&str>, kid: Option<&str>) -> Map<String, Value> {
    let mut header = Map::new();
    header.insert("alg".into(), Value::String("ES256".into()));
    if let Some(typ) = typ {
        header.insert("typ".into(), Value::String(typ.into()));
    }
    if let Some(kid) = kid {
        header.insert("kid".into(), Value::String(kid.into()));
    }
    header
}

/// Convert a `BTreeMap` of extra claims into a JSON map (helper for tests).
#[allow(dead_code)]
pub(crate) fn btree_to_map(extra: BTreeMap<String, Value>) -> Map<String, Value> {
    extra.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::v0_2::validation::Validate;

    fn key_a() -> EcSigningKey {
        EcSigningKey::from_scalar_bytes(&[1u8; 32], Some("key-a".into())).unwrap()
    }

    fn key_b() -> EcSigningKey {
        EcSigningKey::from_scalar_bytes(&[2u8; 32], Some("key-b".into())).unwrap()
    }

    #[test]
    fn base64url_roundtrip_without_padding() {
        let data = b"hello world \0\xff";
        let encoded = b64url_encode(data);
        assert!(!encoded.contains('='));
        assert_eq!(b64url_decode(&encoded).unwrap(), data);
        assert!(b64url_decode("not valid!").is_err());
    }

    #[test]
    fn sha256_matches_known_vector() {
        // SHA-256("abc") = ba7816bf... encoded base64url.
        assert_eq!(
            compute_sha256_b64url("abc"),
            "ungWv48Bz-pBQUDeXa4iI7ADYaOWF3qctBD_YfIAFa0"
        );
        assert_eq!(
            hash_b64url(Some("sha-256"), "abc").unwrap(),
            compute_sha256_b64url("abc")
        );
        assert!(hash_b64url(Some("md5"), "abc").is_err());
    }

    #[test]
    fn jwk_roundtrip_and_reject_bad_key() {
        let signing = key_a();
        let jwk = signing.verifying_key().to_jwk();
        jwk.validate().unwrap();
        assert_eq!(jwk.x.as_ref().unwrap().len(), 43);
        let parsed = EcVerifyingKey::from_jwk(&jwk).unwrap();
        assert_eq!(parsed.to_jwk(), jwk);

        let private = signing.to_jwk();
        let restored = EcSigningKey::from_jwk(&private).unwrap();
        assert_eq!(restored.verifying_key().to_jwk(), jwk);
        assert_eq!(restored.kid(), Some("key-a"));

        let mut bad = jwk.clone();
        bad.x = Some("A".repeat(43));
        assert!(EcVerifyingKey::from_jwk(&bad).is_err());
    }

    #[test]
    fn jwt_sign_verify_and_reject_tampering() {
        let key = key_a();
        let verifying = key.verifying_key();
        let mut payload = Map::new();
        payload.insert("sub".into(), Value::String("alice".into()));
        let token = sign_jwt(&jose_header(Some("JWT"), Some("key-a")), &payload, &key).unwrap();
        let verified = verify_jwt(&token, &verifying).unwrap();
        assert_eq!(verified["sub"], "alice");

        let wrong = key_b().verifying_key();
        assert!(verify_jwt(&token, &wrong).is_err());

        // Flip the payload segment.
        let mut parts: Vec<&str> = token.split('.').collect();
        let mut mutated = parts[1].as_bytes().to_vec();
        mutated[0] = if mutated[0] == b'e' { b'f' } else { b'e' };
        let new_seg = b64url_encode(&mutated);
        parts[1] = &new_seg;
        let tampered = parts.join(".");
        assert!(verify_jwt(&tampered, &verifying).is_err());
    }

    #[test]
    fn jwt_rejects_alg_none_and_malformed() {
        let key = key_a().verifying_key();
        assert!(verify_jwt("not.a.jwt", &key).is_err());
        let header = b64url_encode(br#"{"alg":"none"}"#);
        let payload = b64url_encode(br#"{}"#);
        let token = format!("{header}.{payload}.{payload}");
        assert!(verify_jwt(&token, &key).is_err());
    }
}
