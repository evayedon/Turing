//! Native approvals the MCP lifecycle asks for. Task 10 adds the dialog implementation.

use super::store::ServerDefinition;

pub(crate) trait McpApprover: Send + Sync {
    /// Asked once per start of a local server that cannot run sandboxed; `reason` is one of the
    /// `execution::sandbox` constants (for example `SERVER_UNCONFIRMED`), so callers can tell a
    /// server the sandbox could not confirm from a platform without one.
    fn unsandboxed_start(&self, def: &ServerDefinition, reason: &str) -> bool;
}
