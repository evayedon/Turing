//! Per-device MCP server definitions, workspace settings and tool caches.
//!
//! Files live under `<app_local_data>/mcp/` and never hold secret values.

use super::tools::{ToolInfo, ToolRuleEntry};
use super::url::validate_remote_url;
use super::{McpError, MAX_SERVERS};
use crate::agent::checkpoint::atomic_write;
use crate::drafts::private_dir;
use reqwest::header::HeaderName;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::{fs, io};
use uuid::Uuid;

const SERVERS: &str = "servers.json";
const WORKSPACES: &str = "workspaces.json";
const MAX_NAME_CHARS: usize = 80;
const MAX_ARGS: usize = 64;
const MAX_ARG_BYTES: usize = 4096;
const MAX_ENV_NAME_BYTES: usize = 128;
/// Environment names that change how any program loads or runs.
/// Matched case-insensitively; `LD_` and `DYLD_` are denied as prefixes.
const DENIED_ENV: [&str; 7] = [
    "PATH",
    "NODE_OPTIONS",
    "NODE_PATH",
    "BASH_ENV",
    "PYTHONPATH",
    "PYTHONSTARTUP",
    "JAVA_TOOL_OPTIONS",
];
const DENIED_ENV_PREFIXES: [&str; 2] = ["LD_", "DYLD_"];
/// Headers the MCP transport owns.
const DENIED_HEADERS: [&str; 10] = [
    "host",
    "content-length",
    "content-type",
    "accept",
    "connection",
    "transfer-encoding",
    "te",
    "upgrade",
    "mcp-session-id",
    "mcp-protocol-version",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ServerDefinition {
    pub id: Uuid,
    pub name: String,
    pub transport: Transport,
    pub secrets: Vec<SecretName>,
    #[serde(default)]
    pub workspace_access: WorkspaceAccess,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub enum Transport {
    Stdio {
        program: String,
        args: Vec<String>,
        cwd: CwdMode,
    },
    Http {
        url: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CwdMode {
    DataDir,
    Workspace,
}

/// A1: servers get no workspace access unless the developer grants it.
/// Ordered by how much access it grants.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WorkspaceAccess {
    #[default]
    None,
    Read,
    ReadWrite,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SecretName {
    pub kind: SecretKind,
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SecretKind {
    Env,
    Header,
}

impl SecretName {
    pub(crate) fn is_valid(&self) -> bool {
        let name = self.name.as_str();
        match self.kind {
            SecretKind::Env => {
                let mut bytes = name.bytes();
                bytes
                    .next()
                    .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
                    && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
                    && name.len() <= MAX_ENV_NAME_BYTES
                    // Case-insensitive because Windows environment names are.
                    && !DENIED_ENV.iter().any(|denied| denied.eq_ignore_ascii_case(name))
                    && !DENIED_ENV_PREFIXES.iter().any(|prefix| {
                        name.get(..prefix.len())
                            .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
                    })
            }
            SecretKind::Header => HeaderName::from_bytes(name.as_bytes())
                .is_ok_and(|header| !DENIED_HEADERS.contains(&header.as_str())),
        }
    }
}

impl ServerDefinition {
    pub(crate) fn validate(&self) -> Result<(), McpError> {
        let name_ok = !self.name.is_empty()
            && self.name.chars().count() <= MAX_NAME_CHARS
            && !self.name.chars().any(char::is_control);
        let secret_kind = match &self.transport {
            Transport::Stdio { program, args, cwd } => {
                let program_ok = !program.is_empty()
                    && !program.contains('\0')
                    // A path must be absolute; a bare name is resolved later through PATH.
                    && (!program.contains(['/', '\\']) || Path::new(program).is_absolute());
                let args_ok = args.len() <= MAX_ARGS
                    && args
                        .iter()
                        .all(|arg| arg.len() <= MAX_ARG_BYTES && !arg.contains('\0'));
                let cwd_ok =
                    *cwd == CwdMode::DataDir || self.workspace_access != WorkspaceAccess::None;
                if !(program_ok && args_ok && cwd_ok) {
                    return Err(McpError::InvalidDefinition);
                }
                SecretKind::Env
            }
            Transport::Http { url } => {
                // Remote servers never get workspace access.
                let Ok(canonical) = validate_remote_url(url) else {
                    return Err(McpError::InvalidDefinition);
                };
                if self.workspace_access != WorkspaceAccess::None {
                    return Err(McpError::InvalidDefinition);
                }
                // Dialogs show the stored URL, so it must be exactly what gets requested:
                // parsing drops tabs and newlines, turns `\` into `/` and IDN into punycode.
                if canonical.as_str() != url {
                    return Err(McpError::InvalidUrl);
                }
                SecretKind::Header
            }
        };
        let mut seen = std::collections::HashSet::new();
        let secrets_ok = self.secrets.iter().all(|secret| {
            secret.kind == secret_kind
                && secret.is_valid()
                && seen.insert(secret.name.to_ascii_lowercase())
        });
        if name_ok && secrets_ok {
            Ok(())
        } else {
            Err(McpError::InvalidDefinition)
        }
    }

    /// The exact argv, quoted where needed, or the URL. Shown in every dialog and view.
    pub(crate) fn target(&self) -> String {
        match &self.transport {
            Transport::Stdio { program, args, .. } => std::iter::once(program)
                .chain(args)
                .map(|arg| {
                    let plain = !arg.is_empty()
                        && !arg.chars().any(|c| {
                            c.is_whitespace() || c.is_control() || matches!(c, '"' | '\'')
                        });
                    if plain {
                        arg.clone()
                    } else {
                        format!("{arg:?}")
                    }
                })
                .collect::<Vec<_>>()
                .join(" "),
            Transport::Http { url } => url.clone(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WorkspaceMcp {
    pub servers: BTreeMap<Uuid, WorkspaceServer>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WorkspaceServer {
    pub enabled: bool,
    pub tools: BTreeMap<String, ToolRuleEntry>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ServerCache {
    pub tools: Vec<ToolInfo>,
    pub sandboxed: Option<bool>,
    pub sandbox_label: Option<String>,
}

static STORE_CHANGES: Mutex<()> = Mutex::new(());

pub(crate) struct McpStore {
    root: PathBuf,
}

impl McpStore {
    pub(crate) fn open(app_local_data: &Path) -> Result<Self, McpError> {
        fs::create_dir_all(app_local_data).map_err(|_| McpError::Io)?;
        let root = app_local_data.join("mcp");
        private_dir(&root).map_err(|_| McpError::Io)?;
        Ok(Self { root })
    }

    pub(crate) fn definitions(&self) -> Result<Vec<ServerDefinition>, McpError> {
        let definitions: Vec<ServerDefinition> = read(&self.root.join(SERVERS))?;
        definitions
            .iter()
            .try_for_each(ServerDefinition::validate)?;
        Ok(definitions)
    }

    pub(crate) fn save_definition(&self, def: &ServerDefinition) -> Result<(), McpError> {
        def.validate()?;
        let _guard = self.guard();
        self.write_definition(def)
    }

    /// Saves `def` after the developer granted its raised workspace access for `approved`
    /// only: every other workspace that had it enabled now has it disabled, so enabling it
    /// there asks for that workspace's grant.
    pub(crate) fn save_raised_definition(
        &self,
        def: &ServerDefinition,
        approved: &str,
    ) -> Result<(), McpError> {
        def.validate()?;
        let _guard = self.guard();
        let mut all: BTreeMap<String, WorkspaceMcp> = read(&self.root.join(WORKSPACES))?;
        for (_, workspace) in all.iter_mut().filter(|(key, _)| *key != approved) {
            if let Some(server) = workspace.servers.get_mut(&def.id) {
                server.enabled = false;
            }
        }
        // Disable first: a failure after this leaves the server off, never granted.
        write(&self.root, WORKSPACES, &all)?;
        self.write_definition(def)
    }

    /// Call with the store lock held.
    fn write_definition(&self, def: &ServerDefinition) -> Result<(), McpError> {
        let mut definitions = self.definitions()?;
        match definitions
            .iter()
            .position(|existing| existing.id == def.id)
        {
            Some(index) => definitions[index] = def.clone(),
            None if definitions.len() >= MAX_SERVERS => return Err(McpError::TooMany),
            None => definitions.push(def.clone()),
        }
        write(&self.root, SERVERS, &definitions)
    }

    pub(crate) fn remove_definition(&self, id: Uuid) -> Result<(), McpError> {
        let _guard = self.guard();
        let mut definitions = self.definitions()?;
        let count = definitions.len();
        definitions.retain(|def| def.id != id);
        if definitions.len() == count {
            return Err(McpError::NotFound);
        }
        write(&self.root, SERVERS, &definitions)?;
        self.prune_removed(id)
    }

    /// Replacing a transport rotates its server ID and resets the old workspace rules.
    pub(crate) fn replace_definition(
        &self,
        keyring: &dyn super::secrets::SecretBackend,
        previous: &ServerDefinition,
        next: &ServerDefinition,
    ) -> Result<(), McpError> {
        next.validate()?;
        let _guard = self.guard();
        let mut definitions = self.definitions()?;
        if definitions.iter().any(|def| def.id == next.id) {
            return Err(McpError::InvalidDefinition);
        }
        let index = definitions
            .iter()
            .position(|def| def == previous)
            .ok_or(McpError::NotFound)?;
        let mut shared_secrets = previous.clone();
        shared_secrets
            .secrets
            .retain(|name| next.secrets.contains(name));
        let written = super::secrets::copy_all(keyring, &shared_secrets, next.id).and_then(|()| {
            definitions[index] = next.clone();
            write(&self.root, SERVERS, &definitions)
        });
        if written.is_err()
            && self
                .definitions()
                .is_ok_and(|defs| !defs.iter().any(|def| def.id == next.id))
        {
            let _ = super::secrets::remove_all(keyring, next);
        }
        written
    }

    pub(crate) fn cleanup_removed(
        &self,
        keyring: &dyn super::secrets::SecretBackend,
        previous: &ServerDefinition,
    ) -> Result<(), McpError> {
        let _guard = self.guard();
        self.prune_removed(previous.id)
            .and(super::secrets::remove_all(keyring, previous))
    }

    fn prune_removed(&self, id: Uuid) -> Result<(), McpError> {
        // The definition is gone first, so a failure below leaves only unreachable files.
        let mut all: BTreeMap<String, WorkspaceMcp> = read(&self.root.join(WORKSPACES))?;
        for workspace in all.values_mut() {
            workspace.servers.remove(&id);
        }
        write(&self.root, WORKSPACES, &all)?;
        let removed = [
            fs::remove_file(self.root.join("cache").join(format!("{id}.json"))),
            // Stop the server first: its process writes here.
            fs::remove_dir_all(self.root.join("data").join(id.to_string())),
        ];
        removed
            .into_iter()
            .filter_map(Result::err)
            .find(|error| error.kind() != io::ErrorKind::NotFound)
            .map_or(Ok(()), |_| Err(McpError::Io))
    }

    pub(crate) fn workspace(&self, key: &str) -> Result<WorkspaceMcp, McpError> {
        let mut all: BTreeMap<String, WorkspaceMcp> = read(&self.root.join(WORKSPACES))?;
        Ok(all.remove(key).unwrap_or_default())
    }

    #[cfg(test)]
    pub(crate) fn save_workspace(&self, key: &str, value: &WorkspaceMcp) -> Result<(), McpError> {
        self.update_workspace(key, |workspace| {
            *workspace = value.clone();
            Ok(())
        })
    }

    /// Reads, changes and writes one workspace's settings under the store lock; an error
    /// from `update` writes nothing.
    pub(crate) fn update_workspace(
        &self,
        key: &str,
        update: impl FnOnce(&mut WorkspaceMcp) -> Result<(), McpError>,
    ) -> Result<(), McpError> {
        let _guard = self.guard();
        let mut all: BTreeMap<String, WorkspaceMcp> = read(&self.root.join(WORKSPACES))?;
        update(all.entry(key.to_owned()).or_default())?;
        write(&self.root, WORKSPACES, &all)
    }

    pub(crate) fn cache(&self, id: Uuid) -> Result<ServerCache, McpError> {
        read(&self.root.join("cache").join(format!("{id}.json")))
    }

    pub(crate) fn save_cache(&self, id: Uuid, cache: &ServerCache) -> Result<(), McpError> {
        let dir = self.root.join("cache");
        private_dir(&dir).map_err(|_| McpError::Io)?;
        write(&dir, &format!("{id}.json"), cache)
    }

    /// The server's private data directory, created on demand.
    pub(crate) fn data_dir(&self, id: Uuid) -> Result<PathBuf, McpError> {
        let data = self.root.join("data");
        let dir = data.join(id.to_string());
        private_dir(&data)
            .and_then(|()| private_dir(&dir))
            .map_err(|_| McpError::Io)?;
        Ok(dir)
    }

    pub(crate) fn grants_dir(&self) -> PathBuf {
        self.root.join("grants")
    }

    fn guard(&self) -> std::sync::MutexGuard<'_, ()> {
        STORE_CHANGES
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// A missing file reads as the default; a malformed one is refused.
fn read<T: DeserializeOwned + Default>(path: &Path) -> Result<T, McpError> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| McpError::InvalidDefinition),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(T::default()),
        Err(_) => Err(McpError::Io),
    }
}

fn write<T: Serialize + ?Sized>(dir: &Path, name: &str, value: &T) -> Result<(), McpError> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|_| McpError::Io)?;
    atomic_write(dir, name, &bytes).map_err(|_| McpError::Io)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::secrets::{
        self,
        tests::{walk, Memory},
    };
    use crate::mcp::tools::{ToolInfo, ToolRule, ToolRuleEntry};

    fn stdio(program: &str, args: Vec<String>) -> ServerDefinition {
        ServerDefinition {
            id: Uuid::new_v4(),
            name: "GitHub".into(),
            transport: Transport::Stdio {
                program: program.into(),
                args,
                cwd: CwdMode::DataDir,
            },
            secrets: vec![],
            workspace_access: WorkspaceAccess::None,
        }
    }

    fn http(url: &str) -> ServerDefinition {
        ServerDefinition {
            transport: Transport::Http { url: url.into() },
            ..stdio("x", vec![])
        }
    }

    fn secret(kind: SecretKind, name: &str) -> SecretName {
        SecretName {
            kind,
            name: name.into(),
        }
    }

    fn with_secret(mut def: ServerDefinition, kind: SecretKind, name: &str) -> ServerDefinition {
        def.secrets.push(secret(kind, name));
        def
    }

    fn bad_definitions() -> Vec<ServerDefinition> {
        let named = |name: &str| ServerDefinition {
            name: name.into(),
            ..stdio("npx", vec![])
        };
        let mut bad = vec![
            named(""),
            named(&"n".repeat(81)),
            named("bad\nname"),
            stdio("", vec![]),
            stdio("bin/x", vec![]),
            stdio("npx", vec!["a".into(); 65]),
            stdio("npx", vec!["a".repeat(4097)]),
            http("http://example.com/mcp"),
            http("not a url"),
            ServerDefinition {
                transport: Transport::Stdio {
                    program: "npx".into(),
                    args: vec![],
                    cwd: CwdMode::Workspace,
                },
                ..stdio("npx", vec![])
            },
        ];
        for name in [
            "",
            "1A",
            "A-B",
            &"A".repeat(129),
            "PATH",
            "NODE_OPTIONS",
            "LD_PRELOAD",
            "DYLD_INSERT_LIBRARIES",
            "path",
            "LD_LIBRARY_PATH",
            "ld_audit",
            "DYLD_LIBRARY_PATH",
            "BASH_ENV",
            "PYTHONPATH",
            "PYTHONSTARTUP",
            "NODE_PATH",
            "JAVA_TOOL_OPTIONS",
        ] {
            bad.push(with_secret(stdio("npx", vec![]), SecretKind::Env, name));
        }
        for name in [
            "te",
            "Transfer-Encoding",
            "connection",
            "upgrade",
            "content-type",
            "accept",
            "host",
            "Content-Length",
            "mcp-session-id",
            "mcp-protocol-version",
            "bad header",
            "",
        ] {
            bad.push(with_secret(
                http("https://e.com/mcp"),
                SecretKind::Header,
                name,
            ));
        }
        // Secret kinds must match the transport, and names must be unique.
        bad.push(with_secret(
            http("https://e.com/mcp"),
            SecretKind::Env,
            "A_TOKEN",
        ));
        bad.push(with_secret(
            stdio("npx", vec![]),
            SecretKind::Header,
            "x-key",
        ));
        bad.push(with_secret(
            with_secret(stdio("npx", vec![]), SecretKind::Env, "A"),
            SecretKind::Env,
            "A",
        ));
        bad
    }

    #[test]
    fn validation_rejects_bad_definitions() {
        for def in bad_definitions() {
            assert_eq!(def.validate(), Err(McpError::InvalidDefinition), "{def:?}");
        }
        let abs = if cfg!(windows) {
            r"C:\bin\x.exe"
        } else {
            "/usr/bin/x"
        };
        for good in [
            stdio("npx", vec!["a".into(); 64]),
            stdio(abs, vec!["a".repeat(4096)]),
            with_secret(stdio("npx", vec![]), SecretKind::Env, "GITHUB_TOKEN"),
            with_secret(
                http("https://e.com/mcp"),
                SecretKind::Header,
                "Authorization",
            ),
            ServerDefinition {
                transport: Transport::Stdio {
                    program: "npx".into(),
                    args: vec![],
                    cwd: CwdMode::Workspace,
                },
                workspace_access: WorkspaceAccess::Read,
                ..stdio("npx", vec![])
            },
        ] {
            assert_eq!(good.validate(), Ok(()), "{good:?}");
        }
    }

    #[test]
    fn remote_definitions_store_only_the_canonical_url() {
        for raw in [
            "https://e.com/m\tcp",
            "https://e.com/m\ncp",
            "https://e.com\\mcp",
            "https://b\u{fc}cher.example/mcp",
            "HTTPS://e.com/mcp",
            "https://E.COM/mcp",
            "https://e.com",
            "http://localhost:8/mcp",
        ] {
            assert_eq!(http(raw).validate(), Err(McpError::InvalidUrl), "{raw:?}");
        }
        assert_eq!(
            http("https://user:pw@e.com/mcp").validate(),
            Err(McpError::InvalidDefinition)
        );
        for canonical in [
            "https://e.com/m%09cp",
            "https://xn--bcher-kva.example/mcp",
            "https://e.com/",
            "http://127.0.0.1:8/mcp",
        ] {
            assert_eq!(http(canonical).validate(), Ok(()), "{canonical}");
            assert_eq!(http(canonical).target(), canonical);
        }
    }

    #[test]
    fn target_shows_the_exact_argv_or_the_url() {
        let def = stdio(
            "npx",
            vec!["-y".into(), "a b".into(), "".into(), "x\"y".into()],
        );
        assert_eq!(def.target(), r#"npx -y "a b" "" "x\"y""#);
        assert_eq!(http("https://e.com/mcp").target(), "https://e.com/mcp");
    }

    #[test]
    fn transport_replacement_rotates_the_id_and_copies_only_declared_secrets() {
        let directory = tempfile::tempdir().unwrap();
        let store = McpStore::open(directory.path()).unwrap();
        let keyring = Memory::default();
        let shared = secret(SecretKind::Env, "SHARED");
        let old_only = secret(SecretKind::Env, "OLD_ONLY");
        let mut previous = stdio("node", vec!["old.js".into()]);
        previous.secrets = vec![shared.clone(), old_only.clone()];
        store.save_definition(&previous).unwrap();
        secrets::set(&keyring, previous.id, &shared, "shared-value").unwrap();
        secrets::set(&keyring, previous.id, &old_only, "old-value").unwrap();
        store
            .update_workspace("workspace", |workspace| {
                workspace.servers.entry(previous.id).or_default().enabled = true;
                Ok(())
            })
            .unwrap();
        let mut next = stdio("node", vec!["new.js".into()]);
        next.secrets = vec![shared.clone()];
        store
            .replace_definition(&keyring, &previous, &next)
            .unwrap();
        store.cleanup_removed(&keyring, &previous).unwrap();
        assert_eq!(store.definitions().unwrap(), [next.clone()]);
        assert!(secrets::is_set(&keyring, next.id, &shared).unwrap());
        assert!(!secrets::is_set(&keyring, next.id, &old_only).unwrap());
        assert!(!secrets::is_set(&keyring, previous.id, &shared).unwrap());
        assert!(store.workspace("workspace").unwrap().servers.is_empty());
    }

    #[test]
    fn definitions_round_trip_and_never_contain_secret_values() {
        let dir = tempfile::tempdir().unwrap();
        let store = McpStore::open(dir.path()).unwrap();
        assert!(store.definitions().unwrap().is_empty());
        let def = with_secret(
            stdio("npx", vec!["-y".into()]),
            SecretKind::Env,
            "GITHUB_TOKEN",
        );
        let remote = with_secret(http("https://e.com/mcp"), SecretKind::Header, "x-api-key");
        store.save_definition(&def).unwrap();
        store.save_definition(&remote).unwrap();
        let backend = Memory::default();
        secrets::set(&backend, def.id, &def.secrets[0], "ghp_secretvalue1").unwrap();
        secrets::set(&backend, remote.id, &remote.secrets[0], "header-secret-2").unwrap();
        // Saving again replaces rather than duplicates.
        let renamed = ServerDefinition {
            name: "Renamed".into(),
            ..def.clone()
        };
        store.save_definition(&renamed).unwrap();

        let reopened = McpStore::open(dir.path()).unwrap();
        assert_eq!(
            reopened.definitions().unwrap(),
            vec![renamed.clone(), remote.clone()]
        );

        let workspace = WorkspaceMcp {
            servers: [(
                def.id,
                WorkspaceServer {
                    enabled: true,
                    tools: [(
                        "search".to_owned(),
                        ToolRuleEntry {
                            rule: ToolRule::Allow,
                            identity: "h1".into(),
                            changed: false,
                        },
                    )]
                    .into(),
                },
            )]
            .into(),
        };
        reopened.save_workspace("ws-key/1", &workspace).unwrap();
        assert_eq!(reopened.workspace("ws-key/1").unwrap(), workspace);
        assert_eq!(
            reopened.workspace("other").unwrap(),
            WorkspaceMcp::default()
        );

        let cache = ServerCache {
            tools: vec![ToolInfo {
                name: "search".into(),
                title: None,
                description: "Search".into(),
                input_schema: serde_json::json!({"type": "object"}),
                annotations: Some(serde_json::json!({"readOnlyHint": true})),
                identity: "h1".into(),
            }],
            sandboxed: Some(true),
            sandbox_label: Some("Seatbelt".into()),
        };
        reopened.save_cache(def.id, &cache).unwrap();
        assert_eq!(reopened.cache(def.id).unwrap(), cache);
        assert_eq!(reopened.cache(remote.id).unwrap(), ServerCache::default());
        assert_eq!(ToolRule::default(), ToolRule::Ask);

        let data = reopened.data_dir(def.id).unwrap();
        assert!(data.is_dir() && data.starts_with(dir.path()));
        assert!(reopened.grants_dir().starts_with(dir.path()));

        reopened.remove_definition(def.id).unwrap();
        assert_eq!(reopened.remove_definition(def.id), Err(McpError::NotFound));
        assert_eq!(reopened.definitions().unwrap(), vec![remote]);
        for file in walk(dir.path()) {
            let text = std::fs::read_to_string(&file).unwrap();
            assert!(!text.contains("ghp_secretvalue1") && !text.contains("header-secret-2"));
        }
    }

    #[test]
    fn removing_a_server_clears_its_cache_data_and_workspace_entries() {
        let dir = tempfile::tempdir().unwrap();
        let store = McpStore::open(dir.path()).unwrap();
        let (gone, kept) = (stdio("npx", vec![]), stdio("npx", vec![]));
        let entry = WorkspaceServer {
            enabled: true,
            tools: BTreeMap::new(),
        };
        let mut workspace = WorkspaceMcp::default();
        for def in [&gone, &kept] {
            store.save_definition(def).unwrap();
            store.save_cache(def.id, &ServerCache::default()).unwrap();
            fs::write(store.data_dir(def.id).unwrap().join("state"), "x").unwrap();
            workspace.servers.insert(def.id, entry.clone());
        }
        store.save_workspace("a", &workspace).unwrap();
        store.save_workspace("b", &workspace).unwrap();

        store.remove_definition(gone.id).unwrap();
        assert_eq!(store.definitions().unwrap(), std::slice::from_ref(&kept));
        for key in ["a", "b"] {
            let servers = store.workspace(key).unwrap().servers;
            assert_eq!(servers.keys().collect::<Vec<_>>(), [&kept.id]);
        }
        let root = dir.path().join("mcp");
        assert!(!root.join(format!("cache/{}.json", gone.id)).exists());
        assert!(!root.join(format!("data/{}", gone.id)).exists());
        assert!(root.join(format!("cache/{}.json", kept.id)).exists());
        assert!(root.join(format!("data/{}/state", kept.id)).exists());
        // Never started: no cache or data directory to remove.
        let fresh = stdio("npx", vec![]);
        store.save_definition(&fresh).unwrap();
        store.remove_definition(fresh.id).unwrap();
        assert_eq!(store.remove_definition(fresh.id), Err(McpError::NotFound));
    }

    #[test]
    fn raised_access_stays_enabled_only_in_the_approving_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let store = McpStore::open(dir.path()).unwrap();
        let (mut def, other) = (stdio("npx", vec![]), stdio("npx", vec![]));
        store.save_definition(&def).unwrap();
        store.save_definition(&other).unwrap();
        let mut workspace = WorkspaceMcp::default();
        for id in [def.id, other.id] {
            workspace.servers.insert(
                id,
                WorkspaceServer {
                    enabled: true,
                    tools: BTreeMap::new(),
                },
            );
        }
        for key in ["a", "b", "c"] {
            store.save_workspace(key, &workspace).unwrap();
        }

        def.workspace_access = WorkspaceAccess::Read;
        store.save_raised_definition(&def, "a").unwrap();
        assert_eq!(store.definitions().unwrap()[0], def);
        let enabled = |key: &str, id: Uuid| store.workspace(key).unwrap().servers[&id].enabled;
        assert!(enabled("a", def.id));
        assert!(!enabled("b", def.id) && !enabled("c", def.id));
        // Other servers keep their state.
        assert!(["a", "b", "c"].iter().all(|key| enabled(key, other.id)));
    }

    #[test]
    fn store_refuses_more_than_32_servers() {
        let dir = tempfile::tempdir().unwrap();
        let store = McpStore::open(dir.path()).unwrap();
        let first = stdio("npx", vec![]);
        store.save_definition(&first).unwrap();
        for _ in 1..32 {
            store.save_definition(&stdio("npx", vec![])).unwrap();
        }
        assert_eq!(
            store.save_definition(&stdio("npx", vec![])),
            Err(McpError::TooMany)
        );
        // Updating an existing server is still allowed at the cap.
        store
            .save_definition(&ServerDefinition {
                name: "New".into(),
                ..first
            })
            .unwrap();
        assert_eq!(store.definitions().unwrap().len(), 32);
        assert_eq!(
            store.save_definition(&stdio("", vec![])),
            Err(McpError::InvalidDefinition)
        );
    }

    #[test]
    fn store_files_are_written_atomically_and_unknown_fields_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let store = McpStore::open(dir.path()).unwrap();
        let def = stdio("npx", vec![]);
        store.save_definition(&def).unwrap();
        let file = dir.path().join("mcp").join("servers.json");
        let text = std::fs::read_to_string(&file).unwrap();
        // No partial or temporary files are left behind.
        assert_eq!(walk(&dir.path().join("mcp")), vec![file.clone()]);
        assert!(text.contains("\"workspaceAccess\""));

        let mut value: serde_json::Value = serde_json::from_str(&text).unwrap();
        value[0]["extra"] = serde_json::json!(1);
        std::fs::write(&file, value.to_string()).unwrap();
        assert_eq!(store.definitions(), Err(McpError::InvalidDefinition));

        let mut value: serde_json::Value = serde_json::from_str(&text).unwrap();
        value[0]["transport"]["extra"] = serde_json::json!(1);
        std::fs::write(&file, value.to_string()).unwrap();
        assert_eq!(store.definitions(), Err(McpError::InvalidDefinition));

        // A hand-edited file that fails validation is refused, too.
        let mut value: serde_json::Value = serde_json::from_str(&text).unwrap();
        value[0]["name"] = serde_json::json!("");
        std::fs::write(&file, value.to_string()).unwrap();
        assert_eq!(store.definitions(), Err(McpError::InvalidDefinition));
    }

    #[test]
    fn errors_serialize_as_screaming_snake_case() {
        let all = [
            McpError::InvalidDefinition,
            McpError::InvalidUrl,
            McpError::InvalidSecretName,
            McpError::CredentialStore,
            McpError::SecretMissing,
            McpError::NotFound,
            McpError::WorkspaceDenied,
            McpError::TooMany,
            McpError::StartFailed,
            McpError::InitTimeout,
            McpError::ServerFailed,
            McpError::ProtocolError,
            McpError::CallTimeout,
            McpError::Cancelled,
            McpError::ApprovalDeclined,
            McpError::UnsandboxedDeclined,
            McpError::AllowUnavailable,
            McpError::GrantUnavailable,
            McpError::ImportInvalid,
            McpError::Io,
            McpError::ToolChanged,
        ];
        let names = serde_json::to_value(all).unwrap();
        assert_eq!(names[0], "INVALID_DEFINITION");
        assert_eq!(names[16], "ALLOW_UNAVAILABLE");
        assert_eq!(names[19], "IO");
        assert_eq!(names[20], "TOOL_CHANGED");
    }
}
