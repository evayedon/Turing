//! Recreates a recorded start in a disposable copy under app data. The developer's working
//! tree is only read (`clone --shared` reads its object store and writes into the copy), and
//! every untracked path fails closed before anything is written.
// Task 4 (the replay run) is the first non-test caller.
#![allow(dead_code)]
use crate::agent::task::start::{Start, UntrackedFile};
use crate::drafts::private_dir;
use crate::git::{git_command, run_git};
use cap_std::{ambient_authority, fs::Dir};
use std::{
    fs,
    io::Write,
    path::{Component, Path},
    process::Stdio,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CopyError {
    NotReplayable,
    Git,
    UnsafePath,
    Io,
}

/// A temporary checkout, removed when dropped.
#[derive(Debug)]
pub(crate) struct ReplayCopy {
    dir: tempfile::TempDir,
}

impl ReplayCopy {
    pub(crate) fn path(&self) -> &Path {
        self.dir.path()
    }
}

const GIT_SAFE: [&str; 4] = ["-c", "core.hooksPath=", "-c", "protocol.file.allow=always"];

fn git_ok(root: &Path, args: &[&str]) -> Result<(), CopyError> {
    let full: Vec<&str> = GIT_SAFE.iter().chain(args).copied().collect();
    match run_git(root, &full) {
        Ok(output) if output.status.success() => Ok(()),
        _ => Err(CopyError::Git),
    }
}

pub(crate) fn recreate(
    app_data: &Path,
    source_root: &Path,
    start: &Start,
) -> Result<ReplayCopy, CopyError> {
    let Start::Replayable {
        head,
        patch,
        untracked,
    } = start
    else {
        return Err(CopyError::NotReplayable);
    };
    // The head becomes a git argument; only a commit id is acceptable.
    if head.is_empty() || !head.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(CopyError::Git);
    }
    let parent = app_data.join("replays");
    private_dir(&parent).map_err(|_| CopyError::Io)?;
    let dir = tempfile::Builder::new()
        .prefix("replay-")
        .tempdir_in(&parent)
        .map_err(|_| CopyError::Io)?;
    let copy = dir.path();
    let (source, target) = (source_root.to_string_lossy(), copy.to_string_lossy());
    git_ok(
        source_root,
        &[
            "clone",
            "--shared",
            "--no-checkout",
            "--quiet",
            &source,
            &target,
        ],
    )?;
    git_ok(copy, &["checkout", "--detach", "--quiet", head, "--"])?;
    if !patch.is_empty() {
        apply(copy, patch)?;
    }
    let root = Dir::open_ambient_dir(copy, ambient_authority()).map_err(|_| CopyError::Io)?;
    for file in untracked {
        write_untracked(&root, file)?;
    }
    Ok(ReplayCopy { dir })
}

fn apply(copy: &Path, patch: &str) -> Result<(), CopyError> {
    let mut child = git_command(
        copy,
        &[
            "-c",
            "core.hooksPath=",
            "apply",
            "--binary",
            "--whitespace=nowarn",
            "-",
        ],
    )
    .stdin(Stdio::piped())
    .stdout(Stdio::null())
    .stderr(Stdio::null())
    .spawn()
    .map_err(|_| CopyError::Git)?;
    let written = child
        .stdin
        .take()
        .map(|mut stdin| stdin.write_all(patch.as_bytes()));
    // Reap the child whether or not the write worked.
    let status = child.wait();
    match (written, status) {
        (Some(Ok(())), Ok(status)) if status.success() => Ok(()),
        _ => Err(CopyError::Git),
    }
}

fn write_untracked(root: &Dir, file: &UntrackedFile) -> Result<(), CopyError> {
    if file.path.is_empty() || file.path.contains('\\') {
        return Err(CopyError::UnsafePath);
    }
    let mut names = Vec::new();
    for component in Path::new(&file.path).components() {
        match component {
            Component::Normal(name) => match name.to_str() {
                Some(name) if !name.eq_ignore_ascii_case(".git") => names.push(name),
                _ => return Err(CopyError::UnsafePath),
            },
            _ => return Err(CopyError::UnsafePath),
        }
    }
    let Some((leaf, parents)) = names.split_last() else {
        return Err(CopyError::UnsafePath);
    };
    let mut dir = root.try_clone().map_err(|_| CopyError::Io)?;
    for name in parents {
        match dir.symlink_metadata(name) {
            Ok(meta) if meta.is_dir() => (),
            Ok(_) => return Err(CopyError::UnsafePath),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                dir.create_dir(name).map_err(|_| CopyError::Io)?;
            }
            Err(_) => return Err(CopyError::Io),
        }
        dir = dir.open_dir(name).map_err(|_| CopyError::UnsafePath)?;
    }
    let mut out = dir
        .open_with(
            leaf,
            cap_std::fs::OpenOptions::new().write(true).create_new(true),
        )
        .map_err(|_| CopyError::UnsafePath)?;
    out.write_all(file.content.as_bytes())
        .map_err(|_| CopyError::Io)
}

