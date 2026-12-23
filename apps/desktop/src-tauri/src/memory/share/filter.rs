//! Sensitive-data filter run before memory is shared with a team.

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

const TLDS: [&str; 32] = [
    "com", "net", "org", "io", "dev", "app", "ai", "co", "cloud", "internal", "local", "lan",
    "corp", "intranet", "home", "edu", "gov", "me", "info", "biz", "xyz", "tech", "us", "uk", "de",
    "fr", "eu", "ca", "au", "in", "jp", "cn",
];

const EDGE: [char; 12] = ['"', '\'', '`', '(', ')', '[', ']', '{', '}', '<', '>', ','];

/// Findings, deduplicated by `(kind, matched)`. Credentials come first, then
/// per-token findings in text order, then private terms.
pub(crate) fn scan(text: &str, private_terms: &[String]) -> Vec<Hit> {
    let mut hits = Vec::new();
    let mut seen = HashSet::new();
    let mut add = |kind: SensitiveKind, matched: &str| {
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
        scan_token(raw, &mut add);
        // `--dir=/abs`, `HOME=/abs`, `host=10.0.0.5`: the value is checked on its own too.
        if let Some((_, value)) = raw.rsplit_once('=') {
            scan_token(value, &mut add);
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

fn scan_token(raw: &str, add: &mut impl FnMut(SensitiveKind, &str)) {
    if let Some(ip) = ip_of(raw) {
        return add(SensitiveKind::Ip, &ip);
    }
    let token = tidy(raw);
    if let Some((scheme, rest)) = token.split_once("://") {
        if scheme.eq_ignore_ascii_case("file") {
            if is_path(rest) {
                add(SensitiveKind::Path, rest);
            }
            return;
        }
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        let host = authority.rsplit('@').next().unwrap_or("");
        let host = if host.starts_with('[') {
            host.trim_start_matches('[').split(']').next().unwrap_or("")
        } else {
            host.split(':').next().unwrap_or("")
        };
        if let Ok(ip) = host.parse::<IpAddr>() {
            if !ip.is_loopback() && !ip.is_unspecified() {
                add(SensitiveKind::Ip, &ip.to_string());
            }
        } else if !host.is_empty() && !is_localhost(host) {
            add(SensitiveKind::Host, host);
        }
        return;
    }
    let mail = match token.get(..7) {
        Some(p) if p.eq_ignore_ascii_case("mailto:") => &token[7..],
        _ => token,
    };
    let host = strip_port(token);
    if is_path(token) {
        add(SensitiveKind::Path, token);
    } else if is_email(mail) {
        add(SensitiveKind::Email, mail);
    } else if is_host(host) {
        add(SensitiveKind::Host, host);
    }
}

/// `name:5432` becomes `name`.
fn strip_port(t: &str) -> &str {
    match t.rsplit_once(':') {
        Some((h, p)) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => h,
        _ => t,
    }
}

/// `localhost` or any name under it, such as `api.localhost`.
fn is_localhost(host: &str) -> bool {
    host.rsplit('.')
        .next()
        .is_some_and(|l| l.eq_ignore_ascii_case("localhost"))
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
        && !is_localhost(t)
        && TLDS.contains(&labels[labels.len() - 1].to_lowercase().as_str())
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
    fn common_token_shapes_are_flagged() {
        assert_eq!(
            kinds("db.acme.internal:5432"),
            [(Host, "db.acme.internal".into())]
        );
        assert_eq!(
            kinds("--config=/Users/ana/.aws/config"),
            [(Path, "/Users/ana/.aws/config".into())]
        );
        assert_eq!(kinds("HOME=/Users/ana"), [(Path, "/Users/ana".into())]);
        assert_eq!(kinds("host=10.0.0.5"), [(Ip, "10.0.0.5".into())]);
        assert_eq!(
            kinds("file:///Users/ana/x"),
            [(Path, "/Users/ana/x".into())]
        );
        assert_eq!(
            kinds("mailto:ana@corp.com"),
            [(Email, "ana@corp.com".into())]
        );
    }

    #[test]
    fn localhost_and_ip_url_hosts() {
        assert!(kinds("foo.localhost").is_empty());
        assert!(kinds("http://api.localhost/x").is_empty());
        assert!(kinds("http://127.0.0.1:8080/x").is_empty());
        assert_eq!(kinds("http://10.0.0.5/x"), [(Ip, "10.0.0.5".into())]);
        assert_eq!(
            kinds("https://[2001:db8::1]:443/"),
            [(Ip, "2001:db8::1".into())]
        );
    }

    #[test]
    fn multibyte_and_split_credentials() {
        assert!(kinds("café.acme.internal é=ü mailto:é").is_empty());
        assert_eq!(
            kinds("token: abcdefghijklmnop1234"),
            [
                (Credential, "token: abcdefghijklmnop1234".into()),
                (Credential, "abcdefghijklmnop1234".into()),
            ]
        );
    }

    #[test]
    fn duplicates_collapse() {
        assert_eq!(kinds("a@b.com then a@b.com").len(), 1);
    }
}
