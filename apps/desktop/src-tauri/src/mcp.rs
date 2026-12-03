//! MCP server definitions, secrets, URL rules and redaction (v0.4).

pub(crate) mod grants;
pub(crate) mod redact;
pub(crate) mod secrets;
pub(crate) mod store;
pub(crate) mod tools;
pub(crate) mod url;

use serde::Serialize;

/// Most server definitions one device keeps.
pub(crate) const MAX_SERVERS: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum McpError {
    InvalidDefinition,
    InvalidUrl,
    InvalidSecretName,
    CredentialStore,
    SecretMissing,
    NotFound,
    WorkspaceDenied,
    TooMany,
    StartFailed,
    InitTimeout,
    ServerFailed,
    ProtocolError,
    CallTimeout,
    Cancelled,
    ApprovalDeclined,
    UnsandboxedDeclined,
    /// B1: Allow is refused on a local server that runs unsandboxed.
    AllowUnavailable,
    /// Workspace access cannot be granted on this OS.
    GrantUnavailable,
    ImportInvalid,
    Io,
}
