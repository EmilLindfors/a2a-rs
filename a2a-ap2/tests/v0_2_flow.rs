//! End-to-end tests for the AP2 v0.2 mandate chain, constraints, and receipts.

use a2a_ap2::{
    Amount, CHECKOUT_MANDATE_VCT, CheckoutMandate, CheckoutMandateChain, EcSigningKey, HashMode,
    MandateClient, MandateContext, Merchant, OPEN_CHECKOUT_MANDATE_VCT, OPEN_PAYMENT_MANDATE_VCT,
    OpenCheckoutMandate, OpenPaymentMandate, PAYMENT_MANDATE_VCT, PaymentConstraint,
    PaymentInstrument, PaymentMandate, PaymentMandateChain, PresentOptions, ReceiptClient,
    SdMetadata, VerifyOptions, closed_mandate_reference, compute_disclosure_digest,
    compute_sd_hash, find_payment_mandate_sd_jwt, get_closed_mandate_jwt, parse_chain, parse_token,
    payment_mandate_sd_jwt_message, sign_jwt,
};
use serde_json::json;

fn key(seed: u8, kid: &str) -> EcSigningKey {
    EcSigningKey::from_scalar_bytes(&[seed; 32], Some(kid.into())).unwrap()
}

fn sample_open_payment(agent_key: &EcSigningKey) -> OpenPaymentMandate {
    OpenPaymentMandate {
        vct: OPEN_PAYMENT_MANDATE_VCT.into(),
        constraints: vec![PaymentConstraint::AmountRange {
            currency: "USD".into(),
            max: 5000,
            min: Some(100),
        }],
        cnf: agent_key.verifying_key().to_confirmation(),
        payee: None,
        payment_amount: None,
        payment_instrument: None,
        pisp: None,
        execution_date: None,
        risk_data: None,
        iat: None,
        exp: None,
    }
}

