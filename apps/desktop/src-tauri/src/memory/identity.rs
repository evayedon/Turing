//! Ties memory to the Git project (root commit and folder name), not the folder.
//! A workspace is only bound after the developer confirms; `resolve` never binds.

use super::store::{guard, MemoryStore};
use super::MemoryError;
use crate::agent::checkpoint::atomic_write;
use crate::drafts::private_dir;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;
use std::{fs, io};
use uuid::Uuid;

type Result<T> = std::result::Result<T, MemoryError>;

const FILE: &str = "bindings.json";
const MAX_BINDINGS_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectIdentity {
    pub root_commit: String,
    pub name: String,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Bindings {
    workspaces: BTreeMap<String, Uuid>,
    projects: BTreeMap<Uuid, Option<ProjectIdentity>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolution {
    Bound(Uuid),
    Offer {
        memory_id: Uuid,
        name: String,
        lessons: usize,
        last_used: u64,
    },
    Unbound,
}

fn memory_dir(app_local_data: &Path, id: Uuid) -> PathBuf {
    app_local_data.join("memory").join(id.to_string())
}

fn path(app_local_data: &Path) -> PathBuf {
    app_local_data.join("memory").join(FILE)
}

fn read(app_local_data: &Path) -> Result<Bindings> {
    let file = match fs::File::open(path(app_local_data)) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Bindings::default()),
        Err(_) => return Err(MemoryError::Io),
    };
    let mut bytes = Vec::new();
    file.take(MAX_BINDINGS_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| MemoryError::Io)?;
    if bytes.len() as u64 > MAX_BINDINGS_BYTES {
        return Err(MemoryError::TooLarge);
    }
    serde_json::from_slice(&bytes).map_err(|_| MemoryError::InvalidInput)
}

/// Read-modify-write under the shared memory lock.
fn change<T>(app_local_data: &Path, f: impl FnOnce(&mut Bindings) -> Result<T>) -> Result<T> {
    change_capped(app_local_data, MAX_BINDINGS_BYTES, None, f)
}

/// `new_dir` is made only after the new index passed the size check, and removed
/// again if the write fails, so a refused change leaves no orphan folder.
fn change_capped<T>(
    app_local_data: &Path,
    cap: u64,
    new_dir: Option<&Path>,
    f: impl FnOnce(&mut Bindings) -> Result<T>,
) -> Result<T> {
    private_dir(&app_local_data.join("memory")).map_err(|_| MemoryError::Io)?;
    let _guard = guard();
    let mut bindings = read(app_local_data)?;
    let out = f(&mut bindings)?;
    let bytes = serde_json::to_vec_pretty(&bindings).map_err(|_| MemoryError::Io)?;
    if bytes.len() as u64 > cap {
        return Err(MemoryError::TooLarge);
    }
    if let Some(dir) = new_dir {
        private_dir(dir).map_err(|_| MemoryError::Io)?;
    }
    if atomic_write(&app_local_data.join("memory"), FILE, &bytes).is_err() {
        // The rename may have landed before a later sync failed: keep the folder
        // whenever the index on disk is (or might be) the new one.
        let landed = read(app_local_data).map_or(true, |on_disk| on_disk == bindings);
        if let (Some(dir), false) = (new_dir, landed) {
            let _ = fs::remove_dir_all(dir);
        }
        return Err(MemoryError::Io);
    }
    Ok(out)
}

/// Last use = modification time of the memory's `version` file, which every
/// change rewrites; 0 when the memory has never changed.
fn last_used(app_local_data: &Path, id: Uuid) -> u64 {
    let version = app_local_data
        .join("memory")
        .join(id.to_string())
        .join("version");
    fs::metadata(version)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs())
}

