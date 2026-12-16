//! A record of which memory each Ask turn used, kept so the developer can see it.

use super::store::MemoryStore;
use super::MemoryError;
#[cfg(test)]
use serde_json::json;
#[cfg(test)]
use uuid::Uuid;

const MAX_TURNS: usize = 1000;

/// Writes `turns/<turn_id>.json` through the store's locked path; the newest
/// `MAX_TURNS` files are kept.
pub fn record_turn(
    store: &MemoryStore,
    e: &super::store::learning::Evidence,
) -> Result<(), MemoryError> {
    let bytes = serde_json::to_vec(e).map_err(|_| MemoryError::Io)?;
    store.write_turn(e.id, &bytes, MAX_TURNS)
}

#[cfg(test)]
pub(crate) fn record_capped(
    store: &MemoryStore,
    turn_id: Uuid,
    lesson_ids: &[Uuid],
    brief_version: u64,
    keep: usize,
) -> Result<(), MemoryError> {
    let body = json!({"turnId": turn_id, "briefVersion": brief_version, "lessonIds": lesson_ids});
    let bytes = serde_json::to_vec_pretty(&body).map_err(|_| MemoryError::Io)?;
    store.write_turn(turn_id, &bytes, keep)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::identity;

    fn store() -> (tempfile::TempDir, MemoryStore, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let id = identity::create(dir.path(), "key", None, None).unwrap();
        let store = MemoryStore::open(dir.path(), id).unwrap();
        let turns = dir.path().join("memory").join(id.to_string()).join("turns");
        (dir, store, turns)
    }

    #[test]
    fn records_a_turn_and_prunes_the_oldest() {
        let (_dir, store, turns) = store();
        let lesson = Uuid::new_v4();
        let first = Uuid::new_v4();
        record_capped(&store, first, &[lesson], 7, 2).unwrap();
        let read: serde_json::Value =
            serde_json::from_slice(&std::fs::read(turns.join(format!("{first}.json"))).unwrap())
                .unwrap();
        assert_eq!(read["briefVersion"], 7);
        assert_eq!(read["lessonIds"][0], lesson.to_string());
        std::thread::sleep(std::time::Duration::from_millis(20));
        for _ in 0..2 {
            record_capped(&store, Uuid::new_v4(), &[], 7, 2).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(std::fs::read_dir(&turns).unwrap().count(), 2);
        assert!(!turns.join(format!("{first}.json")).exists());
    }
}