fn sample_closed_payment(amount: i64) -> PaymentMandate {
    PaymentMandate {
        vct: PAYMENT_MANDATE_VCT.into(),
        transaction_id: "tx_1".into(),
        payee: Merchant {
            id: "s-1".into(),
            name: "Shop".into(),
            website: None,
        },
        pisp: None,
        payment_amount: Amount {
            amount,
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
    }
}

#[test]
fn single_open_mandate_create_and_verify() {
    let user = key(1, "user-key-1");
    let agent = key(2, "agent-key-1");
    let client = MandateClient::new();
    let open = sample_open_payment(&agent);
    let token = client.create(&open, &user, None).unwrap();
    assert!(token.ends_with('~'));
    let parsed = parse_token(&token).unwrap();
    assert_eq!(parsed.typ(), Some("example+sd-jwt"));
    assert_eq!(parsed.payload["_sd_alg"], "sha-256");

    let verified = client
        .verify::<OpenPaymentMandate>(&token, &user.verifying_key(), &VerifyOptions::default())
        .unwrap();
    assert_eq!(verified.mandate_payload, open);
    assert_eq!(verified.serialized, parsed.canonical());

    // Wrong key fails signature verification.
    let wrong = key(9, "wrong");
    assert!(
        client
            .verify::<OpenPaymentMandate>(&token, &wrong.verifying_key(), &VerifyOptions::default())
            .is_err()
    );
}

#[test]
fn open_then_closed_payment_chain_verifies_and_checks_constraints() {
    let user = key(1, "user-key-1");
    let agent = key(2, "agent-key-1");
    let client = MandateClient::new();

    let open_token = client
        .create(&sample_open_payment(&agent), &user, None)
        .unwrap();
    let chain = client
        .present(
            &agent,
            &open_token,
            &sample_closed_payment(1000),
            "merchant",
            "nonce-1",
        )
        .unwrap();
    assert!(chain.contains("~~"));

    let payloads = client
        .verify_chain(
            &chain,
            &user.verifying_key(),
            &VerifyOptions {
                expected_aud: Some("merchant"),
                expected_nonce: Some("nonce-1"),
                ..VerifyOptions::default()
            },
        )
        .unwrap();
    assert_eq!(payloads.len(), 2);
    assert_eq!(payloads[0]["vct"], OPEN_PAYMENT_MANDATE_VCT);
    assert_eq!(payloads[1]["transaction_id"], "tx_1");

    let typed = PaymentMandateChain::parse(&payloads).unwrap();
    assert!(
        typed
            .verify(None, None, Some(&MandateContext::default()))
            .is_empty()
    );

    // The terminal hop carries aud/nonce/iat and no cnf.
    let terminal = chain.rsplit("~~").next().unwrap();
    let parsed_terminal = parse_token(terminal).unwrap();
    assert_eq!(parsed_terminal.typ(), Some("kb+sd-jwt"));
    assert_eq!(parsed_terminal.payload["aud"], "merchant");
    assert_eq!(parsed_terminal.payload["nonce"], "nonce-1");
    assert!(parsed_terminal.payload.contains_key("iat"));
    assert!(parsed_terminal.payload.contains_key("sd_hash"));
}

#[test]
fn delegation_chain_constraints_reject_violating_closed_mandate() {
    let user = key(1, "user-key-1");
    let agent = key(2, "agent-key-1");
    let client = MandateClient::new();

    let open_token = client
        .create(&sample_open_payment(&agent), &user, None)
        .unwrap();
    let chain = client
        .present(
            &agent,
            &open_token,
            &sample_closed_payment(10_000),
            "merchant",
            "nonce-1",
        )
        .unwrap();
    let payloads = client
        .verify_chain(&chain, &user.verifying_key(), &VerifyOptions::default())
        .unwrap();
    let typed = PaymentMandateChain::parse(&payloads).unwrap();
    let violations = typed.verify(None, None, Some(&MandateContext::default()));
    assert!(violations.iter().any(|v| v.contains("exceeds maximum")));
    let violations = typed.verify(Some("tx_other"), None, None);
    assert!(
        violations
            .iter()
            .any(|v| v.contains("Payment transaction_id mismatch"))
    );
}

#[test]
fn chain_rejects_wrong_holder_key_and_aud_nonce_mismatch() {
    let user = key(1, "user-key-1");
    let agent = key(2, "agent-key-1");
    let other = key(3, "other-key");
    let client = MandateClient::new();

    let open_token = client
        .create(&sample_open_payment(&agent), &user, None)
        .unwrap();
    let wrong_chain = client
        .present(
            &other,
            &open_token,
            &sample_closed_payment(1000),
            "merchant",
            "nonce-1",
        )
        .unwrap();
    assert!(
        client
            .verify_chain(
                &wrong_chain,
                &user.verifying_key(),
                &VerifyOptions::default()
            )
            .is_err()
    );

    let chain = client
        .present(
            &agent,
            &open_token,
            &sample_closed_payment(1000),
            "merchant",
            "nonce-1",
        )
        .unwrap();
    assert!(
        client
            .verify_chain(
                &chain,
                &user.verifying_key(),
                &VerifyOptions {
                    expected_aud: Some("wrong-aud"),
                    expected_nonce: Some("nonce-1"),
                    ..VerifyOptions::default()
                }
            )
            .is_err()
    );
    assert!(
        client
            .verify_chain(
                &chain,
                &user.verifying_key(),
                &VerifyOptions {
                    expected_aud: Some("merchant"),
                    expected_nonce: Some("wrong-nonce"),
                    ..VerifyOptions::default()
                }
            )
            .is_err()
    );
}

#[test]
fn intermediate_hop_creates_kb_sd_jwt_kb_and_multihop_chain_verifies() {
    let root = key(1, "root");
    let agent = key(2, "agent");
    let sub_agent = key(3, "sub-agent");
    let client = MandateClient::new();

    let open = sample_open_payment(&agent);
    let open_token = client.create(&open, &root, None).unwrap();

    let next_open = OpenPaymentMandate {
        cnf: sub_agent.verifying_key().to_confirmation(),
        ..open.clone()
    };
    let intermediate = client
        .present(&agent, &open_token, &next_open, "sub-agent", "n-1")
        .unwrap();
    let second_hop = intermediate.rsplit("~~").next().unwrap();
    let parsed = parse_token(second_hop).unwrap();
    assert_eq!(parsed.typ(), Some("kb+sd-jwt+kb"));
    assert!(parsed.payload.contains_key("sd_hash"));

    let chain = client
        .present(
            &sub_agent,
            &intermediate,
            &sample_closed_payment(2500),
            "merchant",
            "n-2",
        )
        .unwrap();
    let payloads = client
        .verify_chain(
            &chain,
            &root.verifying_key(),
            &VerifyOptions {
                expected_aud: Some("merchant"),
                expected_nonce: Some("n-2"),
                ..VerifyOptions::default()
            },
        )
        .unwrap();
    assert_eq!(payloads.len(), 3);
    assert_eq!(payloads[0]["vct"], OPEN_PAYMENT_MANDATE_VCT);
    assert_eq!(payloads[1]["vct"], OPEN_PAYMENT_MANDATE_VCT);
    assert_eq!(payloads[2]["transaction_id"], "tx_1");
    assert_eq!(payloads[2]["payment_amount"]["amount"], 2500);
}

#[test]
fn selective_disclosure_can_hide_custom_claims() {
    let user = key(1, "user-key-1");
    let agent = key(2, "agent-key-1");
    let client = MandateClient::new();

    let mut open = sample_open_payment(&agent);
    open.payment_amount = Some(Amount {
        amount: 1000,
        currency: "USD".into(),
    });
    open.payee = Some(Merchant {
        id: "s-1".into(),
        name: "Shop".into(),
        website: None,
    });
    let sd = SdMetadata::new(["payment_amount", "payee"]);
    let open_token = client.create(&open, &user, Some(&sd)).unwrap();
    let parsed_root = parse_token(&open_token).unwrap();
    assert_eq!(parsed_root.disclosures.len(), 3); // two SD fields + payload

    let claims = json!({ "payment_amount": true });
    let chain = client
        .present_with_options(
            &agent,
            &open_token,
            &sample_closed_payment(1000),
            &PresentOptions::new("merchant", "nonce-1").with_claims_to_disclose(Some(&claims)),
        )
        .unwrap();
    let payloads = client
        .verify_chain(&chain, &user.verifying_key(), &VerifyOptions::default())
        .unwrap();
    assert_eq!(payloads.len(), 2);
    assert_eq!(payloads[0]["payment_amount"]["amount"], 1000);
    assert!(!payloads[0].contains_key("payee"));
    // The closed mandate payload is still fully disclosed.
    assert_eq!(payloads[1]["transaction_id"], "tx_1");
}

#[test]
fn issuer_jwt_hash_allows_downstream_redaction_but_sd_hash_rejects_it() {
    let user = key(1, "user-key-1");
    let agent = key(2, "agent-key-1");
    let client = MandateClient::new();

    let mut open = sample_open_payment(&agent);
    open.payment_amount = Some(Amount {
        amount: 1000,
        currency: "USD".into(),
    });
    open.payee = Some(Merchant {
        id: "s-1".into(),
        name: "Shop".into(),
        website: None,
    });
    let sd = SdMetadata::new(["payment_amount", "payee"]);

    let open_token = client.create(&open, &user, Some(&sd)).unwrap();

    // Find a disclosure for `payment_amount` in the root segment.
    let root_segment = open_token.trim_end_matches('~');
    let amount_disclosure = root_segment
        .split('~')
        .skip(1)
        .find(|d| {
            let Ok(bytes) = a2a_ap2::b64url_decode(d) else {
                return false;
            };
            let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
                return false;
            };
            value
                .as_array()
                .is_some_and(|arr| arr.len() == 3 && arr[1] == "payment_amount")
        })
        .expect("payment_amount disclosure present")
        .to_string();

    let redact_root = |chain: &str| {
        let (root, rest) = chain.split_once("~~").unwrap();
        let kept: Vec<&str> = root
            .split('~')
            .filter(|part| *part != amount_disclosure)
            .collect();
        format!("{}~~{}", kept.join("~"), rest)
    };

    // issuer_jwt_hash binds only the issuer JWT: dropping a disclosure verifies.
    let issuer_hash_chain = client
        .present_with_options(
            &agent,
            &open_token,
            &sample_closed_payment(1000),
            &PresentOptions::new("merchant", "n-1").with_hash_mode(HashMode::IssuerJwtHash),
        )
        .unwrap();
    let redacted = redact_root(&issuer_hash_chain);
    let payloads = client
        .verify_chain(&redacted, &user.verifying_key(), &VerifyOptions::default())
        .unwrap();
    assert_eq!(payloads.len(), 2);
    assert!(!payloads[0].contains_key("payment_amount"));
    assert!(payloads[0].contains_key("payee"));

    // sd_hash commits to disclosures: the same redaction breaks verification.
    let sd_hash_chain = client
        .present(
            &agent,
            &open_token,
            &sample_closed_payment(1000),
            "merchant",
            "n-1",
        )
        .unwrap();
    let redacted = redact_root(&sd_hash_chain);
    let err = client
        .verify_chain(&redacted, &user.verifying_key(), &VerifyOptions::default())
        .unwrap_err();
    assert!(err.to_string().contains("sd_hash mismatch"));
}

