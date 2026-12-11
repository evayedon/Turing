//! MCP secret values, kept only in the OS credential store.

use super::store::{SecretKind, SecretName, ServerDefinition};
use super::McpError;
use crate::ask::cloud::SERVICE;
use std::fmt;
use uuid::Uuid;

/// A secret value. Deliberately not `Serialize`; `Debug` and `Display` never print it.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct SecretValue(String);

impl SecretValue {
    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecretValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

impl fmt::Display for SecretValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

/// Where secret values live. Implementations never log or persist values elsewhere.
pub(crate) trait SecretBackend {
    fn get(&self, account: &str) -> Result<Option<String>, McpError>;
    fn set(&self, account: &str, value: &str) -> Result<(), McpError>;
    /// Deleting a missing entry succeeds.
    fn delete(&self, account: &str) -> Result<(), McpError>;
}

/// The OS credential store, under the same service as the v0.2 cloud key.
#[cfg_attr(test, allow(dead_code))]
pub(crate) struct Keyring;

impl SecretBackend for Keyring {
    fn get(&self, account: &str) -> Result<Option<String>, McpError> {
        match entry(account)?.get_password() {
            Ok(value) => Ok(Some(value)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(_) => Err(McpError::CredentialStore),
        }
    }

    fn set(&self, account: &str, value: &str) -> Result<(), McpError> {
        entry(account)?
            .set_password(value)
            .map_err(|_| McpError::CredentialStore)
    }

    fn delete(&self, account: &str) -> Result<(), McpError> {
        match entry(account)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(_) => Err(McpError::CredentialStore),
        }
    }
}

#[cfg_attr(test, allow(dead_code))]
fn entry(account: &str) -> Result<keyring::Entry, McpError> {
    keyring::Entry::new(SERVICE, account).map_err(|_| McpError::CredentialStore)
}

/// One account per server, kind and name, e.g. `mcp:<id>:env:GITHUB_TOKEN`.
fn account(server: Uuid, name: &SecretName) -> Result<String, McpError> {
    if !name.is_valid() {
        return Err(McpError::InvalidSecretName);
    }
    Ok(match name.kind {
        SecretKind::Env => format!("mcp:{server}:env:{}", name.name),
        // Header names are case-insensitive.
        SecretKind::Header => format!("mcp:{server}:header:{}", name.name.to_ascii_lowercase()),
    })
}

pub(crate) fn set(
    backend: &dyn SecretBackend,
    server: Uuid,
    name: &SecretName,
    value: &str,
) -> Result<(), McpError> {
    backend.set(&account(server, name)?, value)
}

pub(crate) fn remove(
    backend: &dyn SecretBackend,
    server: Uuid,
    name: &SecretName,
) -> Result<(), McpError> {
    backend.delete(&account(server, name)?)
}

pub(crate) fn is_set(
    backend: &dyn SecretBackend,
    server: Uuid,
    name: &SecretName,
) -> Result<bool, McpError> {
    Ok(backend.get(&account(server, name)?)?.is_some())
}

/// Every declared secret with its value, or `SecretMissing` if any is unset or too short to
/// redact (stored before entry enforced the minimum), so such a server never starts.
pub(crate) fn load(
    backend: &dyn SecretBackend,
    def: &ServerDefinition,
) -> Result<Vec<(SecretName, SecretValue)>, McpError> {
    def.secrets
        .iter()
        .map(|name| match backend.get(&account(def.id, name)?)? {
            Some(value) if value.len() >= super::redact::MIN_SECRET_LEN => {
                Ok((name.clone(), SecretValue(value)))
            }
            _ => Err(McpError::SecretMissing),
        })
        .collect()
}

/// Copies every set secret of `from` to server `to`; unset ones stay unset.
pub(crate) fn copy_all(
    backend: &dyn SecretBackend,
    from: &ServerDefinition,
    to: Uuid,
) -> Result<(), McpError> {
    for name in &from.secrets {
        if let Some(value) = backend.get(&account(from.id, name)?)? {
            backend.set(&account(to, name)?, &value)?;
        }
    }
    Ok(())
}

pub(crate) fn remove_all(
    backend: &dyn SecretBackend,
    def: &ServerDefinition,
) -> Result<(), McpError> {
    for name in &def.secrets {
        backend.delete(&account(def.id, name)?)?;
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::mcp::store::{
        CwdMode, McpStore, SecretKind, SecretName, ServerDefinition, Transport, WorkspaceAccess,
    };
    use crate::mcp::McpError;
    use std::collections::HashMap;
    use std::sync::Mutex;
    use uuid::Uuid;

    #[derive(Default)]
    pub(crate) struct Memory(pub(crate) Mutex<HashMap<String, String>>);

    impl SecretBackend for Memory {
        fn get(&self, account: &str) -> Result<Option<String>, McpError> {
            Ok(self.0.lock().unwrap().get(account).cloned())
        }
        fn set(&self, account: &str, value: &str) -> Result<(), McpError> {
            self.0.lock().unwrap().insert(account.into(), value.into());
            Ok(())
        }
        fn delete(&self, account: &str) -> Result<(), McpError> {
            self.0.lock().unwrap().remove(account);
            Ok(())
        }
    }

    struct Failing;

    impl SecretBackend for Failing {
        fn get(&self, _: &str) -> Result<Option<String>, McpError> {
            Err(McpError::CredentialStore)
        }
        fn set(&self, _: &str, _: &str) -> Result<(), McpError> {
            Err(McpError::CredentialStore)
        }
        fn delete(&self, _: &str) -> Result<(), McpError> {
            Err(McpError::CredentialStore)
        }
    }

    fn env(name: &str) -> SecretName {
        SecretName {
            kind: SecretKind::Env,
            name: name.into(),
        }
    }

    fn definition(secrets: Vec<SecretName>) -> ServerDefinition {
        ServerDefinition {
            id: Uuid::new_v4(),
            name: "GitHub".into(),
            transport: Transport::Stdio {
                program: "npx".into(),
                args: vec!["-y".into(), "server-github".into()],
                cwd: CwdMode::DataDir,
            },
            secrets,
            workspace_access: WorkspaceAccess::None,
        }
    }

    #[test]
    fn secrets_use_one_account_per_server_kind_and_name() {
        let backend = Memory::default();
        let id = Uuid::new_v4();
        set(&backend, id, &env("GITHUB_TOKEN"), "ghp_value").unwrap();
        let header = SecretName {
            kind: SecretKind::Header,
            name: "X-Api-Key".into(),
        };
        set(&backend, id, &header, "hv").unwrap();
        let accounts = backend.0.lock().unwrap().clone();
        assert_eq!(
            accounts.get(&format!("mcp:{id}:env:GITHUB_TOKEN")).unwrap(),
            "ghp_value"
        );
        assert_eq!(
            accounts.get(&format!("mcp:{id}:header:x-api-key")).unwrap(),
            "hv"
        );
        assert!(is_set(&backend, id, &env("GITHUB_TOKEN")).unwrap());
        assert!(!is_set(&backend, id, &env("OTHER")).unwrap());
        assert_eq!(
            set(&backend, id, &env("PATH"), "x"),
            Err(McpError::InvalidSecretName)
        );
        assert_eq!(
            set(&backend, id, &env("1BAD"), "x"),
            Err(McpError::InvalidSecretName)
        );
    }

    #[test]
    fn copy_and_remove_move_every_secret() {
        let backend = Memory::default();
        let from = definition(vec![env("A_TOKEN"), env("B_TOKEN")]);
        assert_eq!(load(&backend, &from), Err(McpError::SecretMissing));
        set(&backend, from.id, &env("A_TOKEN"), "value-a").unwrap();
        assert_eq!(load(&backend, &from), Err(McpError::SecretMissing));
        set(&backend, from.id, &env("B_TOKEN"), "value-b").unwrap();
        let to = Uuid::new_v4();
        copy_all(&backend, &from, to).unwrap();
        let copied = ServerDefinition {
            id: to,
            ..from.clone()
        };
        let expected = vec![
            (env("A_TOKEN"), SecretValue("value-a".into())),
            (env("B_TOKEN"), SecretValue("value-b".into())),
        ];
        assert_eq!(load(&backend, &copied).unwrap(), expected);
        let loaded = load(&backend, &copied).unwrap();
        assert_eq!(loaded[0].1.expose(), "value-a");
        let shown = format!("{loaded:?} {} {:#?}", loaded[0].1, loaded[1].1);
        assert!(
            !shown.contains("value-") && shown.contains("<redacted>"),
            "{shown}"
        );
        remove_all(&backend, &from).unwrap();
        assert_eq!(load(&backend, &from), Err(McpError::SecretMissing));
        assert_eq!(load(&backend, &copied).unwrap(), expected);
        remove_all(&backend, &copied).unwrap();
        assert!(backend.0.lock().unwrap().is_empty());
    }

    #[test]
    fn a_stored_secret_too_short_to_redact_is_never_loaded() {
        let backend = Memory::default();
        let def = definition(vec![env("A_TOKEN")]);
        // Stored before entry enforced the minimum: the server must not start with it.
        set(&backend, def.id, &env("A_TOKEN"), "abc").unwrap();
        assert_eq!(load(&backend, &def), Err(McpError::SecretMissing));
        set(&backend, def.id, &env("A_TOKEN"), "abcd").unwrap();
        assert!(load(&backend, &def).is_ok());
    }

    #[test]
    fn credential_store_failure_never_falls_back_to_plaintext() {
        let dir = tempfile::tempdir().unwrap();
        let store = McpStore::open(dir.path()).unwrap();
        let def = definition(vec![env("GITHUB_TOKEN")]);
        store.save_definition(&def).unwrap();
        let value = "plaintext-secret-value";
        assert_eq!(
            set(&Failing, def.id, &env("GITHUB_TOKEN"), value),
            Err(McpError::CredentialStore)
        );
        assert_eq!(
            is_set(&Failing, def.id, &env("GITHUB_TOKEN")),
            Err(McpError::CredentialStore)
        );
        assert_eq!(load(&Failing, &def), Err(McpError::CredentialStore));
        assert_eq!(remove_all(&Failing, &def), Err(McpError::CredentialStore));
        for entry in walk(dir.path()) {
            let bytes = std::fs::read(&entry).unwrap();
            assert!(
                !String::from_utf8_lossy(&bytes).contains(value),
                "{}",
                entry.display()
            );
        }
    }

    pub(crate) fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
        let mut files = Vec::new();
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                files.extend(walk(&path));
            } else {
                files.push(path);
            }
        }
        files
    }
}
