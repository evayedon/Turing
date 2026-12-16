//! Parse existing configurations into review-only proposals. Import never starts a server.

use super::{
    store::{CwdMode, SecretKind, SecretName, ServerDefinition, Transport, WorkspaceAccess},
    url::{validate_remote_url, QUERY_WORDS},
    McpError,
};
use serde::Serialize;
use serde_json::Value;
use std::path::{Path, PathBuf};
use uuid::Uuid;

pub(crate) const MAX_IMPORT_BYTES: usize = 1024 * 1024;
const MAX_SERVERS: usize = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum ImportSource {
    ClaudeDesktop,
    Cursor,
    VsCode,
    Picked,
}

pub(crate) struct Proposal {
    pub id: Uuid,
    pub source: ImportSource,
    pub definition: ServerDefinition,
    pub literal: Vec<(SecretName, String)>,
    pub unset: Vec<SecretName>,
    pub problems: Vec<String>,
    /// Shown in review and in the import dialog; unlike `problems`, they do not block import.
    pub warnings: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ProposalView {
    id: Uuid,
    source: ImportSource,
    definition: ServerDefinition,
    literal_names: Vec<SecretName>,
    unset: Vec<SecretName>,
    problems: Vec<String>,
    warnings: Vec<String>,
}

impl Proposal {
    pub(crate) fn view(&self) -> ProposalView {
        ProposalView {
            id: self.id,
            source: self.source,
            definition: self.definition.clone(),
            literal_names: self.literal.iter().map(|(name, _)| name.clone()).collect(),
            unset: self.unset.clone(),
            problems: self.problems.clone(),
            warnings: self.warnings.clone(),
        }
    }
}

pub(crate) fn candidate_files(home: &Path, config_dir: &Path) -> Vec<(ImportSource, PathBuf)> {
    vec![
        (
            ImportSource::ClaudeDesktop,
            config_dir.join("Claude").join("claude_desktop_config.json"),
        ),
        (ImportSource::Cursor, home.join(".cursor").join("mcp.json")),
        (
            ImportSource::VsCode,
            config_dir.join("Code").join("User").join("mcp.json"),
        ),
    ]
}

pub(crate) fn parse(source: ImportSource, text: &str) -> Result<Vec<Proposal>, McpError> {
    if text.len() > MAX_IMPORT_BYTES {
        return Err(McpError::ImportInvalid);
    }
    let root: Value = serde_json::from_str(text).map_err(|_| McpError::ImportInvalid)?;
    let root = root.as_object().ok_or(McpError::ImportInvalid)?;
    let (servers, vscode) = match source {
        ImportSource::VsCode => (root.get("servers"), true),
        ImportSource::Picked
            if root.contains_key("servers") && !root.contains_key("mcpServers") =>
        {
            (root.get("servers"), true)
        }
        ImportSource::Picked if root.contains_key("servers") => {
            return Err(McpError::ImportInvalid)
        }
        _ => (root.get("mcpServers"), false),
    };
    let servers = servers
        .and_then(Value::as_object)
        .ok_or(McpError::ImportInvalid)?;
    if servers.len() > MAX_SERVERS {
        return Err(McpError::ImportInvalid);
    }
    Ok(servers
        .iter()
        .map(|(name, entry)| proposal(source, name, entry, vscode))
        .collect())
}

fn proposal(source: ImportSource, name: &str, entry: &Value, vscode: bool) -> Proposal {
    let mut problems = Vec::new();
    let mut warnings = Vec::new();
    let mut literal = Vec::new();
    let mut unset = Vec::new();
    let id = Uuid::new_v4();
    let kind = entry.get("type").and_then(Value::as_str);
    let remote =
        matches!(kind, Some("http" | "sse")) || (kind.is_none() && entry.get("url").is_some());
    if !entry.is_object()
        || (vscode && !matches!(kind, Some("stdio" | "http" | "sse")))
        || (entry.get("type").is_some() && !matches!(kind, Some("stdio" | "http" | "sse")))
        || (remote
            && (entry.get("command").is_some()
                || entry.get("args").is_some()
                || entry.get("env").is_some()))
        || (!remote && (entry.get("url").is_some() || entry.get("headers").is_some()))
    {
        problems.push("This entry has an unsupported or conflicting transport.".into());
    }

    let (transport, field, secret_kind) = if remote {
        let url = entry
            .get("url")
            .and_then(Value::as_str)
            .and_then(|url| validate_remote_url(url).ok());
        if url.is_none() {
            problems.push("Enter a permitted MCP URL without embedded credentials.".into());
        }
        if url.as_ref().is_some_and(url_may_hold_credential) {
            warnings.push("This URL may contain a credential in its path or parameters. Turing stores and shows the URL in plain text; prefer a header secret if the server supports one.".into());
        }
        (
            Transport::Http {
                url: url.map_or_else(String::new, |url| url.to_string()),
            },
            "headers",
            SecretKind::Header,
        )
    } else {
        let program = entry
            .get("command")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let args = entry.get("args").map(|args| {
            args.as_array()?
                .iter()
                .map(|arg| arg.as_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()
        });
        if matches!(args, Some(None)) {
            problems.push("Command arguments must be an array of strings.".into());
        }
        if program.contains("${")
            || args
                .as_ref()
                .and_then(Option::as_ref)
                .is_some_and(|args| args.iter().any(|arg| arg.contains("${")))
        {
            problems.push("Resolve command and argument variables before importing.".into());
        }
        if args
            .as_ref()
            .and_then(Option::as_ref)
            .is_some_and(|args| args.iter().any(|arg| arg_may_hold_credential(arg)))
        {
            warnings.push("An argument may contain a credential. Turing stores and shows arguments in plain text; prefer an environment secret if the server supports one.".into());
        }
        (
            Transport::Stdio {
                program: program.to_owned(),
                args: args.flatten().unwrap_or_default(),
                cwd: CwdMode::DataDir,
            },
            "env",
            SecretKind::Env,
        )
    };

    let mut secrets = Vec::new();
    if let Some(values) = entry.get(field) {
        if let Some(values) = values.as_object() {
            for (name, value) in values {
                let secret = SecretName {
                    kind: secret_kind,
                    name: name.clone(),
                };
                let value = value.as_str().filter(|value| !value.contains('\0'));
                if !secret.is_valid() || value.is_none() {
                    problems.push("A secret name or value is invalid.".into());
                    continue;
                }
                secrets.push(secret.clone());
                match value {
                    Some(value) if !value.is_empty() && !value.contains("${") => {
                        literal.push((secret, value.to_owned()))
                    }
                    _ => unset.push(secret),
                }
            }
        } else {
            problems.push("Secret settings must be an object with string values.".into());
        }
    }
    let definition = ServerDefinition {
        id,
        name: name.to_owned(),
        transport,
        secrets,
        workspace_access: WorkspaceAccess::None,
    };
    if definition.validate().is_err() && problems.is_empty() {
        problems.push("The server name, command, or secret settings are invalid.".into());
    }

    Proposal {
        id,
        source,
        definition,
        literal,
        unset,
        problems,
        warnings,
    }
}

/// Hosted servers often put an access key in the URL path or in `;` parameters, which the URL
/// rules cannot tell from an ordinary path: a segment naming a credential, or one that looks
/// like a token (20+ characters of letters and digits).
fn url_may_hold_credential(url: &reqwest::Url) -> bool {
    url.path().contains(';')
        || url.query().is_some_and(|query| query.contains(';'))
        || url
            .path_segments()
            .is_some_and(|mut segments| segments.any(looks_like_credential))
}

pub(crate) fn looks_like_credential(segment: &str) -> bool {
    let lower = segment.to_ascii_lowercase();
    QUERY_WORDS.iter().any(|word| lower.contains(word)) || looks_like_secret_value(segment)
}

/// A long token-like value: 20 or more of `[A-Za-z0-9._-]` with a digit and a letter.
pub(crate) fn looks_like_secret_value(segment: &str) -> bool {
    segment.len() >= 20
        && segment
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        && segment.chars().any(|c| c.is_ascii_digit())
        && segment.chars().any(|c| c.is_ascii_alphabetic())
}

/// A token passed as a flag (`--token`, `--api-key=…`), as a bare value, or inside a URL
/// argument such as `mcp-remote https://host/sk-…` or `?apikey=…`.
fn arg_may_hold_credential(arg: &str) -> bool {
    match reqwest::Url::parse(arg) {
        Ok(url) if matches!(url.scheme(), "http" | "https") => {
            url_may_hold_credential(&url)
                || !url.username().is_empty()
                || url.password().is_some()
                || url.query_pairs().any(|(name, value)| {
                    looks_like_credential(&name) || looks_like_credential(&value)
                })
        }
        _ => arg.split('=').any(looks_like_credential),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_each_format_and_keeps_secret_values_off_the_wire() {
        for (source, key) in [
            (ImportSource::ClaudeDesktop, "mcpServers"),
            (ImportSource::Cursor, "mcpServers"),
            (ImportSource::VsCode, "servers"),
            (ImportSource::Picked, "servers"),
        ] {
            let text = serde_json::json!({ (key): {
                "local": {"type":"stdio", "command":"node", "args":["server.js"], "env":{"TOKEN":"opaque-value","KEY":"${input:key}"}},
                "remote": {"type":"sse", "url":"https://example.test/mcp", "headers":{"Authorization":"opaque-header"}}
            }});
            let proposals = parse(source, &text.to_string()).unwrap();
            assert_eq!(proposals.len(), 2);
            assert!(proposals
                .iter()
                .all(|proposal| proposal.problems.is_empty()));
            assert_eq!(proposals[0].literal[0].1, "opaque-value");
            assert_eq!(proposals[0].unset[0].name, "KEY");
            assert!(matches!(
                proposals[1].definition.transport,
                Transport::Http { .. }
            ));
            for proposal in &proposals {
                let serialized = serde_json::to_string(&proposal.view()).unwrap();
                assert!(serialized.contains("literalNames"));
                assert!(!serialized.contains("opaque-"));
            }
        }
    }

    #[test]
    fn flags_invalid_entries_and_hides_rejected_url_credentials() {
        let proposals = parse(
            ImportSource::Cursor,
            r#"{"mcpServers":{
            "a":{"command":"./relative","env":{"PATH":"sensitive"}},
            "b":{"url":"http://example.test/mcp"},
            "c":{"url":"https://example.test/mcp?token=sensitive"}
        }}"#,
        )
        .unwrap();
        for proposal in proposals {
            assert!(!proposal.problems.is_empty());
            assert!(!serde_json::to_string(&proposal.view())
                .unwrap()
                .contains("sensitive"));
        }
    }

    #[test]
    fn warns_about_urls_with_credentials_in_the_path_or_parameters() {
        let text = serde_json::json!({"mcpServers": {
            "token": {"url":"https://mcp.example.test/sk-live-4f9a8b7c6d5e4f3a2b1c/sse"},
            "uuid": {"url":"https://mcp.example.test/s/0f8fad5b-d9cb-469f-a165-70867728950e/mcp"},
            "named": {"url":"https://mcp.example.test/api_key/abc/mcp"},
            "matrix": {"url":"https://mcp.example.test/mcp;token=abc"},
            "query": {"url":"https://mcp.example.test/mcp?page=1;sid=abc"},
            "plain": {"url":"https://mcp.example.test/v1/mcp?page=2"}
        }});
        let proposals = parse(ImportSource::Cursor, &text.to_string()).unwrap();
        for proposal in &proposals {
            // A warning for review, not a refusal.
            assert!(proposal.problems.is_empty(), "{}", proposal.definition.name);
            let warned = !proposal.warnings.is_empty();
            assert_eq!(
                warned,
                proposal.definition.name != "plain",
                "{}",
                proposal.definition.name
            );
            assert_eq!(
                serde_json::to_value(proposal.view()).unwrap()["warnings"]
                    .as_array()
                    .unwrap()
                    .len(),
                proposal.warnings.len()
            );
        }
    }

    #[test]
    fn warns_about_arguments_that_may_hold_credentials() {
        let text = serde_json::json!({"mcpServers": {
            "flag": {"command":"npx", "args":["-y","server","--token","abc"]},
            "inline": {"command":"npx", "args":["server","--api-key=abc"]},
            "bare": {"command":"npx", "args":["server","ghp_4f9a8b7c6d5e4f3a2b1c0d9e8f7a"]},
            "url": {"command":"npx", "args":["mcp-remote","https://mcp.example.test/sse?apikey=abc"]},
            "userinfo": {"command":"npx", "args":["mcp-remote","https://user:pw@mcp.example.test/sse"]},
            "plain": {"command":"npx", "args":["-y","@modelcontextprotocol/server-github","https://mcp.example.test/v1/mcp?page=2","server.js"]}
        }});
        for proposal in parse(ImportSource::Cursor, &text.to_string()).unwrap() {
            let name = &proposal.definition.name;
            assert!(proposal.problems.is_empty(), "{name}");
            assert_eq!(!proposal.warnings.is_empty(), name != "plain", "{name}");
        }
    }

    #[test]
    fn refuses_invalid_or_oversized_inputs() {
        for text in ["[]", "{}", r#"{"servers":{},"mcpServers":{}}"#] {
            assert!(matches!(
                parse(ImportSource::Picked, text),
                Err(McpError::ImportInvalid)
            ));
        }
        assert!(parse(ImportSource::Picked, &" ".repeat(MAX_IMPORT_BYTES + 1)).is_err());
        let servers: serde_json::Map<String, Value> = (0..=MAX_SERVERS)
            .map(|index| (index.to_string(), Value::Null))
            .collect();
        assert!(parse(
            ImportSource::Cursor,
            &serde_json::json!({"mcpServers": servers}).to_string()
        )
        .is_err());
    }

    #[test]
    fn checks_each_users_configuration_location() {
        let files = candidate_files(Path::new("home"), Path::new("config"));
        assert_eq!(
            files[0].1,
            Path::new("config/Claude/claude_desktop_config.json")
        );
        assert_eq!(files[1].1, Path::new("home/.cursor/mcp.json"));
        assert_eq!(files[2].1, Path::new("config/Code/User/mcp.json"));
    }
}