#[test]
fn mandate_expiry_and_future_iat_are_enforced() {
    let user = key(1, "user-key-1");
    let agent = key(2, "agent-key-1");
    let client = MandateClient::new();
    let now = a2a_ap2::now_unix_seconds();

    let mut expired = sample_open_payment(&agent);
    expired.exp = Some(now - 10_000);
    let token = client.create(&expired, &user, None).unwrap();
    let err = client
        .verify::<OpenPaymentMandate>(&token, &user.verifying_key(), &VerifyOptions::default())
        .unwrap_err();
    assert!(err.to_string().contains("expired"));

    // Within the 300s default clock skew it passes.
    let mut skewed = sample_open_payment(&agent);
    skewed.exp = Some(now - 100);
    let token = client.create(&skewed, &user, None).unwrap();
    assert!(
        client
            .verify::<OpenPaymentMandate>(&token, &user.verifying_key(), &VerifyOptions::default())
            .is_ok()
    );

    let mut future = sample_open_payment(&agent);
    future.iat = Some(now + 10_000);
    let token = client.create(&future, &user, None).unwrap();
    let err = client
        .verify::<OpenPaymentMandate>(&token, &user.verifying_key(), &VerifyOptions::default())
        .unwrap_err();
    assert!(err.to_string().contains("in the future"));
}