/// Removes copies a crashed run left behind.
pub(crate) fn sweep(app_data: &Path) {
    let Ok(entries) = fs::read_dir(app_data.join("replays")) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let _ = fs::remove_dir_all(&path).or_else(|_| fs::remove_file(&path));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::task::start::NotReplayable;
    use std::process::Command;

    fn git(root: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(root)
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    /// Source repo with one commit; returns (dir, head).
    fn source() -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().unwrap();
        git(dir.path(), &["init", "-q"]);
        fs::write(dir.path().join("a.txt"), "one\n").unwrap();
        git(dir.path(), &["add", "."]);
        git(dir.path(), &["commit", "-q", "-m", "init"]);
        let head = git(dir.path(), &["rev-parse", "HEAD"]).trim().to_string();
        (dir, head)
    }

    fn start(head: &str, patch: &str, untracked: &[(&str, &str)]) -> Start {
        Start::Replayable {
            head: head.into(),
            patch: patch.into(),
            untracked: untracked
                .iter()
                .map(|(path, content)| UntrackedFile {
                    path: (*path).into(),
                    content: (*content).into(),
                })
                .collect(),
        }
    }

    const PATCH: &str =
        "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1 +1 @@\n-one\n+two\n";

    #[test]
    fn recreates_head_patch_and_untracked() {
        let (src, head) = source();
        let data = tempfile::tempdir().unwrap();
        let s = start(&head, PATCH, &[("dir/new.txt", "hello")]);
        let copy = recreate(data.path(), src.path(), &s).unwrap();
        assert_eq!(
            fs::read_to_string(copy.path().join("a.txt")).unwrap(),
            "two\n"
        );
        assert_eq!(
            fs::read_to_string(copy.path().join("dir/new.txt")).unwrap(),
            "hello"
        );
        assert_eq!(git(copy.path(), &["rev-parse", "HEAD"]).trim(), head);
    }

    #[test]
    fn source_is_untouched() {
        let (src, head) = source();
        let data = tempfile::tempdir().unwrap();
        let mtime = || {
            fs::metadata(src.path().join("a.txt"))
                .unwrap()
                .modified()
                .unwrap()
        };
        let (status, time) = (git(src.path(), &["status", "--porcelain"]), mtime());
        let _copy = recreate(data.path(), src.path(), &start(&head, PATCH, &[("n", "x")])).unwrap();
        assert_eq!(git(src.path(), &["status", "--porcelain"]), status);
        assert_eq!(mtime(), time);
        assert_eq!(
            fs::read_to_string(src.path().join("a.txt")).unwrap(),
            "one\n"
        );
    }

    #[test]
    fn copy_is_removed_on_drop() {
        let (src, head) = source();
        let data = tempfile::tempdir().unwrap();
        let copy = recreate(data.path(), src.path(), &start(&head, "", &[])).unwrap();
        let path = copy.path().to_path_buf();
        assert!(path.exists());
        drop(copy);
        assert!(!path.exists());
    }

    #[test]
    fn untracked_path_escape_is_refused() {
        let (src, head) = source();
        let data = tempfile::tempdir().unwrap();
        for bad in [
            "../x",
            "/etc/x",
            ".git/hooks/pre-commit",
            "",
            "a/../../x",
            "C:\\x",
        ] {
            let result = recreate(data.path(), src.path(), &start(&head, "", &[(bad, "x")]));
            assert_eq!(result.unwrap_err(), CopyError::UnsafePath, "{bad}");
        }
        assert!(!data.path().join("x").exists());
        // Nothing survives a refusal.
        assert_eq!(
            fs::read_dir(data.path().join("replays")).unwrap().count(),
            0
        );
    }

    #[cfg(unix)]
    #[test]
    fn untracked_path_through_a_symlink_is_refused() {
        let (src, head) = source();
        let data = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), src.path().join("link")).unwrap();
        git(src.path(), &["add", "link"]);
        let patch = git(src.path(), &["diff", "--cached", "--binary"]);
        let s = start(&head, &patch, &[("link/x", "x")]);
        let result = recreate(data.path(), src.path(), &s);
        assert_eq!(result.unwrap_err(), CopyError::UnsafePath);
        assert!(!outside.path().join("x").exists());
    }

    #[test]
    fn sweep_removes_leftovers() {
        let data = tempfile::tempdir().unwrap();
        let old = data.path().join("replays/replay-old");
        fs::create_dir_all(old.join("sub")).unwrap();
        sweep(data.path());
        assert!(!old.exists());
    }

    #[test]
    fn not_replayable_start_is_refused() {
        let (src, _) = source();
        let data = tempfile::tempdir().unwrap();
        let s = Start::NotReplayable {
            reason: NotReplayable::NoGit,
        };
        assert_eq!(
            recreate(data.path(), src.path(), &s).unwrap_err(),
            CopyError::NotReplayable
        );
    }

    #[test]
    fn non_hex_head_is_refused() {
        let (src, _) = source();
        let data = tempfile::tempdir().unwrap();
        let s = start("--orphan", "", &[]);
        assert_eq!(
            recreate(data.path(), src.path(), &s).unwrap_err(),
            CopyError::Git
        );
    }
}
