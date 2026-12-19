//! SD-JWT and dSD-JWT chain primitives used by AP2 v0.2 mandates.
//!
//! AP2 mandates are selectively-disclosable JWTs whose `delegate_payload`
//! claim wraps the mandate JSON. Open mandates carry a `cnf.jwk` key binding;
//! subsequent delegation hops are KB-SD-JWTs signed by that holder key and
//! bound to the preceding token (`sd_hash` or `issuer_jwt_hash`). Hops are
//! joined into a chain with `~~`.
//!
//! This module mirrors the upstream Python SDK's observable wire behavior so
//! tokens interoperate in both directions.

use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value};

use crate::error::{Ap2Error, Result};

use super::crypto::{
    EcSigningKey, EcVerifyingKey, b64url_decode, b64url_encode, decode_jwt_json_segment,
    hash_b64url, now_unix_seconds, sign_jwt, verify_jwt_decoded,
};
use super::types::{
    CHECKOUT_MANDATE_VCT, JsonWebKey, OPEN_CHECKOUT_MANDATE_VCT, OPEN_PAYMENT_MANDATE_VCT,
};

/// Header `typ` used by root (issuer-signed) mandate SD-JWTs.
pub const TYP_ROOT: &str = "example+sd-jwt";
/// Header `typ` for an intermediate KB-SD-JWT hop (can delegate further).
pub const TYP_KB_INTERMEDIATE: &str = "kb+sd-jwt+kb";
/// Header `typ` for a terminal KB-SD-JWT hop (closed mandate).
pub const TYP_KB_TERMINAL: &str = "kb+sd-jwt";

const TYP_TERMINAL: [&str; 2] = ["kb+sd-jwt", "kb-sd-jwt"];
const TYP_INTERMEDIATE: [&str; 2] = ["kb+sd-jwt+kb", "kb-sd-jwt+kb"];

/// Custom selective-disclosure metadata for payload construction.
///
/// By default the selective-disclosure layout is derived from the payload's
/// `vct` and AP2 schema annotations. `sd_keys` adds top-level payload fields
/// that should become selectively disclosable object properties on top of the
/// schema-derived layout; it works for any JSON object payload.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SdMetadata {
    /// Top-level payload claim names to mark selectively disclosable.
    pub sd_keys: Vec<String>,
}

impl SdMetadata {
    /// Build metadata marking the given top-level claims as disclosable.
    pub fn new<I, S>(keys: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            sd_keys: keys.into_iter().map(Into::into).collect(),
        }
    }
}

/// How a KB-SD-JWT hop binds to the preceding token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HashMode {
    /// Commit to the preceding token including its disclosures.
    #[default]
    SdHash,
    /// Commit only to the preceding issuer-signed JWT, allowing downstream
    /// redaction of the preceding token's disclosures.
    IssuerJwtHash,
}

/// A parsed SD-JWT compact token.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedToken {
    /// The issuer-signed compact JWT (header.payload.signature).
    pub issuer_jwt: String,
    /// Base64url disclosure strings (without the `~` separators).
    pub disclosures: Vec<String>,
    /// Trailing plain KB-JWT, if the token carried one.
    pub kb_jwt: Option<String>,
    /// Decoded JOSE header of `issuer_jwt`.
    pub header: Map<String, Value>,
    /// Decoded payload of `issuer_jwt` (before disclosure resolution).
    pub payload: Map<String, Value>,
    /// Fully resolved payload after verification.
    pub verified_payload: Option<Map<String, Value>>,
    /// Effective `delegate_payload` items after verification.
    pub delegate_items: Option<Vec<Map<String, Value>>>,
}

impl ParsedToken {
    /// Header `typ`, if present and a string.
    pub fn typ(&self) -> Option<&str> {
        self.header.get("typ").and_then(Value::as_str)
    }

    /// `_sd_alg` from the payload, defaulting to SHA-256 when absent.
    pub fn sd_alg(&self) -> Option<&str> {
        self.payload.get("_sd_alg").and_then(Value::as_str)
    }

    /// The SD-JWT compact serialization without any trailing KB-JWT.
    pub fn sd_jwt(&self) -> String {
        if self.disclosures.is_empty() {
            format!("{}~", self.issuer_jwt)
        } else {
            format!("{}~{}~", self.issuer_jwt, self.disclosures.join("~"))
        }
    }

    /// The full canonical serialization including a trailing KB-JWT if present.
    pub fn canonical(&self) -> String {
        match &self.kb_jwt {
            Some(kb) => format!("{}{}", self.sd_jwt(), kb),
            None => self.sd_jwt(),
        }
    }

    /// Return this token's resolved `cnf.jwk`, if it has one.
    pub fn cnf_jwk(&self) -> Result<Option<JsonWebKey>> {
        if self.verified_payload.is_none() {
            return Err(Ap2Error::TokenError(
                "Token has not been verified; cnf.jwk is unavailable".into(),
            ));
        }
        if let Some(items) = &self.delegate_items {
            for item in items {
                if let Some(cnf) = item.get("cnf")
                    && let Some(jwk) = cnf.get("jwk")
                {
                    let parsed: JsonWebKey = serde_json::from_value(jwk.clone())?;
                    return Ok(Some(parsed));
                }
            }
        }
        if let Some(verified) = &self.verified_payload {
            if let Some(Value::Array(items)) = verified.get("delegate_payload") {
                for item in items {
                    if let Some(map) = item.as_object()
                        && let Some(cnf) = map.get("cnf")
                        && let Some(jwk) = cnf.get("jwk")
                    {
                        let parsed: JsonWebKey = serde_json::from_value(jwk.clone())?;
                        return Ok(Some(parsed));
                    }
                }
            }
            if let Some(cnf) = verified.get("cnf")
                && let Some(jwk) = cnf.get("jwk")
            {
                let parsed: JsonWebKey = serde_json::from_value(jwk.clone())?;
                return Ok(Some(parsed));
            }
        }
        Ok(None)
    }

    fn with_verified_payload(
        &self,
        payload: Map<String, Value>,
        delegate_items: Vec<Map<String, Value>>,
    ) -> Self {
        let mut out = self.clone();
        out.verified_payload = Some(payload);
        out.delegate_items = Some(delegate_items);
        out
    }
}