#[test]
fn checkout_mandate_and_chain_roundtrip() {
    let user = key(1, "user-key-1");
    let agent = key(2, "agent-key-1");
    let merchant = key(9, "merchant-key-1");
    let client = MandateClient::new();

    let checkout_payload = json!({
        "id": "chk_1",
        "merchant": {"id": "m-1", "name": "Good Store"},
        "line_items": [{
            "id": "li_1",
            "item": {"id": "SKU-A", "title": "Widget", "price": 1000},
            "quantity": 2,
            "totals": []
        }],
        "status": "incomplete",
        "currency": "USD",
        "totals": [
            {"type": "subtotal", "amount": 2000},
            {"type": "total", "amount": 2000}
        ],
        "links": []
    });
    let header = json!({"alg": "ES256"}).as_object().unwrap().clone();
    let checkout_jwt = sign_jwt(&header, checkout_payload.as_object().unwrap(), &merchant).unwrap();
    let checkout_hash = a2a_ap2::compute_sha256_b64url(&checkout_jwt);

    let open = OpenCheckoutMandate {
        vct: OPEN_CHECKOUT_MANDATE_VCT.into(),
        constraints: vec![
            a2a_ap2::CheckoutConstraint::AllowedMerchants {
                allowed: vec![Merchant {
                    id: "m-1".into(),
                    name: "Good Store".into(),
                    website: None,
                }],
            },
            a2a_ap2::CheckoutConstraint::LineItems {
                items: vec![a2a_ap2::LineItemRequirement {
                    id: "req-1".into(),
                    acceptable_items: vec![a2a_ap2::AcceptableItem {
                        id: "SKU-A".into(),
                        title: "Widget".into(),
                    }],
                    quantity: 2,
                }],
            },
        ],
        cnf: agent.verifying_key().to_confirmation(),
        iat: None,
        exp: None,
    };
    let open_token = client.create(&open, &user, None).unwrap();

    let closed = CheckoutMandate {
        vct: CHECKOUT_MANDATE_VCT.into(),
        checkout_jwt: checkout_jwt.clone(),
        checkout_hash: checkout_hash.clone(),
        iat: None,
        exp: None,
    };
    let chain = client
        .present(&agent, &open_token, &closed, "merchant", "nonce-1")
        .unwrap();
    let payloads = client
        .verify_chain(&chain, &user.verifying_key(), &VerifyOptions::default())
        .unwrap();
    let typed = CheckoutMandateChain::parse(&payloads).unwrap();
    assert_eq!(typed.closed_mandate.checkout_jwt, checkout_jwt);
    assert!(
        typed
            .verify(&merchant.verifying_key(), Some(&checkout_hash))
            .is_empty()
    );
    assert!(
        !typed.verify(&user.verifying_key(), None).is_empty(),
        "wrong merchant key must reject the checkout"
    );
    let extracted = typed.extract_parsed_checkout_object(&checkout_jwt).unwrap();
    assert_eq!(extracted.merchant.unwrap().id, "m-1");
    assert_eq!(extracted.line_items[0].quantity, 2);
}

