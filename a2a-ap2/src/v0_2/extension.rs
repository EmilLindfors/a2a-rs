//! AP2 v0.2 A2A extension declaration helpers.
//!
//! Upstream AP2 v0.2 uses the extension URI
//! `https://github.com/google-agentic-commerce/ap2/v1`.

use a2a_rs::{AgentCapabilities, AgentCard, AgentExtension};
use serde::{Deserialize, Serialize};

/// A2A extension URI used by AP2 v0.2-capable agents.
pub const EXTENSION_URI: &str = "https://github.com/google-agentic-commerce/ap2/v1";

/// Alias matching the v0.1 constant name in the crate root.
pub const AP2_EXTENSION_URI: &str = EXTENSION_URI;

/// Roles defined by the AP2 v0.2 specification.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Ap2Role {
    /// Performs product discovery, builds the checkout, and executes purchase.
    #[serde(rename = "shopping-agent")]
    ShoppingAgent,
    /// Supplies payment credentials for the purchase.
    #[serde(rename = "credential-provider")]
    CredentialProvider,
    /// Provides and completes the checkout.
    #[serde(rename = "merchant")]
    Merchant,
    /// Processes payments for purchases.
    #[serde(rename = "merchant-payment-processor")]
    MerchantPaymentProcessor,
    /// UI surface obtaining user consent for mandates.
    #[serde(rename = "trusted-surface")]
    TrustedSurface,
}

impl Ap2Role {
    /// Returns the wire-format string for this role.
    pub fn as_str(&self) -> &'static str {
        match self {
            Ap2Role::ShoppingAgent => "shopping-agent",
            Ap2Role::CredentialProvider => "credential-provider",
            Ap2Role::Merchant => "merchant",
            Ap2Role::MerchantPaymentProcessor => "merchant-payment-processor",
            Ap2Role::TrustedSurface => "trusted-surface",
        }
    }
}

impl std::fmt::Display for Ap2Role {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Create an [`AgentExtension`] declaring AP2 v0.2 support with the given roles.
pub fn ap2_extension(roles: Vec<Ap2Role>, required: bool) -> AgentExtension {
    let roles_json: Vec<serde_json::Value> = roles
        .iter()
        .map(|r| serde_json::Value::String(r.as_str().to_string()))
        .collect();
    let mut params_map = serde_json::Map::new();
    params_map.insert("roles".to_string(), serde_json::Value::Array(roles_json));
    let params_struct = serde_json::from_value::<::buffa_types::google::protobuf::Struct>(
        serde_json::Value::Object(params_map),
    )
    .unwrap_or_default();

    AgentExtension {
        uri: EXTENSION_URI.to_string(),
        description: "Agent Payments Protocol (AP2)".to_string(),
        required,
        params: ::buffa::MessageField::some(params_struct),
        ..Default::default()
    }
}

/// Check whether an [`AgentCard`] declares AP2 v0.2 support.
pub fn supports_ap2(card: &AgentCard) -> bool {
    card.capabilities
        .as_option()
        .map(|caps| caps.extensions.iter().any(|e| e.uri == EXTENSION_URI))
        .unwrap_or(false)
}

/// Extract the declared AP2 roles from an [`AgentCard`].
pub fn get_ap2_roles(card: &AgentCard) -> Option<Vec<Ap2Role>> {
    let caps = card.capabilities.as_option()?;
    let ext = caps.extensions.iter().find(|e| e.uri == EXTENSION_URI)?;
    let params = ext.params.as_option()?;
    let json_val = serde_json::to_value(params).ok()?;
    let roles_val = json_val.get("roles")?;
    serde_json::from_value(roles_val.clone()).ok()
}

/// Check whether an [`AgentCard`] declares a specific AP2 role.
pub fn has_ap2_role(card: &AgentCard, role: &Ap2Role) -> bool {
    get_ap2_roles(card).is_some_and(|roles| roles.contains(role))
}

/// Add an AP2 v0.2 extension to existing [`AgentCapabilities`].
pub fn with_ap2(
    mut capabilities: AgentCapabilities,
    roles: Vec<Ap2Role>,
    required: bool,
) -> AgentCapabilities {
    capabilities.extensions.push(ap2_extension(roles, required));
    capabilities
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card_with(capabilities: AgentCapabilities) -> AgentCard {
        AgentCard::builder()
            .name("Test Agent".into())
            .description("test".into())
            .url("https://agent.example.com".into())
            .version("1.0.0".into())
            .capabilities(capabilities)
            .skills(vec![])
            .default_input_modes(vec!["text".into()])
            .default_output_modes(vec!["text".into()])
            .build()
    }

    #[test]
    fn extension_serialization() {
        let ext = ap2_extension(vec![Ap2Role::ShoppingAgent, Ap2Role::Merchant], true);
        let json = serde_json::to_value(&ext).unwrap();
        assert_eq!(json["uri"], EXTENSION_URI);
        assert_eq!(json["required"], true);
        assert_eq!(json["params"]["roles"][0], "shopping-agent");
        assert_eq!(json["params"]["roles"][1], "merchant");
    }

    #[test]
    fn role_roundtrip() {
        for (role, wire) in [
            (Ap2Role::ShoppingAgent, "\"shopping-agent\""),
            (Ap2Role::CredentialProvider, "\"credential-provider\""),
            (Ap2Role::Merchant, "\"merchant\""),
            (
                Ap2Role::MerchantPaymentProcessor,
                "\"merchant-payment-processor\"",
            ),
            (Ap2Role::TrustedSurface, "\"trusted-surface\""),
        ] {
            assert_eq!(serde_json::to_string(&role).unwrap(), wire);
            let back: Ap2Role = serde_json::from_str(wire).unwrap();
            assert_eq!(back, role);
            assert_eq!(role.to_string(), role.as_str());
        }
    }

    #[test]
    fn card_helpers() {
        let card = card_with(with_ap2(
            AgentCapabilities::default(),
            vec![Ap2Role::Merchant, Ap2Role::TrustedSurface],
            true,
        ));
        assert!(supports_ap2(&card));
        assert!(has_ap2_role(&card, &Ap2Role::Merchant));
        assert!(!has_ap2_role(&card, &Ap2Role::ShoppingAgent));
        assert_eq!(
            get_ap2_roles(&card).unwrap(),
            vec![Ap2Role::Merchant, Ap2Role::TrustedSurface]
        );
    }

    #[test]
    fn plain_card_not_ap2() {
        let card = card_with(AgentCapabilities::default());
        assert!(!supports_ap2(&card));
        assert!(get_ap2_roles(&card).is_none());
    }
}
