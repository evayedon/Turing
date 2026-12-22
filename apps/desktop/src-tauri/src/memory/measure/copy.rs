//! Recreates a recorded start in a disposable copy under app data. The developer's working
//! tree is only read (`clone --shared` reads its object store and writes into the copy), and
//! every untracked path fails closed before anything is written.
use crate::agent::task::start::{Start, UntrackedFile};
use crate::drafts::private_dir;
use crate::git::git_command;
use cap_std::{ambient_authority, fs::Dir};
use std::{
    fs,
    io::Write,
    path::{Component, Path},
    process::{Command, Stdio},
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

/// Runs git in the copy with no global or system config (filters, submodule recursion, hooks).
fn hardened(root: &Path, args: &[&str]) -> Command {
    let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
    let mut command = git_command(root, args);
    command
        .env("GIT_CONFIG_GLOBAL", null)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_LFS_SKIP_SMUDGE", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

fn succeeded(command: &mut Command) -> Result<(), CopyError> {
    match command.status() {
        Ok(status) if status.success() => Ok(()),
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
    // Run from `replays/` so the developer's repo config is not read; paths stay OsStr.
    // Only the clone needs the file protocol.
    succeeded(
        hardened(
            &parent,
            &[
                "-c",
                "core.hooksPath=",
                "-c",
                "protocol.file.allow=always",
                "clone",
                "--shared",
                "--no-checkout",
                "--quiet",
                "--template=",
                "--",
            ],
        )
        .arg(source_root)
        .arg(copy),
    )?;
    succeeded(&mut hardened(
        copy,
        &[
            "-c",
            "core.hooksPath=",
            "-c",
            "submodule.recurse=false",
            "checkout",
            "--detach",
            "--quiet",
            head,
            "--",
        ],
    ))?;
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
    let mut child = hardened(
        copy,
        &[
            "-c",
            "core.hooksPath=",
            "-c",
            "submodule.recurse=false",
            "apply",
            "--binary",
            "--whitespace=nowarn",
            "-",
        ],
    )
    .stdin(Stdio::piped())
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

/// Names that are, or on some filesystem resolve to, git metadata or a device. Applied on
/// every platform so a recorded start behaves the same everywhere.
fn unsafe_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let stem = lower.split('.').next().unwrap_or("").trim_end();
    let device = matches!(stem, "con" | "prn" | "aux" | "nul")
        || ((stem.starts_with("com") || stem.starts_with("lpt"))
            && stem.len() == 4
            && matches!(stem.as_bytes()[3], b'1'..=b'9'));
    let short_git = lower
        .strip_prefix("git~")
        .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()));
    lower == ".git"
        || name.ends_with('.')
        || name.ends_with(' ')
        || name.contains(':')
        || short_git
        || device
}

fn write_untracked(root: &Dir, file: &UntrackedFile) -> Result<(), CopyError> {
    if file.path.is_empty() || file.path.contains('\\') {
        return Err(CopyError::UnsafePath);
    }
    let mut names = Vec::new();
    for component in Path::new(&file.path).components() {
        match component {
            Component::Normal(name) => match name.to_str() {
                Some(name) if !unsafe_name(name) => names.push(name),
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

/// At app start: removes the checkpoints of replays an exit or crash cut short, then the
/// copies. A checkpoint is a replay's only when its root is a `replays/replay-*` copy here.
pub(crate) fn clear_leftovers(app_data: &Path) {
    let replays = app_data.join("replays");
    for (task_id, root) in crate::agent::checkpoint::display_roots(app_data) {
        let root = Path::new(&root);
        let replay = root.parent() == Some(replays.as_path())
            && root
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("replay-"));
        if replay {
            // Grants are revoked first; the copy is still there to revoke them on.
            let _ = crate::agent::checkpoint::discard_unreadable(app_data, task_id);
        }
    }
    sweep(app_data);
}

/// Removes copies a crashed run left behind. A symlinked `replays` is left alone.
pub(crate) fn sweep(app_data: &Path) {
    let replays = app_data.join("replays");
    if !fs::symlink_metadata(&replays).is_ok_and(|m| m.is_dir()) {
        return;
    }
    let Ok(entries) = fs::read_dir(&replays) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_name().to_string_lossy().starts_with("replay-") {
            let path = entry.path();
            let _ = fs::remove_dir_all(&path).or_else(|_| fs::remove_file(&path));
        }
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
    fn clearing_leftovers_removes_copies_and_only_replay_checkpoints() {
        use crate::agent::checkpoint::Checkpoint;
        let data = tempfile::tempdir().unwrap();
        let copy = data.path().join("replays/replay-old");
        fs::create_dir_all(&copy).unwrap();
        let checkpoint = |root: &Path| {
            let id = uuid::Uuid::new_v4();
            let root = root.to_string_lossy().into_owned();
            Checkpoint::create(data.path(), id, "i".into(), root).unwrap();
            data.path().join("agent-checkpoints").join(id.to_string())
        };
        let orphan = checkpoint(&copy);
        let kept = [
            checkpoint(&data.path().join("project")),
            checkpoint(&data.path().join("replays/other")),
            checkpoint(&data.path().join("elsewhere/replay-x")),
        ];
        clear_leftovers(data.path());
        assert!(!copy.exists());
        assert!(!orphan.exists());
        for dir in kept {
            assert!(dir.exists(), "{dir:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn clearing_leftovers_does_not_follow_a_symlinked_checkpoint() {
        use crate::agent::checkpoint::Checkpoint;
        let data = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let id = uuid::Uuid::new_v4();
        let root = data.path().join("replays/replay-old");
        Checkpoint::create(outside.path(), id, "i".into(), root.display().to_string()).unwrap();
        fs::create_dir(data.path().join("agent-checkpoints")).unwrap();
        let target = outside
            .path()
            .join("agent-checkpoints")
            .join(id.to_string());
        std::os::unix::fs::symlink(
            &target,
            data.path().join("agent-checkpoints").join(id.to_string()),
        )
        .unwrap();
        clear_leftovers(data.path());
        assert!(target.join("manifest.json").exists());
    }

    #[cfg(unix)]
    #[test]
    fn sweep_ignores_a_symlinked_replays_dir() {
        let data = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::create_dir(outside.path().join("replay-keep")).unwrap();
        std::os::unix::fs::symlink(outside.path(), data.path().join("replays")).unwrap();
        sweep(data.path());
        assert!(outside.path().join("replay-keep").exists());
    }

    #[test]
    fn sweep_only_removes_replay_entries() {
        let data = tempfile::tempdir().unwrap();
        fs::create_dir_all(data.path().join("replays/other")).unwrap();
        sweep(data.path());
        assert!(data.path().join("replays/other").exists());
    }

    #[test]
    fn aliases_of_git_and_devices_are_unsafe_names() {
        for bad in [
            ".git",
            ".GIT",
            ".git.",
            ".git ",
            "GIT~1",
            "git~2",
            "a:b",
            ".git::$INDEX_ALLOCATION",
            "CON",
            "nul.txt",
            "Com1",
            "lpt9.log",
            "aux ",
            "x.",
        ] {
            assert!(unsafe_name(bad), "{bad}");
        }
        for ok in ["a.txt", ".gitignore", "git", "com10", "console", "src"] {
            assert!(!unsafe_name(ok), "{ok}");
        }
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
