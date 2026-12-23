//! Sensitive-data filter run before memory is shared with a team.
// Used by Task 3 share rendering.
#![cfg_attr(not(test), allow(dead_code))]

use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr};

use serde::Serialize;

use crate::memory::model::credential_tokens;

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "camelCase")]
pub(crate) enum SensitiveKind {
    Credential,
    Path,
    Email,
    Host,
    Ip,
    PrivateTerm,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub(crate) struct Hit {
    pub kind: SensitiveKind,
    pub matched: String,
}

const TLDS: [&str; 33] = [
    "com",
    "net",
    "org",
    "io",
    "dev",
    "app",
    "ai",
    "co",
    "cloud",
    "internal",
    "local",
    "lan",
    "corp",
    "intranet",
    "home",
    "edu",
    "gov",
    "me",
    "info",
    "biz",
    "xyz",
    "tech",
    "us",
    "uk",
    "de",
    "fr",
    "eu",
    "ca",
    "au",
    "in",
    "jp",
    "cn",
    "localhost",
];

const EDGE: [char; 12] = ['"', '\'', '`', '(', ')', '[', ']', '{', '}', '<', '>', ','];

/// Findings, deduplicated by `(kind, matched)`. Credentials come first, then
/// per-token findings in text order, then private terms.
pub(crate) fn scan(text: &str, private_terms: &[String]) -> Vec<Hit> {
    let mut hits = Vec::new();
    let mut seen = HashSet::new();
    let mut add = |kind, matched: &str| {
        if seen.insert((kind, matched.to_string())) {
            hits.push(Hit {
                kind,
                matched: matched.to_string(),
            });
        }
    };
    for t in credential_tokens(text) {
        add(SensitiveKind::Credential, &t);
    }
    for raw in text.split_whitespace() {
        if let Some(ip) = ip_of(raw) {
            add(SensitiveKind::Ip, &ip);
            continue;
        }
        let token = tidy(raw);
        if let Some((_, rest)) = token.split_once("://") {
            let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
            let host = authority.rsplit('@').next().unwrap_or("");
            let host = if host.starts_with('[') {
                host.trim_start_matches('[').split(']').next().unwrap_or("")
            } else {
                host.split(':').next().unwrap_or("")
            };
            if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
                add(SensitiveKind::Host, host);
            }
        } else if is_path(token) {
            add(SensitiveKind::Path, token);
        } else if is_email(token) {
            add(SensitiveKind::Email, token);
        } else if is_host(token) {
            add(SensitiveKind::Host, token);
        }
    }
    let lower = text.to_lowercase();
    for term in private_terms.iter().filter(|t| !t.is_empty()) {
        if lower.contains(&term.to_lowercase()) {
            add(SensitiveKind::PrivateTerm, term);
        }
    }
    hits
}

/// Strip surrounding punctuation and one trailing `.` or `:`.
fn tidy(raw: &str) -> &str {
    let t = raw.trim_matches(|c| EDGE.contains(&c) || c == ';');
    let t = t.strip_suffix(['.', ':']).unwrap_or(t);
    t.trim_matches(|c| EDGE.contains(&c) || c == ';')
}

fn is_path(t: &str) -> bool {
    let b = t.as_bytes();
    t.starts_with("~/")
        || t.starts_with("\\\\")
        || (b.len() >= 3
            && b[0].is_ascii_alphabetic()
            && b[1] == b':'
            && matches!(b[2], b'\\' | b'/'))
        || (t.starts_with('/') && t[1..].split('/').filter(|c| !c.is_empty()).count() >= 2)
}

fn label_ok(l: &str) -> bool {
    !l.is_empty() && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

fn is_email(t: &str) -> bool {
    let Some((local, domain)) = t.split_once('@') else {
        return false;
    };
    let labels: Vec<&str> = domain.split('.').collect();
    !local.is_empty()
        && local
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._%+-".contains(c))
        && labels.len() >= 2
        && labels.iter().all(|l| label_ok(l))
}

fn is_host(t: &str) -> bool {
    let labels: Vec<&str> = t.split('.').collect();
    labels.len() >= 2
        && labels.iter().all(|l| label_ok(l))
        && !t.eq_ignore_ascii_case("localhost")
        && TLDS[..TLDS.len() - 1].contains(&labels[labels.len() - 1].to_lowercase().as_str())
}

/// The address in a token, with `[...]` or `:port` removed; not loopback or unspecified.
fn ip_of(raw: &str) -> Option<String> {
    let t = raw.trim_matches(|c| EDGE.contains(&c) && c != '[' && c != ']' || c == ';');
    let t = t.strip_suffix(['.', ':']).unwrap_or(t);
    let inner = match t.strip_prefix('[') {
        Some(rest) => rest.split(']').next()?,
        None => t,
    };
    let ip: IpAddr = inner.parse().ok().or_else(|| {
        let (addr, port) = inner.rsplit_once(':')?;
        port.parse::<u16>().ok()?;
        addr.parse::<Ipv4Addr>().ok().map(IpAddr::V4)
    })?;
    (!ip.is_loopback() && !ip.is_unspecified()).then(|| ip.to_string())
}

#[cfg(test)]
mod tests {
    use super::SensitiveKind::*;
    use super::*;

    fn kinds(text: &str) -> Vec<(SensitiveKind, String)> {
        scan(text, &[])
            .into_iter()
            .map(|h| (h.kind, h.matched))
            .collect()
    }

    #[test]
    fn flags_each_kind() {
        let hits = scan(
            "token=sk-abcdefghijklmnop1234 at /Users/ana/work, mail ana@corp.example.com, host build.acme.internal ip 10.1.2.3 and Zephyr",
            &["zephyr".into()],
        );
        let got: Vec<_> = hits.iter().map(|h| (h.kind, h.matched.as_str())).collect();
        assert_eq!(
            got,
            [
                (Credential, "token=sk-abcdefghijklmnop1234"),
                (Path, "/Users/ana/work"),
                (Email, "ana@corp.example.com"),
                (Host, "build.acme.internal"),
                (Ip, "10.1.2.3"),
                (PrivateTerm, "zephyr"),
            ]
        );
    }

    #[test]
    fn ordinary_code_text_is_clean() {
        let text =
            "Run pnpm test in src/app; see vite.config.ts and README.md; use and/or 1.2 v0.5";
        assert!(scan(text, &[]).is_empty());
    }

    #[test]
    fn urls_report_their_host() {
        assert_eq!(
            kinds("https://git.acme.dev/x"),
            [(Host, "git.acme.dev".into())]
        );
        assert!(kinds("http://localhost:8080/x").is_empty());
    }

    #[test]
    fn loopback_ips_are_not_flagged() {
        assert!(kinds("127.0.0.1").is_empty());
        assert!(kinds("::1").is_empty());
        assert_eq!(kinds("[2001:db8::1]:443"), [(Ip, "2001:db8::1".into())]);
        assert_eq!(kinds("10.0.0.5:8080"), [(Ip, "10.0.0.5".into())]);
    }

    #[test]
    fn windows_and_home_paths() {
        for p in [
            "C:\\Users\\ana",
            "~/secrets",
            "\\\\server\\share",
            "C:/work",
        ] {
            assert_eq!(kinds(p), [(Path, p.to_string())], "{p}");
        }
        assert!(kinds("/etc").is_empty());
    }

    #[test]
    fn duplicates_collapse() {
        assert_eq!(kinds("a@b.com then a@b.com").len(), 1);
    }
}