pub fn resolve(
    app_local_data: &Path,
    key: &str,
    identity: Option<&ProjectIdentity>,
) -> Result<Resolution> {
    let bindings = read(app_local_data)?;
    if let Some(id) = bindings.workspaces.get(key) {
        // A binding to a missing memory is a corrupt index, never a silent rebind.
        let exists = bindings.projects.contains_key(id) && memory_dir(app_local_data, *id).is_dir();
        return if exists {
            Ok(Resolution::Bound(*id))
        } else {
            Err(MemoryError::InvalidInput)
        };
    }
    // Without a Git identity a memory belongs to its folder alone.
    let Some(identity) = identity else {
        return Ok(Resolution::Unbound);
    };
    let best = bindings
        .projects
        .iter()
        .filter(|(id, p)| p.as_ref() == Some(identity) && memory_dir(app_local_data, **id).is_dir())
        .map(|(id, _)| (last_used(app_local_data, *id), *id))
        .max();
    let Some((last_used, memory_id)) = best else {
        return Ok(Resolution::Unbound);
    };
    let lessons = MemoryStore::open(app_local_data, memory_id)?
        .lessons()?
        .len();
    Ok(Resolution::Offer {
        memory_id,
        name: identity.name.clone(),
        lessons,
        last_used,
    })
}

/// `expected` is the workspace's binding as the caller last resolved it (`None` =
/// unbound); a different current binding is a `Conflict` and nothing is written.
pub fn bind(
    app_local_data: &Path,
    key: &str,
    memory_id: Uuid,
    expected: Option<Uuid>,
) -> Result<()> {
    change(app_local_data, |b| {
        if b.workspaces.get(key).copied() != expected {
            return Err(MemoryError::Conflict);
        }
        if !b.projects.contains_key(&memory_id) {
            return Err(MemoryError::NotFound);
        }
        if !memory_dir(app_local_data, memory_id).is_dir() {
            return Err(MemoryError::InvalidInput);
        }
        b.workspaces.insert(key.to_owned(), memory_id);
        Ok(())
    })
}

pub fn create(
    app_local_data: &Path,
    key: &str,
    identity: Option<ProjectIdentity>,
    expected: Option<Uuid>,
) -> Result<Uuid> {
    create_capped(app_local_data, key, identity, expected, MAX_BINDINGS_BYTES)
}

fn create_capped(
    app_local_data: &Path,
    key: &str,
    identity: Option<ProjectIdentity>,
    expected: Option<Uuid>,
    cap: u64,
) -> Result<Uuid> {
    let id = Uuid::new_v4();
    let dir = memory_dir(app_local_data, id);
    change_capped(app_local_data, cap, Some(&dir), |b| {
        if b.workspaces.get(key).copied() != expected {
            return Err(MemoryError::Conflict);
        }
        b.projects.insert(id, identity);
        b.workspaces.insert(key.to_owned(), id);
        Ok(id)
    })
}

pub fn unbind(app_local_data: &Path, key: &str) -> Result<()> {
    change(app_local_data, |b| {
        b.workspaces.remove(key);
        Ok(())
    })
}

