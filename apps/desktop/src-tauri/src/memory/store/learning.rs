//! Outcome evidence stays in the bound memory, never in a checkout.
use super::*;
use crate::memory::model::LessonStatus;
use crate::memory::section::{path_matches, whole_word};
use serde_json::json;
use std::collections::HashSet;

const TASK_LIMIT: usize = 128;
const RECORD_LIMIT: usize = 96 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Evidence {
    pub id: Uuid,
    pub model: String,
    pub cloud: bool,
    pub outcome: String,
    pub request: String,
    pub plan: String,
    pub files: Vec<Value>,
    pub verification: Value,
    pub lesson_ids: Vec<Uuid>,
    pub brief_version: u64,
    pub correction: Option<String>,
    pub at: u64,
    #[serde(default)]
    pub vote: Option<bool>,
    #[serde(default)]
    pub drafted: bool,
}

pub(crate) fn excerpt(text: &str, limit: usize) -> String {
    if crate::workspace::ask::excluded_content(text) {
        return "[redacted]".into();
    }
    crate::agent::task::redact_output(&text[..text.floor_char_boundary(limit.min(text.len()))])
}

fn applies(l: &Lesson, files: &[Value]) -> bool {
    let scope = &l.scope;
    (scope.paths.is_empty() && scope.symbols.is_empty())
        || files.iter().any(|file| {
            scope
                .paths
                .iter()
                .any(|p| path_matches(p, file["path"].as_str().unwrap_or("")))
                || scope.symbols.iter().any(|s| {
                    ["before", "after"]
                        .iter()
                        .any(|k| whole_word(file[*k].as_str().unwrap_or(""), s))
                })
        })
}

impl MemoryStore {
    pub(crate) fn learning(&self) -> Result<bool> {
        Ok(read_json(&self.root.join("learning.json"))?.unwrap_or(true))
    }
    pub(crate) fn set_learning(&self, on: bool) -> Result<()> {
        let _lock = self.lock()?;
        self.reconcile()?;
        write_json(&self.root, "learning.json", &on)
    }
    /// Moves the weight of each active lesson `e` used by `delta`, within -3..=3; at -2 the
    /// lesson is demoted. With `scoped`, only lessons whose scope covers the affected files
    /// move. With `general` false, unscoped (general) lessons stay as they are: an outcome
    /// with no reason given says nothing about a lesson that applies everywhere.
    fn adjust(&self, e: &Evidence, delta: i32, scoped: bool, general: bool) -> Result<()> {
        let affected: Vec<_> = e
            .files
            .iter()
            .filter(|file| e.outcome != "keptAfterEdits" || file["edited"] == true)
            .cloned()
            .collect();
        for mut l in self.lessons()? {
            if l.status != LessonStatus::Active
                || !e.lesson_ids.contains(&l.id)
                || (!general && l.scope.paths.is_empty() && l.scope.symbols.is_empty())
                || (scoped && !applies(&l, &affected))
            {
                continue;
            }
            let next = l.weight.saturating_add(delta).clamp(-3, 3);
            if l.weight == next {
                continue;
            }
            l.weight = next;
            if next <= -2 {
                l.status = LessonStatus::Demoted;
            }
            l.updated = now();
            self.save_lesson_locked(self.version()?, &l, Actor::Outcome)?;
        }
        Ok(())
    }
    pub(crate) fn record_task(&self, e: &Evidence) -> Result<()> {
        let _lock = self.lock()?;
        self.reconcile()?;
        let dir = self.root.join("tasks");
        private_dir(&dir).map_err(|_| MemoryError::Io)?;
        let name = format!("{}.json", e.id);
        if dir.join(&name).try_exists().map_err(|_| MemoryError::Io)? {
            return Err(MemoryError::Conflict);
        }
        let bytes = serde_json::to_vec(e).map_err(|_| MemoryError::InvalidInput)?;
        if bytes.len() > RECORD_LIMIT {
            return Err(MemoryError::TooLarge);
        }
        let records = self.task_records(&dir)?;
        if records.len() >= TASK_LIMIT {
            let cited = self.cited()?;
            let path = records
                .into_iter()
                .map(|(_, p)| p)
                .find(|p| !is_cited(&cited, p))
                .ok_or(MemoryError::TooMany)?;
            fs::remove_file(path).map_err(|_| MemoryError::Io)?;
        }
        atomic_write(&dir, &name, &bytes).map_err(|_| MemoryError::Io)?;
        if self.learning()? {
            if let Some(correction) = &e.correction {
                // A bare roll back or a Keep after edits records the outcome as its
                // correction; only a reason the developer wrote counts against
                // general lessons.
                self.adjust(e, -1, true, correction != &e.outcome)?
            } else if e.outcome == "kept" {
                self.adjust(e, 1, false, true)?
            }
        }
        Ok(())
    }

