//! Whether this memory may be shared with a team, and the terms that must never leave it.
use super::*;

const MAX_TERMS: usize = 50;
const MAX_TERM_BYTES: usize = 100;

#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Sharing {
    pub on: bool,
    pub private_terms: Vec<String>,
}

/// Trims, drops empties and case-insensitive duplicates (first wins).
pub(crate) fn validate_private_terms(terms: &[String]) -> Result<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for t in terms.iter().map(|t| t.trim()).filter(|t| !t.is_empty()) {
        if t.len() > MAX_TERM_BYTES {
            return Err(MemoryError::TooLarge);
        }
        if t.chars().any(char::is_control) {
            return Err(MemoryError::InvalidInput);
        }
        if !out.iter().any(|o| o.to_lowercase() == t.to_lowercase()) {
            out.push(t.to_string());
        }
    }
    if out.len() > MAX_TERMS {
        return Err(MemoryError::TooLarge);
    }
    Ok(out)
}

impl MemoryStore {
    pub(crate) fn sharing(&self) -> Result<Sharing> {
        Ok(read_json(&self.root.join("sharing.json"))?.unwrap_or_default())
    }
    /// Read, change and write under one lock, so concurrent edits of different fields both land.
    pub(crate) fn update_sharing(&self, f: impl FnOnce(&mut Sharing)) -> Result<()> {
        let _lock = self.lock()?;
        self.reconcile()?;
        let mut s = self.sharing()?;
        f(&mut s);
        s.private_terms = validate_private_terms(&s.private_terms)?;
        write_json(&self.root, "sharing.json", &s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, MemoryStore) {
        let dir = tempfile::tempdir().unwrap();
        let s = MemoryStore::open_new(dir.path(), Uuid::new_v4()).unwrap();
        (dir, s)
    }

    fn terms(t: &[&str]) -> Vec<String> {
        t.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn sharing_defaults_off_with_no_terms() {
        let (_d, s) = store();
        assert_eq!(
            s.sharing().unwrap(),
            Sharing {
                on: false,
                private_terms: vec![]
            }
        );
    }

    #[test]
    fn sharing_round_trips() {
        let (_d, s) = store();
        let set = Sharing {
            on: true,
            private_terms: terms(&["Acme", "acme ", " ", "Zed"]),
        };
        s.update_sharing(|c| *c = set).unwrap();
        let got = s.sharing().unwrap();
        assert!(got.on);
        assert_eq!(got.private_terms, terms(&["Acme", "Zed"]));
    }

    #[test]
    fn toggle_and_terms_updates_do_not_lose_each_other() {
        let (_d, s) = store();
        s.update_sharing(|c| c.on = true).unwrap();
        s.update_sharing(|c| c.private_terms = terms(&["Acme"]))
            .unwrap();
        s.update_sharing(|c| c.on = false).unwrap();
        let got = s.sharing().unwrap();
        assert!(!got.on);
        assert_eq!(got.private_terms, terms(&["Acme"]));
    }

    #[test]
    fn private_terms_are_capped() {
        let many: Vec<String> = (0..51).map(|i| format!("t{i}")).collect();
        assert_eq!(validate_private_terms(&many), Err(MemoryError::TooLarge));
        assert_eq!(
            validate_private_terms(&["a".repeat(101)]),
            Err(MemoryError::TooLarge)
        );
        assert_eq!(
            validate_private_terms(&terms(&["a\u{0}b"])),
            Err(MemoryError::InvalidInput)
        );
    }
}
