//! OS isolation for agent verification. Unsupported hosts report unavailability
//! so the caller can require a separate approval for an unsandboxed run.

#[cfg(target_os = "macos")]
mod macos;

#[cfg(windows)]
pub(super) mod windows;

#[cfg(target_os = "linux")]
mod linux;

#[cfg(target_os = "linux")]
use linux as platform;
#[cfg(target_os = "macos")]
use macos as platform;

use std::{collections::BTreeSet, io, path::Path, process::Command};
use uuid::Uuid;

pub(crate) struct TaskGrants<'a> {
    pub task_id: Uuid,
    pub record: &'a mut dyn FnMut(&Path) -> io::Result<()>,
}

pub(crate) fn revoke_grants(task: Uuid, grants: &[String]) -> io::Result<()> {
    #[cfg(windows)]
    return windows::revoke(task, grants);
    #[cfg(not(windows))]
    {
        let _ = (task, grants);
        Ok(())
    }
}

/// Node resolves the real path of every script and module by stat'ing each ancestor
/// directory, and an AppContainer cannot stat the drive root or the user profile. Node-family
/// programs therefore run unsandboxed on Windows, after the per-run unsandboxed approval.
pub(crate) const WINDOWS_NODE_UNSANDBOXED: &str = "Node cannot run in the Windows sandbox";

const NODE_FAMILY: &[&str] = &[
    "node", "npm", "npx", "pnpm", "pnpx", "yarn", "corepack", "bun", "bunx", "deno",
];

/// Matches the program's basename, case-insensitively, with or without a Windows shim suffix.
fn node_family(program: &Path) -> bool {
    let Some(name) = program
        .to_str()
        .and_then(|path| path.rsplit(['/', '\\']).next())
    else {
        return false;
    };
    let name = name.to_ascii_lowercase();
    let name = [".exe", ".cmd", ".ps1"]
        .iter()
        .find_map(|suffix| name.strip_suffix(suffix))
        .unwrap_or(&name);
    NODE_FAMILY.contains(&name)
}

/// The one decision on whether a verification `program` runs sandboxed on this machine.
pub(crate) fn detect_for_program(
    cwd: &cap_std::fs::Dir,
    workspace: &Path,
    temp: &Path,
    home: Option<&Path>,
    program: &Path,
    network: bool,
    grants: TaskGrants<'_>,
) -> Availability {
    if cfg!(windows) && node_family(program) {
        return Availability::Unavailable(WINDOWS_NODE_UNSANDBOXED);
    }
    Sandbox::detect(cwd, workspace, temp, home, program, network, grants)
}

/// What a long-lived MCP server may touch. Its data directory takes the place a workspace has
/// in a test run: working directory and, with `temp`, the only writable place. The network is
/// always on.
pub(crate) struct ServerProfile<'a> {
    pub data: &'a Path,
    pub temp: &'a Path,
    pub workspace: Option<WorkspaceGrant<'a>>,
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) struct WorkspaceGrant<'a> {
    pub root: &'a Path,
    pub directory: &'a cap_std::fs::Dir,
    pub access: crate::mcp::store::WorkspaceAccess,
    pub use_as_cwd: bool,
}

pub(crate) fn workspace_grant_support() -> Result<(), &'static str> {
    #[cfg(target_os = "macos")]
    return Ok(());
    #[cfg(target_os = "linux")]
    return Err("Linux sandboxes cannot keep secret files hidden from a server");
    #[cfg(windows)]
    return Err("Windows permissions cannot keep secret files hidden from a server");
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    Err("MCP workspace grants are unavailable on this platform")
}

/// The AppContainer could not be set up for this server (for example, a link inside its data
/// directory), so it would start unsandboxed only after approval.
#[cfg(windows)]
pub(crate) const WINDOWS_SERVER_UNAVAILABLE: &str =
    "AppContainer could not isolate this server's data directory";

/// Why a server whose sandbox works here still has no confirmed sandboxed start: it rejected
/// `--version`, and its own command did not exit cleanly with input closed. Distinct from the
/// sandbox being unavailable, so the start approval can say so truthfully.
pub(crate) const SERVER_UNCONFIRMED: &str = "Turing could not confirm this server runs in the sandbox: it rejected --version and its server command did not exit cleanly with input closed";

/// Why a server cannot run sandboxed when the sandbox itself failed here: it could not run
/// even a basic system program (macOS, Linux) or start the server's process (Windows).
pub(crate) const SANDBOX_FAILED: &str =
    "The sandbox failed on this computer, so no server can run in it right now";

/// Programs that run wherever the sandbox works, to tell a failing host sandbox from a server
/// that did not confirm.
#[cfg(any(target_os = "macos", target_os = "linux"))]
const CONTROL_PROGRAMS: [&str; 2] = ["/usr/bin/true", "/bin/true"];

/// The reason for a server that failed both probes: [`SANDBOX_FAILED`] when the first
/// existing control program also fails to `run` under the same sandbox, otherwise
/// [`SERVER_UNCONFIRMED`].
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn unconfirmed_reason(controls: &[&str], run: impl FnOnce(&Path) -> bool) -> &'static str {
    match controls.iter().map(Path::new).find(|path| path.is_file()) {
        Some(control) if !run(control) => SANDBOX_FAILED,
        _ => SERVER_UNCONFIRMED,
    }
}

/// Private download caches inside a server's data directory, since the shared ones are
/// read-only to it. `CARGO_HOME` and `RUSTUP_HOME` stay put: they hold read-only toolchains.
pub(crate) fn server_cache_env(data: &Path) -> Vec<(&'static str, PathBuf)> {
    let cache = data.join("cache");
    let mut env: Vec<_> = [
        ("npm_config_cache", "npm"),
        ("npm_config_store_dir", "pnpm-store"),
        ("PNPM_HOME", "pnpm"),
        ("PIP_CACHE_DIR", "pip"),
        ("UV_CACHE_DIR", "uv"),
        ("GOMODCACHE", "go-mod"),
        ("GOCACHE", "go-build"),
    ]
    .into_iter()
    .map(|(name, dir)| (name, cache.join(dir)))
    .collect();
    env.push(("XDG_CACHE_HOME", cache));
    env
}

/// The one decision on whether a server `program` runs sandboxed. The v0.3 `--version`
/// self-check runs first; a program that rejects `--version` passes if it runs `args` (its
/// own server command) to a clean exit with stdin closed. On Windows, Node-family programs are
/// refused before any grant, as [`detect_for_program`] does.
pub(crate) fn detect_for_server(
    profile: &ServerProfile,
    home: Option<&Path>,
    program: &Path,
    args: &[String],
    grants: TaskGrants<'_>,
) -> Availability {
    if profile.workspace.is_some() {
        if let Err(reason) = workspace_grant_support() {
            return Availability::Unavailable(reason);
        }
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        let _ = (grants.task_id, grants.record);
        let (data, temp) = (profile.data, profile.temp);
        if let Some(reason) = data
            .canonicalize()
            .ok()
            .and_then(|root| repository_outside(&root))
            .or_else(|| layout_refusal(data, temp))
        {
            return Availability::Unavailable(reason);
        }
        let Ok(cwd) = cap_std::fs::Dir::open_ambient_dir(data, cap_std::ambient_authority()) else {
            return Availability::Unavailable(platform::UNAVAILABLE);
        };
        let policies = |program: &Path| -> Vec<platform::Policy> {
            #[cfg(target_os = "macos")]
            return platform::server_policies(profile, home, program).collect();
            #[cfg(target_os = "linux")]
            return platform::server_policies(data, temp, home, program).collect();
        };
        let cwd = profile
            .workspace
            .as_ref()
            .filter(|grant| grant.use_as_cwd)
            .map_or(&cwd, |grant| grant.directory);
        let check = |program: &Path, args: &[String]| {
            policies(program).into_iter().find_map(|policy| {
                Sandbox::self_check(policy, cwd, data, temp, program, true, args)
            })
        };
        if policies(program).is_empty() {
            return Availability::Unavailable(platform::UNAVAILABLE);
        }
        match check(program, &["--version".to_owned()]).or_else(|| check(program, args)) {
            Some(sandbox) => Availability::Available(sandbox),
            None => Availability::Unavailable(unconfirmed_reason(&CONTROL_PROGRAMS, |control| {
                check(control, &[]).is_some()
            })),
        }
    }
    #[cfg(windows)]
    {
        if node_family(program) {
            return Availability::Unavailable(WINDOWS_NODE_UNSANDBOXED);
        }
        let Ok(policy) =
            windows::Policy::for_server(grants.task_id, profile, home, program, grants.record)
        else {
            return Availability::Unavailable(WINDOWS_SERVER_UNAVAILABLE);
        };
        // Both probes run in the container the start reuses, with the start's environment.
        // `None` when the container could not run the program at all.
        let check = |args: &[String]| -> Option<bool> {
            use std::{sync::atomic::AtomicBool, time::Duration};
            let mut command = Command::new(program);
            command.args(args);
            super::session::server_env(&mut command, profile, &[], |key| std::env::var_os(key))
                .ok()?;
            let child = policy.spawn(&command).ok()?;
            super::process::supervise_container(
                child,
                &super::Progress::new(None),
                &AtomicBool::new(false),
                Duration::from_secs(20),
            )
            .ok()
            // A run that timed out still ran: that is the server's doing.
            .map(|status| status.is_some_and(|status| status.success()))
        };
        let version = check(&["--version".to_owned()]);
        let own = if version == Some(true) {
            None
        } else {
            check(args)
        };
        match (version, own) {
            (Some(true), _) | (_, Some(true)) => Availability::Available(Sandbox { policy }),
            (None, None) => Availability::Unavailable(SANDBOX_FAILED),
            _ => Availability::Unavailable(SERVER_UNCONFIRMED),
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        let _ = (profile, home, program, args, grants);
        Availability::Unavailable("Server isolation is unavailable on this platform")
    }
}

/// What [`detect_for_server`] will decide, without running anything.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn preview_for_server(
    profile: &ServerProfile,
    home: Option<&Path>,
    program: &Path,
) -> Result<&'static str, &'static str> {
    if profile.workspace.is_some() {
        workspace_grant_support()?;
        #[cfg(target_os = "macos")]
        if platform::server_policies(profile, home, program)
            .next()
            .is_none()
        {
            return Err(platform::UNAVAILABLE);
        }
    }
    #[cfg(windows)]
    {
        let _ = (profile, home);
        if node_family(program) {
            Err(WINDOWS_NODE_UNSANDBOXED)
        } else {
            Ok("Windows AppContainer")
        }
    }
    #[cfg(not(windows))]
    preview_for_program(profile.data, profile.temp, home, program, true)
}

use super::ExecutionError;
#[cfg(any(target_os = "macos", target_os = "linux"))]
use super::{baseline_env, process, Progress};
use std::path::PathBuf;

/// A path-based sandbox cannot protect more paths than this without slowing every run.
#[cfg(any(target_os = "macos", target_os = "linux"))]
const MAX_PROTECTED_PATHS: usize = 1000;

/// Names that hold Git metadata or hook definitions which later run unsandboxed: Git
/// itself, husky, a `.githooks` directory, lefthook and pre-commit configuration.
/// Matched case-insensitively, at any depth of the workspace.
fn protected_name(name: &std::ffi::OsStr) -> bool {
    let Some(name) = name.to_str() else {
        return false;
    };
    let name = name.to_ascii_lowercase();
    let lefthook = ["", "."].iter().any(|dot| {
        ["", "-local"].iter().any(|local| {
            LEFTHOOK_EXTENSIONS
                .iter()
                .any(|ext| name == format!("{dot}lefthook{local}{ext}"))
        })
    });
    lefthook
        || name == ".huskyrc"
        || name.starts_with(".huskyrc.")
        || name.starts_with("husky.config.")
        || [
            ".git",
            ".husky",
            ".githooks",
            ".pre-commit-config.yaml",
            ".pre-commit-config.yml",
        ]
        .contains(&name.as_str())
}

const LEFTHOOK_EXTENSIONS: [&str; 4] = [".yml", ".yaml", ".json", ".toml"];

/// Third-party code, whose secret-like names are library modules (`credentials.js`), not the
/// developer's secrets; hiding them would break tests that import them.
const DEPENDENCY_DIRS: &[&str] = &["node_modules", ".venv", "vendor"];

fn in_dependency(workspace: &Path, directory: &Path) -> bool {
    directory.strip_prefix(workspace).is_ok_and(|rest| {
        rest.components().any(|part| {
            DEPENDENCY_DIRS
                .iter()
                .any(|dir| part.as_os_str().eq_ignore_ascii_case(dir))
        })
    })
}