pub fn bound_folders(app_local_data: &Path, memory_id: Uuid) -> Result<usize> {
    Ok(read(app_local_data)?
        .workspaces
        .values()
        .filter(|id| **id == memory_id)
        .count())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(c: &str, n: &str) -> ProjectIdentity {
        ProjectIdentity {
            root_commit: c.into(),
            name: n.into(),
        }
    }

    #[test]
    fn a_clone_of_the_same_repository_is_offered_the_memory() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let m = create(p, "A", Some(id("c1", "turing")), None).unwrap();
        let r = resolve(p, "B", Some(&id("c1", "turing"))).unwrap();
        assert!(matches!(r, Resolution::Offer { memory_id, lessons: 0, .. } if memory_id == m));
        bind(p, "B", m, None).unwrap();
        assert_eq!(
            resolve(p, "B", Some(&id("c1", "turing"))).unwrap(),
            Resolution::Bound(m)
        );
    }

    #[test]
    fn a_different_repository_is_never_offered_it() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        create(p, "A", Some(id("c1", "turing")), None).unwrap();
        for other in [id("c2", "turing"), id("c1", "other")] {
            assert_eq!(resolve(p, "B", Some(&other)).unwrap(), Resolution::Unbound);
        }
    }

    #[test]
    fn a_workspace_without_identity_is_tied_to_its_folder() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        create(p, "A", None, None).unwrap();
        assert_eq!(resolve(p, "B", None).unwrap(), Resolution::Unbound);
    }

    #[test]
    fn unbinding_keeps_the_memory_for_other_folders() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let m = create(p, "A", None, None).unwrap();
        bind(p, "B", m, None).unwrap();
        assert_eq!(bound_folders(p, m).unwrap(), 2);
        unbind(p, "A").unwrap();
        assert_eq!(resolve(p, "B", None).unwrap(), Resolution::Bound(m));
        assert_eq!(bound_folders(p, m).unwrap(), 1);
    }

    #[test]
    fn corrupt_bindings_and_unknown_memories_are_errors() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        assert_eq!(
            bind(p, "A", Uuid::new_v4(), None),
            Err(MemoryError::NotFound)
        );
        fs::write(path(p), "{ nope").unwrap();
        assert_eq!(resolve(p, "A", None), Err(MemoryError::InvalidInput));
    }

    #[test]
    fn stale_create_and_bind_conflict_without_writing() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let a = create(p, "W", None, None).unwrap();
        assert_eq!(create(p, "W", None, None), Err(MemoryError::Conflict));
        assert_eq!(resolve(p, "W", None).unwrap(), Resolution::Bound(a));
        let other = create(p, "X", None, None).unwrap();
        assert_eq!(bind(p, "W", other, None), Err(MemoryError::Conflict));
        bind(p, "W", other, Some(a)).unwrap();
        assert_eq!(bind(p, "W", a, Some(a)), Err(MemoryError::Conflict));
        assert_eq!(resolve(p, "W", None).unwrap(), Resolution::Bound(other));
        // Two memories plus bindings.json: the stale create made no folder.
        assert_eq!(fs::read_dir(p.join("memory")).unwrap().count(), 3);
    }

    #[test]
    fn the_index_is_size_capped_on_read_and_write() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let a = create(p, "A", None, None).unwrap();
        let before = fs::read(path(p)).unwrap();
        let grow = |b: &mut Bindings| {
            b.workspaces.insert("B".into(), a);
            Ok(())
        };
        assert_eq!(
            change_capped(p, before.len() as u64, None, grow),
            Err(MemoryError::TooLarge)
        );
        assert_eq!(fs::read(path(p)).unwrap(), before);
        fs::write(path(p), vec![b' '; MAX_BINDINGS_BYTES as usize + 1]).unwrap();
        assert_eq!(resolve(p, "A", None), Err(MemoryError::TooLarge));
    }

    #[test]
    fn a_dangling_binding_is_corrupt_not_bound() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let m = create(p, "A", None, None).unwrap();
        fs::remove_dir_all(memory_dir(p, m)).unwrap();
        assert_eq!(resolve(p, "A", None), Err(MemoryError::InvalidInput));
        let ghost = Uuid::new_v4();
        fs::write(
            path(p),
            format!(r#"{{"workspaces":{{"A":"{ghost}"}},"projects":{{}}}}"#),
        )
        .unwrap();
        assert_eq!(resolve(p, "A", None), Err(MemoryError::InvalidInput));
    }

    #[test]
    fn a_refused_create_leaves_no_folder_and_a_dangling_bind_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let a = create(p, "A", None, None).unwrap();
        let bytes = fs::read(path(p)).unwrap();
        let listing = || {
            let mut v: Vec<_> = fs::read_dir(p.join("memory"))
                .unwrap()
                .map(|e| e.unwrap().file_name())
                .collect();
            v.sort();
            v
        };
        let before = listing();
        let r = create_capped(p, "B", None, None, bytes.len() as u64);
        assert_eq!(r, Err(MemoryError::TooLarge));
        assert_eq!(fs::read(path(p)).unwrap(), bytes);
        assert_eq!(listing(), before);

        let gone = create(p, "C", None, None).unwrap();
        fs::remove_dir_all(memory_dir(p, gone)).unwrap();
        assert_eq!(bind(p, "A", gone, Some(a)), Err(MemoryError::InvalidInput));
        assert_eq!(resolve(p, "A", None).unwrap(), Resolution::Bound(a));
    }
}