/// Parse a single compact SD-JWT token.
pub fn parse_token(token: &str) -> Result<ParsedToken> {
    if token.starts_with('~') {
        return Err(Ap2Error::TokenError(
            "Malformed SD-JWT: empty issuer JWT".into(),
        ));
    }
    if !token.contains('~') {
        return Err(Ap2Error::TokenError(
            "Malformed SD-JWT: missing disclosure separator".into(),
        ));
    }
    let parts: Vec<&str> = token.split('~').collect();
    let issuer_jwt = parts[0];
    if issuer_jwt.split('.').count() != 3 {
        return Err(Ap2Error::TokenError(
            "Malformed SD-JWT: issuer JWT must have header.payload.signature".into(),
        ));
    }

    let (disclosure_slice, kb_jwt) = if token.ends_with('~') {
        let slice = &parts[1..parts.len() - 1];
        (slice, None)
    } else {
        let kb = parts[parts.len() - 1];
        if kb.split('.').count() != 3 {
            return Err(Ap2Error::TokenError(
                "Malformed KB-JWT: expected header.payload.signature".into(),
            ));
        }
        (&parts[1..parts.len() - 1], Some(kb.to_string()))
    };
    if disclosure_slice.iter().any(|d| d.is_empty()) {
        return Err(Ap2Error::TokenError(
            "Malformed SD-JWT: empty disclosure segment".into(),
        ));
    }
    let disclosures: Vec<String> = disclosure_slice.iter().map(|s| (*s).to_string()).collect();

    let issuer_parts: Vec<&str> = issuer_jwt.split('.').collect();
    let header = decode_jwt_json_segment(issuer_parts[0], "header")?;
    let payload = decode_jwt_json_segment(issuer_parts[1], "payload")?;
    Ok(ParsedToken {
        issuer_jwt: issuer_jwt.to_string(),
        disclosures,
        kb_jwt,
        header,
        payload,
        verified_payload: None,
        delegate_items: None,
    })
}

pub(crate) fn normalize_segment(segment: &str, is_last: bool) -> String {
    if is_last || segment.ends_with('~') {
        return segment.to_string();
    }
    let last_segment = segment.rsplit('~').next().unwrap_or(segment);
    if last_segment.split('.').count() == 3 {
        segment.to_string()
    } else {
        format!("{segment}~")
    }
}

fn canonical_chain_segment(segment: &str, index: usize, total: usize) -> String {
    normalize_segment(segment, index == total - 1)
}

/// Parse a single token or a `~~`-joined delegation chain.
pub fn parse_chain(token: &str) -> Result<Vec<ParsedToken>> {
    let segments: Vec<&str> = token.split("~~").collect();
    let total = segments.len();
    let mut parsed = Vec::with_capacity(total);
    for (index, segment) in segments.iter().enumerate() {
        if segment.is_empty() {
            return Err(Ap2Error::TokenError(
                "Malformed SD-JWT chain: empty segment".into(),
            ));
        }
        let canonical = canonical_chain_segment(segment, index, total);
        parsed.push(parse_token(&canonical)?);
    }
    Ok(parsed)
}

/// Hash an SD-JWT including its disclosures, excluding any trailing KB-JWT.
pub fn compute_sd_hash(token: &ParsedToken) -> Result<String> {
    hash_b64url(token.sd_alg(), &token.sd_jwt())
}

/// Hash only the issuer-signed JWT portion of an SD-JWT.
pub fn compute_issuer_jwt_hash(token: &ParsedToken) -> Result<String> {
    hash_b64url(token.sd_alg(), &token.issuer_jwt)
}

/// Hash a disclosure string using the token's SD algorithm (default SHA-256).
pub fn compute_disclosure_digest(disclosure: &str, sd_alg: Option<&str>) -> Result<String> {
    hash_b64url(sd_alg, disclosure)
}

/// Return the `(claim_name, value)` pair binding a hop to `prev_token`.
pub fn compute_binding(
    prev_token: &ParsedToken,
    hash_mode: HashMode,
) -> Result<(&'static str, String)> {
    match hash_mode {
        HashMode::SdHash => Ok(("sd_hash", compute_sd_hash(prev_token)?)),
        HashMode::IssuerJwtHash => Ok(("issuer_jwt_hash", compute_issuer_jwt_hash(prev_token)?)),
    }
}

