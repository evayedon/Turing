//! Per-project memory: a brief and scoped lessons, owned by the host.

pub mod commands;
pub mod identity;
pub mod model;
mod section;
pub mod store;

use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum MemoryError {
    WorkspaceDenied,
    NotFound,
    InvalidInput,
    TooLarge,
    TooMany,
    Conflict,
    ApprovalDeclined,
    NotBound,
    Io,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract_fixtures::assert_error_codes;

    #[test]
    fn memory_errors_match_the_shared_contract() {
        use MemoryError::*;
        assert_error_codes(
            "memory",
            &[
                WorkspaceDenied,
                NotFound,
                InvalidInput,
                TooLarge,
                TooMany,
                Conflict,
                ApprovalDeclined,
                NotBound,
                Io,
            ],
        );
    }
}