    /// Task records in `dir`, oldest first.
    fn task_records(&self, dir: &Path) -> Result<Vec<(std::time::SystemTime, PathBuf)>> {
        let mut records = Vec::new();
        for entry in fs::read_dir(dir).map_err(|_| MemoryError::Io)? {
            let item = entry.map_err(|_| MemoryError::Io)?;
            let path = item.path();
            if path.extension().is_none_or(|x| x != "json") {
                continue;
            }
            if !item.file_type().is_ok_and(|t| t.is_file()) {
                return Err(MemoryError::InvalidInput);
            }
            records.push((
                item.metadata()
                    .and_then(|m| m.modified())
                    .map_err(|_| MemoryError::Io)?,
                path,
            ));
        }
        records.sort();
        Ok(records)
    }

    /// Evidence IDs that a lesson or a pending proposal cites; their records are never pruned.
    fn cited(&self) -> Result<HashSet<String>> {
        let mut cited = HashSet::new();
        for l in self.lessons()? {
            cited.extend(l.evidence)
        }
        for p in self.proposals()? {
            if let ProposedChange::Lesson(l) = p.change {
                cited.extend(l.evidence)
            }
        }
        Ok(cited)
    }

    /// True when the task history is at its limit and every record is cited, so a new
    /// task outcome cannot be recorded until a citing lesson or proposal goes. Caller
    /// holds the lock.
    pub(super) fn task_history_full_locked(&self) -> Result<bool> {
        let dir = self.root.join("tasks");
        if !fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()) {
            return Ok(false);
        }
        let records = self.task_records(&dir)?;
        if records.len() < TASK_LIMIT {
            return Ok(false);
        }
        let cited = self.cited()?;
        Ok(records.iter().all(|(_, p)| is_cited(&cited, p)))
    }

    fn evidence(&self, id: Uuid, ask: bool) -> Result<(PathBuf, String, Evidence)> {
        let dir = self.root.join(if ask { "turns" } else { "tasks" });
        if !fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()) {
            return Err(MemoryError::NotFound);
        }
        let name = format!("{id}.json");
        let path = dir.join(&name);
        if !fs::symlink_metadata(&path).is_ok_and(|m| m.is_file() && m.len() <= RECORD_LIMIT as u64)
        {
            return Err(MemoryError::NotFound);
        }
        let e: Evidence = read_json(&path)?.ok_or(MemoryError::NotFound)?;
        if e.id != id {
            return Err(MemoryError::InvalidInput);
        }
        Ok((dir, name, e))
    }

    /// Every readable task record, newest first. A record that does not parse is skipped.
    pub(crate) fn task_evidence(&self) -> Result<Vec<Evidence>> {
        let _lock = self.lock()?;
        self.reconcile()?;
        let dir = self.root.join("tasks");
        if !fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()) {
            return Ok(vec![]);
        }
        let mut out: Vec<Evidence> = self
            .task_records(&dir)?
            .into_iter()
            .filter_map(|(_, p)| Uuid::parse_str(p.file_stem()?.to_str()?).ok())
            .filter_map(|id| self.evidence(id, false).ok())
            .map(|(_, _, e)| e)
            .collect();
        out.sort_by_key(|e| std::cmp::Reverse(e.at));
        Ok(out)
    }

    pub(crate) fn inspect_evidence(&self, id: Uuid) -> Result<Evidence> {
        let _lock = self.lock()?;
        self.reconcile()?;
        match self.evidence(id, false) {
            Err(MemoryError::NotFound) => self.evidence(id, true),
            other => other,
        }
        .map(|(_, _, e)| e)
    }
    pub(crate) fn feedback(
        &self,
        id: Uuid,
        vote: Option<bool>,
        note: &str,
    ) -> Result<Option<Evidence>> {
        let _lock = self.lock()?;
        self.reconcile()?;
        let (dir, name, mut e) = self.evidence(id, vote.is_some())?;
        if !self.learning()? {
            return Ok(None);
        }
        if let Some(v) = vote {
            if e.vote != Some(v) {
                let delta = if e.vote.is_none() { 1 } else { 2 };
                e.vote = Some(v);
                e.correction = (!v).then(|| excerpt(note, 1024));
                write_json(&dir, &name, &e)?;
                self.adjust(&e, if v { delta } else { -delta }, false, true)?;
            }
        }
        Ok((e.correction.is_some() && !e.drafted).then_some(e))
    }

    pub(crate) fn finish_draft(&self, original: &Evidence, proposals: &[Proposal]) -> Result<()> {
        let _lock = self.lock()?;
        self.reconcile()?;
        let (dir, name, mut e) = self.evidence(original.id, original.vote.is_some())?;
        if !self.learning()? || e.drafted || e.vote != original.vote || e.at != original.at {
            return Err(MemoryError::Conflict);
        }
        self.add_proposals_locked(proposals)?;
        e.drafted = true;
        write_json(&dir, &name, &e)
    }

    pub(super) fn log_dismissal(&self, id: Uuid) -> Result<()> {
        let path = self.root.join("dismissed.json");
        let mut entries: Vec<Value> = read_json(&path)?.unwrap_or_default();
        let origin = self
            .proposals()?
            .into_iter()
            .find(|p| p.id == id)
            .ok_or(MemoryError::NotFound)?
            .origin;
        entries.insert(0, json!({"id":id,"at":now(),"origin":origin}));
        entries.truncate(500);
        write_json(&self.root, "dismissed.json", &entries)
    }
}