// ---------------------------------------------------------------------------
// Disclosure generation
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
enum PathStep {
    Key(String),
    Index(usize),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum DisclosureKind {
    Payload,
    ObjectProperty(String),
    ArrayElement,
}

#[derive(Debug, Clone)]
pub(crate) struct DisclosureRecord {
    disclosure: String,
    #[allow(dead_code)]
    digest: String,
    kind: DisclosureKind,
    path: Vec<PathStep>,
}

#[derive(Debug, Clone)]
enum Rule {
    None,
    Object(HashMap<String, Rule>),
    Array(Vec<ArrayElementRule>),
    Field(Box<Rule>),
}

#[derive(Debug, Clone)]
struct ArrayElementRule {
    rule: Rule,
    disclose: bool,
}

fn object_rule(entries: impl IntoIterator<Item = (String, Rule)>) -> Rule {
    Rule::Object(entries.into_iter().collect())
}

fn array_rule(elements: Vec<ArrayElementRule>) -> Rule {
    Rule::Array(elements)
}

fn field_rule(inner: Rule) -> Rule {
    Rule::Field(Box::new(inner))
}

fn disclosed_array() -> Rule {
    Rule::Array(vec![])
}

/// Build the rule for an `allowed`/`acceptable_items` array whose elements
/// are all selectively disclosable.
fn array_rule_for_elements(items: &[Value], inner: impl Fn(&Value) -> Rule) -> Rule {
    Rule::Array(
        items
            .iter()
            .map(|item| ArrayElementRule {
                rule: inner(item),
                disclose: true,
            })
            .collect(),
    )
}

fn default_rule_for_value(value: &Value) -> Rule {
    let Some(map) = value.as_object() else {
        return Rule::None;
    };
    let vct = map.get("vct").and_then(Value::as_str);
    match vct {
        Some(CHECKOUT_MANDATE_VCT) => {
            object_rule([("checkout_jwt".to_string(), field_rule(Rule::None))])
        }
        Some(OPEN_CHECKOUT_MANDATE_VCT) => {
            let constraint_rules = match map.get("constraints").and_then(Value::as_array) {
                Some(constraints) => constraints
                    .iter()
                    .map(|constraint| {
                        let kind = constraint.get("type").and_then(Value::as_str);
                        match kind {
                            Some("checkout.allowed_merchants") => {
                                let elements = match constraint
                                    .get("allowed")
                                    .and_then(Value::as_array)
                                {
                                    Some(items) => array_rule_for_elements(items, |_| Rule::None),
                                    None => disclosed_array(),
                                };
                                object_rule([("allowed".to_string(), elements)])
                            }
                            Some("checkout.line_items") => {
                                let items = match constraint.get("items").and_then(Value::as_array)
                                {
                                    Some(items) => items
                                        .iter()
                                        .map(|item| {
                                            let acceptable = match item
                                                .get("acceptable_items")
                                                .and_then(Value::as_array)
                                            {
                                                Some(acc) => {
                                                    array_rule_for_elements(acc, |_| Rule::None)
                                                }
                                                None => disclosed_array(),
                                            };
                                            ArrayElementRule {
                                                rule: object_rule([(
                                                    "acceptable_items".to_string(),
                                                    acceptable,
                                                )]),
                                                disclose: false,
                                            }
                                        })
                                        .collect(),
                                    None => vec![],
                                };
                                object_rule([("items".to_string(), array_rule(items))])
                            }
                            _ => Rule::None,
                        }
                    })
                    .map(|rule| ArrayElementRule {
                        rule,
                        disclose: false,
                    })
                    .collect(),
                None => vec![],
            };
            object_rule([("constraints".to_string(), array_rule(constraint_rules))])
        }
        Some(OPEN_PAYMENT_MANDATE_VCT) => {
            let constraint_rules = match map.get("constraints").and_then(Value::as_array) {
                Some(constraints) => constraints
                    .iter()
                    .map(|constraint| {
                        let kind = constraint.get("type").and_then(Value::as_str);
                        let rule = match kind {
                            Some("payment.allowed_payees")
                            | Some("payment.allowed_payment_instruments") => {
                                let elements = match constraint
                                    .get("allowed")
                                    .and_then(Value::as_array)
                                {
                                    Some(items) => array_rule_for_elements(items, |_| Rule::None),
                                    None => disclosed_array(),
                                };
                                object_rule([("allowed".to_string(), elements)])
                            }
                            _ => Rule::None,
                        };
                        ArrayElementRule {
                            rule,
                            disclose: false,
                        }
                    })
                    .collect(),
                None => vec![],
            };
            object_rule([("constraints".to_string(), array_rule(constraint_rules))])
        }
        Some(_) | None => Rule::Object(HashMap::new()),
    }
}

fn build_rule(payload: &Value, custom_sd_keys: &[String]) -> Rule {
    let mut rule = default_rule_for_value(payload);
    if let Rule::Object(ref mut map) = rule {
        for key in custom_sd_keys {
            map.insert(key.clone(), field_rule(Rule::None));
        }
    }
    rule
}

fn new_salt() -> Result<String> {
    let mut salt = [0u8; 16];
    getrandom::fill(&mut salt)
        .map_err(|e| Ap2Error::CryptoError(format!("failed to generate salt: {e}")))?;
    Ok(b64url_encode(&salt))
}

fn make_disclosure(parts: Vec<Value>) -> Result<(String, String)> {
    let encoded = b64url_encode(&serde_json::to_vec(&Value::Array(parts))?);
    let digest = compute_disclosure_digest(&encoded, Some("sha-256"))?;
    Ok((encoded, digest))
}

fn transform_value(
    rule: &Rule,
    value: &Value,
    records: &mut Vec<DisclosureRecord>,
    path: &mut Vec<PathStep>,
) -> Result<Value> {
    match rule {
        Rule::None => Ok(value.clone()),
        Rule::Field(inner) => transform_value(inner, value, records, path),
        Rule::Object(field_rules) => {
            let Some(map) = value.as_object() else {
                return Ok(value.clone());
            };
            let mut new_map = Map::new();
            let mut sd_digests: Vec<Value> = Vec::new();
            for (key, val) in map {
                let child_rule = field_rules.get(key);
                match child_rule {
                    Some(Rule::Field(inner)) => {
                        path.push(PathStep::Key(key.clone()));
                        let transformed = transform_value(inner, val, records, path)?;
                        path.pop();
                        let salt = new_salt()?;
                        let (disclosure, digest) = make_disclosure(vec![
                            Value::String(salt),
                            Value::String(key.clone()),
                            transformed,
                        ])?;
                        records.push(DisclosureRecord {
                            disclosure,
                            digest: digest.clone(),
                            kind: DisclosureKind::ObjectProperty(key.clone()),
                            path: path_with_key(path, key),
                        });
                        sd_digests.push(Value::String(digest));
                    }
                    other => {
                        path.push(PathStep::Key(key.clone()));
                        let transformed = match other {
                            Some(rule) => transform_value(rule, val, records, path)?,
                            None => val.clone(),
                        };
                        path.pop();
                        new_map.insert(key.clone(), transformed);
                    }
                }
            }
            if !sd_digests.is_empty() {
                new_map.insert("_sd".into(), Value::Array(sd_digests));
            }
            Ok(Value::Object(new_map))
        }
        Rule::Array(element_rules) => {
            let Some(items) = value.as_array() else {
                return Ok(value.clone());
            };
            let mut new_items = Vec::with_capacity(items.len());
            for (index, item) in items.iter().enumerate() {
                let element_rule = element_rules.get(index);
                let child_rule = element_rule.map(|r| &r.rule).unwrap_or(&Rule::None);
                let disclose = element_rule.is_some_and(|r| r.disclose);
                path.push(PathStep::Index(index));
                let transformed = transform_value(child_rule, item, records, path)?;
                let record_path = path.clone();
                path.pop();
                if disclose {
                    let salt = new_salt()?;
                    let (disclosure, digest) =
                        make_disclosure(vec![Value::String(salt), transformed])?;
                    records.push(DisclosureRecord {
                        disclosure,
                        digest: digest.clone(),
                        kind: DisclosureKind::ArrayElement,
                        path: record_path,
                    });
                    let mut placeholder = Map::new();
                    placeholder.insert("...".into(), Value::String(digest));
                    new_items.push(Value::Object(placeholder));
                } else {
                    new_items.push(transformed);
                }
            }
            Ok(Value::Array(new_items))
        }
    }
}

fn path_with_key(path: &[PathStep], key: &str) -> Vec<PathStep> {
    let mut out = path.to_vec();
    out.push(PathStep::Key(key.to_string()));
    out
}

pub(crate) struct IssuedSdJwt {
    pub issuer_jwt: String,
    pub records: Vec<DisclosureRecord>,
}

/// Issue a root or KB-hop SD-JWT for `payload`, returning the signed JWT and
/// the full ordered list of generated disclosure records.
pub(crate) fn issue_sd_jwt(
    payload: &Value,
    extra_claims: Map<String, Value>,
    issuer_key: &EcSigningKey,
    typ: Option<&str>,
    custom_sd_keys: &[String],
) -> Result<IssuedSdJwt> {
    let rule = build_rule(payload, custom_sd_keys);
    let mut records = Vec::new();
    let mut path = Vec::new();
    let transformed = transform_value(&rule, payload, &mut records, &mut path)?;

    // Wrap the whole transformed delegate payload as an array-element
    // disclosure. Nested disclosures were emitted before this one, matching
    // the upstream Python SDK's ordering.
    let salt = new_salt()?;
    let (payload_disclosure, payload_digest) =
        make_disclosure(vec![Value::String(salt), transformed])?;
    records.push(DisclosureRecord {
        disclosure: payload_disclosure,
        digest: payload_digest.clone(),
        kind: DisclosureKind::Payload,
        path: Vec::new(),
    });

    let mut jwt_payload = Map::new();
    let mut placeholder = Map::new();
    placeholder.insert("...".into(), Value::String(payload_digest));
    jwt_payload.insert(
        "delegate_payload".into(),
        Value::Array(vec![Value::Object(placeholder)]),
    );
    for (key, value) in extra_claims {
        jwt_payload.insert(key, value);
    }
    if !jwt_payload.contains_key("_sd_alg") {
        jwt_payload.insert("_sd_alg".into(), Value::String("sha-256".into()));
    }

    let header = super::crypto::jose_header(typ, issuer_key.kid());
    let issuer_jwt = sign_jwt(&header, &jwt_payload, issuer_key)?;
    Ok(IssuedSdJwt {
        issuer_jwt,
        records,
    })
}

fn selection_selects(spec: &Value, path: &[PathStep]) -> bool {
    let mut current = spec;
    for step in path {
        match step {
            PathStep::Key(key) => match current {
                Value::Bool(true) => return true,
                Value::Object(map) => match map.get(key) {
                    Some(value) => current = value,
                    None => return false,
                },
                _ => return false,
            },
            PathStep::Index(index) => match current {
                Value::Bool(true) => return true,
                Value::Array(items) => match items.get(*index) {
                    Some(value) => current = value,
                    None => return false,
                },
                _ => return false,
            },
        }
    }
    match current {
        Value::Bool(selected) => *selected,
        Value::Object(map) => !map.is_empty(),
        Value::Array(items) => !items.is_empty(),
        _ => false,
    }
}

pub(crate) fn select_disclosures(
    issued: &IssuedSdJwt,
    claims_to_disclose: Option<&Value>,
) -> Vec<String> {
    match claims_to_disclose {
        None => issued
            .records
            .iter()
            .map(|r| r.disclosure.clone())
            .collect(),
        Some(spec) => issued
            .records
            .iter()
            .filter(|record| {
                matches!(record.kind, DisclosureKind::Payload)
                    || (!record.path.is_empty() && selection_selects(spec, &record.path))
            })
            .map(|r| r.disclosure.clone())
            .collect(),
    }
}

/// Assemble a compact SD-JWT from an issuer JWT and selected disclosures.
pub(crate) fn assemble_token(issuer_jwt: &str, disclosures: &[String]) -> String {
    if disclosures.is_empty() {
        format!("{issuer_jwt}~")
    } else {
        format!("{issuer_jwt}~{}~", disclosures.join("~"))
    }
}

// ---------------------------------------------------------------------------
// Redaction of a preceding token's disclosures
// ---------------------------------------------------------------------------

fn collect_disclosure_paths(
    value: &Value,
    path: &[PathStep],
    disclosures: &HashMap<String, Vec<Value>>,
    decisions: &mut HashMap<String, Vec<PathStep>>,
    always_keep: &mut HashSet<String>,
) {
    match value {
        Value::Object(map) => {
            if let Some(Value::Array(digests)) = map.get("_sd") {
                for digest in digests {
                    let Some(digest) = digest.as_str() else {
                        continue;
                    };
                    let Some(arr) = disclosures.get(digest) else {
                        continue;
                    };
                    if arr.len() != 3 {
                        continue;
                    }
                    let Some(key) = arr[1].as_str() else {
                        continue;
                    };
                    let mut child_path = path.to_vec();
                    child_path.push(PathStep::Key(key.to_string()));
                    decisions.insert(digest.to_string(), child_path.clone());
                    collect_disclosure_paths(
                        &arr[2],
                        &child_path,
                        disclosures,
                        decisions,
                        always_keep,
                    );
                }
            }
            for (key, val) in map {
                if key == "_sd" {
                    continue;
                }
                if key == "delegate_payload" {
                    collect_delegate_payload_paths(val, disclosures, decisions, always_keep);
                    continue;
                }
                let mut child_path = path.to_vec();
                child_path.push(PathStep::Key(key.clone()));
                collect_disclosure_paths(val, &child_path, disclosures, decisions, always_keep);
            }
        }
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                if let Value::Object(map) = item
                    && map.len() == 1
                    && let Some(Value::String(digest)) = map.get("...")
                {
                    if let Some(arr) = disclosures.get(digest)
                        && arr.len() == 2
                    {
                        let mut child_path = path.to_vec();
                        child_path.push(PathStep::Index(index));
                        decisions.insert(digest.clone(), child_path.clone());
                        collect_disclosure_paths(
                            &arr[1],
                            &child_path,
                            disclosures,
                            decisions,
                            always_keep,
                        );
                    }
                    continue;
                }
                let mut child_path = path.to_vec();
                child_path.push(PathStep::Index(index));
                collect_disclosure_paths(item, &child_path, disclosures, decisions, always_keep);
            }
        }
        _ => {}
    }
}

