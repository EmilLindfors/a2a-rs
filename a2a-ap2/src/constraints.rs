//! Constraint evaluation for open AP2 v0.2 mandates.
//!
//! A verifier holding an open mandate and a closed mandate (or UCP checkout)
//! calls [`check_payment_constraints`] or [`check_checkout_constraints`]. The
//! functions return a list of human-readable violation messages; an empty list
//! means the closed mandate satisfies every constraint.
//!
//! The line-item constraint evaluation uses a maximal-flow matching over
//! requirement slots and checkout items; every requirement slot must be filled
//! and every positive-quantity cart item assigned.

use std::collections::{HashMap, HashSet, VecDeque};

use chrono::{DateTime, Months, Utc};

use crate::crypto::now_unix_seconds;

use super::types::{
    Checkout, CheckoutConstraint, LineItem, LineItemRequirement, Merchant, OpenCheckoutMandate,
    OpenPaymentMandate, PaymentConstraint, PaymentMandate, RecurrenceFrequency,
};

/// Aggregated usage context for a mandate, required by stateful constraints
/// (`payment.budget`, `payment.agent_recurrence`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct MandateContext {
    /// Total amount already spent under this open mandate, in minor units.
    pub total_amount: i64,
    /// Number of times this open mandate has already been used.
    pub total_uses: u32,
    /// Unix timestamp (seconds) of the most recent use, if any. Required to
    /// evaluate the `frequency` of `payment.agent_recurrence` when
    /// `total_uses > 0`.
    pub last_used_date: Option<f64>,
}

/// Match merchants by `id` (preferred) or by `name` + `website`.
///
/// This follows the upstream SDK: when both candidates carry a non-empty
/// `id`, ids decide; otherwise both `name` and a non-empty `website` must
/// match.
pub fn merchant_matches(candidate: &Merchant, target: &Merchant) -> bool {
    if !candidate.id.is_empty() && !target.id.is_empty() {
        return candidate.id == target.id;
    }
    candidate.name == target.name
        && !candidate.name.is_empty()
        && candidate.website == target.website
        && candidate.website.as_deref().is_some_and(|w| !w.is_empty())
}

/// Check constraints of a closed payment mandate against an open one.
///
/// `open_checkout_hash` is required when the open mandate contains a
/// `payment.reference` constraint. `mandate_context` is required for budget
/// and recurrence constraints.
pub fn check_payment_constraints(
    open_mandate: &OpenPaymentMandate,
    closed_payment: &PaymentMandate,
    open_checkout_hash: Option<&str>,
    mandate_context: Option<&MandateContext>,
) -> Vec<String> {
    let mut violations = check_preset_payment_claims(open_mandate, closed_payment);

    let has_recurrence = open_mandate
        .constraints
        .iter()
        .any(|c| matches!(c, PaymentConstraint::AgentRecurrence { .. }));
    if has_recurrence {
        let has_amount = open_mandate
            .constraints
            .iter()
            .any(|c| matches!(c, PaymentConstraint::AmountRange { .. }));
        let has_budget = open_mandate
            .constraints
            .iter()
            .any(|c| matches!(c, PaymentConstraint::Budget { .. }));
        if !has_amount {
            violations
                .push("payment.agent_recurrence requires payment.amount_range constraint".into());
        }
        if !has_budget {
            violations.push("payment.agent_recurrence requires payment.budget constraint".into());
        }
    }

    let now = now_unix_seconds() as f64;
    for constraint in &open_mandate.constraints {
        evaluate_payment_constraint(
            constraint,
            closed_payment,
            open_checkout_hash,
            mandate_context,
            now,
            &mut violations,
        );
    }
    violations
}

/// Check that pre-set claims in an open payment mandate match the closed one.
///
/// If a field is present in the open mandate, the closed mandate must carry an
/// identical value.
pub fn check_preset_payment_claims(
    open_mandate: &OpenPaymentMandate,
    closed_payment: &PaymentMandate,
) -> Vec<String> {
    let mut violations = Vec::new();

    if let Some(expected) = &open_mandate.payee
        && !merchant_matches(expected, &closed_payment.payee)
    {
        violations.push(format!(
            "Pre-set payee mismatch: expected {}, got {}",
            expected.name, closed_payment.payee.name
        ));
    }
    if let Some(expected) = &open_mandate.payment_amount
        && expected != &closed_payment.payment_amount
    {
        violations.push(format!(
            "Pre-set amount mismatch: expected {expected:?}, got {:?}",
            closed_payment.payment_amount
        ));
    }
    if let Some(expected) = &open_mandate.payment_instrument
        && expected != &closed_payment.payment_instrument
    {
        violations.push("Pre-set payment_instrument mismatch".into());
    }
    if let Some(expected) = &open_mandate.pisp
        && closed_payment.pisp.as_ref() != Some(expected)
    {
        violations.push("Pre-set pisp mismatch".into());
    }
    if let Some(expected) = &open_mandate.execution_date
        && closed_payment.execution_date.as_deref() != Some(expected.as_str())
    {
        violations.push(format!(
            "Pre-set execution_date mismatch: expected {expected}, got {}",
            closed_payment.execution_date.as_deref().unwrap_or("<none>")
        ));
    }
    violations
}