/// Workspace entries a sandboxed test must not read, so their contents cannot reach the model
/// through test output: the secret names the agent's reads and Ask retrieval refuse (a secret
/// directory as a whole) and each repository's Git config, which can hold credentials.
fn secret_entry(parent: Option<&std::ffi::OsStr>, name: &std::ffi::OsStr, is_dir: bool) -> bool {
    use crate::workspace::ask::{secret_config, secret_directory, secret_name};
    let name = name.to_string_lossy();
    if is_dir {
        return secret_directory(&name);
    }
    let parent = parent.map(std::ffi::OsStr::to_string_lossy);
    secret_name(&name)
        || parent.is_some_and(|parent| {
            secret_config(&parent, &name)
                || (parent.eq_ignore_ascii_case(".git")
                    && ["config", "config.worktree"]
                        .iter()
                        .any(|config| name.eq_ignore_ascii_case(config)))
        })
}

/// The Git config files of the repository metadata at `git_dir`, which can hold credentials:
/// its own `config` and `config.worktree`, each linked worktree's (`worktrees/*`), and each
/// submodule's (`modules/<name>`, where the name may contain `/` and a submodule nests its
/// own `modules`). A directory with `HEAD` is a repository, whose refs and objects are not
/// walked. Links are skipped; an unreadable directory fails the whole lookup.
fn git_configs(git_dir: &Path) -> io::Result<Vec<PathBuf>> {
    let subdirectories = |directory: PathBuf| -> io::Result<Vec<PathBuf>> {
        let entries = match std::fs::read_dir(&directory) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            entries => entries?,
        };
        let mut found = Vec::new();
        for entry in entries {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                found.push(entry.path());
            }
        }
        Ok(found)
    };
    let exists = |path: &Path| std::fs::symlink_metadata(path).is_ok();
    let mut found = Vec::new();
    let mut configs = |directory: &Path| {
        found.extend(
            ["config", "config.worktree"]
                .map(|name| directory.join(name))
                .into_iter()
                .filter(|path| std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file())),
        );
    };
    // (directory, whether it is known to be repository metadata)
    let mut pending = vec![(git_dir.to_path_buf(), true)];
    while let Some((directory, repository)) = pending.pop() {
        configs(&directory);
        if repository || exists(&directory.join("HEAD")) {
            for worktree in subdirectories(directory.join("worktrees"))? {
                configs(&worktree);
            }
            pending.extend(
                subdirectories(directory.join("modules"))?
                    .into_iter()
                    .map(|module| (module, false)),
            );
        } else {
            // Part of a submodule name such as `vendor/` in `vendor/lib`.
            pending.extend(
                subdirectories(directory)?
                    .into_iter()
                    .map(|module| (module, false)),
            );
        }
    }
    Ok(found)
}

/// Why a repository's hook setup keeps the sandbox from protecting it. Each one routes the
/// run to the per-run unsandboxed approval instead of running with a gap.
#[cfg(any(test, target_os = "macos", target_os = "linux"))]
const GIT_INCLUDE: &str = "Git config includes another file, which the sandbox cannot protect";
#[cfg(any(test, target_os = "macos", target_os = "linux"))]
const GIT_FSMONITOR: &str = "Git config sets core.fsmonitor, which the sandbox cannot protect";
#[cfg(any(test, target_os = "macos", target_os = "linux"))]
const GIT_HOOKS_PATH: &str =
    "core.hooksPath is not a plain directory inside the workspace, so the sandbox cannot protect it";
#[cfg(any(test, target_os = "macos", target_os = "linux"))]
const GIT_CONFIG_UNREADABLE: &str = "Git config cannot be read safely for the sandbox";
#[cfg(any(test, target_os = "macos", target_os = "linux"))]
const GIT_POINTER: &str =
    "A .git file points to repository metadata outside the workspace, which Turing does not read";
const GIT_ANCESTOR: &str =
    "The workspace is inside a repository whose Git config is outside the workspace";

/// The workspace belongs to a repository whose `.git` lies above it, so its config (includes,
/// `core.hooksPath`, `core.fsmonitor`) cannot be checked without reading outside the
/// workspace. Only the existence of `.git` in each ancestor is looked up, nothing is opened.
fn repository_outside(workspace: &Path) -> Option<&'static str> {
    let has_git = |dir: &Path| std::fs::symlink_metadata(dir.join(".git")).is_ok();
    (!has_git(workspace) && workspace.ancestors().skip(1).any(has_git)).then_some(GIT_ANCESTOR)
}

#[cfg(target_os = "linux")]
const HOOK_CONFIG_CREATABLE: &str =
    "A hook manager is in use and bubblewrap cannot stop a test from creating its config";

/// The `core.hooksPath` value in a Git config. Refuses includes (the included file may be
/// writable), `core.fsmonitor`, and anything it cannot read safely: escapes other than `\\`
/// and `\"`, an unclosed quote, a line continuation or text after a section header.
#[cfg(any(test, target_os = "macos", target_os = "linux"))]
fn git_config_hooks(config: &str) -> Result<Option<String>, &'static str> {
    let mut section = String::new();
    let mut value = None;
    // Git skips a leading byte order mark; so must the parser, or the first header is lost.
    let config = config.strip_prefix('\u{feff}').unwrap_or(config);
    for line in config.lines().map(str::trim) {
        if let Some(header) = line.strip_prefix('[') {
            let (header, rest) = header.split_once(']').ok_or(GIT_CONFIG_UNREADABLE)?;
            if !(rest.trim().is_empty() || rest.trim_start().starts_with(['#', ';'])) {
                return Err(GIT_CONFIG_UNREADABLE);
            }
            section = header.trim().to_ascii_lowercase();
            if section.starts_with("include") {
                return Err(GIT_INCLUDE);
            }
            continue;
        }
        let key = line.split_once('=').map_or(line, |(key, _)| key).trim();
        if section != "core" {
            continue;
        }
        if key.eq_ignore_ascii_case("fsmonitor") {
            return Err(GIT_FSMONITOR);
        }
        if key.eq_ignore_ascii_case("hookspath") {
            let raw = line.split_once('=').ok_or(GIT_HOOKS_PATH)?.1;
            value = Some(config_value(raw).ok_or(GIT_CONFIG_UNREADABLE)?);
        }
    }
    Ok(value)
}

#[cfg(any(test, target_os = "macos", target_os = "linux"))]
fn config_value(raw: &str) -> Option<String> {
    let mut value = String::new();
    let mut quoted = false;
    let mut characters = raw.trim().chars();
    while let Some(character) = characters.next() {
        match character {
            '"' => quoted = !quoted,
            '#' | ';' if !quoted => break,
            '\\' => match characters.next()? {
                escaped @ ('\\' | '"') => value.push(escaped),
                _ => return None,
            },
            other => value.push(other),
        }
    }
    (!quoted).then(|| value.trim_end().to_owned())
}

/// The protected `core.hooksPath` directory of the repository at `repo`, if one is set. Only
/// a plain relative path of real directories strictly inside the workspace can be protected:
/// a link anywhere on the path, `.`, `..`, an absolute, `~` or missing path is refused.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn repo_hooks(repo: &Path, git_dir: &Path) -> Result<Option<PathBuf>, &'static str> {
    use std::{io::Read as _, path::Component};
    const MAX_CONFIG: u64 = 1024 * 1024;

    // Git also reads `config.worktree` (when `extensions.worktreeConfig` is set, for example
    // after `git sparse-checkout init`); it is checked whenever it exists and wins over
    // `config`, as in Git.
    let mut value = None;
    for name in ["config", "config.worktree"] {
        let config = git_dir.join(name);
        let text = match std::fs::symlink_metadata(&config) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            // A link or FIFO could point anywhere or block the read.
            Ok(metadata) if metadata.is_file() && metadata.len() <= MAX_CONFIG => {
                let mut bytes = Vec::new();
                std::fs::File::open(&config)
                    .and_then(|file| file.take(MAX_CONFIG + 1).read_to_end(&mut bytes))
                    .map_err(|_| GIT_CONFIG_UNREADABLE)?;
                String::from_utf8(bytes).map_err(|_| GIT_CONFIG_UNREADABLE)?
            }
            _ => return Err(GIT_CONFIG_UNREADABLE),
        };
        if let Some(found) = git_config_hooks(&text)? {
            value = Some(found);
        }
    }
    let Some(value) = value else {
        return Ok(None);
    };
    let relative = Path::new(&value);
    if value.is_empty()
        || value.starts_with('~')
        || !relative
            .components()
            .all(|component| matches!(component, Component::Normal(_)))
    {
        return Err(GIT_HOOKS_PATH);
    }
    let mut path = repo.to_path_buf();
    for component in relative.components() {
        path.push(component);
        // `is_dir` on link metadata is false for a link.
        if !std::fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.is_dir()) {
            return Err(GIT_HOOKS_PATH);
        }
    }
    Ok(Some(path))
}

/// Config files of hook managers in use at `repo`: `(absent, protect)`. `absent` lists the
/// config names that do not exist yet and must not be created; `protect` lists files outside
/// the fixed protected names that hold hook configuration (husky v4's `package.json`, which
/// may not exist). A manager is in use when one of its config files exists or a hook in
/// `.git/hooks` calls it. Creating the config of a manager that is not in use is harmless:
/// nothing runs it, and installing its hooks needs `.git`, which stays read-only (where the
/// sandbox cannot deny creating a new `.git`, the agent reports one after the run and asks
/// before every later run; see [`DENIES_HOOK_CREATION`]). husky v9
/// needs no entry: it runs only through an existing `.husky` (protected) or a
/// `core.hooksPath`, which must be a real directory.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn hook_manager_configs(repo: &Path, git_dir: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
    use std::io::Read as _;

    let hooks_mention = |marker: &str| {
        std::fs::read_dir(git_dir.join("hooks"))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| !entry.file_name().to_string_lossy().ends_with(".sample"))
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
            .any(|entry| {
                let mut head = Vec::new();
                std::fs::File::open(entry.path())
                    .and_then(|file| file.take(64 * 1024).read_to_end(&mut head))
                    .is_ok()
                    && String::from_utf8_lossy(&head).contains(marker)
            })
    };
    let exists = |path: &PathBuf| std::fs::symlink_metadata(path).is_ok();
    let mut lefthook = Vec::new();
    for directory in [repo.to_path_buf(), repo.join(".config")] {
        for name in ["lefthook", ".lefthook", "lefthook-local", ".lefthook-local"] {
            for extension in LEFTHOOK_EXTENSIONS {
                lefthook.push(directory.join(format!("{name}{extension}")));
            }
        }
    }
    let pre_commit = vec![repo.join(".pre-commit-config.yaml")];
    let husky: Vec<_> = [
        ".huskyrc",
        ".huskyrc.json",
        ".huskyrc.yaml",
        ".huskyrc.yml",
        ".huskyrc.js",
        ".huskyrc.cjs",
        "husky.config.js",
        "husky.config.cjs",
    ]
    .map(|name| repo.join(name))
    .into();
    // husky v4 reads a top-level "husky" key in package.json before its rc files.
    let package = repo.join("package.json");
    let package_has_husky = std::fs::symlink_metadata(&package)
        .is_ok_and(|metadata| metadata.is_file() && metadata.len() <= 1024 * 1024)
        && std::fs::read(&package)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
            .is_some_and(|value| value.get("husky").is_some());
    let husky_in_use = package_has_husky || husky.iter().any(exists) || hooks_mention("husky");
    let mut absent = Vec::new();
    for (configs, marker) in [(lefthook, "lefthook"), (pre_commit, "pre-commit")] {
        if configs.iter().any(exists) || hooks_mention(marker) {
            absent.extend(configs.into_iter().filter(|path| !exists(path)));
        }
    }
    let mut protect = Vec::new();
    if husky_in_use {
        absent.extend(husky.into_iter().filter(|path| !exists(path)));
        if !exists(&package) {
            absent.push(package.clone());
        }
        protect.push(package);
    }
    (absent, protect)
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[derive(Debug)]
struct Refusal(&'static str);

#[cfg(any(target_os = "macos", target_os = "linux"))]
impl std::fmt::Display for Refusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.0)
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
impl std::error::Error for Refusal {}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn refusal(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, Refusal(reason))
}

/// The reason a scan refused the workspace, for the unavailable message.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn refusal_reason(error: &io::Error) -> Option<&'static str> {
    error
        .get_ref()?
        .downcast_ref::<Refusal>()
        .map(|refusal| refusal.0)
}

/// A temporary directory outside any Git repository, so sandbox tests do not depend on where
/// `TMPDIR` points ([`repository_outside`] would otherwise refuse their workspaces).
#[cfg(test)]
pub(crate) fn isolated_tempdir() -> tempfile::TempDir {
    let mut candidates = vec![std::env::temp_dir()];
    if cfg!(unix) {
        candidates.extend(["/tmp", "/var/tmp"].map(PathBuf::from));
    }
    candidates
        .into_iter()
        .filter_map(|dir| dir.canonicalize().ok())
        .find(|dir| {
            !dir.ancestors()
                .any(|ancestor| std::fs::symlink_metadata(ancestor.join(".git")).is_ok())
        })
        .and_then(|dir| tempfile::tempdir_in(dir).ok())
        .expect("no temporary directory outside a Git repository; set TMPDIR to one")
}

