//! Bridge implementations for A2A-MCP integration

pub mod agent_to_mcp;
pub mod mcp_to_a2a;

pub use agent_to_mcp::{AgentToMcpBridge, SKILL_ID_METADATA_KEY};
pub use mcp_to_a2a::{ElicitationRouter, McpToA2ABridge};