fn evaluate_payment_constraint(
    constraint: &PaymentConstraint,
    closed: &PaymentMandate,
    open_checkout_hash: Option<&str>,
    mandate_context: Option<&MandateContext>,
    now: f64,
    violations: &mut Vec<String>,
) {
    match constraint {
        PaymentConstraint::AmountRange {
            currency,
            max,
            min,
        } => {
            let amount = &closed.payment_amount;
            if amount.currency != *currency {
                violations.push(format!(
                    "Currency mismatch: expected {currency}, got {}",
                    amount.currency
                ));
            }
            if let Some(min) = min
                && amount.amount < *min
            {
                violations.push(format!("Amount {} below minimum {min}", amount.amount));
            }
            if amount.amount > *max {
                violations.push(format!("Amount {} exceeds maximum {max}", amount.amount));
            }
        }
        PaymentConstraint::AllowedPayees { allowed } => {
            if !allowed
                .iter()
                .any(|candidate| merchant_matches(candidate, &closed.payee))
            {
                violations.push(format!(
                    "Payee {} not in allowed list",
                    closed.payee.name
                ));
            }
        }
        PaymentConstraint::PaymentReference {
            conditional_transaction_id,
        } => match open_checkout_hash {
            None | Some("") => violations.push(
                "open_checkout_hash is required to evaluate PaymentReference constraints".into(),
            ),
            Some(actual) if actual != conditional_transaction_id => violations.push(format!(
                "PaymentReference mismatch: expected open checkout hash {conditional_transaction_id}, got {actual}"
            )),
            Some(_) => {}
        },
        PaymentConstraint::AgentRecurrence {
            frequency,
            max_occurrences,
        } => {
            let needs_context = max_occurrences.is_some()
                || !matches!(frequency, RecurrenceFrequency::OnDemand);
            let Some(ctx) = mandate_context else {
                if needs_context {
                    violations.push(
                        "Missing mandate context required to evaluate recurrence".into(),
                    );
                }
                return;
            };
            if let Some(limit) = max_occurrences
                && ctx.total_uses >= *limit
            {
                violations.push(format!(
                    "Maximum occurrences exceeded: {} >= {limit}",
                    ctx.total_uses
                ));
            }
            evaluate_recurrence_frequency(*frequency, ctx, now, violations);
        }
        PaymentConstraint::AllowedPaymentInstruments { allowed } => {
            let instrument = &closed.payment_instrument;
            if !allowed.iter().any(|a| a.id == instrument.id) {
                violations.push(format!(
                    "Payment instrument {} not in allowed list",
                    instrument.id
                ));
            }
        }
        PaymentConstraint::AllowedPisps { allowed } => match &closed.pisp {
            None => violations.push("Missing PISP in closed mandate".into()),
            Some(pisp) => {
                let matches = allowed.iter().any(|a| {
                    a.domain_name == pisp.domain_name
                        && a.legal_name == pisp.legal_name
                        && a.brand_name == pisp.brand_name
                });
                if !matches {
                    violations.push(format!(
                        "PISP {} ({}) not in allowed list",
                        pisp.brand_name, pisp.domain_name
                    ));
                }
            }
        },
        PaymentConstraint::Budget { max, currency } => {
            if closed.payment_amount.currency != *currency {
                violations.push(format!(
                    "Budget currency mismatch: expected {currency}, got {}",
                    closed.payment_amount.currency
                ));
            }
            match mandate_context {
                None => violations.push(
                    "Missing mandate context required to evaluate budget".into(),
                ),
                Some(ctx) => {
                    let Some(budget_max_cents) = budget_limit_minor(*max) else {
                        violations.push(format!(
                            "Invalid payment.budget maximum {max}: must be a finite non-negative number"
                        ));
                        return;
                    };
                    let past_spend = i128::from(ctx.total_amount);
                    let total_spend = past_spend + i128::from(closed.payment_amount.amount);
                    if total_spend > i128::from(budget_max_cents) {
                        violations.push(format!(
                            "Cumulative spend {total_spend} exceeds budget limit {budget_max_cents} (past spend: {past_spend})"
                        ));
                    }
                }
            }
        }
        PaymentConstraint::ExecutionDate {
            not_before,
            not_after,
        } => {
            let Some(exec_date) = &closed.execution_date else {
                return;
            };
            if let Some(not_before) = not_before
                && exec_date < not_before
            {
                violations.push(format!(
                    "Execution date {exec_date} is before allowed window {not_before}"
                ));
            }
            if let Some(not_after) = not_after
                && exec_date > not_after
            {
                violations.push(format!(
                    "Execution date {exec_date} is after allowed window {not_after}"
                ));
            }
        }
    }
}

fn budget_limit_minor(max: f64) -> Option<i64> {
    if !max.is_finite() || max < 0.0 {
        return None;
    }
    let minor = (max * 100.0).round();
    if minor >= i64::MAX as f64 {
        return Some(i64::MAX);
    }
    Some(minor as i64)
}