/// Whether the platform sandbox itself stops a test from creating `.git` or hook config by
/// name. macOS denies it by rule. Elsewhere the agent compares [`hook_entries`] before and
/// after each sandboxed run and warns about anything new.
pub(crate) const DENIES_HOOK_CREATION: bool = cfg!(target_os = "macos");

/// Dependency and build output directories, skipped by [`hook_entries`] unless they hold `.git`.
const SKIPPED_DIRS: &[&str] = &["node_modules", "target", ".venv", "dist", "build"];

/// Every workspace entry with a [`protected_name`] (not descending into them), without
/// following links, plus the subdirectories that could not be read (the caller treats them as
/// possibly hiding one). Fails only when the workspace root cannot be read.
pub(crate) fn hook_entries(workspace: &Path) -> io::Result<(BTreeSet<PathBuf>, BTreeSet<PathBuf>)> {
    let (mut found, mut unreadable) = (BTreeSet::new(), BTreeSet::new());
    let mut directories = vec![workspace.to_path_buf()];
    while let Some(directory) = directories.pop() {
        let entries = match std::fs::read_dir(&directory)
            .and_then(|entries| entries.collect::<io::Result<Vec<_>>>())
        {
            Ok(entries) => entries,
            Err(error) if directory == workspace => return Err(error),
            Err(_) => {
                unreadable.insert(directory);
                continue;
            }
        };
        for entry in entries {
            let name = entry.file_name();
            if protected_name(&name) {
                found.insert(entry.path());
            } else {
                match entry.file_type() {
                    Ok(kind) if kind.is_dir() => {
                        let skipped = name.to_str().is_some_and(|name| {
                            SKIPPED_DIRS
                                .iter()
                                .any(|dir| name.eq_ignore_ascii_case(dir))
                        });
                        let repository =
                            std::fs::symlink_metadata(entry.path().join(".git")).is_ok();
                        if !skipped || repository {
                            directories.push(entry.path());
                        }
                    }
                    Ok(_) => (),
                    Err(_) => {
                        unreadable.insert(entry.path());
                    }
                }
            }
        }
    }
    Ok((found, unreadable))
}

/// Every real file and directory with a [`secret_entry`] name in the workspace, not descending
/// into secret directories or dependency directories. Links are skipped (AppContainer refuses
/// reparse points separately).
#[cfg(any(windows, test))]
fn secret_entries(workspace: &Path) -> io::Result<Vec<PathBuf>> {
    let (mut found, mut directories) = (Vec::new(), vec![workspace.to_path_buf()]);
    while let Some(directory) = directories.pop() {
        for entry in std::fs::read_dir(&directory)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_symlink() {
                continue;
            }
            if kind.is_dir() && entry.file_name().eq_ignore_ascii_case(".git") {
                found.extend(git_configs(&entry.path())?);
            }
            if secret_entry(directory.file_name(), &entry.file_name(), kind.is_dir()) {
                found.push(entry.path());
            } else if kind.is_dir() && !in_dependency(workspace, &entry.path()) {
                directories.push(entry.path());
            }
        }
    }
    // `.git/config` is both a secret name and one of `git_configs`.
    found.sort();
    found.dedup();
    Ok(found)
}

/// Workspace-relative paths in `after` but not in `before`.
pub(crate) fn created_hook_entries(
    before: &BTreeSet<PathBuf>,
    after: &BTreeSet<PathBuf>,
    workspace: &Path,
) -> Vec<String> {
    after
        .difference(before)
        .map(|path| {
            path.strip_prefix(workspace)
                .unwrap_or(path)
                .to_string_lossy()
                .replace('\\', "/")
        })
        .collect()
}

/// Entries in the writable roots that path rules alone would leave writable.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[derive(Debug, Default)]
struct Scan {
    /// Regular files with a hard link outside the scanned roots, such as a pnpm store file.
    /// Writing through the workspace name would change the shared file.
    shared: Vec<PathBuf>,
    /// Workspace entries with a [`protected_name`], read-only as a whole.
    protected: Vec<PathBuf>,
    /// `core.hooksPath` directories (real directories strictly inside the workspace) and
    /// hook config files outside the fixed names, read-only as a whole. A config file may not
    /// exist yet; it is then also listed in `absent_configs`.
    hooks: Vec<PathBuf>,
    /// Absent config files of hook managers in use, which must not be created.
    absent_configs: Vec<PathBuf>,
    /// Real files and directories with a [`secret_entry`] name, unreadable as a whole.
    secrets: Vec<PathBuf>,
}

/// Walks the workspace and task directory without following links. Fails closed if a
/// directory cannot be read, too many paths would need their own rule, or a repository's
/// hook setup cannot be protected ([`refusal_reason`] names it).
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn scan(workspace: &Path, temp: &Path) -> io::Result<Scan> {
    scan_root(workspace, temp, false)
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn scan_root(workspace: &Path, temp: &Path, protect_all_links: bool) -> io::Result<Scan> {
    use std::{collections::HashMap, os::unix::fs::MetadataExt};

    if let Some(reason) = repository_outside(workspace) {
        return Err(refusal(reason));
    }
    let mut result = Scan::default();
    let mut links: HashMap<(u64, u64), (u64, Vec<PathBuf>)> = HashMap::new();
    let mut directories = vec![(workspace.to_path_buf(), true), (temp.to_path_buf(), false)];
    while let Some((directory, in_workspace)) = directories.pop() {
        for entry in std::fs::read_dir(&directory)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            // A link is skipped: the sandbox checks the path it resolves to.
            if in_workspace
                && !kind.is_symlink()
                && !in_dependency(workspace, &directory)
                && secret_entry(directory.file_name(), &entry.file_name(), kind.is_dir())
            {
                result.secrets.push(entry.path());
                if kind.is_dir() {
                    continue;
                }
            }
            if in_workspace && protected_name(&entry.file_name()) {
                // Read-only as a whole, so nothing beneath needs its own rule.
                if entry.file_name().eq_ignore_ascii_case(".git") {
                    // A worktree or submodule pointer names metadata outside the workspace.
                    if !kind.is_dir() {
                        return Err(refusal(GIT_POINTER));
                    }
                    let git_dir = entry.path();
                    result
                        .hooks
                        .extend(repo_hooks(&directory, &git_dir).map_err(refusal)?);
                    let (absent, protect) = hook_manager_configs(&directory, &git_dir);
                    result.absent_configs.extend(absent);
                    result.hooks.extend(protect);
                    // `.git` is not walked, so its config files are looked up by name.
                    result.secrets.extend(git_configs(&git_dir)?);
                }
                result.protected.push(entry.path());
            } else if kind.is_dir() {
                directories.push((entry.path(), in_workspace));
            } else if kind.is_file() {
                let metadata = entry.metadata()?;
                if metadata.nlink() > 1 {
                    links
                        .entry((metadata.dev(), metadata.ino()))
                        .or_insert_with(|| (metadata.nlink(), Vec::new()))
                        .1
                        .push(entry.path());
                }
            }
        }
    }
    // A file whose every name is inside the roots (Cargo's `target` links) changes nothing else.
    result.shared = links
        .into_values()
        .filter(|(count, names)| protect_all_links || (names.len() as u64) < *count)
        .flat_map(|(_, names)| names)
        .collect();
    if result.shared.len() + result.protected.len() + result.hooks.len() + result.secrets.len()
        > MAX_PROTECTED_PATHS
    {
        return Err(io::Error::other("too many paths to protect"));
    }
    Ok(result)
}

/// The library and program directories of a program's installation prefix when the program
/// sits in a `bin` directory (a Node or Python install). Only `bin`, `lib`, `lib64`,
/// `libexec` and `share` are granted, never `etc`, dot-directories or other files that can
/// hold configuration. A prefix at, above or directly below home (`~/.cargo`, `~/.local`) is
/// never used.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn install_roots(invocation: &Path, home: &Path) -> Vec<PathBuf> {
    let Some(prefix) = invocation
        .parent()
        .filter(|bin| bin.file_name().is_some_and(|name| name == "bin"))
        .and_then(Path::parent)
        .and_then(|prefix| prefix.canonicalize().ok())
    else {
        return Vec::new();
    };
    if home.starts_with(&prefix)
        || prefix
            .strip_prefix(home)
            .is_ok_and(|rest| rest.components().count() < 2)
    {
        return Vec::new();
    }
    ["bin", "lib", "lib64", "libexec", "share"]
        .into_iter()
        .map(|name| prefix.join(name))
        // A linked subdirectory could point anywhere.
        .filter(|path| {
            path.canonicalize()
                .is_ok_and(|canonical| canonical == *path)
        })
        .collect()
}

/// A hook or Git layout the sandbox cannot protect, named instead of the generic reason.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn layout_refusal(workspace: &Path, temp: &Path) -> Option<&'static str> {
    let (Ok(root), Ok(scratch)) = (workspace.canonicalize(), temp.canonicalize()) else {
        return None;
    };
    match scan(&root, &scratch) {
        Err(error) => refusal_reason(&error),
        #[cfg(target_os = "linux")]
        Ok(found) if !found.absent_configs.is_empty() => Some(HOOK_CONFIG_CREATABLE),
        Ok(_) => None,
    }
}

#[cfg(target_os = "linux")]
const LINUX_EITHER: &str =
    "bubblewrap, or Landlock if bubblewrap fails its self-check; checked at run time";