fn collect_delegate_payload_paths(
    value: &Value,
    disclosures: &HashMap<String, Vec<Value>>,
    decisions: &mut HashMap<String, Vec<PathStep>>,
    always_keep: &mut HashSet<String>,
) {
    let items = match value {
        Value::Array(items) => items.as_slice(),
        other => std::slice::from_ref(other),
    };
    for item in items {
        match item {
            Value::Object(map)
                if map.len() == 1 && matches!(map.get("..."), Some(Value::String(_))) =>
            {
                if let Some(Value::String(digest)) = map.get("...")
                    && let Some(arr) = disclosures.get(digest)
                    && arr.len() == 2
                {
                    always_keep.insert(digest.clone());
                    collect_disclosure_paths(&arr[1], &[], disclosures, decisions, always_keep);
                }
            }
            Value::String(digest) => {
                if let Some(arr) = disclosures.get(digest) {
                    always_keep.insert(digest.clone());
                    if arr.len() == 2 {
                        collect_disclosure_paths(&arr[1], &[], disclosures, decisions, always_keep);
                    }
                } else if let Ok(bytes) = b64url_decode(digest)
                    && let Ok(decoded) = serde_json::from_slice::<Value>(&bytes)
                    && let Some(arr) = decoded.as_array()
                    && arr.len() == 2
                {
                    collect_disclosure_paths(&arr[1], &[], disclosures, decisions, always_keep);
                }
            }
            other => {
                collect_disclosure_paths(other, &[], disclosures, decisions, always_keep);
            }
        }
    }
}