fn add_months_timestamp(last_used: f64, months: u32) -> Option<f64> {
    if !last_used.is_finite() {
        return None;
    }
    let secs_f = last_used.floor();
    if secs_f < i64::MIN as f64 || secs_f >= i64::MAX as f64 {
        return None;
    }
    let dt = DateTime::<Utc>::from_timestamp(secs_f as i64, 0)?;
    let shifted = dt.checked_add_months(Months::new(months))?;
    Some(shifted.timestamp() as f64)
}

fn evaluate_recurrence_frequency(
    frequency: RecurrenceFrequency,
    ctx: &MandateContext,
    now: f64,
    violations: &mut Vec<String>,
) {
    if matches!(frequency, RecurrenceFrequency::OnDemand) {
        return;
    }
    let Some(last_used) = ctx.last_used_date else {
        if ctx.total_uses > 0 {
            violations.push(
                "Missing last_used_date in mandate context required to evaluate recurrence frequency"
                    .into(),
            );
        }
        return;
    };
    if !last_used.is_finite() || !now.is_finite() {
        violations.push("Invalid timestamp in mandate context for recurrence frequency".into());
        return;
    }
    let satisfied = match frequency {
        RecurrenceFrequency::OnDemand => true,
        RecurrenceFrequency::Daily => now - last_used >= 86_400.0,
        RecurrenceFrequency::Weekly => now - last_used >= 7.0 * 86_400.0,
        RecurrenceFrequency::Biweekly => now - last_used >= 14.0 * 86_400.0,
        RecurrenceFrequency::Monthly => {
            add_months_timestamp(last_used, 1).is_some_and(|t| now >= t)
        }
        RecurrenceFrequency::Quarterly => {
            add_months_timestamp(last_used, 3).is_some_and(|t| now >= t)
        }
        RecurrenceFrequency::Annually => {
            add_months_timestamp(last_used, 12).is_some_and(|t| now >= t)
        }
    };
    if !satisfied {
        violations.push(format!(
            "Payment recurrence frequency {frequency:?} not satisfied: last use at {last_used} is too recent for {frequency:?}"
        ));
    }
}

/// Check checkout constraints of an open checkout mandate against a checkout.
pub fn check_checkout_constraints(
    open_mandate: &OpenCheckoutMandate,
    checkout: &Checkout,
) -> Vec<String> {
    let mut violations = Vec::new();
    for constraint in &open_mandate.constraints {
        match constraint {
            CheckoutConstraint::AllowedMerchants { allowed } => match &checkout.merchant {
                None => violations.push("Missing merchant in checkout".into()),
                Some(merchant) => {
                    if !allowed
                        .iter()
                        .any(|candidate| merchant_matches(candidate, merchant))
                    {
                        violations.push(format!("Merchant {} not in allowed list", merchant.name));
                    }
                }
            },
            CheckoutConstraint::LineItems { items } => {
                if checkout.line_items.is_empty() {
                    violations.push("Empty cart does not satisfy line_items constraint".into());
                } else {
                    violations.extend(evaluate_line_items_max_flow(&checkout.line_items, items));
                }
            }
        }
    }
    violations
}

const INF: i64 = 1_000_000_000_000_000;

