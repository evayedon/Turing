use super::{theme, ExtensionError};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Navigation and presentation commands with no filesystem or network side effects.
pub(crate) const TURING_COMMANDS: &[&str] = &[
    "selectAll",
    "find",
    "symbol",
    "goFile",
    "goLine",
    "splitEditor",
    "focusNextGroup",
    "focusPreviousGroup",
    "explorer",
    "search",
    "sidebar",
    "dock",
    "output",
    "problems",
    "palette",
    "settings",
    "sourceControl",
    "assistant",
    "nextProblem",
    "previousProblem",
    "shortcuts",
    "about",
];

pub(crate) const SNIPPET_LANGUAGES: &[&str] = &[
    "c",
    "cpp",
    "csharp",
    "css",
    "go",
    "html",
    "java",
    "javascript",
    "jsx",
    "json",
    "markdown",
    "plaintext",
    "python",
    "rust",
    "shell",
    "sql",
    "typescript",
    "tsx",
    "yaml",
];

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Manifest {
    pub manifest_version: u32,
    pub id: String,
    pub version: String,
    pub display_name: String,
    pub capabilities: Capabilities,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Capabilities {
    pub commands: Option<Vec<CommandContribution>>,
    pub themes: Option<Vec<ThemeContribution>>,
    pub snippets: Option<Vec<SnippetContribution>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CommandContribution {
    pub title: String,
    pub command: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ThemeContribution {
    pub label: String,
    pub tokens: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SnippetContribution {
    pub language: String,
    pub prefix: String,
    pub body: Vec<String>,
    pub description: Option<String>,
}

pub(crate) fn parse(bytes: &[u8]) -> Result<Manifest, ExtensionError> {
    let manifest: Manifest =
        serde_json::from_slice(bytes).map_err(|_| ExtensionError::InvalidManifest)?;
    if manifest.manifest_version != 1 {
        return Err(ExtensionError::UnsupportedVersion);
    }
    let id_part = |part: &str| {
        let alphanumeric = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
        part.len() <= 63
            && part.bytes().next().is_some_and(alphanumeric)
            && part.bytes().all(|byte| alphanumeric(byte) || byte == b'-')
    };
    let valid_id = manifest
        .id
        .split_once('.')
        .is_some_and(|(publisher, name)| id_part(publisher) && id_part(name));
    let version: Vec<_> = manifest.version.split('.').collect();
    if !valid_id
        || version.len() != 3
        || !version.iter().all(|part| {
            (1..=9).contains(&part.len()) && part.bytes().all(|byte| byte.is_ascii_digit())
        })
        || !label(&manifest.display_name, 80)
    {
        return Err(ExtensionError::InvalidManifest);
    }
    let commands = manifest
        .capabilities
        .commands
        .as_deref()
        .unwrap_or_default();
    let themes = manifest.capabilities.themes.as_deref().unwrap_or_default();
    let snippets = manifest
        .capabilities
        .snippets
        .as_deref()
        .unwrap_or_default();
    if commands.len() > 50 || themes.len() > 10 || snippets.len() > 200 {
        return Err(ExtensionError::TooLarge);
    }
    for command in commands {
        if !TURING_COMMANDS.contains(&command.command.as_str()) {
            return Err(ExtensionError::UnknownCommand);
        }
        if !label(&command.title, 80) {
            return Err(ExtensionError::InvalidManifest);
        }
    }
    for theme in themes {
        if !label(&theme.label, 80) {
            return Err(ExtensionError::InvalidManifest);
        }
        theme::check_contrast(&theme.tokens)?;
    }
    for snippet in snippets {
        if !SNIPPET_LANGUAGES.contains(&snippet.language.as_str())
            || !label(&snippet.prefix, 64)
            || snippet.body.iter().any(|line| line.contains('\0'))
            || snippet
                .description
                .as_ref()
                .is_some_and(|description| !label(description, 240))
        {
            return Err(ExtensionError::InvalidManifest);
        }
        let bytes = snippet.body.iter().map(String::len).sum::<usize>()
            + snippet.body.len().saturating_sub(1);
        if bytes > 8192 {
            return Err(ExtensionError::TooLarge);
        }
    }
    Ok(manifest)
}

fn label(value: &str, limit: usize) -> bool {
    !value.trim().is_empty()
        && value.chars().count() <= limit
        && !value.chars().any(char::is_control)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn parse_capabilities(capabilities: Value) -> Result<Manifest, ExtensionError> {
        let value = json!({"manifestVersion": 1, "id": "demo.theme", "version": "1.2.3", "displayName": "Demo", "capabilities": capabilities});
        parse(&serde_json::to_vec(&value).unwrap())
    }

    #[test]
    fn accepts_declarative_data_only() {
        assert!(
            parse_capabilities(json!({"commands":[{"title":"Find","command":"find"}]})).is_ok()
        );
        assert_eq!(
            parse_capabilities(json!({"scripts":[]})),
            Err(ExtensionError::InvalidManifest)
        );
        assert_eq!(
            parse_capabilities(json!({"commands":[{"title":"Run","command":"run"}]})),
            Err(ExtensionError::UnknownCommand)
        );
        assert_eq!(parse(br#"{"manifestVersion":2,"id":"demo.theme","version":"1.2.3","displayName":"Demo","capabilities":{}}"#), Err(ExtensionError::UnsupportedVersion));
    }

    #[test]
    fn rejects_unknown_theme_colors_and_low_contrast() {
        for (token, color, error) in [
            ("--nebula-text", "#202633", ExtensionError::ContrastTooLow),
            ("--unknown", "#ffffff", ExtensionError::UnknownToken),
            ("--nebula-text", "red", ExtensionError::InvalidManifest),
        ] {
            assert_eq!(
                parse_capabilities(json!({"themes":[{"label":"Theme","tokens":{(token):color}}]})),
                Err(error)
            );
        }
    }
}
