//! Demonstrates an AP2 v0.2 payment flow over A2A messages and artifacts.
//!
//! Steps:
//! 1. A user/trusted surface issues an open Payment Mandate bound to the
//!    shopping agent's key.
//! 2. The shopping agent presents a closed Payment Mandate as a delegation hop.
//! 3. The verifier checks the chain and evaluates the open mandate's
//!    constraints against the closed mandate.
//! 4. A payment processor creates and signs a Payment Receipt bound to the
//!    closed mandate's reference.

use a2a_ap2::{
    AcceptableItem, Amount, Ap2Role, CheckoutConstraint, EcSigningKey, LineItemRequirement,
    MandateClient, MandateContext, Merchant, OpenCheckoutMandate, OpenPaymentMandate,
    PaymentConstraint, PaymentInstrument, PaymentMandate, PaymentMandateChain, ReceiptClient,
    VerifyOptions, ap2_extension, closed_mandate_reference, find_payment_mandate_sd_jwt,
    payment_mandate_sd_jwt_message, payment_receipt_to_part,
};

fn main() {
    println!("=== AP2 v0.2 Payment Flow Demo ===\n");

    // -----------------------------------------------------------------------
    // Step 0: Agent card declares AP2 v0.2 support
    // -----------------------------------------------------------------------
    let shopper_ext = ap2_extension(vec![Ap2Role::ShoppingAgent], false);
    let merchant_ext = ap2_extension(vec![Ap2Role::Merchant], true);
    println!(
        "Shopping agent extension:\n{}\n",
        serde_json::to_string_pretty(&shopper_ext).unwrap()
    );
    println!(
        "Merchant extension:\n{}\n",
        serde_json::to_string_pretty(&merchant_ext).unwrap()
    );

    let user_key = EcSigningKey::from_scalar_bytes(&[1u8; 32], Some("user-key-1".into()))
        .expect("valid test key");
    let agent_key = EcSigningKey::from_scalar_bytes(&[2u8; 32], Some("agent-key-1".into()))
        .expect("valid test key");
    let processor_key = EcSigningKey::from_scalar_bytes(
        &[3u8; 32],
        Some("merchant-payment-processor-key-1".into()),
    )
    .expect("valid test key");
    let client = MandateClient::new();

    // -----------------------------------------------------------------------
    // Step 1: Open Payment Mandate bound to the shopping agent's key
    // -----------------------------------------------------------------------
    let open_payment = OpenPaymentMandate {
        vct: a2a_ap2::OPEN_PAYMENT_MANDATE_VCT.into(),
        constraints: vec![
            PaymentConstraint::AmountRange {
                currency: "USD".into(),
                max: 15000,
                min: Some(1000),
            },
            PaymentConstraint::AllowedPayees {
                allowed: vec![Merchant {
                    id: "nike-store".into(),
                    name: "Nike Store".into(),
                    website: Some("https://nike.example".into()),
                }],
            },
        ],
        cnf: agent_key.verifying_key().to_confirmation(),
        payee: None,
        payment_amount: None,
        payment_instrument: None,
        pisp: None,
        execution_date: None,
        risk_data: None,
        iat: None,
        exp: None,
    };
    let open_token = client
        .create(&open_payment, &user_key, None)
        .expect("open mandate creation");

    // -----------------------------------------------------------------------
    // Step 2: Shopping agent presents a closed Payment Mandate
    // -----------------------------------------------------------------------
    let closed_payment = PaymentMandate {
        vct: a2a_ap2::PAYMENT_MANDATE_VCT.into(),
        transaction_id: "checkout-jwt-hash".into(),
        payee: Merchant {
            id: "nike-store".into(),
            name: "Nike Store".into(),
            website: Some("https://nike.example".into()),
        },
        pisp: None,
        payment_amount: Amount {
            amount: 12999,
            currency: "USD".into(),
        },
        payment_instrument: PaymentInstrument {
            id: "card-1".into(),
            r#type: "card".into(),
            description: Some("Visa •••• 4242".into()),
        },
        execution_date: None,
        risk_data: None,
        iat: None,
        exp: None,
    };
    let chain = client
        .present(
            &agent_key,
            &open_token,
            &closed_payment,
            "merchant-payment-processor",
            "nonce-123",
        )
        .expect("delegation hop");

    let message = payment_mandate_sd_jwt_message(&chain, "msg-payment-001".into())
        .expect("carry mandate in A2A message");
    let received = find_payment_mandate_sd_jwt(&message)
        .expect("extract mandate from message")
        .expect("mandate present");
    assert_eq!(received, chain);
    println!(
        "1. PaymentMandate Message:\n{}\n",
        serde_json::to_string_pretty(&message).unwrap()
    );

    // -----------------------------------------------------------------------
    // Step 3: Verify the delegation chain and evaluate constraints
    // -----------------------------------------------------------------------
    let payloads = client
        .verify_chain(
            &received,
            &user_key.verifying_key(),
            &VerifyOptions {
                expected_aud: Some("merchant-payment-processor"),
                expected_nonce: Some("nonce-123"),
                ..VerifyOptions::default()
            },
        )
        .expect("chain verification");
    let typed = PaymentMandateChain::parse(&payloads).expect("typed payment chain");
    let violations = typed.verify(None, None, Some(&MandateContext::default()));
    assert!(
        violations.is_empty(),
        "constraint violations: {violations:?}"
    );
    println!("2. Chain verified; constraints satisfied.\n");

    // -----------------------------------------------------------------------
    // Step 4: Payment receipt bound to the closed mandate reference
    // -----------------------------------------------------------------------
    let reference = closed_mandate_reference(&chain).expect("mandate reference");
    let receipt_client = ReceiptClient::new();
    let receipt = receipt_client.create_payment_receipt(&typed.closed_mandate, reference.clone());
    let receipt_jwt = receipt_client
        .sign_receipt(&receipt, &processor_key)
        .expect("sign receipt");
    let verified = receipt_client
        .verify_payment_receipt(
            &receipt_jwt,
            &processor_key.verifying_key(),
            Some(&|r| r == reference),
        )
        .expect("verify receipt");
    println!("3. Payment receipt verified for reference {reference}: {verified:?}");
    let receipt_part = payment_receipt_to_part(&verified).expect("receipt part");
    println!(
        "4. PaymentReceipt Part:\n{}\n",
        serde_json::to_string_pretty(&receipt_part).unwrap()
    );

    // Also show a checkout-mandate constraint example compiles/round-trips.
    let _checkout_example = OpenCheckoutMandate {
        vct: a2a_ap2::OPEN_CHECKOUT_MANDATE_VCT.into(),
        constraints: vec![CheckoutConstraint::LineItems {
            items: vec![LineItemRequirement {
                id: "line_1".into(),
                acceptable_items: vec![AcceptableItem {
                    id: "SKU-1".into(),
                    title: "Widget".into(),
                }],
                quantity: 1,
            }],
        }],
        cnf: agent_key.verifying_key().to_confirmation(),
        iat: None,
        exp: None,
    };

    println!("=== Payment flow completed successfully! ===");
}