/// Validate checkout line items against a `checkout.line_items` constraint.
///
/// Each requirement requires exactly `quantity` matching items, each accepting
/// the SKUs listed in `acceptable_items` (or any SKU when that list is empty).
/// Every requirement slot must be filled and every positive-quantity checkout
/// item must be assigned to a slot, so the cart's total quantity must equal the
/// total required quantity. Assignment is resolved with a bipartite
/// maximal-flow computation after eliminating degree-1 matches greedily.
pub fn evaluate_line_items_max_flow(
    checkout_items: &[LineItem],
    requirements: &[LineItemRequirement],
) -> Vec<String> {
    let mut order: Vec<String> = Vec::new();
    let mut cart_qty: HashMap<String, i64> = HashMap::new();
    for line_item in checkout_items {
        let sku = line_item.item.id.clone();
        if !cart_qty.contains_key(&sku) {
            order.push(sku.clone());
        }
        *cart_qty.entry(sku).or_insert(0) += i64::from(line_item.quantity);
    }

    let req_acceptable: Vec<HashSet<String>> = requirements
        .iter()
        .map(|req| {
            req.acceptable_items
                .iter()
                .map(|item| item.id.clone())
                .collect()
        })
        .collect();
    let req_is_wildcard: Vec<bool> = requirements
        .iter()
        .map(|req| req.acceptable_items.is_empty())
        .collect();

    let has_wildcard = req_is_wildcard.iter().any(|&w| w);
    let mut all_acceptable: HashSet<String> = HashSet::new();
    if !has_wildcard {
        for acceptable in &req_acceptable {
            all_acceptable.extend(acceptable.iter().cloned());
        }
    }

    let total_required: i64 = requirements.iter().map(|r| i64::from(r.quantity)).sum();
    let total_cart: i64 = cart_qty.values().filter(|q| **q > 0).sum();
    let mut violations = Vec::new();
    if total_cart != total_required {
        violations.push(format!(
            "Cannot satisfy line item constraints: cart quantity {total_cart} does not match required quantity {total_required}"
        ));
    }
    let mut disallowed = Vec::new();
    for sku in &order {
        if cart_qty[sku] <= 0 {
            continue;
        }
        if !has_wildcard && !all_acceptable.contains(sku) {
            disallowed.push(format!(
                "Item {sku} not in any requirement's acceptable items"
            ));
        }
    }
    if !disallowed.is_empty() {
        violations.extend(disallowed);
        return violations;
    }

    // Greedy elimination of degree-1 matches.
    let mut req_remaining: Vec<i64> = requirements
        .iter()
        .map(|req| i64::from(req.quantity))
        .collect();
    let mut complex_sku_list: Vec<String> = Vec::new();
    let mut unassigned_items: Vec<String> = Vec::new();

    for sku in &order {
        let qty = cart_qty[sku];
        if qty <= 0 {
            continue;
        }
        let mut match_idx: Option<usize> = None;
        let mut is_complex = false;
        for j in 0..requirements.len() {
            if req_is_wildcard[j] || req_acceptable[j].contains(sku) {
                if match_idx.is_none() {
                    match_idx = Some(j);
                } else {
                    is_complex = true;
                    break;
                }
            }
        }
        if let Some(j) = match_idx
            && !is_complex
        {
            let assigned = qty.min(req_remaining[j]);
            req_remaining[j] -= assigned;
            let leftover = qty - assigned;
            if leftover > 0 {
                unassigned_items.push(format!("{sku} ({leftover})"));
            }
        } else {
            complex_sku_list.push(sku.clone());
        }
    }

    if !complex_sku_list.is_empty() {
        let mut graph = build_flow_graph(
            &complex_sku_list,
            &cart_qty,
            &req_acceptable,
            &req_is_wildcard,
            &req_remaining,
        );
        let source = 0;
        let sku_offset = 1;
        let sink = graph.len() - 1;
        let max_f = dinic_max_flow(&mut graph, source, sink);
        let total_complex_cart: i64 = complex_sku_list.iter().map(|sku| cart_qty[sku]).sum();
        if max_f < total_complex_cart {
            for (i, sku) in complex_sku_list.iter().enumerate() {
                let sku_node = sku_offset + i;
                let remaining = graph[source].get(&sku_node).copied().unwrap_or(0);
                if remaining > 0 {
                    unassigned_items.push(format!("{sku} ({remaining})"));
                }
            }
        }
    }

    if !unassigned_items.is_empty() {
        violations.push(format!(
            "Cannot satisfy line item constraints: {} could not be assigned to any requirement slot",
            unassigned_items.join(", ")
        ));
    }
    violations
}

fn build_flow_graph(
    sku_list: &[String],
    cart_qty: &HashMap<String, i64>,
    req_acceptable: &[HashSet<String>],
    req_is_wildcard: &[bool],
    req_remaining: &[i64],
) -> Vec<HashMap<usize, i64>> {
    let s_count = sku_list.len();
    let r_count = req_acceptable.len();
    let n = 1 + s_count + r_count + 1;
    let source = 0;
    let sink = n - 1;
    let sku_offset = 1;
    let req_offset = sku_offset + s_count;

    let mut graph: Vec<HashMap<usize, i64>> = vec![HashMap::new(); n];

    // 1. Source -> SKUs.
    for (i, sku) in sku_list.iter().enumerate() {
        let u = source;
        let v = sku_offset + i;
        graph[u].insert(v, cart_qty[sku]);
        graph[v].insert(u, 0);
    }
    // 2. SKUs -> requirements.
    for (i, sku) in sku_list.iter().enumerate() {
        for (j, (acceptable, is_wildcard)) in req_acceptable
            .iter()
            .zip(req_is_wildcard.iter())
            .enumerate()
        {
            if *is_wildcard || acceptable.contains(sku) {
                let u = sku_offset + i;
                let v = req_offset + j;
                graph[u].insert(v, INF);
                graph[v].insert(u, 0);
            }
        }
    }
    // 3. Requirements -> sink.
    for (j, remaining) in req_remaining.iter().enumerate() {
        let u = req_offset + j;
        let v = sink;
        graph[u].insert(v, *remaining);
        graph[v].insert(u, 0);
    }
    graph
}

fn dinic_max_flow(graph: &mut [HashMap<usize, i64>], source: usize, sink: usize) -> i64 {
    let n = graph.len();
    let mut total_flow = 0i64;

    loop {
        // BFS level graph.
        let mut level = vec![-1i32; n];
        level[source] = 0;
        let mut queue = VecDeque::new();
        queue.push_back(source);
        while let Some(u) = queue.pop_front() {
            for (&v, &cap) in &graph[u] {
                if cap > 0 && level[v] < 0 {
                    level[v] = level[u] + 1;
                    queue.push_back(v);
                }
            }
        }
        if level[sink] < 0 {
            break;
        }

        // Stable adjacency iteration order for the current residual graph.
        let adj: Vec<Vec<usize>> = graph.iter().map(|m| m.keys().copied().collect()).collect();
        let mut iter = vec![0usize; n];
        loop {
            let pushed = dinic_dfs(graph, &level, &adj, &mut iter, source, sink, i64::MAX);
            if pushed == 0 {
                break;
            }
            total_flow += pushed;
        }
    }
    total_flow
}