/// Redact a single token segment's disclosures according to a disclosure
/// selection specification that mirrors the mandate payload structure.
///
/// The delegate payload envelope and any `cnf` property are always kept;
/// every other disclosure is kept only when `claims` selects its path.
pub(crate) fn redact_segment(segment: &str, claims: &Value) -> Result<String> {
    let parsed = parse_token(&normalize_segment(segment, false))?;
    let sd_alg = parsed.sd_alg();

    let mut disclosures: HashMap<String, Vec<Value>> = HashMap::new();
    let mut parsed_values: Vec<Option<(String, Vec<Value>)>> =
        Vec::with_capacity(parsed.disclosures.len());
    for disclosure in &parsed.disclosures {
        let parsed_value = (|| -> Option<(String, Vec<Value>)> {
            let bytes = b64url_decode(disclosure).ok()?;
            let value = serde_json::from_slice::<Value>(&bytes).ok()?;
            let arr = value.as_array()?.clone();
            let digest = compute_disclosure_digest(disclosure, sd_alg).ok()?;
            Some((digest, arr))
        })();
        if let Some((digest, arr)) = &parsed_value {
            disclosures.insert(digest.clone(), arr.clone());
        }
        parsed_values.push(parsed_value);
    }

    let mut decisions: HashMap<String, Vec<PathStep>> = HashMap::new();
    let mut always_keep: HashSet<String> = HashSet::new();
    collect_disclosure_paths(
        &Value::Object(parsed.payload.clone()),
        &[],
        &disclosures,
        &mut decisions,
        &mut always_keep,
    );

    let mut kept = Vec::new();
    for (disclosure, parsed_value) in parsed.disclosures.iter().zip(parsed_values.iter()) {
        let Some((digest, arr)) = parsed_value else {
            continue;
        };
        let keep = if always_keep.contains(digest) {
            true
        } else if let Some(path) = decisions.get(digest) {
            matches!(path.as_slice(), [PathStep::Key(key)] if key == "cnf")
                || selection_selects(claims, path)
        } else {
            match arr.as_slice() {
                [_, second] => second
                    .as_object()
                    .is_some_and(|obj| obj.contains_key("vct")),
                [_, key, _] => key.as_str() == Some("cnf"),
                _ => false,
            }
        };
        if keep {
            kept.push(disclosure.clone());
        }
    }
    Ok(assemble_token(&parsed.issuer_jwt, &kept))
}

// ---------------------------------------------------------------------------
// Verification
// ---------------------------------------------------------------------------

/// Resolves the verification key for a root mandate token.
pub trait PublicKeyProvider {
    /// Resolve the verifying key for the root token (header `kid`, `x5c`, ...).
    fn resolve(&self, token: &ParsedToken) -> Result<EcVerifyingKey>;
}

impl PublicKeyProvider for EcVerifyingKey {
    fn resolve(&self, _token: &ParsedToken) -> Result<EcVerifyingKey> {
        Ok(self.clone())
    }
}

impl<F> PublicKeyProvider for F
where
    F: Fn(&ParsedToken) -> Result<EcVerifyingKey>,
{
    fn resolve(&self, token: &ParsedToken) -> Result<EcVerifyingKey> {
        self(token)
    }
}

/// Options controlling chain verification.
#[derive(Debug, Clone, Copy)]
pub struct VerifyOptions<'a> {
    /// Expected `aud` on the terminal hop (or the single-token payload), if any.
    pub expected_aud: Option<&'a str>,
    /// Expected `nonce` on the terminal hop (or the single-token payload), if any.
    pub expected_nonce: Option<&'a str>,
    /// Override the current time (Unix seconds) for deterministic tests.
    pub current_time: Option<i64>,
    /// Clock skew tolerance in seconds (default 300).
    pub clock_skew_seconds: i64,
}

impl Default for VerifyOptions<'_> {
    fn default() -> Self {
        Self {
            expected_aud: None,
            expected_nonce: None,
            current_time: None,
            clock_skew_seconds: 300,
        }
    }
}

/// Verify a single token or delegation chain and return the effective mandate
/// payload for each hop.
pub fn verify_chain(
    token: &str,
    public_key_provider: &dyn PublicKeyProvider,
    expected_aud: Option<&str>,
    expected_nonce: Option<&str>,
) -> Result<Vec<Map<String, Value>>> {
    verify_chain_with_options(
        token,
        public_key_provider,
        &VerifyOptions {
            expected_aud,
            expected_nonce,
            ..VerifyOptions::default()
        },
    )
}

