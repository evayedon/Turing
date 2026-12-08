//! Remote MCP server URL rules: `https`, or `http` on loopback only (as in v0.2).

use super::McpError;
use crate::execution::argv::secret_env_name;
use reqwest::Url;

/// Query keys containing any of these are refused (case-insensitive).
pub(super) const QUERY_WORDS: [&str; 11] = [
    "token",
    "secret",
    "key",
    "password",
    "passwd",
    "pwd",
    "auth",
    "sig",
    "signature",
    "credential",
    "session",
];

pub(crate) fn validate_remote_url(raw: &str) -> Result<Url, McpError> {
    let mut url = Url::parse(raw).map_err(|_| McpError::InvalidUrl)?;
    if !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
        return Err(McpError::InvalidUrl);
    }
    // Credentials belong in header secrets, never in the URL.
    if url.query_pairs().any(|(key, _)| {
        let lower = key.to_ascii_lowercase();
        secret_env_name(&key) || QUERY_WORDS.iter().any(|word| lower.contains(word))
    }) {
        return Err(McpError::InvalidUrl);
    }
    match (url.scheme(), url.host_str()) {
        ("https", Some(_)) => Ok(url),
        ("http", Some("127.0.0.1" | "[::1]")) => Ok(url),
        // Pin `localhost` to IPv4 loopback so an edited hosts file cannot redirect it.
        ("http", Some("localhost")) => {
            url.set_host(Some("127.0.0.1"))
                .map_err(|_| McpError::InvalidUrl)?;
            Ok(url)
        }
        _ => Err(McpError::InvalidUrl),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::McpError;

    #[test]
    fn remote_urls_require_https_except_loopback() {
        for ok in [
            "https://api.example.com/mcp",
            "https://api.example.com/mcp?page=2&mode=fast",
            "http://127.0.0.1:3000/mcp",
            "http://[::1]:9/mcp",
            "http://localhost:8/mcp",
        ] {
            assert!(validate_remote_url(ok).is_ok(), "{ok}");
        }
        for bad in [
            "http://example.com/mcp",
            "https://user:pw@example.com/",
            "https://e.com/#x",
            "https://e.com/mcp?api_key=1",
            "https://e.com/mcp?token=1",
            "https://e.com/mcp?Password=1",
            "https://e.com/mcp?passwd=1",
            "https://e.com/mcp?pwd=1",
            "https://e.com/mcp?auth=1",
            "https://e.com/mcp?x_sig=1",
            "https://e.com/mcp?signature=1",
            "https://e.com/mcp?credentials=1",
            "https://e.com/mcp?SessionId=1",
            "file:///etc/passwd",
            "ftp://e.com",
        ] {
            assert_eq!(validate_remote_url(bad), Err(McpError::InvalidUrl), "{bad}");
        }
        assert_eq!(
            validate_remote_url("http://localhost:8/mcp")
                .unwrap()
                .host_str(),
            Some("127.0.0.1")
        );
    }
}