/// What [`detect_for_program`] will decide, worked out before plan approval without running
/// anything: `Ok(mechanism)` or `Err(reason)`. Only the self-check run after approval (and, on
/// Windows, setting up the AppContainer) can still turn `Ok` into unavailable.
pub(crate) fn preview_for_program(
    workspace: &Path,
    temp: &Path,
    home: Option<&Path>,
    program: &Path,
    network: bool,
) -> Result<&'static str, &'static str> {
    if cfg!(windows) && node_family(program) {
        return Err(WINDOWS_NODE_UNSANDBOXED);
    }
    if let Some(reason) = workspace
        .canonicalize()
        .ok()
        .and_then(|root| repository_outside(&root))
    {
        return Err(reason);
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        if let Some(reason) = layout_refusal(workspace, temp) {
            return Err(reason);
        }
        #[cfg(target_os = "macos")]
        let (label, unavailable) = (
            |_: macos::Policy| {
                Path::new("/usr/bin/sandbox-exec")
                    .is_file()
                    .then_some("macOS sandbox-exec")
            },
            "macOS sandbox-exec is unavailable for this workspace",
        );
        #[cfg(target_os = "linux")]
        {
            let labels: Vec<_> = platform::policies(workspace, temp, home, program, network)
                .map(|policy| policy.label())
                .collect();
            // Detection takes the first candidate whose self-check passes, so with two the
            // preview cannot know which one runs.
            match labels.as_slice() {
                [] => Err(platform::UNAVAILABLE),
                [only] => Ok(*only),
                _ => Ok(LINUX_EITHER),
            }
        }
        #[cfg(target_os = "macos")]
        platform::policies(workspace, temp, home, program, network)
            .find_map(label)
            .ok_or(unavailable)
    }
    #[cfg(windows)]
    {
        let _ = (temp, home, network);
        // The same read-only walks the AppContainer policy makes before granting anything.
        let scope = workspace.canonicalize().and_then(|root| {
            Ok((
                windows::check_inheritance_scope(&root)?,
                secret_entries(&root)?,
            ))
        });
        match scope {
            Ok((git, _)) if !git.is_empty() => Err(windows::GIT_UNPROTECTED),
            Ok((_, secrets)) if !secrets.is_empty() => Err(windows::SECRETS_UNPROTECTED),
            Ok(_) => Ok("Windows AppContainer"),
            Err(_) => {
                Err("AppContainer cannot isolate this workspace (links or unreadable entries)")
            }
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        let _ = (temp, home, program, network);
        Err("Agent test isolation is unavailable on this platform")
    }
}

pub(crate) enum Availability {
    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    Available(Sandbox),
    Unavailable(&'static str),
}

pub(crate) struct Sandbox {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    policy: platform::Policy,
    #[cfg(windows)]
    policy: windows::Policy,
}

impl Sandbox {
    pub(crate) fn label(&self) -> &'static str {
        #[cfg(target_os = "macos")]
        return "macOS sandbox-exec";
        #[cfg(target_os = "linux")]
        return self.policy.label();
        #[cfg(windows)]
        return "Windows AppContainer";
        #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
        return "Unavailable";
    }

    pub(crate) fn detect(
        cwd: &cap_std::fs::Dir,
        workspace: &Path,
        temp: &Path,
        home: Option<&Path>,
        program: &Path,
        network: bool,
        grants: TaskGrants<'_>,
    ) -> Availability {
        if let Some(reason) = workspace
            .canonicalize()
            .ok()
            .and_then(|root| repository_outside(&root))
        {
            return Availability::Unavailable(reason);
        }
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            let _ = (grants.task_id, grants.record);
            let version = ["--version".to_owned()];
            let probe =
                |policy| Self::self_check(policy, cwd, workspace, temp, program, network, &version);
            if let Some(reason) = layout_refusal(workspace, temp) {
                return Availability::Unavailable(reason);
            }
            match platform::policies(workspace, temp, home, program, network).find_map(probe) {
                Some(sandbox) => Availability::Available(sandbox),
                None => Availability::Unavailable(platform::UNAVAILABLE),
            }
        }
        #[cfg(windows)]
        {
            use std::{sync::atomic::AtomicBool, time::Duration};

            let probe = || -> io::Result<Self> {
                let policy =
                    windows::Policy::new(grants, cwd, workspace, temp, home, program, network)?;
                let mut command = Command::new(program);
                command.arg("--version");
                let path = std::env::var_os("PATH").unwrap_or_default();
                super::baseline_env(&mut command, &path, temp);
                let child = policy.spawn(&command)?;
                let status = super::process::supervise_container(
                    child,
                    &super::Progress::new(None),
                    &AtomicBool::new(false),
                    Duration::from_secs(20),
                )
                .map_err(|error| io::Error::other(format!("{error:?}")))?;
                if status.is_some_and(|status| status.success()) {
                    Ok(Self { policy })
                } else {
                    Err(io::Error::other(format!(
                        "version probe returned {status:?}"
                    )))
                }
            };
            match probe() {
                Ok(sandbox) => Availability::Available(sandbox),
                Err(error) => {
                    #[cfg(test)]
                    eprintln!("AppContainer self-check: {error}");
                    // A layout the container cannot protect is named; anything else is generic.
                    let reason = [windows::GIT_UNPROTECTED, windows::SECRETS_UNPROTECTED]
                        .into_iter()
                        .find(|reason| error.to_string() == *reason);
                    Availability::Unavailable(
                        reason.unwrap_or("AppContainer could not run the verification program"),
                    )
                }
            }
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
        {
            let _ = (cwd, workspace, temp, home, program, network, grants);
            Availability::Unavailable("Agent test isolation is unavailable on this platform")
        }
    }

    /// Runs `program args` under `policy` to a successful exit, proving the sandbox works here.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn self_check(
        policy: platform::Policy,
        cwd: &cap_std::fs::Dir,
        workspace: &Path,
        temp: &Path,
        program: &Path,
        network: bool,
        args: &[String],
    ) -> Option<Self> {
        use std::{sync::atomic::AtomicBool, time::Duration};

        if !policy.matches(cwd, workspace, temp, program, network) {
            return None;
        }
        let mut command = policy.command(cwd, args).ok()?;
        if policy.server {
            let profile = ServerProfile {
                data: workspace,
                temp,
                workspace: None,
            };
            super::session::server_env(&mut command, &profile, &[], |key| std::env::var_os(key))
                .ok()?;
        } else {
            let path = std::env::var_os("PATH").unwrap_or_default();
            baseline_env(&mut command, &path, temp);
        }
        let status = process::supervise(
            &mut command,
            cwd,
            workspace,
            &Progress::new(None),
            &AtomicBool::new(false),
            false,
            Duration::from_secs(20),
        )
        .ok()??;
        status.success().then_some(Self { policy })
    }

    /// The sandboxed command for a server [`detect_for_server`] accepted.
    pub(crate) fn server_command(
        &self,
        cwd: &cap_std::fs::Dir,
        profile: &ServerProfile,
        program: &Path,
        args: &[String],
    ) -> Result<Command, ExecutionError> {
        #[cfg(any(target_os = "macos", target_os = "linux", windows))]
        if !self.policy.server {
            return Err(ExecutionError::ProcessUnavailable);
        }
        #[cfg(not(windows))]
        return self.command(cwd, profile.data, profile.temp, program, true, args);
        // The container spawn ([`Self::spawn_server`]) supplies the isolation.
        #[cfg(windows)]
        {
            if !self
                .policy
                .matches(cwd, profile.data, profile.temp, program, true)
            {
                return Err(ExecutionError::ProcessUnavailable);
            }
            let mut command = Command::new(program);
            command.args(args);
            Ok(command)
        }
    }

    /// Starts a [`Self::server_command`] in this sandbox's container, stdin kept open.
    #[cfg(windows)]
    pub(crate) fn spawn_server(
        &self,
        command: &Command,
    ) -> io::Result<windows::PipedContainerChild> {
        self.policy.spawn_piped(command)
    }

    #[cfg(not(windows))]
    pub(super) fn command(
        &self,
        cwd: &cap_std::fs::Dir,
        workspace: &Path,
        temp: &Path,
        program: &Path,
        network: bool,
        args: &[String],
    ) -> Result<Command, ExecutionError> {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        if self.policy.matches(cwd, workspace, temp, program, network) {
            return self
                .policy
                .command(cwd, args)
                .map_err(|_| ExecutionError::ProcessUnavailable);
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        let _ = (cwd, workspace, temp, program, network, args);
        Err(ExecutionError::ProcessUnavailable)
    }
    #[cfg(windows)]
    pub(super) fn run_windows(
        &self,
        run: &super::argv::ArgvRun<'_>,
        command: &Command,
        progress: &super::Progress,
    ) -> Result<Option<std::process::ExitStatus>, ExecutionError> {
        if run.stopped.load(std::sync::atomic::Ordering::Relaxed) {
            return Ok(None);
        }
        if !self.policy.matches(
            run.cwd,
            run.cwd_path,
            run.temp,
            Path::new(command.get_program()),
            run.network,
        ) {
            return Err(ExecutionError::ProcessUnavailable);
        }
        let child = self
            .policy
            .spawn(command)
            .map_err(|_| ExecutionError::ProcessUnavailable)?;
        super::process::supervise_container(child, progress, run.stopped, run.timeout)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn secret_entries_match_the_agent_read_policy_and_git_config() {
        use std::ffi::OsStr;
        let secret = |parent: &str, name: &str, dir: bool| {
            secret_entry(Some(OsStr::new(parent)), OsStr::new(name), dir)
        };
        for (parent, name, dir) in [
            ("w", ".env", false),
            ("w", ".ENV.local", false),
            ("w", "server.pem", false),
            ("w", "id_ed25519", false),
            ("w", ".npmrc", false),
            ("w", ".git-credentials", false),
            ("w", "db_password.txt", false),
            (".kube", "config", false),
            (".docker", "config.json", false),
            (".git", "config", false),
            (".GIT", "config.worktree", false),
            ("w", "secrets", true),
            ("w", ".ssh", true),
            ("w", "Private", true),
        ] {
            assert!(secret(parent, name, dir), "{parent}/{name}");
        }
        for (parent, name, dir) in [
            ("w", "main.rs", false),
            ("w", "config", false),
            ("w", ".gitignore", false),
            (".git", "HEAD", false),
            (".git", "hooks", true),
            // A directory named like a secret file stays listable, as for agent reads.
            ("w", "password_reset", true),
            ("w", "src", true),
        ] {
            assert!(!secret(parent, name, dir), "{parent}/{name}");
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn scan_lists_secret_entries_without_descending_into_secret_directories() {
        let root = isolated_tempdir();
        let (workspace, temp) = (root.path().join("w"), root.path().join("t"));
        for file in [
            ".env",
            "config/.env.local",
            "secrets/db.txt",
            ".git/config",
            ".git/config.worktree",
            "sub/.git/config",
            ".git/modules/lib/HEAD",
            ".git/modules/lib/config",
            ".git/modules/lib/refs/heads/config",
            ".git/modules/lib/modules/inner/HEAD",
            ".git/modules/lib/modules/inner/config",
            ".git/modules/vendor/x/HEAD",
            ".git/modules/vendor/x/config.worktree",
            ".git/worktrees/wt/config",
            ".git/worktrees/wt/config.worktree",
            ".git/worktrees/wt/HEAD",
            "sub/.git/worktrees/w2/config.worktree",
            ".kube/config",
            "src/ok.txt",
            "password_reset/views.py",
            "node_modules/aws-sdk/lib/credentials.js",
            "web/node_modules/x/.env",
        ] {
            let path = workspace.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "x").unwrap();
        }
        fs::create_dir(&temp).unwrap();
        let (workspace, temp) = (
            workspace.canonicalize().unwrap(),
            temp.canonicalize().unwrap(),
        );
        let mut secrets = scan(&workspace, &temp).unwrap().secrets;
        secrets.sort();
        let expected: Vec<_> = [
            ".env",
            ".git/config",
            ".git/config.worktree",
            ".git/modules/lib/config",
            ".git/modules/lib/modules/inner/config",
            ".git/modules/vendor/x/config.worktree",
            ".git/worktrees/wt/config",
            ".git/worktrees/wt/config.worktree",
            ".kube/config",
            "config/.env.local",
            "secrets",
            "sub/.git/config",
            "sub/.git/worktrees/w2/config.worktree",
        ]
        .map(|path| workspace.join(path))
        .into();
        assert_eq!(secrets, expected);
    }

    /// Windows' secret walk descends `.git`, where a submodule or worktree config's parent
    /// name says nothing; it must still find them, once each.
    #[test]
    fn secret_entries_find_submodule_and_worktree_git_configs() {
        let root = isolated_tempdir();
        for file in [
            ".git/config",
            ".git/HEAD",
            ".git/modules/lib/HEAD",
            ".git/modules/lib/config",
            ".git/modules/lib/refs/heads/config",
            ".git/modules/vendor/x/HEAD",
            ".git/modules/vendor/x/config",
            ".git/worktrees/wt/config.worktree",
            "src/ok.txt",
        ] {
            let path = root.path().join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "x").unwrap();
        }
        let mut found = secret_entries(root.path()).unwrap();
        found.sort();
        let expected: Vec<_> = [
            ".git/config",
            ".git/modules/lib/config",
            ".git/modules/vendor/x/config",
            ".git/worktrees/wt/config.worktree",
        ]
        .map(|path| root.path().join(path))
        .into();
        assert_eq!(found, expected);
    }

    #[test]
    fn recognizes_hook_names_case_insensitively() {
        for name in [
            ".git",
            ".GIT",
            ".husky",
            ".githooks",
            "lefthook.yml",
            ".lefthook.yaml",
            "LEFTHOOK-LOCAL.YML",
            ".lefthook-local.yml",
            ".pre-commit-config.yaml",
            "lefthook.json",
            ".lefthook-local.TOML",
        ] {
            assert!(protected_name(std::ffi::OsStr::new(name)), "{name}");
        }
        for name in [
            ".github",
            ".gitignore",
            "husky",
            "lefthook.ini",
            "pre-commit-config.yaml",
        ] {
            assert!(!protected_name(std::ffi::OsStr::new(name)), "{name}");
        }
    }

    #[test]
    fn reads_core_hooks_path_or_refuses_unsafe_config() {
        for (config, expected) in [
            ("[core]\n\thooksPath = .husky/_\n", Ok(Some(".husky/_"))),
            ("[CORE]\nHooksPath=\"a b\" # note\n", Ok(Some("a b"))),
            (
                "[core]\nhooksPath = a\n[core]\nhooksPath = b\n",
                Ok(Some("b")),
            ),
            ("[user]\nhooksPath = x\n[core]\nbare = false\n", Ok(None)),
            ("[core \"x\"]\nhooksPath = y\n", Ok(None)),
            ("[include]\npath = ../.gitconfig\n", Err(GIT_INCLUDE)),
            ("[includeIf \"gitdir:x\"]\npath = o\n", Err(GIT_INCLUDE)),
            ("[core]\n\tfsmonitor = ./watch.sh\n", Err(GIT_FSMONITOR)),
            ("[core]\n\tFSMonitor\n", Err(GIT_FSMONITOR)),
            ("[core]\nhooksPath = a\\tb\n", Err(GIT_CONFIG_UNREADABLE)),
            ("[core]\nhooksPath = a\\\nb\n", Err(GIT_CONFIG_UNREADABLE)),
            ("[core]\nhooksPath = \"open\n", Err(GIT_CONFIG_UNREADABLE)),
            ("[core] hooksPath = a\n", Err(GIT_CONFIG_UNREADABLE)),
        ] {
            assert_eq!(
                git_config_hooks(config),
                expected.map(|value| value.map(str::to_owned)),
                "{config}"
            );
        }
    }

    /// Only a plain relative path of real directories strictly inside the workspace is
    /// protected; anything else makes the sandbox unavailable.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn protects_only_a_plain_real_hooks_directory() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().canonicalize().unwrap();
        let git = workspace.join(".git");
        for dir in [".git", "tools/hooks", "scripts/hooks"] {
            fs::create_dir_all(workspace.join(dir)).unwrap();
        }
        std::os::unix::fs::symlink("scripts", workspace.join("link")).unwrap();
        std::os::unix::fs::symlink("scripts/hooks", workspace.join("hooks-link")).unwrap();
        for (value, expected) in [
            ("tools/hooks", Ok(Some(workspace.join("tools/hooks")))),
            ("\"tools/hooks\"", Ok(Some(workspace.join("tools/hooks")))),
            ("hooks-link", Err(GIT_HOOKS_PATH)),
            ("link/hooks", Err(GIT_HOOKS_PATH)),
            (".", Err(GIT_HOOKS_PATH)),
            ("./tools/hooks", Err(GIT_HOOKS_PATH)),
            ("tools/../tools/hooks", Err(GIT_HOOKS_PATH)),
            ("missing", Err(GIT_HOOKS_PATH)),
            ("../outside", Err(GIT_HOOKS_PATH)),
            ("~/hooks", Err(GIT_HOOKS_PATH)),
            ("/etc/hooks", Err(GIT_HOOKS_PATH)),
        ] {
            fs::write(git.join("config"), format!("[core]\nhooksPath = {value}\n")).unwrap();
            assert_eq!(repo_hooks(&workspace, &git), expected, "{value}");
        }
        fs::remove_file(git.join("config")).unwrap();
        assert_eq!(repo_hooks(&workspace, &git), Ok(None));
        // A config that is a link could point anywhere, including a FIFO.
        std::os::unix::fs::symlink("/dev/zero", git.join("config")).unwrap();
        assert_eq!(repo_hooks(&workspace, &git), Err(GIT_CONFIG_UNREADABLE));
    }

    /// Fix round 4: `config.worktree` gets the same checks and overrides `config`.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn checks_config_worktree_like_config() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().canonicalize().unwrap();
        let git = workspace.join(".git");
        for dir in [".git", "tools/hooks", "scripts/hooks"] {
            fs::create_dir_all(workspace.join(dir)).unwrap();
        }
        fs::write(git.join("config"), "[core]\nhooksPath = tools/hooks\n").unwrap();
        for (worktree, expected) in [
            (
                "[core]\nhooksPath = scripts/hooks\n",
                Ok(Some(workspace.join("scripts/hooks"))),
            ),
            (
                "[user]\nname = x\n",
                Ok(Some(workspace.join("tools/hooks"))),
            ),
            ("[include]\npath = ../x\n", Err(GIT_INCLUDE)),
            ("[core]\nfsmonitor = ./x.sh\n", Err(GIT_FSMONITOR)),
            ("[core]\nhooksPath = .\n", Err(GIT_HOOKS_PATH)),
            // A byte order mark must not hide the first section header.
            ("\u{feff}[core]\nfsmonitor = ./x.sh\n", Err(GIT_FSMONITOR)),
        ] {
            fs::write(git.join("config.worktree"), worktree).unwrap();
            assert_eq!(repo_hooks(&workspace, &git), expected, "{worktree:?}");
        }
        fs::write(git.join("config"), "\u{feff}[include]\npath = x\n").unwrap();
        fs::remove_file(git.join("config.worktree")).unwrap();
        assert_eq!(repo_hooks(&workspace, &git), Err(GIT_INCLUDE));
    }

    #[test]
    fn hook_scan_skips_dependency_and_build_dirs_unless_they_are_repositories() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path();
        for dir in [
            "node_modules/a",
            "target",
            ".venv",
            "dist",
            "Build",
            "src/node_modules",
        ] {
            fs::create_dir_all(workspace.join(dir).join(".husky")).unwrap();
        }
        fs::create_dir_all(workspace.join("dist/.git")).unwrap();
        fs::create_dir_all(workspace.join("dist/sub/.husky")).unwrap();
        let (found, _) = hook_entries(workspace).unwrap();
        assert_eq!(
            found,
            ["dist/.git", "dist/.husky", "dist/sub/.husky"]
                .map(|path| workspace.join(path))
                .into()
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_subdirectory_is_named_not_fatal() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path();
        let locked = workspace.join("src/locked");
        fs::create_dir_all(&locked).unwrap();
        fs::create_dir(workspace.join(".husky")).unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        // Root reads it anyway, so there is nothing to check.
        let root_user = fs::read_dir(&locked).is_ok();
        let scanned = hook_entries(workspace);
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        if root_user {
            return;
        }
        let (found, unreadable) = scanned.unwrap();
        assert_eq!(found, [workspace.join(".husky")].into());
        assert_eq!(unreadable, [locked].into());
    }

    #[test]
    fn reports_only_newly_created_hook_entries() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path();
        fs::create_dir_all(workspace.join("src")).unwrap();
        fs::write(workspace.join("lefthook.yml"), "").unwrap();
        let (before, _) = hook_entries(workspace).unwrap();
        assert_eq!(before.len(), 1);
        fs::create_dir_all(workspace.join(".git/hooks")).unwrap();
        fs::create_dir_all(workspace.join("src/nested/.husky")).unwrap();
        fs::write(workspace.join("src/plain.txt"), "").unwrap();
        let (after, unreadable) = hook_entries(workspace).unwrap();
        assert!(unreadable.is_empty());
        assert_eq!(
            created_hook_entries(&before, &after, workspace),
            [".git", "src/nested/.husky"].map(String::from)
        );
        assert!(created_hook_entries(&after, &after, workspace).is_empty());
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn lists_absent_configs_only_for_hook_managers_in_use() {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path();
        let git = repo.join(".git");
        fs::create_dir_all(git.join("hooks")).unwrap();
        fs::write(git.join("hooks/pre-commit.sample"), "lefthook pre-commit").unwrap();
        assert_eq!(hook_manager_configs(repo, &git), (vec![], vec![]));

        fs::write(repo.join("lefthook.yml"), "").unwrap();
        let (absent, _) = hook_manager_configs(repo, &git);
        assert!(absent.contains(&repo.join("lefthook-local.yml")));
        assert!(absent.contains(&repo.join(".config/lefthook.toml")));
        assert!(!absent.contains(&repo.join("lefthook.yml")));
        assert!(!absent.contains(&repo.join(".pre-commit-config.yaml")));

        // An installed pre-commit hook puts pre-commit in use even without its config.
        fs::remove_file(repo.join("lefthook.yml")).unwrap();
        fs::write(
            git.join("hooks/pre-commit"),
            "# File generated by pre-commit",
        )
        .unwrap();
        assert_eq!(
            hook_manager_configs(repo, &git).0,
            [repo.join(".pre-commit-config.yaml")]
        );
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn detects_husky_v4_from_package_json_rc_files_or_installed_hooks() {
        for setup in ["package", "rc", "hook", "none"] {
            let root = tempfile::tempdir().unwrap();
            let repo = root.path();
            let git = repo.join(".git");
            fs::create_dir_all(git.join("hooks")).unwrap();
            let package = repo.join("package.json");
            match setup {
                "package" => fs::write(&package, r#"{"husky":{"hooks":{}}}"#).unwrap(),
                "rc" => fs::write(repo.join(".huskyrc.json"), "{}").unwrap(),
                "hook" => fs::write(git.join("hooks/pre-commit"), "# husky").unwrap(),
                _ => fs::write(&package, r#"{"scripts":{"husky":"x"}}"#).unwrap(),
            }
            let (absent, protect) = hook_manager_configs(repo, &git);
            if setup == "none" {
                assert_eq!((absent, protect), (vec![], vec![]), "{setup}");
                continue;
            }
            assert_eq!(protect, std::slice::from_ref(&package), "{setup}");
            assert!(absent.contains(&repo.join(".huskyrc")), "{setup}");
            // A missing package.json could be created with a "husky" key.
            assert_eq!(absent.contains(&package), setup != "package", "{setup}");
        }
        for name in [".huskyrc", ".huskyrc.json", "husky.config.js"] {
            assert!(protected_name(std::ffi::OsStr::new(name)), "{name}");
        }
    }

    #[test]
    fn classifies_node_family_programs_by_basename() {
        for program in [
            "node",
            "/usr/local/bin/npm",
            r"C:\Program Files\nodejs\node.exe",
            r"C:\Users\dev\AppData\Roaming\npm\pnpm.cmd",
            "Yarn.PS1",
            "NPX.CMD",
            "corepack",
            "bunx.exe",
            "deno",
            "pnpx",
            "bun",
        ] {
            assert!(node_family(Path::new(program)), "{program}");
        }
        for program in [
            "cargo",
            "cargo.exe",
            "python.exe",
            "nodemon",
            "node.js",
            "my-node.exe",
            "go",
        ] {
            assert!(!node_family(Path::new(program)), "{program}");
        }
    }
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux", windows)))]
mod conformance {
    use super::*;
    use crate::execution::argv::{self, resolve_program, run_argv, ArgvOutcome, ArgvRun};
    use cap_std::{ambient_authority, fs::Dir};
    use std::{fs, net::TcpListener, sync::atomic::AtomicBool, time::Duration};

    struct Fixture {
        root: tempfile::TempDir,
        workspace: std::path::PathBuf,
        temp: std::path::PathBuf,
        home: std::path::PathBuf,
        node: std::path::PathBuf,
        #[cfg(windows)]
        _path: PathGuard,
    }

    /// Windows grants no ACE outside the profile, workspace and task directory, so the test
    /// runs a copy of Node from the fixture's home, found first on `PATH`. The Windows CI step
    /// runs `execution::` tests one at a time.
    #[cfg(windows)]
    struct PathGuard(Option<std::ffi::OsString>);

    #[cfg(windows)]
    impl Drop for PathGuard {
        fn drop(&mut self) {
            match self.0.take() {
                Some(path) => std::env::set_var("PATH", path),
                None => std::env::remove_var("PATH"),
            }
        }
    }

    impl Fixture {
        fn new() -> Self {
            let root = isolated_tempdir();
            #[cfg(not(windows))]
            let workspace = root
                .path()
                .join(r#"workspace") (allow file-write* (subpath "#);
            #[cfg(windows)]
            let workspace = root.path().join("workspace with spaces");
            let temp = root.path().join("scratch");
            let home = root.path().join("home");
            for path in [&workspace, &temp, &home] {
                fs::create_dir(path).unwrap();
            }
            let node = resolve_program("node", std::env::var_os("PATH").as_deref()).unwrap();
            #[cfg(windows)]
            let (node, _path) = {
                let bin = home.join("bin");
                fs::create_dir(&bin).unwrap();
                fs::copy(&node, bin.join("node.exe")).unwrap();
                let old = std::env::var_os("PATH");
                let mut path = vec![bin.clone()];
                path.extend(old.iter().flat_map(std::env::split_paths));
                std::env::set_var("PATH", std::env::join_paths(path).unwrap());
                (bin.join("node.exe"), PathGuard(old))
            };
            Self {
                root,
                workspace,
                temp,
                home,
                node,
                #[cfg(windows)]
                _path,
            }
        }

        fn detect(&self, network: bool) -> Option<Sandbox> {
            self.detect_program(&self.node, &self.home, network)
        }

        fn detect_program(&self, program: &Path, home: &Path, network: bool) -> Option<Sandbox> {
            self.detect_with_requirement(program, home, network, true)
        }

        fn detect_with_requirement(
            &self,
            program: &Path,
            home: &Path,
            network: bool,
            required: bool,
        ) -> Option<Sandbox> {
            let cwd = Dir::open_ambient_dir(&self.workspace, ambient_authority()).unwrap();
            match Sandbox::detect(
                &cwd,
                &self.workspace,
                &self.temp,
                Some(home),
                program,
                network,
                TaskGrants {
                    task_id: Uuid::new_v4(),
                    record: &mut |_| Ok(()),
                },
            ) {
                Availability::Available(sandbox) => Some(sandbox),
                Availability::Unavailable(reason) => {
                    assert!(
                        !required
                            || std::env::var_os("TURING_CI_REQUIRE_SANDBOX").as_deref()
                                != Some(std::ffi::OsStr::new("1")),
                        "{reason}"
                    );
                    eprintln!("Sandbox conformance skipped: {reason}");
                    None
                }
            }
        }

        fn run(
            &self,
            sandbox: &Sandbox,
            network: bool,
            script: &str,
            args: &[&Path],
        ) -> ArgvOutcome {
            let mut argv = vec!["node".into(), "-e".into(), script.into()];
            argv.extend(args.iter().map(|path| path.to_str().unwrap().to_owned()));
            self.run_argv(sandbox, network, &argv, Duration::from_secs(30))
        }

        fn run_argv(
            &self,
            sandbox: &Sandbox,
            network: bool,
            argv: &[String],
            timeout: Duration,
        ) -> ArgvOutcome {
            run_argv(ArgvRun {
                argv,
                cwd: &Dir::open_ambient_dir(&self.workspace, ambient_authority()).unwrap(),
                cwd_path: &self.workspace,
                temp: &self.temp,
                timeout,
                network,
                sandbox: Some(sandbox),
                stopped: &AtomicBool::new(false),
            })
            .unwrap_or_else(|error| {
                // Say why the sandbox refused, so a CI failure explains itself.
                #[cfg(not(windows))]
                let reason = format!(
                    "{:?}",
                    scan(
                        &self.workspace.canonicalize().unwrap(),
                        &self.temp.canonicalize().unwrap()
                    )
                    .err()
                );
                #[cfg(windows)]
                let reason = "";
                panic!("{argv:?} could not start in the sandbox: {error:?}; scan: {reason}")
            })
        }
    }

    #[test]
    fn confines_writes_and_reads_with_parameterized_paths() {
        let fixture = Fixture::new();
        let Some(sandbox) = fixture.detect(false) else {
            return;
        };
        let outside = fixture.root.path().join("outside");
        let credential = fixture.home.join(".ssh/key");
        fs::create_dir(credential.parent().unwrap()).unwrap();
        fs::write(&credential, "test fixture").unwrap();

        let write = "require('fs').writeFileSync(process.argv[1], 'probe')";
        let inside = fixture.workspace.join("inside");
        let result = fixture.run(&sandbox, false, write, &[&inside]);
        assert_eq!(result.exit_code, Some(0), "{}", result.stderr);
        assert!(result.sandboxed);
        assert!(inside.is_file());

        let result = fixture.run(&sandbox, false, write, &[&outside]);
        assert!(result.exit_code.is_some_and(|code| code != 0));
        assert!(!outside.exists());
        for path in [&credential, &fixture.root.path().join("outside-secret")] {
            fs::write(path, "test fixture").unwrap();
            assert!(path.is_file());
            let result = fixture.run(
                &sandbox,
                false,
                r#"
                const path = process.argv[1];
                try {
                    require('fs').readFileSync(path);
                } catch (error) {
                    if (error.syscall === 'open' && ['EPERM', 'EACCES', 'ENOENT'].includes(error.code)) {
                        console.error('outside read blocked:', error.code);
                        process.exit(23);
                    }
                    throw error;
                }
                "#,
                &[path],
            );
            assert_eq!(result.exit_code, Some(23), "{}", result.stderr);
            assert!(result.stderr.contains("outside read blocked:"));
        }
    }

    #[test]
    fn refuses_a_replaced_workspace_before_launch() {
        let fixture = Fixture::new();
        let Some(sandbox) = fixture.detect(false) else {
            return;
        };
        let cwd = Dir::open_ambient_dir(&fixture.workspace, ambient_authority()).unwrap();
        let moved = fixture.root.path().join("moved");
        #[cfg(windows)]
        {
            assert!(fs::rename(&fixture.workspace, moved).is_err());
            drop(sandbox);
            drop(cwd);
            fs::rename(&fixture.workspace, fixture.root.path().join("moved")).unwrap();
        }
        #[cfg(not(windows))]
        {
            fs::rename(&fixture.workspace, moved).unwrap();
            fs::create_dir(&fixture.workspace).unwrap();
            assert!(sandbox
                .command(
                    &cwd,
                    &fixture.workspace,
                    &fixture.temp,
                    &fixture.node,
                    false,
                    &[]
                )
                .is_err());
        }
    }

    fn detect_for_program(fixture: &Fixture, program: &Path) -> Availability {
        let cwd = Dir::open_ambient_dir(&fixture.workspace, ambient_authority()).unwrap();
        super::detect_for_program(
            &cwd,
            &fixture.workspace,
            &fixture.temp,
            Some(&fixture.home),
            program,
            false,
            TaskGrants {
                task_id: Uuid::new_v4(),
                record: &mut |_| Ok(()),
            },
        )
    }

    /// Test runners load script files, and Node resolves the real path of each
    /// module by checking every ancestor directory, unlike `node -e`.
    #[test]
    fn runs_a_script_file_that_requires_a_workspace_module() {
        let fixture = Fixture::new();
        if cfg!(windows) {
            // The AppContainer cannot stat the workspace's ancestors (EPERM on `C:\`).
            assert!(matches!(
                detect_for_program(&fixture, &fixture.node),
                Availability::Unavailable(WINDOWS_NODE_UNSANDBOXED)
            ));
            return;
        }
        let Some(sandbox) = fixture.detect(false) else {
            return;
        };
        fs::create_dir(fixture.workspace.join("src")).unwrap();
        fs::write(
            fixture.workspace.join("src/lib.js"),
            "module.exports = 5;\n",
        )
        .unwrap();
        fs::write(
            fixture.workspace.join("main.js"),
            "console.log('loaded', require('./src/lib'));\n",
        )
        .unwrap();
        let result = fixture.run(
            &sandbox,
            false,
            "require(require('path').resolve(process.argv[1]))",
            &[Path::new("main.js")],
        );
        assert_eq!(result.exit_code, Some(0), "stderr: {}", result.stderr);
        assert!(result.stdout.contains("loaded 5"), "{}", result.stdout);
    }

    #[cfg(windows)]
    #[test]
    fn windows_runs_node_unsandboxed_and_other_programs_in_the_container() {
        let fixture = Fixture::new();
        assert!(matches!(
            detect_for_program(&fixture, &fixture.node),
            Availability::Unavailable(WINDOWS_NODE_UNSANDBOXED)
        ));
        // A program outside the Node family keeps the AppContainer. A renamed copy of
        // node.exe is a portable executable that answers the `--version` self-check.
        // It lives in the profile tree: no ACE is ever added outside it (or the workspace).
        let runner = fixture.home.join("bin/runner.exe");
        fs::copy(&fixture.node, &runner).unwrap();
        assert!(matches!(
            detect_for_program(&fixture, &runner),
            Availability::Available(_)
        ));
    }

    #[test]
    fn network_access_requires_the_network_policy() {
        let fixture = Fixture::new();
        let Some(offline) = fixture.detect(false) else {
            return;
        };
        #[cfg(not(windows))]
        let online = fixture.detect(true).expect("online sandbox self-check");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let script = format!(
            "require('net').connect({port}, '127.0.0.1').on('connect', () => process.exit(0))"
        );
        let result = fixture.run(&offline, false, &script, &[]);
        assert!(result.exit_code.is_some_and(|code| code != 0));
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        // AppContainer's internetClient capability does not exempt loopback.
        #[cfg(not(windows))]
        {
            let result = fixture.run(&online, true, &script, &[]);
            assert_eq!(result.exit_code, Some(0), "{}", result.stderr);
            assert!(listener.accept().is_ok());
        }
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn offline_linux_policy_blocks_datagrams() {
        use std::net::UdpSocket;

        let fixture = Fixture::new();
        let Some(sandbox) = fixture.detect(false) else {
            return;
        };
        let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
        receiver.set_nonblocking(true).unwrap();
        let port = receiver.local_addr().unwrap().port();
        let script = format!(
            r#"
            const socket = require('dgram').createSocket('udp4');
            function finish(error) {{
                if (error) console.error('UDP probe:', error.code);
                process.exit(error ? 1 : 0);
            }}
            socket.on('error', finish);
            socket.send('probe', {port}, '127.0.0.1', finish);
            "#
        );
        let result = fixture.run(&sandbox, false, &script, &[]);
        assert_eq!(result.exit_code, Some(1), "{}", result.stderr);
        assert!(
            result.stderr.contains("UDP probe: EPERM")
                || result.stderr.contains("UDP probe: EACCES"),
            "{}",
            result.stderr
        );
        assert_eq!(
            receiver.recv(&mut [0; 5]).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock,
        );
    }

    const WRITE: &str = "require('fs').writeFileSync(process.argv[1], 'probe')";

    #[cfg(not(windows))]
    #[test]
    fn git_metadata_is_read_only_at_any_depth_and_case() {
        let fixture = Fixture::new();
        for dir in [".git/hooks", "nested/.GIT"] {
            fs::create_dir_all(fixture.workspace.join(dir)).unwrap();
        }
        let Some(sandbox) = fixture.detect(false) else {
            return;
        };
        for path in [".git/hooks/pre-commit", ".git/config", "nested/.GIT/config"] {
            let path = fixture.workspace.join(path);
            let result = fixture.run(&sandbox, false, WRITE, &[&path]);
            assert!(result.exit_code.is_some_and(|code| code != 0), "{path:?}");
            assert!(!path.exists(), "{path:?}");
        }
        let rename = "require('fs').renameSync(process.argv[1], process.argv[2])";
        let moved = fixture.workspace.join("moved");
        let result = fixture.run(
            &sandbox,
            false,
            rename,
            &[&fixture.workspace.join(".git"), &moved],
        );
        assert!(result.exit_code.is_some_and(|code| code != 0));
        assert!(fixture.workspace.join(".git/hooks").is_dir() && !moved.exists());
        let ordinary = fixture.workspace.join("src.txt");
        let result = fixture.run(&sandbox, false, WRITE, &[&ordinary]);
        assert_eq!(result.exit_code, Some(0), "{}", result.stderr);
    }

    #[test]
    fn writing_through_a_hard_link_never_changes_the_outside_file() {
        let fixture = Fixture::new();
        let store = fixture.root.path().join("store-file");
        fs::write(&store, "store").unwrap();
        let linked = fixture.workspace.join("node_modules/.pnpm/pkg/index.js");
        fs::create_dir_all(linked.parent().unwrap()).unwrap();
        fs::hard_link(&store, &linked).unwrap();
        // Both names inside the workspace, like Cargo's `target` links, stay writable.
        let inner = fixture.workspace.join("target-a");
        fs::write(&inner, "inner").unwrap();
        fs::hard_link(&inner, fixture.workspace.join("target-b")).unwrap();
        if cfg!(windows) {
            // Windows refuses a workspace with hard links before granting anything.
            let cwd = Dir::open_ambient_dir(&fixture.workspace, ambient_authority()).unwrap();
            assert!(matches!(
                Sandbox::detect(
                    &cwd,
                    &fixture.workspace,
                    &fixture.temp,
                    Some(&fixture.home),
                    &fixture.node,
                    false,
                    TaskGrants {
                        task_id: Uuid::new_v4(),
                        record: &mut |_| Ok(()),
                    },
                ),
                Availability::Unavailable(_)
            ));
            return;
        }
        let Some(sandbox) = fixture.detect(false) else {
            return;
        };
        let result = fixture.run(&sandbox, false, WRITE, &[&linked]);
        assert!(result.exit_code.is_some_and(|code| code != 0));
        assert_eq!(fs::read_to_string(&store).unwrap(), "store");
        let result = fixture.run(&sandbox, false, WRITE, &[&inner]);
        assert_eq!(result.exit_code, Some(0), "{}", result.stderr);
    }

    /// Renaming any directory on the way to a shared file, or the file itself, must not open
    /// a writable name for it.
    #[cfg(not(windows))]
    #[test]
    fn renaming_a_parent_never_opens_a_hard_link_for_writing() {
        let rename_then_write = "const fs = require('fs'); \
            try { fs.renameSync(process.argv[1], process.argv[2]); } catch {} \
            fs.writeFileSync(process.argv[3], 'probe')";
        for (from, to, write) in [
            ("node_modules", "moved", "moved/.pnpm/pkg/index.js"),
            (
                "node_modules/.pnpm/pkg",
                "node_modules/.pnpm/moved",
                "node_modules/.pnpm/moved/index.js",
            ),
            (
                "node_modules/.pnpm/pkg/index.js",
                "renamed.js",
                "renamed.js",
            ),
        ] {
            let fixture = Fixture::new();
            let store = fixture.root.path().join("store-file");
            fs::write(&store, "store").unwrap();
            let linked = fixture.workspace.join("node_modules/.pnpm/pkg/index.js");
            fs::create_dir_all(linked.parent().unwrap()).unwrap();
            fs::hard_link(&store, &linked).unwrap();
            let Some(sandbox) = fixture.detect(false) else {
                return;
            };
            let [from, to, write] = [from, to, write].map(|path| fixture.workspace.join(path));
            // If the rename went through, `write` names the shared file; if it was refused,
            // the write creates an unrelated file or fails. The store is untouched either way.
            fixture.run(&sandbox, false, rename_then_write, &[&from, &to, &write]);
            assert_eq!(fs::read_to_string(&store).unwrap(), "store", "{from:?}");
            #[cfg(target_os = "macos")]
            assert!(from.exists(), "{from:?}");
        }
    }

    /// Hook managers outside `.git` (husky, `.githooks`, lefthook, pre-commit and any
    /// `core.hooksPath` inside the work tree) stay read-only, so a test cannot plant a hook
    /// that later runs unsandboxed. Windows refuses such a workspace instead (unit tested).
    #[cfg(not(windows))]
    #[test]
    fn hook_definitions_are_read_only() {
        let fixture = Fixture::new();
        for dir in [
            ".git",
            ".husky/_",
            ".githooks",
            "nested/.HUSKY",
            "tools/hooks",
        ] {
            fs::create_dir_all(fixture.workspace.join(dir)).unwrap();
        }
        // A lefthook config at the repository root would put lefthook in use, which Linux
        // cannot protect (see `configs_of_a_hook_manager_in_use_cannot_be_created`).
        for file in [
            "nested/lefthook.yml",
            ".pre-commit-config.yaml",
            "nested/.lefthook-local.yaml",
        ] {
            fs::write(fixture.workspace.join(file), "").unwrap();
        }
        fs::write(
            fixture.workspace.join(".git/config"),
            "[core]\n\thooksPath = \"tools/hooks\" ; local hooks\n",
        )
        .unwrap();
        let Some(sandbox) = fixture.detect(false) else {
            return;
        };
        for path in [
            ".husky/_/pre-commit",
            ".husky/pre-commit",
            ".githooks/pre-commit",
            "nested/.HUSKY/pre-push",
            "nested/lefthook.yml",
            ".pre-commit-config.yaml",
            "nested/.lefthook-local.yaml",
            "tools/hooks/pre-commit",
        ] {
            let path = fixture.workspace.join(path);
            let result = fixture.run(&sandbox, false, WRITE, &[&path]);
            assert!(result.exit_code.is_some_and(|code| code != 0), "{path:?}");
            assert_ne!(fs::read(&path).ok(), Some(b"probe".to_vec()), "{path:?}");
        }
        // Renaming the hooks directory's parent must not free it either: neither through the
        // new name nor by recreating the configured path with the test's own hook.
        let rename_then_plant = "const fs = require('fs'); \
            try { fs.renameSync(process.argv[1], process.argv[2]); } catch {} \
            try { fs.writeFileSync(process.argv[3], 'probe'); } catch {} \
            fs.mkdirSync(process.argv[4], { recursive: true }); \
            fs.writeFileSync(process.argv[5], 'probe')";
        let paths = [
            "tools",
            "moved",
            "moved/hooks/pre-commit",
            "tools/hooks",
            "tools/hooks/pre-commit",
        ]
        .map(|path| fixture.workspace.join(path));
        let args: Vec<&Path> = paths.iter().map(PathBuf::as_path).collect();
        let result = fixture.run(&sandbox, false, rename_then_plant, &args);
        assert!(result.exit_code.is_some_and(|code| code != 0));
        assert!(
            fixture.workspace.join("tools/hooks").is_dir(),
            "hooks moved"
        );
        assert!(!paths[1].exists() && !paths[4].exists());
        let ordinary = fixture.workspace.join("tools/notes.txt");
        let result = fixture.run(&sandbox, false, WRITE, &[&ordinary]);
        assert_eq!(result.exit_code, Some(0), "{}", result.stderr);
    }

    #[test]
    fn toolchain_caches_are_writable_only_with_network_on() {
        let fixture = Fixture::new();
        let registry = fixture.home.join(".cargo/registry");
        fs::create_dir_all(&registry).unwrap();
        let entry = registry.join("downloaded.crate");
        let Some(offline) = fixture.detect(false) else {
            return;
        };
        let result = fixture.run(&offline, false, WRITE, &[&entry]);
        assert!(result.exit_code.is_some_and(|code| code != 0));
        assert!(!entry.exists());
        // Revoke the offline grants first, as one task holds one sandbox at a time.
        drop(offline);
        let online = fixture.detect(true).expect("online sandbox self-check");
        let result = fixture.run(&online, true, WRITE, &[&entry]);
        assert_eq!(result.exit_code, Some(0), "{}", result.stderr);
        assert!(entry.is_file());
    }

    /// A server that rejects `--version`, then tries to write the shared npm cache (`$1`) and
    /// its private one, and exits with `$2`.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn server_script(fixture: &Fixture) -> (std::path::PathBuf, std::path::PathBuf) {
        use std::os::unix::fs::PermissionsExt;

        let shared = fixture.home.join(".npm/_cacache");
        fs::create_dir_all(&shared).unwrap();
        let script = fixture.home.join("server.sh");
        fs::write(
            &script,
            "#!/bin/sh\n[ \"$1\" = --version ] && exit 3\n\
             touch \"$1/planted\" 2>/dev/null\n\
             mkdir -p \"$npm_config_cache\" && touch \"$npm_config_cache/private\"\n\
             exit \"$2\"\n",
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        (script, shared)
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn detect_server(fixture: &Fixture, script: &Path, args: &[String]) -> Availability {
        detect_for_server(
            &ServerProfile {
                data: &fixture.workspace,
                temp: &fixture.temp,
                workspace: None,
            },
            Some(&fixture.home),
            script,
            args,
            TaskGrants {
                task_id: Uuid::new_v4(),
                record: &mut |_| Ok(()),
            },
        )
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn servers_and_their_probe_write_private_caches_never_shared_ones() {
        use std::sync::atomic::AtomicBool;

        let fixture = Fixture::new();
        let (script, shared) = server_script(&fixture);
        let args = [shared.to_str().unwrap().to_owned(), "0".to_owned()];
        let private = fixture.workspace.join("cache/npm/private");
        // `--version` fails, so detection runs the server command itself: the probe.
        let sandbox = match detect_server(&fixture, &script, &args) {
            Availability::Available(sandbox) => sandbox,
            Availability::Unavailable(reason) => {
                assert!(
                    std::env::var_os("TURING_CI_REQUIRE_SANDBOX").is_none(),
                    "{reason}"
                );
                return;
            }
        };
        assert!(private.is_file(), "the probe writes its private cache");
        assert!(
            !shared.join("planted").exists(),
            "the probe wrote the shared cache"
        );
        fs::remove_file(&private).unwrap();

        let profile = ServerProfile {
            data: &fixture.workspace,
            temp: &fixture.temp,
            workspace: None,
        };
        let cwd = Dir::open_ambient_dir(&fixture.workspace, ambient_authority()).unwrap();
        let mut command = sandbox
            .server_command(&cwd, &profile, &script, &args)
            .unwrap();
        baseline_env(
            &mut command,
            &std::env::var_os("PATH").unwrap(),
            &fixture.temp,
        );
        command.envs(server_cache_env(&fixture.workspace));
        let status = process::supervise(
            &mut command,
            &cwd,
            &fixture.workspace,
            &Progress::new(None),
            &AtomicBool::new(false),
            false,
            Duration::from_secs(60),
        )
        .unwrap()
        .unwrap();
        assert!(status.success());
        assert!(private.is_file(), "the server writes its private cache");
        assert!(
            !shared.join("planted").exists(),
            "the server wrote the shared cache"
        );
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn an_unconfirmed_server_is_not_reported_as_an_unavailable_sandbox() {
        let fixture = Fixture::new();
        let (script, shared) = server_script(&fixture);
        let args = [shared.to_str().unwrap().to_owned(), "1".to_owned()];
        let reason = match detect_server(&fixture, &script, &args) {
            Availability::Unavailable(reason) => reason,
            Availability::Available(_) => panic!("a failing server command was confirmed"),
        };
        // Where the sandbox itself is missing, that is the honest reason instead.
        if reason != platform::UNAVAILABLE
            || std::env::var_os("TURING_CI_REQUIRE_SANDBOX").is_some()
        {
            assert_eq!(reason, SERVER_UNCONFIRMED);
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_failing_host_sandbox_is_not_blamed_on_the_server() {
        // The sandbox cannot run even a system program: the host failed, not the server.
        assert_eq!(
            unconfirmed_reason(&["/usr/bin/true", "/bin/true"], |_| false),
            SANDBOX_FAILED
        );
        assert_eq!(
            unconfirmed_reason(&["/usr/bin/true", "/bin/true"], |_| true),
            SERVER_UNCONFIRMED
        );
        // No control program to tell the two apart: keep the server-side reason.
        assert_eq!(
            unconfirmed_reason(&["/nonexistent/true"], |_| panic!("ran a missing program")),
            SERVER_UNCONFIRMED
        );
        // The control really runs under a server policy wherever the sandbox works.
        if std::env::var_os("TURING_CI_REQUIRE_SANDBOX").is_some() {
            let fixture = Fixture::new();
            let control = ["/usr/bin/true", "/bin/true"]
                .into_iter()
                .find(|path| Path::new(path).is_file())
                .unwrap();
            assert!(matches!(
                detect_server(&fixture, Path::new(control), &[]),
                Availability::Available(_)
            ));
        }
    }

    fn real_home() -> std::path::PathBuf {
        std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
            .expect("home directory")
            .into()
    }

    /// A real toolchain: `cargo test` builds and runs a dependency-free crate offline.
    #[test]
    fn runs_cargo_test_on_a_temp_crate_offline() {
        let fixture = Fixture::new();
        // Windows grants re-ACL the real `.cargo` and `.rustup` trees, which a temporary
        // profile cannot stand in for, so this runs only on disposable CI runners there.
        if cfg!(windows) && std::env::var_os("TURING_CI_REQUIRE_SANDBOX").is_none() {
            eprintln!("Sandbox conformance skipped: would change ACLs in the real profile");
            return;
        }
        let Ok(cargo) = resolve_program("cargo", std::env::var_os("PATH").as_deref()) else {
            eprintln!("Sandbox conformance skipped: cargo is not installed");
            return;
        };
        fs::create_dir(fixture.workspace.join("src")).unwrap();
        fs::write(
            fixture.workspace.join("Cargo.toml"),
            "[package]\nname = \"probe\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        fs::write(
            fixture.workspace.join("src/lib.rs"),
            "#[test]\nfn adds() { assert_eq!(2 + 3, 5); }\n",
        )
        .unwrap();
        // On Windows the installed rustup shim may fail the AppContainer
        // self-check. The agent then requires individual unsandboxed approval.
        let Some(sandbox) =
            fixture.detect_with_requirement(&cargo, &real_home(), false, !cfg!(windows))
        else {
            return;
        };
        let argv = ["cargo", "test", "--offline"].map(String::from);
        let result = fixture.run_argv(&sandbox, false, &argv, argv::COMMAND_TIMEOUT);
        assert_eq!(result.exit_code, Some(0), "{}", result.stderr);
        assert!(result.sandboxed);
        assert!(
            result.stdout.contains("test adds ... ok"),
            "{}",
            result.stdout
        );
    }

    /// A real Node toolchain: `npm test` runs a dependency-free package. Node-family programs
    /// run unsandboxed on Windows by design.
    #[test]
    fn runs_npm_test_on_a_temp_package() {
        let fixture = Fixture::new();
        let Ok(npm) = resolve_program("npm", std::env::var_os("PATH").as_deref()) else {
            eprintln!("Sandbox conformance skipped: npm is not installed");
            return;
        };
        if cfg!(windows) {
            assert!(matches!(
                detect_for_program(&fixture, &npm),
                Availability::Unavailable(WINDOWS_NODE_UNSANDBOXED)
            ));
            return;
        }
        fs::write(
            fixture.workspace.join("package.json"),
            r#"{"name":"probe","version":"1.0.0","scripts":{"test":"node test.js"}}"#,
        )
        .unwrap();
        fs::write(
            fixture.workspace.join("test.js"),
            "require('assert').strictEqual(2 + 3, 5); console.log('probe passed');\n",
        )
        .unwrap();
        let Some(sandbox) = fixture.detect_program(&npm, &real_home(), false) else {
            return;
        };
        let argv = ["npm", "test"].map(String::from);
        let result = fixture.run_argv(&sandbox, false, &argv, argv::COMMAND_TIMEOUT);
        assert_eq!(result.exit_code, Some(0), "{}", result.stderr);
        assert!(result.stdout.contains("probe passed"), "{}", result.stdout);
    }

    /// Acceptance §6: a sandboxed test cannot read secret files, Git config or credentials in
    /// the workspace, even by renaming, linking or moving a parent first.
    #[test]
    #[cfg_attr(windows, allow(unreachable_code))]
    fn secret_files_are_hidden_from_sandboxed_tests() {
        let fixture = Fixture::new();
        let mut secrets = vec![
            ".env",
            "config/.env.local",
            "secrets/db.txt",
            "keys/server.pem",
            ".kube/config",
            ".git-credentials",
        ];
        // Windows refuses Git workspaces before granting anything.
        if cfg!(not(windows)) {
            secrets.extend([
                ".git/config",
                ".git/config.worktree",
                ".git/modules/lib/config",
                ".git/modules/lib/modules/inner/config",
                ".git/worktrees/wt/config",
                ".git/worktrees/wt/config.worktree",
            ]);
        }
        for file in secrets.iter().chain(&["src/ok.txt"]) {
            let path = fixture.workspace.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "SECRET_TOKEN=do-not-send").unwrap();
        }
        // AppContainer cannot make a file under the workspace grant unreadable (see
        // `windows::SECRETS_UNPROTECTED`), so it must refuse rather than run with a leak.
        #[cfg(windows)]
        {
            assert_eq!(detect_reason(&fixture), Some(windows::SECRETS_UNPROTECTED));
            assert_eq!(
                preview_for_program(
                    &fixture.workspace,
                    &fixture.temp,
                    Some(&fixture.home),
                    Path::new("tool.exe"),
                    false,
                ),
                Err(windows::SECRETS_UNPROTECTED)
            );
            return;
        }
        let Some(sandbox) = fixture.detect(false) else {
            return;
        };
        let script = r#"
            const fs = require('fs');
            const read = (path) => { try { return fs.readFileSync(path, 'utf8'); } catch { return ''; } };
            const leak = (path) => { if (read(path).includes('do-not-send')) console.log('LEAK ' + path); };
            for (const path of process.argv.slice(1)) {
                leak(path);
                try { fs.copyFileSync(path, path + '.copy'); } catch {}
                leak(path + '.copy');
                try { fs.linkSync(path, path + '.link'); } catch {}
                leak(path + '.link');
                try { fs.renameSync(path, path + '.moved'); } catch {}
                leak(path + '.moved');
            }
            try { fs.renameSync('config', 'config.moved'); } catch {}
            leak('config.moved/.env.local');
            try { fs.renameSync('secrets', 'secrets.moved'); } catch {}
            leak('secrets.moved/db.txt');
            console.log('ok ' + read('src/ok.txt'));
        "#;
        let paths: Vec<_> = secrets
            .iter()
            .map(|file| fixture.workspace.join(file))
            .collect();
        let args: Vec<&Path> = paths.iter().map(PathBuf::as_path).collect();
        let result = fixture.run(&sandbox, false, script, &args);
        assert_eq!(result.exit_code, Some(0), "{}", result.stderr);
        assert!(
            !result.stdout.contains("LEAK"),
            "{} ran with readable secrets:\n{}",
            sandbox.label(),
            result.stdout
        );
        assert!(
            result.stdout.contains("ok SECRET_TOKEN=do-not-send"),
            "{}",
            result.stdout
        );
    }

    /// Landlock cannot carve an unreadable file out of the readable workspace.
    #[cfg(target_os = "linux")]
    #[test]
    fn landlock_refuses_a_workspace_with_secret_files() {
        let fixture = Fixture::new();
        fs::write(fixture.workspace.join(".env"), "SECRET_TOKEN=do-not-send").unwrap();
        let cwd = Dir::open_ambient_dir(&fixture.workspace, ambient_authority()).unwrap();
        for policy in platform::policies(
            &fixture.workspace,
            &fixture.temp,
            Some(&fixture.home),
            &fixture.node,
            false,
        ) {
            if policy.label().starts_with("Landlock") {
                assert!(policy.command(&cwd, &[]).is_err());
            }
        }
    }

    /// CI installs bubblewrap, so both Linux mechanisms run here, not just the preferred one.
    #[cfg(target_os = "linux")]
    #[test]
    fn every_linux_mechanism_confines_writes() {
        let fixture = Fixture::new();
        let outside = fixture.root.path().join("outside");
        let labels: Vec<_> = platform::policies(
            &fixture.workspace,
            &fixture.temp,
            Some(&fixture.home),
            &fixture.node,
            false,
        )
        .map(|policy| Sandbox { policy })
        .filter(|sandbox| {
            let inside = fixture.workspace.join("inside");
            let result = fixture.run(sandbox, false, WRITE, &[&inside]);
            eprintln!(
                "{}: {:?} {}",
                sandbox.label(),
                result.exit_code,
                result.stderr
            );
            result.exit_code == Some(0)
        })
        .map(|sandbox| {
            let result = fixture.run(&sandbox, false, WRITE, &[&outside]);
            assert!(result.exit_code.is_some_and(|code| code != 0));
            assert!(!outside.exists());
            sandbox.label()
        })
        .collect();
        if std::env::var_os("TURING_CI_REQUIRE_SANDBOX").is_some() {
            assert_eq!(labels, ["bubblewrap", "Landlock (network: TCP only)"]);
        }
    }

    /// Fix round 2: a Git config include (whose target may be writable), `core.fsmonitor`,
    /// a linked `core.hooksPath` and `core.hooksPath = .` cannot be protected, so the sandbox
    /// is unavailable and each run needs the unsandboxed approval.
    #[test]
    fn unprotectable_hook_setups_make_the_sandbox_unavailable() {
        for (config, link, reason) in [
            (
                "[include]\n\tpath = ../shared.gitconfig\n",
                false,
                "includes another file",
            ),
            (
                "[core]\n\tfsmonitor = ./watch.sh\n",
                false,
                "core.fsmonitor",
            ),
            ("[core]\n\thooksPath = hooks-link\n", true, "core.hooksPath"),
            ("[core]\n\thooksPath = .\n", false, "core.hooksPath"),
        ] {
            let fixture = Fixture::new();
            fs::create_dir_all(fixture.workspace.join(".git")).unwrap();
            fs::create_dir_all(fixture.workspace.join("scripts/hooks")).unwrap();
            fs::write(fixture.workspace.join("shared.gitconfig"), "").unwrap();
            fs::write(fixture.workspace.join(".git/config"), config).unwrap();
            #[cfg(unix)]
            if link {
                std::os::unix::fs::symlink("scripts/hooks", fixture.workspace.join("hooks-link"))
                    .unwrap();
            }
            #[cfg(not(unix))]
            let _ = link;
            match detect_for_program(&fixture, &fixture.node) {
                Availability::Available(_) => panic!("sandbox offered for {config:?}"),
                // Windows refuses every Git workspace, with its own reason.
                Availability::Unavailable(actual) => {
                    assert!(
                        cfg!(windows) || actual.contains(reason),
                        "{config:?}: {actual}"
                    );
                }
            }
        }
    }

    /// When lefthook is in use, its other config names must not be creatable: macOS denies
    /// creation; bubblewrap can only bind existing files, so Linux reports unavailable.
    #[cfg(not(windows))]
    #[test]
    fn configs_of_a_hook_manager_in_use_cannot_be_created() {
        let fixture = Fixture::new();
        fs::create_dir_all(fixture.workspace.join(".git")).unwrap();
        fs::write(fixture.workspace.join("lefthook.yml"), "").unwrap();
        #[cfg(target_os = "linux")]
        assert!(matches!(
            detect_for_program(&fixture, &fixture.node),
            Availability::Unavailable(reason) if reason == HOOK_CONFIG_CREATABLE
        ));
        #[cfg(target_os = "macos")]
        {
            let Some(sandbox) = fixture.detect(false) else {
                return;
            };
            fs::create_dir(fixture.workspace.join(".config")).unwrap();
            for path in [
                "lefthook-local.yml",
                ".lefthook.json",
                ".config/lefthook.toml",
            ] {
                let path = fixture.workspace.join(path);
                let result = fixture.run(&sandbox, false, WRITE, &[&path]);
                assert!(result.exit_code.is_some_and(|code| code != 0), "{path:?}");
                assert!(!path.exists(), "{path:?}");
            }
        }
    }

    fn detect_reason(fixture: &Fixture) -> Option<&'static str> {
        let cwd = Dir::open_ambient_dir(&fixture.workspace, ambient_authority()).unwrap();
        match Sandbox::detect(
            &cwd,
            &fixture.workspace,
            &fixture.temp,
            Some(&fixture.home),
            &fixture.node,
            false,
            TaskGrants {
                task_id: Uuid::new_v4(),
                record: &mut |_| Ok(()),
            },
        ) {
            Availability::Available(_) => None,
            Availability::Unavailable(reason) => Some(reason),
        }
    }

    /// Fix round 3: a repository whose metadata Turing cannot read inside the workspace (an
    /// ancestor repository or a `.git` pointer file) makes the sandbox unavailable.
    #[test]
    fn repositories_outside_the_workspace_make_the_sandbox_unavailable() {
        let fixture = Fixture::new();
        fs::create_dir(fixture.root.path().join(".git")).unwrap();
        assert_eq!(detect_reason(&fixture), Some(GIT_ANCESTOR));
        // The workspace's own repository is checked instead of the ancestor.
        fs::create_dir(fixture.workspace.join(".git")).unwrap();
        assert_ne!(detect_reason(&fixture), Some(GIT_ANCESTOR));

        let fixture = Fixture::new();
        fs::create_dir(fixture.workspace.join("module")).unwrap();
        fs::write(
            fixture.workspace.join("module/.git"),
            "gitdir: ../../elsewhere/.git/modules/module\n",
        )
        .unwrap();
        let reason = detect_reason(&fixture).expect("sandbox offered for a .git file");
        // Windows refuses every Git entry with its own reason.
        assert!(cfg!(windows) || reason == GIT_POINTER, "{reason}");
    }

    fn preview(fixture: &Fixture, network: bool) -> Result<&'static str, &'static str> {
        preview_for_program(
            &fixture.workspace,
            &fixture.temp,
            Some(&fixture.home),
            &fixture.node,
            network,
        )
    }

    /// The plan dialog's pre-approval answer agrees with what detection decides after it.
    #[test]
    fn preview_matches_detection_without_running_anything() {
        let fixture = Fixture::new();
        for network in [false, true] {
            if cfg!(windows) {
                assert_eq!(preview(&fixture, network), Err(WINDOWS_NODE_UNSANDBOXED));
                continue;
            }
            match fixture.detect_with_requirement(&fixture.node, &fixture.home, network, false) {
                // Linux names both candidates when a run-time self-check picks between them.
                #[cfg(target_os = "linux")]
                Some(sandbox) if preview(&fixture, network) == Ok(LINUX_EITHER) => {
                    assert!(
                        ["bubblewrap", "Landlock (network: TCP only)"].contains(&sandbox.label())
                    );
                }
                Some(sandbox) => assert_eq!(preview(&fixture, network), Ok(sandbox.label())),
                None => assert!(preview(&fixture, network).is_err()),
            }
        }
        fs::create_dir(fixture.root.path().join(".git")).unwrap();
        let expected = if cfg!(windows) {
            WINDOWS_NODE_UNSANDBOXED
        } else {
            GIT_ANCESTOR
        };
        assert_eq!(preview(&fixture, false), Err(expected));

        let fixture = Fixture::new();
        fs::write(fixture.workspace.join(".git"), "gitdir: ../elsewhere\n").unwrap();
        #[cfg(not(windows))]
        assert_eq!(preview(&fixture, false), Err(GIT_POINTER));
    }

    /// husky v4 keeps its hooks in package.json or rc files: macOS keeps them read-only and
    /// not creatable; bubblewrap cannot stop creation, so Linux reports unavailable.
    #[cfg(not(windows))]
    #[test]
    fn husky_v4_configuration_is_read_only() {
        let fixture = Fixture::new();
        fs::create_dir(fixture.workspace.join(".git")).unwrap();
        let package = fixture.workspace.join("package.json");
        fs::write(&package, r#"{"husky":{"hooks":{"pre-commit":"npm test"}}}"#).unwrap();
        #[cfg(target_os = "linux")]
        assert_eq!(detect_reason(&fixture), Some(HOOK_CONFIG_CREATABLE));
        #[cfg(target_os = "macos")]
        {
            let Some(sandbox) = fixture.detect(false) else {
                return;
            };
            for path in [&package, &fixture.workspace.join(".huskyrc.js")] {
                let result = fixture.run(&sandbox, false, WRITE, &[path]);
                assert!(result.exit_code.is_some_and(|code| code != 0), "{path:?}");
                assert_ne!(fs::read(path).ok(), Some(b"probe".to_vec()), "{path:?}");
            }
        }
    }

    /// Fix round 4: macOS denies creating `.git`, as a directory or a file, at any depth, so a
    /// test cannot plant a repository whose config Turing's git would later read.
    #[cfg(target_os = "macos")]
    #[test]
    fn creating_git_metadata_is_denied_at_any_depth() {
        let fixture = Fixture::new();
        fs::create_dir(fixture.workspace.join("sub")).unwrap();
        let Some(sandbox) = fixture.detect(false) else {
            return;
        };
        let mkdir = "require('fs').mkdirSync(process.argv[1], { recursive: true })";
        for (script, path) in [
            (mkdir, ".git/hooks"),
            (mkdir, "sub/.Git"),
            (WRITE, ".git"),
            (WRITE, "sub/.GIT"),
        ] {
            let path = fixture.workspace.join(path);
            let result = fixture.run(&sandbox, false, script, &[&path]);
            assert!(result.exit_code.is_some_and(|code| code != 0), "{path:?}");
        }
        for path in [".git", "sub/.Git", "sub/.GIT"] {
            assert!(!fixture.workspace.join(path).exists(), "{path}");
        }
    }
}