/// Verify a single token or delegation chain with full options.
pub fn verify_chain_with_options(
    token: &str,
    public_key_provider: &dyn PublicKeyProvider,
    options: &VerifyOptions<'_>,
) -> Result<Vec<Map<String, Value>>> {
    let parsed_tokens = parse_chain(token)?;
    if parsed_tokens.is_empty() {
        return Err(Ap2Error::TokenError("Tokens list cannot be empty".into()));
    }
    for (index, token) in parsed_tokens.iter().enumerate() {
        if token.kb_jwt.is_some() {
            return Err(Ap2Error::TokenError(format!(
                "Token {index}: trailing KB-JWT is not supported; AP2 chains use separate KB-SD-JWT hops"
            )));
        }
    }
    let now = options.current_time.unwrap_or_else(now_unix_seconds);
    let mut tokens = parsed_tokens;
    let mut payloads: Vec<Map<String, Value>> = Vec::new();

    // Root hop.
    let root_token = tokens[0].clone();
    let root_key = public_key_provider.resolve(&root_token)?;
    let verified_root = verify_jwt_decoded(&root_token.issuer_jwt, &root_key)?;
    let disclosure_map = build_disclosure_map(&root_token)?;
    reject_unresolved_delegate_payload(&verified_root.payload, &disclosure_map, 0)?;
    let root_payload = resolve_value(&Value::Object(verified_root.payload), &disclosure_map)?;
    let root_payload = match root_payload {
        Value::Object(map) => map,
        _ => {
            return Err(Ap2Error::TokenError(
                "resolved root payload is not an object".into(),
            ));
        }
    };
    let root_items = extract_delegate_items(&root_payload, &disclosure_map)?;
    if root_items.len() > 1 {
        return Err(Ap2Error::TokenError(format!(
            "Token 0: delegate_payload has {} disclosed items, expected exactly 1",
            root_items.len()
        )));
    }
    if tokens.len() == 1 && (options.expected_aud.is_some() || options.expected_nonce.is_some()) {
        verify_expected_claims(&root_payload, options)?;
    }
    tokens[0] = root_token.with_verified_payload(root_payload.clone(), root_items.clone());
    check_time_claims(
        std::slice::from_ref(&root_payload),
        0,
        now,
        options.clock_skew_seconds,
    )?;
    check_time_claims(&root_items, 0, now, options.clock_skew_seconds)?;
    if root_items.is_empty() {
        payloads.push(root_payload);
    } else {
        payloads.extend(root_items);
    }

    // Subsequent KB-SD-JWT hops.
    for index in 1..tokens.len() {
        let current_token = tokens[index].clone();
        let is_last = index == tokens.len() - 1;
        let prev_token = tokens[index - 1].clone();

        let typ = current_token
            .typ()
            .ok_or_else(|| Ap2Error::TokenError(format!("Token {index}: missing JWT typ")))?;
        let is_terminal = TYP_TERMINAL.contains(&typ);
        let is_intermediate = TYP_INTERMEDIATE.contains(&typ);
        if !is_terminal && !is_intermediate {
            return Err(Ap2Error::TokenError(format!(
                "Unexpected JWT typ: expected one of {:?}, got '{}'",
                [TYP_TERMINAL.as_slice(), TYP_INTERMEDIATE.as_slice()].concat(),
                typ
            )));
        }
        if is_last && !is_terminal {
            return Err(Ap2Error::TokenError(format!(
                "Token {index}: chain must end with a terminal KB-SD-JWT, got '{typ}'"
            )));
        }
        if !is_last && !is_intermediate {
            return Err(Ap2Error::TokenError(format!(
                "Token {index}: only the terminal hop may use '{typ}'"
            )));
        }

        let prev_jwk = prev_token
            .cnf_jwk()?
            .ok_or_else(|| Ap2Error::TokenError("Previous token missing cnf.jwk".into()))?;
        let prev_key = EcVerifyingKey::from_jwk(&prev_jwk)?;

        let verified = verify_jwt_decoded(&current_token.issuer_jwt, &prev_key)?;
        let disclosure_map = build_disclosure_map(&current_token)?;
        reject_unresolved_delegate_payload(&verified.payload, &disclosure_map, index)?;
        let payload_value = resolve_value(&Value::Object(verified.payload), &disclosure_map)?;
        let payload_map = match payload_value {
            Value::Object(map) => map,
            _ => {
                return Err(Ap2Error::TokenError(
                    "resolved hop payload is not an object".into(),
                ));
            }
        };

        verify_binding(&payload_map, &prev_token)?;

        if is_terminal {
            if !payload_map.contains_key("iat") {
                return Err(Ap2Error::TokenError(
                    "KB-SD-JWT missing required 'iat' claim".into(),
                ));
            }
            if is_last {
                verify_expected_claims(&payload_map, options)?;
            }
        }

        let delegate_items = extract_delegate_items(&payload_map, &disclosure_map)?;
        let has_cnf = payload_map.get("cnf").is_some_and(Value::is_object)
            || delegate_items
                .iter()
                .any(|item| item.get("cnf").is_some_and(Value::is_object));
        if is_terminal && has_cnf {
            return Err(Ap2Error::TokenError(
                "Terminal KB-SD-JWT MUST NOT carry a 'cnf' claim".into(),
            ));
        }
        if is_intermediate && !has_cnf {
            return Err(Ap2Error::TokenError(format!(
                "Intermediate {typ} requires a 'cnf' claim"
            )));
        }
        if !is_last && delegate_items.len() > 1 {
            return Err(Ap2Error::TokenError(format!(
                "Token {index}: delegate_payload has {} disclosed items, expected exactly 1",
                delegate_items.len()
            )));
        }

        check_time_claims(
            std::slice::from_ref(&payload_map),
            index,
            now,
            options.clock_skew_seconds,
        )?;
        check_time_claims(&delegate_items, index, now, options.clock_skew_seconds)?;
        if delegate_items.is_empty() {
            payloads.push(payload_map.clone());
        } else {
            payloads.extend(delegate_items.clone());
        }
        tokens[index] = current_token.with_verified_payload(payload_map, delegate_items);
    }

    Ok(payloads)
}