#[test]
fn root_checkout_mandate_resolves_selective_checkout_jwt() {
    let issuer = key(4, "issuer");
    let client = MandateClient::new();
    let closed = CheckoutMandate {
        vct: CHECKOUT_MANDATE_VCT.into(),
        checkout_jwt: "hdr.payload.sig".into(),
        checkout_hash: "hash".into(),
        iat: Some(100),
        exp: None,
    };
    let token = client.create(&closed, &issuer, None).unwrap();
    let parsed = parse_token(&token).unwrap();
    // checkout_jwt is selectively disclosable: payload disclosure + field disclosure.
    assert_eq!(parsed.disclosures.len(), 2);
    let verified = client
        .verify::<CheckoutMandate>(&token, &issuer.verifying_key(), &VerifyOptions::default())
        .unwrap();
    assert_eq!(verified.mandate_payload, closed);

    // Dropping the checkout_jwt disclosure hides the claim and fails typed extraction.
    let payload_disclosure = parsed
        .disclosures
        .iter()
        .find(|d| {
            let bytes = a2a_ap2::b64url_decode(d).unwrap();
            let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            value.as_array().is_some_and(|arr| arr.len() == 2)
        })
        .unwrap();
    let redacted = format!("{}~{}~", parsed.issuer_jwt, payload_disclosure);
    assert!(
        client
            .verify::<CheckoutMandate>(
                &redacted,
                &issuer.verifying_key(),
                &VerifyOptions::default()
            )
            .is_err()
    );
}

#[test]
fn receipt_reference_binds_to_closed_leaf_jwt() {
    let user = key(1, "user-key-1");
    let agent = key(2, "agent-key-1");
    let client = MandateClient::new();
    let open_token = client
        .create(&sample_open_payment(&agent), &user, None)
        .unwrap();
    let chain = client
        .present(
            &agent,
            &open_token,
            &sample_closed_payment(1000),
            "merchant",
            "nonce-1",
        )
        .unwrap();

    let leaf = get_closed_mandate_jwt(&chain);
    assert_eq!(leaf.split('.').count(), 3);
    assert_eq!(leaf, get_closed_mandate_jwt(leaf));
    let reference = closed_mandate_reference(&chain).unwrap();
    let parsed_chain = parse_chain(&chain).unwrap();
    assert_eq!(
        reference,
        compute_sd_hash(parsed_chain.last().unwrap()).unwrap()
    );
    assert_ne!(reference, a2a_ap2::compute_sha256_b64url(leaf));

    let receipt_client = ReceiptClient::new();
    let payloads = client
        .verify_chain(&chain, &user.verifying_key(), &VerifyOptions::default())
        .unwrap();
    let typed = PaymentMandateChain::parse(&payloads).unwrap();
    let receipt = receipt_client.create_payment_receipt(&typed.closed_mandate, reference.clone());
    assert_eq!(receipt.reference(), reference);
    let jwt = receipt_client.sign_receipt(&receipt, &agent).unwrap();
    let verified = receipt_client
        .verify_payment_receipt(&jwt, &agent.verifying_key(), Some(&|r| r == reference))
        .unwrap();
    assert_eq!(verified, receipt);
    assert!(
        receipt_client
            .verify_payment_receipt(&jwt, &agent.verifying_key(), Some(&|_| false))
            .is_err()
    );
}

#[test]
fn mandate_sd_jwt_can_be_carried_in_a2a_message() {
    let user = key(1, "user-key-1");
    let agent = key(2, "agent-key-1");
    let client = MandateClient::new();
    let open_token = client
        .create(&sample_open_payment(&agent), &user, None)
        .unwrap();
    let chain = client
        .present(
            &agent,
            &open_token,
            &sample_closed_payment(1000),
            "merchant",
            "nonce-1",
        )
        .unwrap();
    let message = payment_mandate_sd_jwt_message(&chain, "msg-1".into()).unwrap();
    assert_eq!(
        find_payment_mandate_sd_jwt(&message).unwrap().as_deref(),
        Some(chain.as_str())
    );
}

