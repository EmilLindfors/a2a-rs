//! High-level facade for creating, presenting, and verifying AP2 v0.2
//! mandates as SD-JWT delegation chains.

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::error::{Ap2Error, Result};

use super::crypto::{EcSigningKey, EcVerifyingKey, now_unix_seconds};
use super::sdjwt::{
    HashMode, ParsedToken, PublicKeyProvider, SdMetadata, TYP_KB_INTERMEDIATE, TYP_KB_TERMINAL,
    TYP_ROOT, VerifyOptions, assemble_token, issue_sd_jwt, normalize_segment, parse_chain,
    parse_token, redact_segment, select_disclosures, verify_chain_with_options,
};
use super::validation::Validate;

/// Options for appending one delegation hop with [`MandateClient::present`].
#[derive(Debug, Clone)]
pub struct PresentOptions<'a> {
    /// Audience for this hop (required, non-empty).
    pub aud: &'a str,
    /// Nonce from the verifier/next delegate (required, non-empty).
    pub nonce: &'a str,
    /// How this hop binds to the preceding token.
    pub hash_mode: HashMode,
    /// Optional disclosure selection for the new payload and redaction filter
    /// for the preceding token. `None` discloses everything. The value mirrors
    /// the payload JSON structure: `{"field": true}` selects an object-property
    /// disclosure, and arrays select array-element disclosures by index (for
    /// example `{"constraints": [false, {"allowed": [true, false]}]}` keeps
    /// only the first allowed merchant of the second constraint). The mandate
    /// payload envelope and any `cnf` property are always kept.
    pub claims_to_disclose: Option<&'a Value>,
    /// Optional custom selective-disclosure metadata for the new payload.
    pub sd: Option<&'a SdMetadata>,
}

impl<'a> PresentOptions<'a> {
    /// Default options for a new hop with the given audience and nonce.
    pub fn new(aud: &'a str, nonce: &'a str) -> Self {
        Self {
            aud,
            nonce,
            hash_mode: HashMode::default(),
            claims_to_disclose: None,
            sd: None,
        }
    }

    /// Set the binding hash mode.
    pub fn with_hash_mode(mut self, hash_mode: HashMode) -> Self {
        self.hash_mode = hash_mode;
        self
    }

    /// Set claims to disclose / redact.
    pub fn with_claims_to_disclose(mut self, claims: Option<&'a Value>) -> Self {
        self.claims_to_disclose = claims;
        self
    }

    /// Set custom selective-disclosure metadata for the new payload.
    pub fn with_sd(mut self, sd: Option<&'a SdMetadata>) -> Self {
        self.sd = sd;
        self
    }
}

/// A verified mandate with its serialized compact token.
#[derive(Debug, Clone)]
pub struct VerifiedMandate<T> {
    /// The compact serialization that was verified.
    pub serialized: String,
    /// The deserialized mandate payload.
    pub mandate_payload: T,
}

/// Stateless client for creating, presenting, and verifying AP2 mandates.
#[derive(Debug, Clone, Copy, Default)]
pub struct MandateClient;

impl MandateClient {
    /// Create a new client.
    pub fn new() -> Self {
        Self
    }

    /// Sign a root SD-JWT mandate with `issuer_key`.
    pub fn create<T: Serialize>(
        &self,
        payload: &T,
        issuer_key: &EcSigningKey,
        sd: Option<&SdMetadata>,
    ) -> Result<String> {
        let payload_value = serde_json::to_value(payload)?;
        let custom_keys = sd.map(|m| m.sd_keys.as_slice()).unwrap_or(&[]);
        let issued = issue_sd_jwt(
            &payload_value,
            Map::new(),
            issuer_key,
            Some(TYP_ROOT),
            custom_keys,
        )?;
        let disclosures = select_disclosures(&issued, None);
        Ok(assemble_token(&issued.issuer_jwt, &disclosures))
    }

    /// Append one delegation hop on top of `mandate_token`.
    ///
    /// `aud` and `nonce` are both required and must be non-empty.
    pub fn present<T: Serialize>(
        &self,
        holder_key: &EcSigningKey,
        mandate_token: &str,
        payload: &T,
        aud: &str,
        nonce: &str,
    ) -> Result<String> {
        self.present_with_options(
            holder_key,
            mandate_token,
            payload,
            &PresentOptions::new(aud, nonce),
        )
    }