fn reject_unresolved_delegate_payload(
    raw_payload: &Map<String, Value>,
    disclosures: &HashMap<String, Vec<Value>>,
    token_index: usize,
) -> Result<()> {
    let Some(Value::Array(items)) = raw_payload.get("delegate_payload") else {
        return Ok(());
    };
    for item in items {
        match item {
            Value::Object(map) if map.len() == 1 => {
                if let Some(Value::String(digest)) = map.get("...")
                    && !disclosures.contains_key(digest)
                {
                    return Err(Ap2Error::TokenError(format!(
                        "Token {token_index}: delegate_payload contains an unresolved disclosure digest '{digest}'"
                    )));
                }
            }
            Value::String(s) => {
                if disclosures.contains_key(s) {
                    continue;
                }
                let raw_ok = b64url_decode(s).is_ok_and(|bytes| {
                    serde_json::from_slice::<Value>(&bytes).is_ok_and(|value| {
                        value.as_array().is_some_and(|arr| {
                            matches!(
                                arr.as_slice(),
                                [_, Value::Object(_)] | [_, _, Value::Object(_)]
                            )
                        })
                    })
                });
                if !raw_ok {
                    return Err(Ap2Error::TokenError(format!(
                        "Token {token_index}: delegate_payload contains an unresolved disclosure '{s}'"
                    )));
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn verify_expected_claims(payload: &Map<String, Value>, options: &VerifyOptions<'_>) -> Result<()> {
    if let Some(expected) = options.expected_aud {
        let actual = payload.get("aud").and_then(Value::as_str);
        if actual != Some(expected) {
            return Err(Ap2Error::TokenError(format!(
                "KB-SD-JWT aud mismatch: expected '{expected}', got '{}'",
                actual.unwrap_or("<missing>")
            )));
        }
    }
    if let Some(expected) = options.expected_nonce {
        let actual = payload.get("nonce").and_then(Value::as_str);
        if actual != Some(expected) {
            return Err(Ap2Error::TokenError(format!(
                "KB-SD-JWT nonce mismatch: expected '{expected}', got '{}'",
                actual.unwrap_or("<missing>")
            )));
        }
    }
    Ok(())
}

fn verify_binding(payload: &Map<String, Value>, prev_token: &ParsedToken) -> Result<()> {
    let has_sd = payload.contains_key("sd_hash");
    let has_issuer = payload.contains_key("issuer_jwt_hash");
    if has_sd == has_issuer {
        return Err(Ap2Error::TokenError(format!(
            "KB-SD-JWT payload must contain exactly one of 'sd_hash' or 'issuer_jwt_hash' (got sd_hash={has_sd}, issuer_jwt_hash={has_issuer})"
        )));
    }
    if has_sd {
        let expected = compute_sd_hash(prev_token)?;
        let actual = payload.get("sd_hash").and_then(Value::as_str).unwrap_or("");
        if actual != expected {
            return Err(Ap2Error::TokenError(format!(
                "sd_hash mismatch: expected '{expected}', got '{actual}'"
            )));
        }
    } else {
        let expected = compute_issuer_jwt_hash(prev_token)?;
        let actual = payload
            .get("issuer_jwt_hash")
            .and_then(Value::as_str)
            .unwrap_or("");
        if actual != expected {
            return Err(Ap2Error::TokenError(format!(
                "issuer_jwt_hash mismatch: expected '{expected}', got '{actual}'"
            )));
        }
    }
    Ok(())
}

fn build_disclosure_map(token: &ParsedToken) -> Result<HashMap<String, Vec<Value>>> {
    let mut map = HashMap::new();
    for disclosure in &token.disclosures {
        let bytes = b64url_decode(disclosure)?;
        let value: Value = serde_json::from_slice(&bytes)
            .map_err(|e| Ap2Error::TokenError(format!("cannot parse disclosure JSON: {e}")))?;
        let Some(arr) = value.as_array() else {
            return Err(Ap2Error::TokenError(
                "disclosure must be a JSON array".into(),
            ));
        };
        if arr.len() != 2 && arr.len() != 3 {
            return Err(Ap2Error::TokenError(format!(
                "disclosure must have 2 or 3 elements, got {}",
                arr.len()
            )));
        }
        let digest = compute_disclosure_digest(disclosure, token.sd_alg())?;
        map.insert(digest, arr.clone());
    }
    Ok(map)
}

fn resolve_value(value: &Value, disclosures: &HashMap<String, Vec<Value>>) -> Result<Value> {
    match value {
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                if let Value::Object(map) = item
                    && map.len() == 1
                    && let Some(Value::String(digest)) = map.get("...")
                {
                    if let Some(arr) = disclosures.get(digest) {
                        if arr.len() != 2 {
                            return Err(Ap2Error::TokenError(
                                "array-element disclosure must have 2 elements".into(),
                            ));
                        }
                        out.push(resolve_value(&arr[1], disclosures)?);
                    }
                    // Undisclosed array elements are omitted from the resolved
                    // claim, like undisclosed object properties in `_sd`.
                    continue;
                }
                out.push(resolve_value(item, disclosures)?);
            }
            Ok(Value::Array(out))
        }
        Value::Object(map) => {
            let mut out = Map::new();
            let sd_list = match map.get("_sd") {
                Some(Value::Array(items)) => {
                    let mut digests = Vec::with_capacity(items.len());
                    for item in items {
                        let digest = item.as_str().ok_or_else(|| {
                            Ap2Error::TokenError(
                                "_sd entries must be base64url digest strings".into(),
                            )
                        })?;
                        digests.push(digest.to_string());
                    }
                    Some(digests)
                }
                Some(_) => {
                    return Err(Ap2Error::TokenError("_sd must be an array".into()));
                }
                None => None,
            };
            for (key, val) in map {
                if key == "_sd" {
                    continue;
                }
                out.insert(key.clone(), resolve_value(val, disclosures)?);
            }
            if let Some(digests) = sd_list {
                for digest in digests {
                    if let Some(arr) = disclosures.get(&digest) {
                        if arr.len() != 3 {
                            return Err(Ap2Error::TokenError(
                                "object-property disclosure must have 3 elements".into(),
                            ));
                        }
                        let key = arr[1].as_str().ok_or_else(|| {
                            Ap2Error::TokenError(
                                "object-property disclosure claim name must be a string".into(),
                            )
                        })?;
                        let resolved = resolve_value(&arr[2], disclosures)?;
                        out.insert(key.to_string(), resolved);
                    }
                }
            }
            Ok(Value::Object(out))
        }
        other => Ok(other.clone()),
    }
}

fn extract_delegate_items(
    payload: &Map<String, Value>,
    disclosures: &HashMap<String, Vec<Value>>,
) -> Result<Vec<Map<String, Value>>> {
    let Some(Value::Array(items)) = payload.get("delegate_payload") else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for item in items {
        match item {
            Value::Object(map) => {
                if map.len() == 1
                    && let Some(Value::String(digest)) = map.get("...")
                {
                    return Err(Ap2Error::TokenError(format!(
                        "delegate_payload contains an unresolved disclosure digest '{digest}'"
                    )));
                }
                out.push(map.clone());
            }
            Value::String(s) => {
                // CMWallet-style raw disclosure or digest inside delegate_payload.
                if let Some(arr) = disclosures.get(s) {
                    if arr.len() == 2
                        && let Value::Object(map) = &arr[1]
                    {
                        out.push(map.clone());
                    }
                    continue;
                }
                if let Ok(bytes) = b64url_decode(s)
                    && let Ok(value) = serde_json::from_slice::<Value>(&bytes)
                    && let Some(arr) = value.as_array()
                {
                    let val = match arr.as_slice() {
                        [_, val] => Some(val),
                        [_, _, val] => Some(val),
                        _ => None,
                    };
                    if let Some(Value::Object(map)) = val {
                        out.push(map.clone());
                    }
                }
            }
            _ => {}
        }
    }
    Ok(out)
}

fn check_time_claims(
    payloads: &[Map<String, Value>],
    token_index: usize,
    now: i64,
    clock_skew: i64,
) -> Result<()> {
    for payload in payloads {
        if let Some(exp) = payload.get("exp") {
            let Some(exp_num) = exp.as_i64() else {
                return Err(Ap2Error::TokenError(format!(
                    "Token {token_index} has invalid 'exp' claim type"
                )));
            };
            if now > exp_num.saturating_add(clock_skew) {
                return Err(Ap2Error::TokenError(format!(
                    "Token {token_index} expired at {exp_num}"
                )));
            }
        }
        if let Some(iat) = payload.get("iat") {
            let Some(iat_num) = iat.as_i64() else {
                return Err(Ap2Error::TokenError(format!(
                    "Token {token_index} has invalid 'iat' claim type"
                )));
            };
            if iat_num > now.saturating_add(clock_skew) {
                return Err(Ap2Error::TokenError(format!(
                    "Token {token_index} iat is in the future: {iat_num}"
                )));
            }
        }
    }
    Ok(())
}

/// Return the closed-mandate leaf issuer JWT of a single token or chain.
pub fn get_closed_mandate_jwt(presentation_token: &str) -> &str {
    let last_segment = presentation_token
        .rsplit("~~")
        .next()
        .unwrap_or(presentation_token);
    last_segment.split('~').next().unwrap_or(last_segment)
}

/// Compute the canonical receipt reference for a closed mandate or chain.
///
/// The reference is the base64url hash of the final SD-JWT in the chain,
/// calculated in the same manner as `sd_hash` (issuer JWT, disclosures, and
/// trailing `~`) using the token's `_sd_alg` (SHA-256 when absent).
pub fn closed_mandate_reference(presentation_token: &str) -> Result<String> {
    let parsed = parse_chain(presentation_token)?;
    let last = parsed
        .last()
        .ok_or_else(|| Ap2Error::TokenError("empty mandate token".into()))?;
    compute_sd_hash(last)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_token_rejects_malformed() {
        assert!(parse_token("~abc").is_err());
        assert!(parse_token("no-tilde").is_err());
        let fake = "eyJhbGciOiJub25lIn0.eyJ2Y3QiOiJ0ZXN0In0.fakesig~";
        let parsed = parse_token(fake).unwrap();
        assert_eq!(parsed.payload["vct"], "test");
        assert!(parse_token(&format!("{fake}~")).is_err());
        assert!(parse_token(&fake[..fake.len() - 1]).is_err());
        let valid = format!(
            "{}.{}.sig~d~",
            b64url_encode(br#"{"alg":"none"}"#),
            b64url_encode(br#"{"vct":"test"}"#),
        );
        assert!(parse_token(&valid).is_ok());
        let malformed_kb = format!(
            "{}.{}.sig~d~not-a-kb-jwt",
            b64url_encode(br#"{"alg":"none"}"#),
            b64url_encode(br#"{"vct":"test"}"#),
        );
        assert!(parse_token(&malformed_kb).is_err());
    }

    #[test]
    fn compute_hashes_match_upstream_semantics() {
        let fake = format!(
            "{}.{}.fakesig~",
            b64url_encode(br#"{"alg":"none"}"#),
            b64url_encode(br#"{"vct":"test"}"#),
        );
        let parsed = parse_token(&fake).unwrap();
        let expected_sd = super::super::crypto::hash_b64url(None, &fake).unwrap();
        assert_eq!(compute_sd_hash(&parsed).unwrap(), expected_sd);
        let issuer_jwt = fake.split('~').next().unwrap();
        let expected_issuer = super::super::crypto::hash_b64url(None, issuer_jwt).unwrap();
        assert_eq!(compute_issuer_jwt_hash(&parsed).unwrap(), expected_issuer);

        let with_extra = fmt_with_disclosure(&fake, "ZmFrZS1kaXNjbG9zdXJl");
        let parsed_extra = parse_token(&with_extra).unwrap();
        assert_ne!(
            compute_sd_hash(&parsed_extra).unwrap(),
            compute_sd_hash(&parsed).unwrap()
        );
        assert_eq!(
            compute_issuer_jwt_hash(&parsed_extra).unwrap(),
            compute_issuer_jwt_hash(&parsed).unwrap()
        );
    }

    fn fmt_with_disclosure(base: &str, disclosure: &str) -> String {
        let head = base.strip_suffix('~').unwrap();
        format!("{head}~{disclosure}~")
    }

    #[test]
    fn sd_hash_uses_payload_sd_alg() {
        let fake = format!(
            "{}.{}.fakesig~",
            b64url_encode(br#"{"alg":"none"}"#),
            b64url_encode(br#"{"vct":"test","_sd_alg":"sha-512"}"#),
        );
        let parsed = parse_token(&fake).unwrap();
        let expected = super::super::crypto::hash_b64url(Some("sha-512"), &fake).unwrap();
        assert_eq!(compute_sd_hash(&parsed).unwrap(), expected);
    }

    #[test]
    fn parse_chain_canonicalizes_non_final_segments() {
        let fake = format!(
            "{}.{}.fakesig~d~",
            b64url_encode(br#"{"alg":"none"}"#),
            b64url_encode(br#"{"vct":"test"}"#),
        );
        let root_trimmed = fake.strip_suffix('~').unwrap();
        let chain = format!("{root_trimmed}~~{fake}");
        let parsed = parse_chain(&chain).unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].sd_jwt(), fake);
        assert_eq!(parsed[1].sd_jwt(), fake);
    }

    #[test]
    fn closed_mandate_reference_hashes_final_sd_jwt_with_sd_alg() {
        let issuer_jwt = format!(
            "{}.{}.fakesig",
            b64url_encode(br#"{"alg":"ES256"}"#),
            b64url_encode(br#"{"_sd_alg":"sha-512"}"#),
        );
        let token = format!("{issuer_jwt}~");
        let expected = crate::crypto::hash_b64url(Some("sha-512"), &token).unwrap();
        assert_eq!(closed_mandate_reference(&token).unwrap(), expected);
        assert!(closed_mandate_reference("not-an-sd-jwt").is_err());
    }
}