#[test]
fn upstream_doc_fixture_parses_and_hashes_consistently() {
    // Open Payment Mandate SD-JWT from upstream docs/ap2/payment_mandate.md.
    let token = "eyJhbGciOiAiRVMyNTYiLCAidHlwIjogImV4YW1wbGUtc2Qtand0IiwgImtpZCI6ICJhZ2VudC1wcm92aWRlci1rZXktMSJ9.eyJkZWxlZ2F0ZV9wYXlsb2FkIjogW3siLi4uIjogIjNZUnRaLWxCTmhJX1loZ2dTaHJkSGhyU3VEUFNwd012SjNWV2pVbmhEUU0ifV0sICJfc2RfYWxnIjogInNoYS0yNTYifQ.ZQ_5x2hYLusuUNAA2OJloeS2w3fxZRCsSvcU-wg9fK7nlMmsbpK6EPlntD8oHq5waegxsLmSL51V5hfyaQViMg~WyJzOVdQdDJVNEdhcGNKc255RWI2YmpnIiwgeyJpZCI6ICJtZXJjaGFudF8xIiwgIm5hbWUiOiAiRGVtbyBNZXJjaGFudCIsICJ3ZWJzaXRlIjogImh0dHBzOi8vZGVtby1tZXJjaGFudC5leGFtcGxlIn1d~WyJadEtTNUZTcklBWTZIbEdCNEhvN21nIiwgeyJ2Y3QiOiAibWFuZGF0ZS5wYXltZW50Lm9wZW4uMSIsICJjb25zdHJhaW50cyI6IFt7InR5cGUiOiAicGF5bWVudC5hbW91bnRfcmFuZ2UiLCAiY3VycmVuY3kiOiAiVVNEIiwgIm1heCI6IDIwMDAwLCAibWluIjogMH0sIHsidHlwZSI6ICJwYXltZW50LmFsbG93ZWRfcGF5ZWVzIiwgImFsbG93ZWQiOiBbeyIuLi4iOiAib0VIN2kxZ3liLXpuNmF3d2p5NTdMdnp4a1FEZkQtOHR2bEMyWHVJa2dPQSJ9XX0sIHsidHlwZSI6ICJwYXltZW50LnJlZmVyZW5jZSIsICJjb25kaXRpb25hbF90cmFuc2FjdGlvbl9pZCI6ICJGekxveGJidGdRR1laeG9TTTJOSllKdGtGVFNzZGZVQm9WRVExMms3Sk44In1dLCAiY25mIjogeyJqd2siOiB7ImNydiI6ICJQLTI1NiIsICJrdHkiOiAiRUMiLCAieCI6ICJRcFN5eFBRSHkzOHhja3l2RHI1NGdaM1Q0MnpqOWlMdFY0a295YjVVMjdjIiwgInkiOiAiMzdITGQ3SkppbnhqSkluOEo3SGlqc3NvZWNCbGZoZFctZ1VMN2ZlSTlsdyJ9fSwgImlhdCI6IDE3NzczNDIzNTcsICJleHAiOiAxNzczNDU5NTd9XQ~";
    let parsed = parse_token(token).unwrap();
    assert_eq!(parsed.disclosures.len(), 2);

    let payload_disclosure = parsed
        .disclosures
        .iter()
        .find(|d| {
            let bytes = a2a_ap2::b64url_decode(d).unwrap();
            let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            value
                .as_array()
                .is_some_and(|arr| arr.len() == 2 && arr[1].get("vct").is_some())
        })
        .unwrap();
    let merchant_disclosure = parsed
        .disclosures
        .iter()
        .find(|d| {
            let bytes = a2a_ap2::b64url_decode(d).unwrap();
            let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            value
                .as_array()
                .is_some_and(|arr| arr.len() == 2 && arr[1].get("id").is_some())
        })
        .unwrap();

    // The merchant disclosure digest matches the known upstream documentation
    // value, confirming our base64url + SHA-256 hashing matches the SDK.
    let merchant_digest = compute_disclosure_digest(merchant_disclosure, parsed.sd_alg()).unwrap();
    assert_eq!(
        merchant_digest,
        "oEH7i1gyb-zn6awwjy57LvzxkQDfD-8tvlC2XuIkgOA"
    );
    let decoded_payload: serde_json::Value =
        serde_json::from_slice(&a2a_ap2::b64url_decode(payload_disclosure).unwrap()).unwrap();
    assert_eq!(
        decoded_payload[1]["constraints"][1]["allowed"][0]["..."],
        merchant_digest
    );
    assert_eq!(decoded_payload[1]["vct"], "mandate.payment.open.1");
    assert_eq!(decoded_payload[1]["cnf"]["jwk"]["kty"], "EC");
    assert_eq!(decoded_payload[1]["cnf"]["jwk"]["crv"], "P-256");
}