    /// Append one delegation hop with explicit options.
    pub fn present_with_options<T: Serialize>(
        &self,
        holder_key: &EcSigningKey,
        mandate_token: &str,
        payload: &T,
        options: &PresentOptions<'_>,
    ) -> Result<String> {
        if options.aud.is_empty() || options.nonce.is_empty() {
            return Err(Ap2Error::TokenError(
                "aud and nonce are required for KB-SD-JWT hops".into(),
            ));
        }

        let mut segments: Vec<String> = mandate_token.split("~~").map(str::to_string).collect();
        if segments.iter().any(|s| s.is_empty()) {
            return Err(Ap2Error::TokenError(
                "Malformed SD-JWT chain: empty segment".into(),
            ));
        }
        let last_idx = segments.len() - 1;
        // Parse the chain once to obtain the canonical last token for binding.
        let parsed_chain = parse_chain(mandate_token)?;
        let last_parsed: ParsedToken = parsed_chain
            .last()
            .ok_or_else(|| Ap2Error::TokenError("empty mandate token".into()))?
            .clone();

        let prev_for_binding = if let Some(claims) = options.claims_to_disclose {
            let redacted = redact_segment(&segments[last_idx], claims)?;
            let parsed = parse_token(&redacted)?;
            segments[last_idx] = redacted;
            parsed
        } else {
            last_parsed
        };

        let (binding_claim, binding_value) =
            super::sdjwt::compute_binding(&prev_for_binding, options.hash_mode)?;

        let payload_value = serde_json::to_value(payload)?;
        let has_cnf = payload_value
            .as_object()
            .is_some_and(|map| map.contains_key("cnf"));
        let typ = if has_cnf {
            TYP_KB_INTERMEDIATE
        } else {
            TYP_KB_TERMINAL
        };
        let mut extra_claims = Map::new();
        extra_claims.insert("iat".into(), Value::Number(now_unix_seconds().into()));
        extra_claims.insert("aud".into(), Value::String(options.aud.to_string()));
        extra_claims.insert("nonce".into(), Value::String(options.nonce.to_string()));
        extra_claims.insert(binding_claim.into(), Value::String(binding_value));

        let custom_keys = options.sd.map(|m| m.sd_keys.as_slice()).unwrap_or(&[]);
        let issued = issue_sd_jwt(
            &payload_value,
            extra_claims,
            holder_key,
            Some(typ),
            custom_keys,
        )?;
        let disclosures = select_disclosures(&issued, options.claims_to_disclose);
        let new_token = assemble_token(&issued.issuer_jwt, &disclosures);

        let mut previous_chain = segments.join("~~");
        if previous_chain.ends_with('~') {
            previous_chain.pop();
        }
        Ok(format!("{previous_chain}~~{new_token}"))
    }

    /// Verify a single mandate token, validate it, and deserialize its payload
    /// as `T`.
    pub fn verify<T: DeserializeOwned + Validate>(
        &self,
        token: &str,
        issuer_key: &EcVerifyingKey,
        options: &VerifyOptions<'_>,
    ) -> Result<VerifiedMandate<T>> {
        let parsed = parse_chain(token)?;
        if parsed.len() != 1 {
            return Err(Ap2Error::TokenError(
                "Single mandate verification requires a single token".into(),
            ));
        }
        let payloads = verify_chain_with_options(token, issuer_key, options)?;
        let first = payloads
            .into_iter()
            .next()
            .ok_or_else(|| Ap2Error::TokenError("verified token produced no payload".into()))?;
        let mandate_payload: T = serde_json::from_value(Value::Object(first))?;
        mandate_payload.validate()?;
        Ok(VerifiedMandate {
            serialized: parsed[0].canonical(),
            mandate_payload,
        })
    }

    /// Verify a chain and return each hop's effective mandate payload.
    pub fn verify_chain(
        &self,
        token: &str,
        public_key_provider: &dyn PublicKeyProvider,
        options: &VerifyOptions<'_>,
    ) -> Result<Vec<Map<String, Value>>> {
        verify_chain_with_options(token, public_key_provider, options)
    }
}

/// Normalize a chain segment for external callers/tests.
#[allow(dead_code)]
pub(crate) fn canonical_segment(segment: &str, is_last: bool) -> String {
    normalize_segment(segment, is_last)
}