fn is_cited(cited: &HashSet<String>, path: &Path) -> bool {
    path.file_stem()
        .and_then(|s| s.to_str())
        .is_some_and(|s| cited.contains(s))
}

pub(crate) fn hunk(before: &str, after: &str) -> (String, String) {
    let offset = before
        .bytes()
        .zip(after.bytes())
        .take_while(|(a, b)| a == b)
        .count()
        .saturating_sub(128);
    let start = before.floor_char_boundary(offset);
    (
        excerpt(&before[start..], 2048),
        excerpt(&after[start..], 2048),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::{
        learn,
        model::{LessonKind, Scope},
        turns,
    };

    fn fixture() -> (tempfile::TempDir, MemoryStore, Evidence) {
        let dir = tempfile::tempdir().unwrap();
        let store =
            MemoryStore::open_with_log_cap(dir.path(), Uuid::new_v4(), LOG_CAP_BYTES).unwrap();
        let l = Lesson {
            command: None,
            id: Uuid::new_v4(),
            kind: LessonKind::Fact,
            text: "Use pnpm".into(),
            source: LessonSource::Hand,
            status: LessonStatus::Active,
            weight: 0,
            evidence: vec![],
            scope: Scope {
                paths: vec!["src".into()],
                symbols: vec![],
            },
            created: 1,
            updated: 1,
        };
        store.save_lesson(0, &l, Actor::Developer).unwrap();
        let e = Evidence {
            id: Uuid::new_v4(),
            at: 1,
            cloud: false,
            model: String::new(),
            outcome: "kept".into(),
            request: "Fix tests".into(),
            plan: String::new(),
            verification: Value::Null,
            files: vec![json!({"path":"src/test.ts"})],
            lesson_ids: vec![l.id],
            brief_version: 1,
            correction: None,
            vote: None,
            drafted: false,
        };
        (dir, store, e)
    }

    #[test]
    fn only_used_in_scope_corrections_demote_and_restore_reverses_them() {
        let (_dir, s, mut e) = fixture();
        s.record_task(&e).unwrap();
        assert_eq!(s.record_task(&e), Err(MemoryError::Conflict));
        assert_eq!(s.lessons().unwrap()[0].weight, 1);
        e.outcome = "rolledBack".into();
        e.correction = Some("Use yarn".into());
        e.id = Uuid::new_v4();
        e.files[0]["path"] = json!("docs/t.md");
        s.record_task(&e).unwrap();
        assert_eq!(s.lessons().unwrap()[0].weight, 1);
        e.files[0]["path"] = json!("src/t.ts");
        for _ in 0..3 {
            e.id = Uuid::new_v4();
            s.record_task(&e).unwrap();
        }
        assert_eq!(s.lessons().unwrap()[0].status, LessonStatus::Demoted);
        assert_eq!(s.history().unwrap()[0].actor, Actor::Outcome);
        s.restore(s.version().unwrap(), 2).unwrap();
        assert_eq!(s.lessons().unwrap()[0].status, LessonStatus::Active);
    }

    #[test]
    fn a_roll_back_without_a_reason_leaves_general_lessons_alone() {
        let (_dir, s, mut e) = fixture();
        let mut general = s.lessons().unwrap().remove(0);
        general.id = Uuid::new_v4();
        general.scope = Scope::default();
        s.save_lesson(s.version().unwrap(), &general, Actor::Developer)
            .unwrap();
        e.lesson_ids.push(general.id);
        let weight = |id: Uuid| {
            let l = s
                .lessons()
                .unwrap()
                .into_iter()
                .find(|l| l.id == id)
                .unwrap();
            (l.weight, l.status)
        };
        for outcome in ["rolledBack", "rolledBack", "keptAfterEdits"] {
            e.id = Uuid::new_v4();
            e.outcome = outcome.into();
            e.correction = Some(outcome.into());
            e.files[0]["edited"] = json!(true);
            s.record_task(&e).unwrap();
        }
        assert_eq!(weight(general.id), (0, LessonStatus::Active));
        // The scoped lesson covers the touched file, so the bare outcomes still count.
        assert_eq!(weight(e.lesson_ids[0]).1, LessonStatus::Demoted);
        e.id = Uuid::new_v4();
        e.outcome = "rolledBack".into();
        e.correction = Some("Never edit generated files".into());
        s.record_task(&e).unwrap();
        assert_eq!(weight(general.id), (-1, LessonStatus::Active));
    }

    #[test]
    fn ratings_require_a_real_turn_and_never_double_count() {
        let (_dir, s, e) = fixture();
        assert!(matches!(
            s.feedback(e.id, Some(false), ""),
            Err(MemoryError::NotFound)
        ));
        turns::record_turn(&s, &e).unwrap();
        s.set_learning(false).unwrap();
        assert!(s.feedback(e.id, Some(false), "").unwrap().is_none());
        assert_eq!(s.version(), Ok(1));
        s.set_learning(true).unwrap();
        for _ in 0..2 {
            s.feedback(e.id, Some(true), "").unwrap();
        }
        assert_eq!(s.version(), Ok(2));
        let evidence = s
            .feedback(e.id, Some(false), "Wrong command")
            .unwrap()
            .unwrap();
        assert_eq!(s.lessons().unwrap()[0].weight, -1);
        assert!(learn::payload(&evidence).contains("Wrong command"));
        assert!(learn::parse(
            &evidence,
            r#"{"kind":"rule","text":"ok","scope":{"paths":["../x"],"symbols":[]}}"#
        )
        .is_err());
        let proposals = learn::parse(
            &evidence,
            r#"{"kind":"correction","text":"Use yarn","scope":{"paths":["src"],"symbols":[]}}"#,
        )
        .unwrap();
        s.finish_draft(&evidence, &proposals).unwrap();
        assert_eq!(s.lessons().unwrap().len(), 1);
        s.dismiss_proposal(proposals[0].id).unwrap();
        assert_eq!(
            s.finish_draft(&evidence, &proposals),
            Err(MemoryError::Conflict)
        );
        assert!(s.feedback(e.id, Some(false), "").unwrap().is_none());
        assert!(s.proposals().unwrap().is_empty());
    }
    #[test]
    fn check_drafts_require_safe_argv_and_approval_before_matching() {
        let (_dir, s, e) = fixture();
        // A drafted lesson cites the task record it came from.
        s.record_task(&e).unwrap();
        let mut draft = serde_json::json!({"kind":"check","text":"Run Rust tests","scope":{"paths":["src"],"symbols":[]}});
        assert!(learn::parse(&e, &draft.to_string()).is_err());
        for command in [
            ["npm", "install"],
            ["bash", "-c"],
            ["cargo", "password=example"],
        ] {
            draft["command"] = serde_json::json!(command);
            assert!(learn::parse(&e, &draft.to_string()).is_err());
        }
        draft["command"] = serde_json::json!(["cargo", "test"]);
        let proposals = learn::parse(&e, &draft.to_string()).unwrap();
        draft["kind"] = serde_json::json!("rule");
        assert!(learn::parse(&e, &draft.to_string()).is_err());
        s.add_proposals(&proposals).unwrap();
        let matches =
            || crate::memory::checks_for(&s, "", &["src/a.rs".into()], &|_| None).unwrap();
        assert!(matches().is_empty());
        s.approve_proposal(s.version().unwrap(), proposals[0].id, None)
            .unwrap();
        assert_eq!(matches()[0].command, ["cargo", "test"]);
    }

    #[test]
    fn a_taught_credential_is_flagged_and_never_approved_unedited() {
        let (_dir, s, e) = fixture();
        let flagged = |draft: serde_json::Value| {
            let proposals = learn::parse(&e, &draft.to_string()).unwrap();
            assert_eq!(proposals[0].flags, [crate::memory::import::CREDENTIAL]);
            s.add_proposals(&proposals).unwrap();
            assert_eq!(
                s.approve_proposal(s.version().unwrap(), proposals[0].id, None),
                Err(MemoryError::Credential)
            );
        };
        flagged(
            serde_json::json!({"kind":"rule","text":"Call it with FAKE-TOKEN-0123456789abcdef","scope":{"paths":["src"],"symbols":[]}}),
        );
        flagged(
            serde_json::json!({"kind":"check","command":["cargo","test","--token=abc123"],"text":"Run the tests","scope":{"paths":["src"],"symbols":[]}}),
        );
        // Adjacent argv tokens are scanned together, for warnings and approval alike.
        flagged(
            serde_json::json!({"kind":"check","command":["cargo","test","token:","shortvalue"],"text":"Run the tests","scope":{"paths":["src"],"symbols":[]}}),
        );
        assert_eq!(s.lessons().unwrap().len(), 1);
    }

    #[test]
    fn uuid_evidence_must_cite_a_record_or_already_be_there() {
        let (_dir, s, e) = fixture();
        let mut l = s.lessons().unwrap().remove(0);
        let save = |l: &Lesson| s.save_lesson(s.version().unwrap(), l, Actor::Developer);
        l.evidence = vec!["0123456789abcdef0123456789abcdef".into()];
        assert_eq!(save(&l), Err(MemoryError::Credential));
        l.evidence = vec![Uuid::new_v4().to_string()];
        assert_eq!(save(&l), Err(MemoryError::Credential));
        l.evidence = vec![e.id.to_string()];
        assert_eq!(save(&l), Err(MemoryError::Credential));
        s.record_task(&e).unwrap();
        // An upper-case citation of a known record is the same citation.
        l.evidence = vec![e.id.to_string().to_ascii_uppercase()];
        save(&l).unwrap();
        l.evidence = vec![e.id.to_string()];
        save(&l).unwrap();
        // Once stored, the citation stays valid even after its record is pruned.
        fs::remove_file(s.root.join("tasks").join(format!("{}.json", e.id))).unwrap();
        l.text = "Use pnpm, not npm".into();
        save(&l).unwrap();
    }

    #[test]
    fn pruning_preserves_cited_tasks_and_refuses_oversized_records() {
        let (_dir, s, mut e) = fixture();
        let pinned = e.id;
        s.record_task(&e).unwrap();
        let mut lesson = s.lessons().unwrap().remove(0);
        lesson.evidence.push(pinned.to_string());
        s.save_lesson(s.version().unwrap(), &lesson, Actor::Developer)
            .unwrap();
        e.lesson_ids.clear();
        for _ in 0..TASK_LIMIT {
            e.id = Uuid::new_v4();
            s.record_task(&e).unwrap();
        }
        assert!(s.inspect_evidence(pinned).is_ok());
        assert_eq!(
            fs::read_dir(s.root.join("tasks")).unwrap().count(),
            TASK_LIMIT
        );
        assert!(!s.snapshot_locked().unwrap().task_history_full);
        // Once every kept record is cited, new outcomes are refused and the panel is told.
        // A lesson cites at most 16 records, so the 128 are spread over 8 lessons.
        let records: Vec<String> = fs::read_dir(s.root.join("tasks"))
            .unwrap()
            .map(|f| {
                f.unwrap()
                    .path()
                    .file_stem()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .to_owned()
            })
            .collect();
        for (i, chunk) in records
            .chunks(crate::memory::model::MAX_EVIDENCE)
            .enumerate()
        {
            if i > 0 {
                lesson.id = Uuid::new_v4();
            }
            lesson.evidence = chunk.to_vec();
            s.save_lesson(s.version().unwrap(), &lesson, Actor::Developer)
                .unwrap();
        }
        assert!(s.snapshot_locked().unwrap().task_history_full);
        e.id = Uuid::new_v4();
        assert_eq!(s.record_task(&e), Err(MemoryError::TooMany));
        e.id = Uuid::new_v4();
        e.request = "x".repeat(RECORD_LIMIT);
        assert_eq!(s.record_task(&e), Err(MemoryError::TooLarge));
    }

    #[test]
    fn bounded_excerpt_retains_utf8_and_redacts_secrets() {
        let pre = "界".repeat(1200);
        let (before, after) = hunk(&format!("{pre}old"), &format!("{pre}new"));
        assert!(before.ends_with("old") && after.ends_with("new"));
        assert_eq!(excerpt("password=secret", 64), "[redacted]");
    }
    #[cfg(unix)]
    #[test]
    fn symlinked_evidence_is_denied() {
        let (dir, s, e) = fixture();
        std::os::unix::fs::symlink(dir.path(), s.root.join("tasks")).unwrap();
        assert_eq!(s.record_task(&e), Err(MemoryError::Io));
        assert!(!dir.path().join(format!("{}.json", e.id)).exists());
    }
}