fn unsigned_jwt(payload: &serde_json::Value) -> String {
    let header = a2a_ap2::b64url_encode(br#"{"alg":"ES256"}"#);
    let body = a2a_ap2::b64url_encode(&serde_json::to_vec(payload).unwrap());
    format!("{header}.{body}.not-a-valid-signature")
}

#[test]
fn trailing_kb_jwt_is_rejected_and_single_expected_claims_checked() {
    let user = key(1, "user-key-1");
    let agent = key(2, "agent-key-1");
    let client = MandateClient::new();
    let open_token = client
        .create(&sample_open_payment(&agent), &user, None)
        .unwrap();

    let fake_kb = unsigned_jwt(&json!({
        "aud": "someone-else",
        "nonce": "other-nonce",
        "iat": a2a_ap2::now_unix_seconds(),
        "sd_hash": "bogus"
    }));
    let token_with_kb = format!("{}~{fake_kb}", open_token.trim_end_matches('~'));
    assert!(parse_token(&token_with_kb).unwrap().kb_jwt.is_some());
    assert!(
        client
            .verify::<OpenPaymentMandate>(
                &token_with_kb,
                &user.verifying_key(),
                &VerifyOptions::default()
            )
            .is_err()
    );
    assert!(
        client
            .verify_chain(
                &token_with_kb,
                &user.verifying_key(),
                &VerifyOptions::default()
            )
            .is_err()
    );

    // Expected aud/nonce must not be silently ignored on a single token.
    let opts = VerifyOptions {
        expected_aud: Some("merchant"),
        expected_nonce: Some("nonce-1"),
        ..VerifyOptions::default()
    };
    assert!(
        client
            .verify::<OpenPaymentMandate>(&open_token, &user.verifying_key(), &opts)
            .is_err()
    );
    assert!(
        client
            .verify_chain(&open_token, &user.verifying_key(), &opts)
            .is_err()
    );
}

#[test]
fn chain_ending_in_intermediate_hop_is_rejected() {
    let user = key(1, "user-key-1");
    let agent = key(2, "agent-key-1");
    let other = key(3, "other-key");
    let client = MandateClient::new();
    let open_token = client
        .create(&sample_open_payment(&agent), &user, None)
        .unwrap();

    let mut closed_value = serde_json::to_value(sample_closed_payment(1000)).unwrap();
    closed_value["cnf"] = serde_json::to_value(other.verifying_key().to_confirmation()).unwrap();
    let chain = client
        .present(
            &agent,
            &open_token,
            &closed_value,
            "wrong-aud",
            "wrong-nonce",
        )
        .unwrap();
    let last = parse_token(chain.rsplit("~~").next().unwrap()).unwrap();
    assert_eq!(last.typ(), Some("kb+sd-jwt+kb"));

    assert!(
        client
            .verify_chain(&chain, &user.verifying_key(), &VerifyOptions::default())
            .is_err()
    );
    assert!(
        client
            .verify_chain(
                &chain,
                &user.verifying_key(),
                &VerifyOptions {
                    expected_aud: Some("merchant"),
                    expected_nonce: Some("nonce-1"),
                    ..VerifyOptions::default()
                }
            )
            .is_err()
    );
}

#[test]
fn withheld_payload_disclosure_is_rejected() {
    let user = key(1, "user-key-1");
    let agent = key(2, "agent-key-1");
    let client = MandateClient::new();
    let open_token = client
        .create(&sample_open_payment(&agent), &user, None)
        .unwrap();
    let issuer_jwt = open_token.split('~').next().unwrap();
    let bare = format!("{issuer_jwt}~");
    let err = client
        .verify_chain(&bare, &user.verifying_key(), &VerifyOptions::default())
        .unwrap_err();
    assert!(err.to_string().contains("unresolved disclosure digest"));
}

#[test]
fn selective_presentation_keeps_selected_constraint_disclosures() {
    let user = key(1, "user-key-1");
    let agent = key(2, "agent-key-1");
    let client = MandateClient::new();

    let mut open = sample_open_payment(&agent);
    open.constraints.push(PaymentConstraint::AllowedPayees {
        allowed: vec![
            Merchant {
                id: "s-1".into(),
                name: "Shop".into(),
                website: None,
            },
            Merchant {
                id: "s-2".into(),
                name: "Other".into(),
                website: None,
            },
        ],
    });
    let open_token = client.create(&open, &user, None).unwrap();
    let root = parse_token(&open_token).unwrap();
    assert_eq!(root.disclosures.len(), 3); // two allowed payees + payload

    // Keep only the first allowed payee disclosure (constraints[1].allowed[0]).
    let claims = json!({"constraints": [false, {"allowed": [true, false]}]});
    let chain = client
        .present_with_options(
            &agent,
            &open_token,
            &sample_closed_payment(1000),
            &PresentOptions::new("merchant", "nonce-1").with_claims_to_disclose(Some(&claims)),
        )
        .unwrap();
    let payloads = client
        .verify_chain(&chain, &user.verifying_key(), &VerifyOptions::default())
        .unwrap();
    let allowed = payloads[0]["constraints"][1]["allowed"].as_array().unwrap();
    assert_eq!(allowed.len(), 1);
    assert_eq!(allowed[0]["id"], "s-1");
    let typed = PaymentMandateChain::parse(&payloads).unwrap();
    assert!(
        typed
            .verify(None, None, Some(&MandateContext::default()))
            .is_empty()
    );

    // Revealing no payees fails the constraint instead of failing to parse.
    let empty_claims = json!({});
    let chain = client
        .present_with_options(
            &agent,
            &open_token,
            &sample_closed_payment(1000),
            &PresentOptions::new("merchant", "nonce-2")
                .with_claims_to_disclose(Some(&empty_claims)),
        )
        .unwrap();
    let payloads = client
        .verify_chain(&chain, &user.verifying_key(), &VerifyOptions::default())
        .unwrap();
    let typed = PaymentMandateChain::parse(&payloads).unwrap();
    let violations = typed.verify(None, None, Some(&MandateContext::default()));
    assert!(violations.iter().any(|m| m.contains("not in allowed list")));
}

#[test]
fn sd_metadata_applies_to_closed_mandates_and_custom_payloads() {
    let user = key(1, "user-key-1");
    let client = MandateClient::new();

    let closed = sample_closed_payment(1000);
    let token = client
        .create(&closed, &user, Some(&SdMetadata::new(["payee"])))
        .unwrap();
    let parsed = parse_token(&token).unwrap();
    assert_eq!(parsed.disclosures.len(), 2);
    assert!(parsed.disclosures.iter().any(|disclosure| {
        let bytes = a2a_ap2::b64url_decode(disclosure).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        value
            .as_array()
            .is_some_and(|arr| arr.len() == 3 && arr[1] == "payee")
    }));
    let verified = client
        .verify::<PaymentMandate>(&token, &user.verifying_key(), &VerifyOptions::default())
        .unwrap();
    assert_eq!(verified.mandate_payload, closed);

    let custom = json!({"secret": "s", "public": "p"});
    let token = client
        .create(&custom, &user, Some(&SdMetadata::new(["secret"])))
        .unwrap();
    let parsed = parse_token(&token).unwrap();
    assert_eq!(parsed.disclosures.len(), 2);
    let payloads = client
        .verify_chain(&token, &user.verifying_key(), &VerifyOptions::default())
        .unwrap();
    assert_eq!(payloads[0]["secret"], "s");
    assert_eq!(payloads[0]["public"], "p");
}

#[test]
fn wrong_vct_is_rejected_by_chain_parsing() {
    let agent = key(2, "agent-key-1");
    let open = sample_open_payment(&agent);
    let mut closed = sample_closed_payment(1000);
    closed.vct = "mandate.payment.2".into();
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
    assert!(PaymentMandateChain::parse(&payloads).is_err());
}