fn dinic_dfs(
    graph: &mut [HashMap<usize, i64>],
    level: &[i32],
    adj: &[Vec<usize>],
    iter: &mut [usize],
    u: usize,
    sink: usize,
    limit: i64,
) -> i64 {
    if u == sink {
        return limit;
    }
    while iter[u] < adj[u].len() {
        let v = adj[u][iter[u]];
        if level[v] == level[u] + 1 {
            let cap = graph[u].get(&v).copied().unwrap_or(0);
            if cap > 0 {
                let pushed = dinic_dfs(graph, level, adj, iter, v, sink, limit.min(cap));
                if pushed > 0 {
                    *graph[u].entry(v).or_insert(0) -= pushed;
                    *graph[v].entry(u).or_insert(0) += pushed;
                    return pushed;
                }
            }
        }
        iter[u] += 1;
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{
        AcceptableItem, Amount, CheckoutStatus, Confirmation, JsonWebKey, LineItem, Link,
        OpenPaymentMandate, PaymentInstrument, Pisp, ProductItem, RecurrenceFrequency, Total,
    };

    fn jwk() -> Confirmation {
        Confirmation::from_jwk(JsonWebKey {
            x: Some("A".repeat(43)),
            y: Some("A".repeat(43)),
            ..JsonWebKey::default()
        })
    }

    fn open_payment(constraints: Vec<PaymentConstraint>) -> OpenPaymentMandate {
        OpenPaymentMandate {
            vct: crate::types::OPEN_PAYMENT_MANDATE_VCT.into(),
            constraints,
            cnf: jwk(),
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

    fn open_checkout(constraints: Vec<CheckoutConstraint>) -> OpenCheckoutMandate {
        OpenCheckoutMandate {
            vct: crate::types::OPEN_CHECKOUT_MANDATE_VCT.into(),
            constraints,
            cnf: jwk(),
            iat: None,
            exp: None,
        }
    }

    fn closed_payment() -> PaymentMandate {
        PaymentMandate {
            vct: crate::types::PAYMENT_MANDATE_VCT.into(),
            transaction_id: "tx_1".into(),
            payee: Merchant {
                id: "s-1".into(),
                name: "Shop".into(),
                website: None,
            },
            pisp: None,
            payment_amount: Amount {
                amount: 1000,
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

    fn merchant(id: &str, name: &str, website: Option<&str>) -> Merchant {
        Merchant {
            id: id.into(),
            name: name.into(),
            website: website.map(Into::into),
        }
    }

    #[test]
    fn merchant_matching_semantics() {
        assert!(merchant_matches(
            &merchant("m-1", "A", Some("https://a.com")),
            &merchant("m-1", "B", Some("https://b.com"))
        ));
        assert!(merchant_matches(
            &merchant("", "Shop", Some("https://shop.com")),
            &merchant("", "Shop", Some("https://shop.com"))
        ));
        assert!(!merchant_matches(
            &merchant("m-1", "A", None),
            &merchant("m-2", "A", None)
        ));
        assert!(!merchant_matches(
            &merchant("", "Shop", None),
            &merchant("", "Shop", None)
        ));
        assert!(!merchant_matches(
            &merchant("", "Shop", Some("")),
            &merchant("", "Shop", Some(""))
        ));
    }

    #[test]
    fn empty_payment_constraints_pass() {
        assert!(
            check_payment_constraints(&open_payment(vec![]), &closed_payment(), None, None)
                .is_empty()
        );
    }

    #[test]
    fn amount_range_boundaries_and_currency() {
        let open = open_payment(vec![PaymentConstraint::AmountRange {
            currency: "USD".into(),
            min: Some(1000),
            max: 5000,
        }]);
        assert!(check_payment_constraints(&open, &closed_payment(), None, None).is_empty());
        let mut below = closed_payment();
        below.payment_amount.amount = 500;
        let v = check_payment_constraints(&open, &below, None, None);
        assert_eq!(v.len(), 1);
        assert!(v[0].contains("below minimum"));
        let mut above = closed_payment();
        above.payment_amount.amount = 6000;
        let v = check_payment_constraints(&open, &above, None, None);
        assert!(v.iter().any(|m| m.contains("exceeds maximum")));
        let mut eur = closed_payment();
        eur.payment_amount.currency = "EUR".into();
        let v = check_payment_constraints(&open, &eur, None, None);
        assert!(v.iter().any(|m| m.contains("Currency mismatch")));
    }

    #[test]
    fn allowed_payee_and_multiple_constraints() {
        let open = open_payment(vec![
            PaymentConstraint::AmountRange {
                currency: "USD".into(),
                min: None,
                max: 500,
            },
            PaymentConstraint::AllowedPayees {
                allowed: vec![merchant("s-1", "Shop", None)],
            },
        ]);
        let v = check_payment_constraints(&open, &closed_payment(), None, None);
        assert!(v.iter().any(|m| m.contains("exceeds maximum")));
        assert!(!v.iter().any(|m| m.contains("not in allowed list")));

        let mut other = closed_payment();
        other.payee = merchant("other", "Other", None);
        let v = check_payment_constraints(&open, &other, None, None);
        assert!(v.iter().any(|m| m.contains("not in allowed list")));
    }

    #[test]
    fn payment_reference_requires_hash() {
        let open = open_payment(vec![PaymentConstraint::PaymentReference {
            conditional_transaction_id: "expected_hash".into(),
        }]);
        assert!(
            check_payment_constraints(&open, &closed_payment(), Some("expected_hash"), None)
                .is_empty()
        );
        let v = check_payment_constraints(&open, &closed_payment(), Some("wrong"), None);
        assert_eq!(v.len(), 1);
        assert!(v[0].contains("PaymentReference mismatch"));
        let v = check_payment_constraints(&open, &closed_payment(), None, None);
        assert!(v[0].contains("open_checkout_hash is required"));
    }

    #[test]
    fn allowed_instruments_and_pisps() {
        let open = open_payment(vec![
            PaymentConstraint::AllowedPaymentInstruments {
                allowed: vec![PaymentInstrument {
                    id: "pi-1".into(),
                    r#type: "credit".into(),
                    description: None,
                }],
            },
            PaymentConstraint::AllowedPisps {
                allowed: vec![Pisp {
                    legal_name: "Example Ltd".into(),
                    brand_name: "ExamplePay".into(),
                    domain_name: "example.com".into(),
                }],
            },
        ]);
        let v = check_payment_constraints(&open, &closed_payment(), None, None);
        assert!(v.iter().any(|m| m.contains("Missing PISP")));
        let mut with_pisp = closed_payment();
        with_pisp.pisp = Some(Pisp {
            legal_name: "Example Ltd".into(),
            brand_name: "ExamplePay".into(),
            domain_name: "example.com".into(),
        });
        assert!(check_payment_constraints(&open, &with_pisp, None, None).is_empty());
        with_pisp.payment_instrument.id = "pi-other".into();
        let v = check_payment_constraints(&open, &with_pisp, None, None);
        assert!(v.iter().any(|m| m.contains("not in allowed list")));
    }

    #[test]
    fn budget_checks_cumulative_spend_and_context() {
        let open = open_payment(vec![PaymentConstraint::Budget {
            max: 15.0,
            currency: "USD".into(),
        }]);
        let ctx = MandateContext::default();
        assert!(check_payment_constraints(&open, &closed_payment(), None, Some(&ctx)).is_empty());
        let v = check_payment_constraints(&open, &closed_payment(), None, None);
        assert!(v[0].contains("Missing mandate context"));
        let ctx = MandateContext {
            total_amount: 600,
            total_uses: 1,
            last_used_date: None,
        };
        let v = check_payment_constraints(&open, &closed_payment(), None, Some(&ctx));
        assert!(
            v.iter()
                .any(|m| m.contains("Cumulative spend 1600 exceeds budget limit 1500"))
        );
        let eur_open = open_payment(vec![PaymentConstraint::Budget {
            max: 10.0,
            currency: "EUR".into(),
        }]);
        let v = check_payment_constraints(&eur_open, &closed_payment(), None, Some(&ctx));
        assert!(v.iter().any(|m| m.contains("Budget currency mismatch")));
    }

    #[test]
    fn budget_rounds_minor_units_and_handles_large_amounts() {
        let open = open_payment(vec![PaymentConstraint::Budget {
            max: 19.99,
            currency: "USD".into(),
        }]);
        let ctx = MandateContext::default();
        // $19.99 is 1999 minor units; the exact limit must be accepted.
        let mut closed = closed_payment();
        closed.payment_amount.amount = 1999;
        assert!(check_payment_constraints(&open, &closed, None, Some(&ctx)).is_empty());
        closed.payment_amount.amount = 2000;
        let v = check_payment_constraints(&open, &closed, None, Some(&ctx));
        assert!(v.iter().any(|m| m.contains("exceeds budget limit 1999")));

        // i64::MAX plus past spend must not overflow (debug panic or wrap).
        closed.payment_amount.amount = i64::MAX;
        let ctx = MandateContext {
            total_amount: 1,
            total_uses: 1,
            last_used_date: None,
        };
        let v = check_payment_constraints(&open, &closed, None, Some(&ctx));
        assert!(v.iter().any(|m| m.contains("exceeds budget limit 1999")));
    }

    #[test]
    fn execution_date_window() {
        let open = open_payment(vec![PaymentConstraint::ExecutionDate {
            not_before: Some("2025-01-01".into()),
            not_after: Some("2025-12-31".into()),
        }]);
        let mut closed = closed_payment();
        assert!(check_payment_constraints(&open, &closed, None, None).is_empty());
        closed.execution_date = Some("2025-06-01".into());
        assert!(check_payment_constraints(&open, &closed, None, None).is_empty());
        closed.execution_date = Some("2024-12-31".into());
        let v = check_payment_constraints(&open, &closed, None, None);
        assert!(v[0].contains("before allowed window"));
        closed.execution_date = Some("2026-01-01".into());
        let v = check_payment_constraints(&open, &closed, None, None);
        assert!(v[0].contains("after allowed window"));
    }

    #[test]
    fn recurrence_requires_range_and_budget_and_limits_uses() {
        let open = open_payment(vec![PaymentConstraint::AgentRecurrence {
            frequency: RecurrenceFrequency::Monthly,
            max_occurrences: Some(2),
        }]);
        let v = check_payment_constraints(&open, &closed_payment(), None, None);
        assert!(v.iter().any(|m| m.contains("payment.amount_range")));
        assert!(v.iter().any(|m| m.contains("payment.budget")));
        assert!(v.iter().any(|m| m.contains("Missing mandate context")));

        let ctx = MandateContext {
            total_amount: 0,
            total_uses: 2,
            last_used_date: None,
        };
        let v = check_payment_constraints(&open, &closed_payment(), None, Some(&ctx));
        assert!(v.iter().any(|m| m.contains("Maximum occurrences exceeded")));
    }

    #[test]
    fn recurrence_frequency_is_enforced() {
        let now = crate::crypto::now_unix_seconds() as f64;
        let open = |frequency| {
            open_payment(vec![
                PaymentConstraint::AgentRecurrence {
                    frequency,
                    max_occurrences: Some(12),
                },
                PaymentConstraint::AmountRange {
                    currency: "USD".into(),
                    max: 5000,
                    min: None,
                },
                PaymentConstraint::Budget {
                    max: 100.0,
                    currency: "USD".into(),
                },
            ])
        };

        // Reused a minute after the previous use: Daily is violated.
        let open_daily = open(RecurrenceFrequency::Daily);
        let recent = MandateContext {
            total_amount: 1000,
            total_uses: 1,
            last_used_date: Some(now - 60.0),
        };
        let v = check_payment_constraints(&open_daily, &closed_payment(), None, Some(&recent));
        assert!(
            v.iter()
                .any(|m| m.contains("recurrence frequency Daily not satisfied")),
            "expected frequency violation, got {v:?}"
        );

        // Two days later: Daily is satisfied.
        let old = MandateContext {
            last_used_date: Some(now - 2.0 * 86_400.0),
            ..recent
        };
        assert!(
            check_payment_constraints(&open_daily, &closed_payment(), None, Some(&old)).is_empty()
        );

        // Missing last_used_date after prior use cannot be evaluated.
        let unknown = MandateContext {
            last_used_date: None,
            ..recent
        };
        let v = check_payment_constraints(&open_daily, &closed_payment(), None, Some(&unknown));
        assert!(v.iter().any(|m| m.contains("Missing last_used_date")));

        // Monthly requires a month to pass; OnDemand ignores spacing.
        let open_monthly = open(RecurrenceFrequency::Monthly);
        let last_month = MandateContext {
            last_used_date: Some(now - 40.0 * 86_400.0),
            ..recent
        };
        assert!(
            check_payment_constraints(&open_monthly, &closed_payment(), None, Some(&last_month))
                .is_empty()
        );
        let v = check_payment_constraints(&open_monthly, &closed_payment(), None, Some(&recent));
        assert!(
            v.iter()
                .any(|m| m.contains("recurrence frequency Monthly not satisfied"))
        );

        let open_on_demand = open(RecurrenceFrequency::OnDemand);
        assert!(
            check_payment_constraints(&open_on_demand, &closed_payment(), None, Some(&recent))
                .is_empty()
        );
    }

    #[test]
    fn preset_claims_must_match() {
        let mut open = open_payment(vec![]);
        open.payment_amount = Some(Amount {
            amount: 2000,
            currency: "USD".into(),
        });
        open.payee = Some(merchant("s-1", "Shop", None));
        let v = super::check_preset_payment_claims(&open, &closed_payment());
        assert_eq!(v.len(), 1);
        assert!(v[0].contains("Pre-set amount mismatch"));
    }

    fn line_item(sku: &str, quantity: u32) -> LineItem {
        LineItem {
            id: format!("li_{sku}"),
            item: ProductItem {
                id: sku.into(),
                title: sku.into(),
                price: 0,
                image_url: None,
            },
            quantity,
            totals: vec![],
            parent_id: None,
        }
    }

    fn req(id: &str, skus: &[&str], quantity: u32) -> LineItemRequirement {
        LineItemRequirement {
            id: id.into(),
            acceptable_items: skus
                .iter()
                .map(|s| AcceptableItem {
                    id: (*s).into(),
                    title: (*s).into(),
                })
                .collect(),
            quantity,
        }
    }

    fn checkout(items: &[(&str, u32)]) -> Checkout {
        Checkout {
            id: "chk_test".into(),
            merchant: None,
            line_items: items
                .iter()
                .map(|(sku, qty)| line_item(sku, *qty))
                .collect(),
            status: CheckoutStatus::Incomplete,
            currency: "USD".into(),
            totals: vec![
                Total {
                    r#type: "subtotal".into(),
                    display_text: None,
                    amount: 0,
                },
                Total {
                    r#type: "total".into(),
                    display_text: None,
                    amount: 0,
                },
            ],
            links: vec![Link {
                r#type: "privacy_policy".into(),
                url: "https://example.com/privacy".into(),
                title: None,
            }],
            expires_at: None,
            continue_url: None,
            extra: Default::default(),
        }
    }

    #[test]
    fn line_items_single_sku_exact_quantity() {
        let open = open_checkout(vec![CheckoutConstraint::LineItems {
            items: vec![req("r1", &["A"], 3)],
        }]);
        // Fewer items than required does not satisfy the constraint.
        let v = check_checkout_constraints(&open, &checkout(&[("A", 2)]));
        assert!(
            v.iter()
                .any(|m| m.contains("does not match required quantity"))
        );

        let open = open_checkout(vec![CheckoutConstraint::LineItems {
            items: vec![req("r1", &["A"], 2)],
        }]);
        assert!(check_checkout_constraints(&open, &checkout(&[("A", 2)])).is_empty());
        let v = check_checkout_constraints(&open, &checkout(&[("A", 3)]));
        assert!(v.iter().any(|m| m.contains("could not be assigned")));
    }

    #[test]
    fn line_items_disallowed_sku_and_wildcard() {
        let open = open_checkout(vec![CheckoutConstraint::LineItems {
            items: vec![req("r1", &["A"], 5)],
        }]);
        let v = check_checkout_constraints(&open, &checkout(&[("Z", 1)]));
        assert!(v.iter().any(|m| m.contains("not in any requirement")));

        let wildcard = open_checkout(vec![CheckoutConstraint::LineItems {
            items: vec![req("wild", &[], 10)],
        }]);
        let v = check_checkout_constraints(&wildcard, &checkout(&[("ANY", 5)]));
        assert!(
            v.iter()
                .any(|m| m.contains("does not match required quantity"))
        );
        assert!(check_checkout_constraints(&wildcard, &checkout(&[("ANY", 10)])).is_empty());
    }

    #[test]
    fn line_items_competing_and_shared_skus() {
        let competing = open_checkout(vec![CheckoutConstraint::LineItems {
            items: vec![req("r1", &["A"], 1), req("r2", &["B", "C"], 1)],
        }]);
        let v = check_checkout_constraints(&competing, &checkout(&[("B", 1), ("C", 1)]));
        assert!(v.iter().any(|m| m.contains("could not be assigned")));
        assert!(
            check_checkout_constraints(&competing, &checkout(&[("A", 1), ("B", 1)])).is_empty()
        );

        let shared = open_checkout(vec![CheckoutConstraint::LineItems {
            items: vec![req("r1", &["A"], 2), req("r2", &["A", "B"], 3)],
        }]);
        assert!(check_checkout_constraints(&shared, &checkout(&[("A", 5)])).is_empty());
        let v = check_checkout_constraints(&shared, &checkout(&[("A", 6)]));
        assert!(v.iter().any(|m| m.contains("could not be assigned")));
    }

    #[test]
    fn line_items_multi_slot_routing() {
        let open = open_checkout(vec![CheckoutConstraint::LineItems {
            items: vec![
                req("r1", &["A", "B"], 1),
                req("r2", &["B", "C"], 1),
                req("r3", &["C", "D"], 1),
            ],
        }]);
        assert!(
            check_checkout_constraints(&open, &checkout(&[("A", 1), ("B", 1), ("C", 1)]))
                .is_empty()
        );

        let impossible = open_checkout(vec![CheckoutConstraint::LineItems {
            items: vec![req("r1", &["A"], 1), req("r2", &["A"], 1)],
        }]);
        let v = check_checkout_constraints(&impossible, &checkout(&[("A", 1), ("B", 1)]));
        assert!(v.iter().any(|m| m.contains("not in any requirement")));
    }

    #[test]
    fn checkout_merchant_constraint() {
        let open = open_checkout(vec![CheckoutConstraint::AllowedMerchants {
            allowed: vec![merchant("m-1", "Good Store", None)],
        }]);
        let empty = checkout(&[]);
        let v = check_checkout_constraints(&open, &empty);
        assert!(v.iter().any(|m| m.contains("Missing merchant")));

        let mut good = checkout(&[]);
        good.merchant = Some(merchant("m-1", "Good Store", None));
        assert!(check_checkout_constraints(&open, &good).is_empty());

        let mut evil = checkout(&[]);
        evil.merchant = Some(merchant("m-2", "Evil Store", None));
        let v = check_checkout_constraints(&open, &evil);
        assert!(v.iter().any(|m| m.contains("not in allowed list")));
    }

    #[test]
    fn empty_cart_fails_line_items() {
        let open = open_checkout(vec![CheckoutConstraint::LineItems {
            items: vec![req("r1", &["A"], 1)],
        }]);
        let v = check_checkout_constraints(&open, &checkout(&[]));
        assert!(v[0].contains("Empty cart"));
    }
}
