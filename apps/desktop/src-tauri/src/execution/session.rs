//! A long-lived MCP server process: sandboxed where the OS allows, stdin and stdout piped and
//! kept open, a bounded and redacted stderr tail, and its process tree killed on stop or drop.

use super::{
    argv, baseline_env_with, is_executable, process,
    sandbox::{self, Availability, Sandbox, ServerProfile, TaskGrants},
    toolchain, ExecutionError,
};
use crate::{
    language::process::{capture_stderr, has_exited, kill_group},
    mcp::redact::redact_text,
};
use std::{
    collections::VecDeque,
    ffi::OsString,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{mpsc, Arc, Mutex},
    thread,
};
use uuid::Uuid;

/// A server's whole environment: the baseline (with `PATH` cut to toolchain directories), its
/// private caches and its declared secrets. The sandbox probe uses it too, without secrets, so
/// it checks exactly what the real start will run.
pub(crate) fn server_env(
    command: &mut Command,
    profile: &ServerProfile<'_>,
    secrets: &[(String, String)],
    lookup: impl Fn(&str) -> Option<OsString>,
) -> Result<(), ExecutionError> {
    let inherited = lookup("PATH");
    let path = std::env::join_paths(toolchain::directories(inherited.as_deref()))
        .map_err(|_| ExecutionError::ProcessUnavailable)?;
    baseline_env_with(command, &path, profile.temp, lookup);
    command.envs(sandbox::server_cache_env(profile.data));
    command.envs(secrets.iter().map(|(name, value)| (name, value)));
    Ok(())
}

/// A bare name resolves through `PATH`; an absolute path must be an executable file.
pub(crate) fn resolve_server_program(program: &str) -> Result<PathBuf, ExecutionError> {
    let path = Path::new(program);
    if path.is_absolute() {
        return is_executable(path)
            .then(|| path.to_owned())
            .ok_or(ExecutionError::ProcessUnavailable);
    }
    // Refuses relative paths and anything else that is not a bare name.
    argv::resolve_program(program, std::env::var_os("PATH").as_deref())
}

pub(crate) struct SessionSpec<'a> {
    /// Names the sandbox identity and grant log; never reused.
    pub session_id: Uuid,
    pub program: &'a Path,
    pub args: &'a [String],
    pub cwd: &'a cap_std::fs::Dir,
    pub cwd_path: &'a Path,
    pub profile: ServerProfile<'a>,
    /// The server's declared secrets, the only variables added to the baseline environment.
    pub env: &'a [(String, String)],
    /// Durably logs a sandbox grant before it is applied.
    pub record_grant: &'a mut dyn FnMut(&Path) -> io::Result<()>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SessionSandbox {
    Sandboxed { label: &'static str },
    Unsandboxed { reason: &'static str },
}

/// The server's leader process.
enum Leader {
    Child(Child),
    /// Started in a Windows AppContainer.
    #[cfg(windows)]
    Container(std::os::windows::io::OwnedHandle),
}

type Pipes = (Box<dyn Write + Send>, Box<dyn Read + Send>);

/// What the spawn thread hands back; it keeps stderr.
struct Spawned {
    leader: Leader,
    #[cfg(windows)]
    job: crate::terminal::platform::ProcessGuard,
    io: Pipes,
    /// The Windows container's grants live as long as the server.
    sandbox: Option<Sandbox>,
}

pub(crate) struct ServerProcess {
    /// `None` once stopped, so the reaped pid is never signalled again.
    child: Option<Leader>,
    /// Killing the job kills the whole Windows process tree.
    #[cfg(windows)]
    job: Option<crate::terminal::platform::ProcessGuard>,
    io: Option<Pipes>,
    sandbox: SessionSandbox,
    /// Dropped after the tree is killed, which revokes the Windows grants through their handles.
    held: Option<Sandbox>,
    session_id: Uuid,
    stderr: StderrTail,
    /// Dropping it lets the thread that spawned the server exit.
    _owner: mpsc::Sender<()>,
}

/// A handle on a server's stderr tail that outlives the process, so a failure can show it.
#[derive(Clone, Default)]
pub(crate) struct StderrTail {
    lines: Arc<Mutex<VecDeque<String>>>,
    secrets: Arc<[String]>,
}

impl StderrTail {
    /// The last 100 stderr lines, with secret-looking lines and declared secret values redacted.
    pub(crate) fn lines(&self) -> Vec<String> {
        let secrets: Vec<&str> = self.secrets.iter().map(String::as_str).collect();
        self.lines
            .lock()
            .map(|lines| {
                lines
                    .iter()
                    .map(|line| redact_text(line, &secrets))
                    .collect()
            })
            .unwrap_or_default()
    }
}

impl ServerProcess {
    /// Starts `spec` sandboxed, or unsandboxed only when `approve_unsandboxed(reason)` agrees.
    pub(crate) fn start(
        spec: SessionSpec<'_>,
        approve_unsandboxed: &dyn Fn(&'static str) -> bool,
    ) -> Result<Self, ExecutionError> {
        Self::start_with(spec, approve_unsandboxed, sandbox::detect_for_server)
    }

    pub(crate) fn start_with(
        spec: SessionSpec<'_>,
        approve_unsandboxed: &dyn Fn(&'static str) -> bool,
        detect: impl FnOnce(
            &ServerProfile<'_>,
            Option<&Path>,
            &Path,
            &[String],
            TaskGrants<'_>,
        ) -> Availability,
    ) -> Result<Self, ExecutionError> {
        let SessionSpec {
            session_id,
            program,
            args,
            cwd,
            cwd_path,
            profile,
            env,
            record_grant,
        } = spec;
        let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
        let home = home.as_deref().map(Path::new);
        let grants = TaskGrants {
            task_id: session_id,
            record: record_grant,
        };
        let (mut command, sandbox, held) = match detect(&profile, home, program, args, grants) {
            #[cfg(any(target_os = "macos", target_os = "linux", windows))]
            Availability::Available(sandbox) => (
                sandbox.server_command(cwd, &profile, program, args)?,
                SessionSandbox::Sandboxed {
                    label: sandbox.label(),
                },
                Some(sandbox),
            ),
            Availability::Unavailable(reason) => {
                if profile.workspace.is_some() || !approve_unsandboxed(reason) {
                    return Err(ExecutionError::ProcessUnavailable);
                }
                let mut command = Command::new(program);
                command.args(args);
                (command, SessionSandbox::Unsandboxed { reason }, None)
            }
        };
        server_env(&mut command, &profile, env, |key| std::env::var_os(key))?;
        process::prepare(&mut command, cwd, cwd_path);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let stderr = StderrTail {
            lines: Arc::default(),
            secrets: env.iter().map(|(_, value)| value.clone()).collect(),
        };
        let logs = Arc::clone(&stderr.lines);
        let (spawned, child) = mpsc::channel();
        let (owner, released) = mpsc::channel::<()>();
        // bubblewrap's --die-with-parent fires when the spawning *thread* exits, so a thread
        // that lives as long as the session spawns the server, then reads its stderr.
        thread::Builder::new()
            .name("mcp-server".into())
            .spawn(move || {
                let Ok((started, stderr)) = launch(&mut command, held) else {
                    let _ = spawned.send(None);
                    return;
                };
                if spawned.send(Some(started)).is_err() {
                    return;
                }
                capture_stderr(stderr, &logs);
                let _ = released.recv();
            })
            .map_err(|_| ExecutionError::ProcessUnavailable)?;
        // The working-directory handle `prepare` uses stays borrowed until spawn has returned.
        let started = child
            .recv()
            .ok()
            .flatten()
            .ok_or(ExecutionError::ProcessUnavailable)?;
        let process = Self {
            child: Some(started.leader),
            #[cfg(windows)]
            job: Some(started.job),
            io: Some(started.io),
            sandbox,
            held: started.sandbox,
            session_id,
            stderr,
            _owner: owner,
        };
        Ok(process)
    }

    /// The server's stdin and stdout. A second call gets a closed pair.
    pub(crate) fn take_io(&mut self) -> (Box<dyn Write + Send>, Box<dyn Read + Send>) {
        self.io
            .take()
            .unwrap_or_else(|| (Box::new(io::sink()), Box::new(io::empty())))
    }

    pub(crate) fn sandbox(&self) -> SessionSandbox {
        self.sandbox
    }

    /// The last 100 stderr lines, with secret-looking lines and declared secret values redacted.
    pub(crate) fn stderr_tail(&self) -> Vec<String> {
        self.stderr.lines()
    }

    pub(crate) fn stderr(&self) -> StderrTail {
        self.stderr.clone()
    }

    /// The leader's host process id, where Turing spawned it directly (not a Windows container).
    pub(crate) fn pid(&self) -> Option<u32> {
        match self.child.as_ref()? {
            Leader::Child(child) => Some(child.id()),
            #[cfg(windows)]
            Leader::Container(_) => None,
        }
    }

    /// Leaves the exited leader unreaped, so its process group id cannot be reused before stop.
    pub(crate) fn exited(&mut self) -> bool {
        match self.child.as_mut() {
            None => true,
            Some(Leader::Child(child)) => has_exited(child),
            #[cfg(windows)]
            Some(Leader::Container(process)) => {
                !matches!(sandbox::windows::try_wait(process), Ok(None))
            }
        }
    }

    /// Kills the process tree, then revokes the session's logged sandbox grants.
    pub(crate) fn stop(mut self, grants: &[String]) -> io::Result<()> {
        self.kill_tree();
        drop(self.held.take());
        sandbox::revoke_grants(self.session_id, grants)
    }

    fn kill_tree(&mut self) {
        #[cfg(windows)]
        drop(self.job.take());
        match self.child.take() {
            Some(Leader::Child(mut child)) => {
                // The group first, while the unreaped leader still reserves its id.
                kill_group(&child);
                let _ = child.kill();
                let _ = child.wait();
            }
            #[cfg(windows)]
            Some(Leader::Container(process)) => sandbox::windows::terminate(&process),
            None => {}
        }
    }
}

impl Drop for ServerProcess {
    fn drop(&mut self) {
        self.kill_tree();
    }
}

/// Spawns the server: in the Windows container when `sandbox` holds one, else from `command`.
fn launch(
    command: &mut Command,
    sandbox: Option<Sandbox>,
) -> io::Result<(Spawned, Box<dyn Read + Send>)> {
    #[cfg(windows)]
    if let Some(sandbox) = sandbox {
        let child = sandbox.spawn_server(command)?;
        let spawned = Spawned {
            leader: Leader::Container(child.process),
            job: child.job,
            io: (Box::new(child.stdin), Box::new(child.stdout)),
            sandbox: Some(sandbox),
        };
        return Ok((spawned, Box::new(child.stderr)));
    }
    #[cfg(not(windows))]
    let mut child = command.spawn()?;
    #[cfg(windows)]
    let (mut child, job) = process::spawn_guarded(command)?;
    let pipes = (child.stdin.take(), child.stdout.take(), child.stderr.take());
    let (Some(stdin), Some(stdout), Some(stderr)) = pipes else {
        kill_group(&child);
        let _ = child.kill();
        let _ = child.wait();
        return Err(io::ErrorKind::BrokenPipe.into());
    };
    let spawned = Spawned {
        leader: Leader::Child(child),
        #[cfg(windows)]
        job,
        io: (Box::new(stdin), Box::new(stdout)),
        sandbox,
    };
    Ok((spawned, Box::new(stderr)))
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
mod tests {
    use super::*;
    use crate::execution::sandbox::isolated_tempdir;
    use cap_std::{ambient_authority, fs::Dir};
    use std::{
        cell::RefCell,
        fs,
        io::{BufRead, BufReader},
        net::TcpListener,
        time::{Duration, Instant},
    };

    struct Fixture {
        _root: tempfile::TempDir,
        data: PathBuf,
        temp: PathBuf,
        home: PathBuf,
        workspace: PathBuf,
        node: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let root = isolated_tempdir();
            let [data, temp, home, workspace] = ["data", "temp", "home", "workspace"].map(|name| {
                let path = root.path().join(name);
                fs::create_dir(&path).unwrap();
                path
            });
            Self {
                node: resolve_server_program("node").expect("node on PATH"),
                _root: root,
                data,
                temp,
                home,
                workspace,
            }
        }

        fn spec_parts(&self, script: &str, extra: &[&str]) -> (Dir, Vec<String>) {
            let path = self.data.join("server.js");
            fs::write(&path, script).unwrap();
            let mut args = vec![path.to_str().unwrap().to_owned()];
            args.extend(extra.iter().map(|arg| (*arg).to_owned()));
            (
                Dir::open_ambient_dir(&self.data, ambient_authority()).unwrap(),
                args,
            )
        }

        /// Starts `script` sandboxed; `None` skips the test where no sandbox exists locally.
        fn start(
            &self,
            script: &str,
            extra: &[&str],
            env: &[(String, String)],
        ) -> Option<ServerProcess> {
            let (cwd, args) = self.spec_parts(script, extra);
            let declined = RefCell::new(None);
            let started = ServerProcess::start(
                SessionSpec {
                    session_id: Uuid::new_v4(),
                    program: &self.node,
                    args: &args,
                    cwd: &cwd,
                    cwd_path: &self.data,
                    profile: self.profile(),
                    env,
                    record_grant: &mut |_| Ok(()),
                },
                &|reason| {
                    *declined.borrow_mut() = Some(reason);
                    false
                },
            );
            match started {
                Ok(process) => {
                    assert!(matches!(
                        process.sandbox(),
                        SessionSandbox::Sandboxed { .. }
                    ));
                    Some(process)
                }
                Err(error) => {
                    let reason = declined.into_inner().unwrap_or("no reason");
                    assert!(
                        std::env::var_os("TURING_CI_REQUIRE_SANDBOX").is_none(),
                        "server sandbox unavailable: {reason} ({error:?})"
                    );
                    eprintln!("Server sandbox test skipped: {reason}");
                    None
                }
            }
        }

        fn profile(&self) -> ServerProfile<'_> {
            ServerProfile {
                data: &self.data,
                temp: &self.temp,
                workspace: None,
            }
        }
    }

    fn read_line(reader: &mut impl BufRead, process: &ServerProcess) -> String {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert!(
            !line.is_empty(),
            "server closed stdout; stderr: {:?}",
            process.stderr_tail()
        );
        line.trim_end().to_owned()
    }

    fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
        // CI hosts can be several times slower than a laptop.
        let deadline = Instant::now() + Duration::from_secs(120);
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting: {what}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn workspace_grants_enforce_read_write_and_secret_boundaries() {
        use crate::execution::sandbox::WorkspaceGrant;
        use crate::mcp::store::WorkspaceAccess;

        for access in [WorkspaceAccess::Read, WorkspaceAccess::ReadWrite] {
            let fixture = Fixture::new();
            for name in ["src", ".aws", ".docker", ".git", ".husky"] {
                fs::create_dir(fixture.workspace.join(name)).unwrap();
            }
            for name in [
                "README",
                ".env",
                ".aws/config",
                ".docker/config.json",
                ".git/config",
            ] {
                fs::write(fixture.workspace.join(name), "test marker").unwrap();
            }
            fs::hard_link(
                fixture.workspace.join(".env"),
                fixture.workspace.join("alias"),
            )
            .unwrap();
            std::os::unix::fs::symlink(".env", fixture.workspace.join("linked")).unwrap();
            let script = r#"
                const fs = require('fs');
                const attempt = run => { try { run(); return true; } catch { return false; } };
                const read = file => attempt(() => fs.readFileSync(file));
                const write = file => attempt(() => fs.writeFileSync(file, 'change'));
                const check = () => console.log(JSON.stringify({
                    ordinary: read('README'),
                    write: write('src/a.txt'),
                    env: read('.env'),
                    late: read('src/.env.local'),
                    config: read('.docker/config.json'),
                    aws: read('.aws/config'),
                    git: read('.git/config'),
                    alias: read('alias'),
                    symlink: read('linked'),
                    gitWrite: write('.git/new'),
                    hookWrite: write('.husky/pre-commit'),
                    secretWrite: write('.env'),
                    linkSecret: attempt(() => fs.linkSync('.env', 'new-link')),
                    renameConfig: attempt(() => fs.renameSync('.docker', 'renamed')),
                }));
                check();
                require('readline').createInterface({input: process.stdin}).once('line', check);
            "#;
            let (_, args) = fixture.spec_parts(script, &[]);
            let workspace = Dir::open_ambient_dir(&fixture.workspace, ambient_authority()).unwrap();
            let mut process = ServerProcess::start(
                SessionSpec {
                    session_id: Uuid::new_v4(),
                    program: &fixture.node,
                    args: &args,
                    cwd: &workspace,
                    cwd_path: &fixture.workspace,
                    profile: ServerProfile {
                        workspace: Some(WorkspaceGrant {
                            root: &fixture.workspace,
                            directory: &workspace,
                            access,
                            use_as_cwd: true,
                        }),
                        ..fixture.profile()
                    },
                    env: &[],
                    record_grant: &mut |_| Ok(()),
                },
                &|_| panic!("a grant must never offer unsandboxed execution"),
            )
            .unwrap();
            let (mut stdin, out) = process.take_io();
            let mut out = BufReader::new(out);
            for turn in 0..2 {
                if turn == 1 {
                    fs::write(fixture.workspace.join("src/.env.local"), "late secret").unwrap();
                    writeln!(stdin, "check again").unwrap();
                    stdin.flush().unwrap();
                }
                let result: serde_json::Value =
                    serde_json::from_str(&read_line(&mut out, &process)).unwrap();
                assert_eq!(
                    result,
                    serde_json::json!({
                        "ordinary": true, "write": access == WorkspaceAccess::ReadWrite,
                        "env": false, "late": false, "config": false, "aws": false,
                        "git": false, "alias": false, "symlink": false, "gitWrite": false,
                        "hookWrite": false, "secretWrite": false, "linkSecret": false, "renameConfig": false
                    })
                );
            }
            process.stop(&[]).unwrap();
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn workspace_grant_rejects_a_replaced_registered_directory() {
        use crate::{execution::sandbox::WorkspaceGrant, mcp::store::WorkspaceAccess};
        let fixture = Fixture::new();
        let approved = Dir::open_ambient_dir(&fixture.workspace, ambient_authority()).unwrap();
        fs::rename(
            &fixture.workspace,
            fixture.workspace.with_file_name("moved"),
        )
        .unwrap();
        fs::create_dir(&fixture.workspace).unwrap();
        let (cwd, args) = fixture.spec_parts("", &[]);
        let result = ServerProcess::start(
            SessionSpec {
                session_id: Uuid::new_v4(),
                program: &fixture.node,
                args: &args,
                cwd: &cwd,
                cwd_path: &fixture.data,
                profile: ServerProfile {
                    workspace: Some(WorkspaceGrant {
                        root: &fixture.workspace,
                        directory: &approved,
                        access: WorkspaceAccess::Read,
                        use_as_cwd: false,
                    }),
                    ..fixture.profile()
                },
                env: &[],
                record_grant: &mut |_| Ok(()),
            },
            &|_| panic!("a workspace grant must never fall back to unsandboxed execution"),
        );
        assert!(matches!(result, Err(ExecutionError::ProcessUnavailable)));
    }

    #[test]
    fn stdin_and_stdout_stay_open_for_a_conversation() {
        let fixture = Fixture::new();
        let script = "require('readline').createInterface({ input: process.stdin })\
            .on('line', (line) => process.stdout.write('echo:' + line + '\\n'));";
        let Some(mut process) = fixture.start(script, &[], &[]) else {
            return;
        };
        let (mut stdin, stdout) = process.take_io();
        let mut stdout = BufReader::new(stdout);
        for turn in 0..3 {
            writeln!(stdin, "turn {turn}").unwrap();
            stdin.flush().unwrap();
            assert_eq!(
                read_line(&mut stdout, &process),
                format!("echo:turn {turn}")
            );
        }
        assert!(!process.exited());
        process.stop(&[]).unwrap();
    }

    #[test]
    fn server_cannot_write_outside_its_data_and_temp_dirs() {
        let fixture = Fixture::new();
        let script = "const fs = require('fs');\
            for (const dir of process.argv.slice(2)) {\
              try { fs.writeFileSync(dir + '/turing-probe', 'x'); } catch (error) {}\
            }\
            console.log('done');";
        let dirs = [
            &fixture.data,
            &fixture.temp,
            &fixture.home,
            &fixture.workspace,
        ]
        .map(|dir| dir.to_str().unwrap());
        let Some(mut process) = fixture.start(script, &dirs, &[]) else {
            return;
        };
        let (_stdin, stdout) = process.take_io();
        assert_eq!(read_line(&mut BufReader::new(stdout), &process), "done");
        assert!(fixture.data.join("turing-probe").exists());
        assert!(fixture.temp.join("turing-probe").exists());
        assert!(!fixture.home.join("turing-probe").exists());
        assert!(!fixture.workspace.join("turing-probe").exists());
    }

    #[test]
    fn workspace_is_unreadable_without_a_grant() {
        let fixture = Fixture::new();
        let readme = fixture.workspace.join("README");
        fs::write(&readme, "workspace contents").unwrap();
        let script = "try { require('fs').readFileSync(process.argv[2]); console.log('READ'); }\
            catch (error) { console.log(error.code); }";
        let Some(mut process) = fixture.start(script, &[readme.to_str().unwrap()], &[]) else {
            return;
        };
        let (_stdin, stdout) = process.take_io();
        let code = read_line(&mut BufReader::new(stdout), &process);
        // bubblewrap leaves the workspace out of the mount tree altogether.
        assert!(
            ["EACCES", "EPERM", "ENOENT"].contains(&code.as_str()),
            "{code}"
        );
    }

    #[test]
    fn network_is_available_to_servers() {
        let fixture = Fixture::new();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port().to_string();
        let script = "require('net').connect(Number(process.argv[2]), '127.0.0.1', () => {\
              console.log('connected'); process.exit(0);\
            }).on('error', (error) => console.log(error.code));";
        let Some(mut process) = fixture.start(script, &[&port], &[]) else {
            return;
        };
        let (_stdin, stdout) = process.take_io();
        assert_eq!(
            read_line(&mut BufReader::new(stdout), &process),
            "connected"
        );
    }

    #[test]
    fn server_env_is_the_baseline_plus_private_caches_and_declared_secrets() {
        let parent = [
            ("HOME", "/home/dev"),
            ("PATH", "/usr/bin"),
            ("FOO_TOKEN", "parent-only-value"),
            ("NODE_OPTIONS", "--require planted.js"),
        ];
        let lookup = |key: &str| {
            parent
                .iter()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| OsString::from(value))
        };
        let (data, temp) = (Path::new("/srv/data"), Path::new("/srv/temp"));
        let profile = ServerProfile {
            data,
            temp,
            workspace: None,
        };
        let secrets = [("MCP_KEY".to_owned(), "declared-value".to_owned())];
        let mut command = Command::new("server");
        server_env(&mut command, &profile, &secrets, lookup).unwrap();
        let env: std::collections::HashMap<_, _> = command
            .get_envs()
            .map(|(name, value)| (name.to_str().unwrap(), value.map(Path::new)))
            .collect();
        let path = std::env::join_paths(toolchain::directories(Some("/usr/bin".as_ref()))).unwrap();
        assert_eq!(env["PATH"], Some(Path::new(&path)));
        assert_eq!(env["HOME"], Some(Path::new("/home/dev")));
        assert_eq!(env["TMPDIR"], Some(temp));
        assert_eq!(env["MCP_KEY"], Some(Path::new("declared-value")));
        assert_eq!(
            env["npm_config_cache"],
            Some(data.join("cache/npm").as_path())
        );
        assert!(!env.contains_key("FOO_TOKEN"));
        assert!(!env.contains_key("NODE_OPTIONS"));
        assert!(!env.contains_key("CARGO_HOME"));
    }

    #[test]
    fn a_running_server_sees_only_its_constructed_env() {
        let fixture = Fixture::new();
        let script = "console.log(JSON.stringify(process.env));";
        let env = [("MCP_KEY".to_owned(), "declared-value".to_owned())];
        let Some(mut process) = fixture.start(script, &[], &env) else {
            return;
        };
        let (_stdin, stdout) = process.take_io();
        let seen: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(&read_line(&mut BufReader::new(stdout), &process)).unwrap();
        assert_eq!(seen["MCP_KEY"], "declared-value");
        // The test process has many more variables (cargo's among them); none may leak.
        let mut expected = Command::new("node");
        server_env(&mut expected, &fixture.profile(), &env, |key| {
            std::env::var_os(key)
        })
        .unwrap();
        let allowed: Vec<_> = expected
            .get_envs()
            .map(|(key, _)| key.to_str().unwrap().to_owned())
            .collect();
        // bubblewrap's --chdir sets PWD; it may only name the server's own working directory.
        let data = fixture.data.canonicalize().unwrap();
        let own_pwd =
            |key: &str, value: &serde_json::Value| key == "PWD" && value.as_str() == data.to_str();
        for (key, value) in &seen {
            assert!(
                allowed.contains(key) || own_pwd(key, value),
                "unexpected variable {key}={value}"
            );
        }
    }

    #[test]
    fn the_probe_runs_with_the_environment_the_server_gets() {
        use std::os::unix::fs::PermissionsExt;

        // The probe and start differ observably only when PATH has a relative entry (which
        // would resolve inside the server's writable data directory), so the check reruns in
        // a child test process with one, instead of changing this process's environment.
        const CHILD: &str = "TURING_PROBE_ENV_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let mut path = std::ffi::OsString::from("relative-bin:");
            path.push(std::env::var_os("PATH").unwrap_or_default());
            let status = Command::new(std::env::current_exe().unwrap())
                .args([
                    "execution::session::tests::the_probe_runs_with_the_environment_the_server_gets",
                    "--exact",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .env("PATH", path)
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        let fixture = Fixture::new();
        // Rejects `--version`, so detection probes with the server command itself.
        let script = fixture.data.join("server.sh");
        fs::write(
            &script,
            "#!/bin/sh\n[ \"$1\" = --version ] && exit 3\n\
             echo \"$PATH|$npm_config_cache|$TMPDIR\" >> \"$(dirname \"$0\")/seen\"\n",
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        let cwd = Dir::open_ambient_dir(&fixture.data, ambient_authority()).unwrap();
        let declined = RefCell::new(None);
        let started = ServerProcess::start(
            SessionSpec {
                session_id: Uuid::new_v4(),
                program: &script,
                args: &[],
                cwd: &cwd,
                cwd_path: &fixture.data,
                profile: fixture.profile(),
                env: &[],
                record_grant: &mut |_| Ok(()),
            },
            &|reason| {
                *declined.borrow_mut() = Some(reason);
                false
            },
        );
        let Ok(process) = started else {
            let reason = declined.into_inner();
            assert!(
                std::env::var_os("TURING_CI_REQUIRE_SANDBOX").is_none(),
                "server sandbox unavailable: {reason:?}"
            );
            return;
        };
        let seen = fixture.data.join("seen");
        wait_until("probe and server both ran", || {
            fs::read_to_string(&seen).is_ok_and(|text| text.lines().count() == 2)
        });
        drop(process);
        let text = fs::read_to_string(&seen).unwrap();
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(lines[0], lines[1]);
        assert!(lines[0].contains("/cache/npm|"), "{}", lines[0]);
        assert!(!lines[0].contains("relative-bin"), "{}", lines[0]);
    }

    fn running(marker: &str) -> usize {
        let output = Command::new("pgrep").args(["-f", marker]).output().unwrap();
        String::from_utf8_lossy(&output.stdout).lines().count()
    }

    #[test]
    fn stop_kills_the_process_tree_and_drop_does_too() {
        let fixture = Fixture::new();
        // The child writes `ready` from its own code, so it is running, not just forked.
        let script = "const [marker, ready] = process.argv.slice(2);\
            require('child_process').spawn(process.execPath, ['-e',\
              'require(\"fs\").writeFileSync(process.argv[2], \"\"); setInterval(() => {}, 1000)',\
              marker, ready], { stdio: 'ignore' });\
            setInterval(() => {}, 1000);";
        for stop in [true, false] {
            let marker = Uuid::new_v4().to_string();
            let ready = fixture.data.join(format!("ready-{marker}"));
            let Some(process) = fixture.start(script, &[&marker, ready.to_str().unwrap()], &[])
            else {
                return;
            };
            wait_until("child ready", || ready.exists());
            assert!(running(&marker) >= 2);
            if stop {
                process.stop(&[]).unwrap();
            } else {
                drop(process);
            }
            wait_until("process tree killed", || running(&marker) == 0);
        }
    }

    #[test]
    fn stop_and_drop_kill_descendants_after_the_leader_exits() {
        let root = isolated_tempdir();
        let path = root.path();
        let cwd = Dir::open_ambient_dir(path, ambient_authority()).unwrap();
        let args = [
            "-c".to_owned(),
            "(printf 'ready\\n'; exec /bin/sleep 60) & exit 7".to_owned(),
        ];
        for stop in [true, false] {
            let mut process = ServerProcess::start_with(
                SessionSpec {
                    session_id: Uuid::new_v4(),
                    program: Path::new("/bin/sh"),
                    args: &args,
                    cwd: &cwd,
                    cwd_path: path,
                    profile: ServerProfile {
                        data: path,
                        temp: path,
                        workspace: None,
                    },
                    env: &[],
                    record_grant: &mut |_| Ok(()),
                },
                &|_| true,
                |_, _, _, _, _| Availability::Unavailable("forced for the test"),
            )
            .unwrap();
            let (_, stdout) = process.take_io();
            let (events, observed) = mpsc::channel();
            let reader = thread::spawn(move || {
                let mut stdout = BufReader::new(stdout);
                let mut line = String::new();
                stdout.read_line(&mut line).unwrap();
                assert_eq!(line, "ready\n");
                events.send(()).unwrap();
                // Sleep inherits stdout, so EOF means the remaining descendant stopped.
                assert_eq!(stdout.read_line(&mut line).unwrap(), 0);
                events.send(()).unwrap();
            });

            let timeout = Duration::from_secs(5);
            observed.recv_timeout(timeout).unwrap();
            wait_until("leader exited", || process.exited());
            assert_eq!(observed.try_recv(), Err(mpsc::TryRecvError::Empty));
            if stop {
                process.stop(&[]).unwrap();
            } else {
                drop(process);
            }
            observed.recv_timeout(timeout).unwrap();
            reader.join().unwrap();
        }
    }

    #[test]
    fn stderr_tail_is_bounded_and_redacted() {
        let fixture = Fixture::new();
        let script = "for (let i = 0; i < 150; i++) {\
              process.stderr.write(i === 120 ? 'token=abc123\\n'\
                : i === 130 ? 'value ' + process.env.MCP_KEY + '\\n' : 'line ' + i + '\\n');\
            }\
            setInterval(() => {}, 1000);";
        let env = [("MCP_KEY".to_owned(), "declared-value".to_owned())];
        let Some(process) = fixture.start(script, &[], &env) else {
            return;
        };
        wait_until("stderr captured", || {
            process.stderr_tail().last().map(String::as_str) == Some("line 149")
        });
        let tail = process.stderr_tail();
        assert_eq!(tail.len(), 100);
        assert_eq!(tail[0], "line 50");
        assert_eq!(tail[70], "[redacted]");
        assert_eq!(tail[80], "value [redacted]");
        assert!(!tail.iter().any(|line| line.contains("declared-value")));
    }

    #[test]
    fn unsandboxed_start_requires_approval() {
        let fixture = Fixture::new();
        let (cwd, args) = fixture.spec_parts("setInterval(() => {}, 1000);", &[]);
        for approve in [false, true] {
            let asked = RefCell::new(Vec::new());
            let started = ServerProcess::start_with(
                SessionSpec {
                    session_id: Uuid::new_v4(),
                    program: &fixture.node,
                    args: &args,
                    cwd: &cwd,
                    cwd_path: &fixture.data,
                    profile: fixture.profile(),
                    env: &[],
                    record_grant: &mut |_| Ok(()),
                },
                &|reason| {
                    asked.borrow_mut().push(reason);
                    approve
                },
                |_, _, _, _, _| Availability::Unavailable("forced for the test"),
            );
            assert_eq!(asked.into_inner(), ["forced for the test"]);
            match started {
                Ok(process) => {
                    assert!(approve);
                    assert_eq!(
                        process.sandbox(),
                        SessionSandbox::Unsandboxed {
                            reason: "forced for the test"
                        }
                    );
                    process.stop(&[]).unwrap();
                }
                Err(error) => {
                    assert!(!approve);
                    assert_eq!(error, ExecutionError::ProcessUnavailable);
                }
            }
        }
    }

    #[test]
    fn preview_names_the_sandbox_detection_picks() {
        let fixture = Fixture::new();
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let preview =
            sandbox::preview_for_server(&fixture.profile(), home.as_deref(), &fixture.node);
        let Some(process) = fixture.start("", &[], &[]) else {
            return;
        };
        let SessionSandbox::Sandboxed { label } = process.sandbox() else {
            unreachable!("start asserts a sandbox");
        };
        // Linux may preview "bubblewrap, or Landlock ..." when both are candidates.
        assert!(preview.is_ok_and(|text| text.contains(label.split(' ').next().unwrap())));
    }

    #[test]
    fn server_programs_are_bare_names_or_absolute_executables() {
        let fixture = Fixture::new();
        assert_eq!(
            resolve_server_program(fixture.node.to_str().unwrap()).unwrap(),
            fixture.node
        );
        let plain = fixture.data.join("plain");
        fs::write(&plain, "").unwrap();
        for refused in ["", "./node", "bin/node", plain.to_str().unwrap()] {
            assert_eq!(
                resolve_server_program(refused),
                Err(ExecutionError::ProcessUnavailable),
                "{refused}"
            );
        }
    }
}

/// Start approval and the Windows AppContainer session, on every OS.
#[cfg(test)]
mod platform_tests {
    use super::*;
    use crate::execution::sandbox::isolated_tempdir;
    use cap_std::{ambient_authority, fs::Dir};
    use std::{cell::RefCell, fs};

    struct Fixture {
        _root: tempfile::TempDir,
        data: PathBuf,
        temp: PathBuf,
        /// Not granted to any server; holds the Windows runner and grant logs.
        #[cfg_attr(not(windows), allow(dead_code))]
        outside: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let root = isolated_tempdir();
            let [data, temp, outside] = ["data", "temp", "outside"].map(|name| {
                let path = root.path().join(name);
                fs::create_dir(&path).unwrap();
                path.canonicalize().unwrap()
            });
            Self {
                _root: root,
                data,
                temp,
                outside,
            }
        }

        fn profile(&self) -> ServerProfile<'_> {
            ServerProfile {
                data: &self.data,
                temp: &self.temp,
                workspace: None,
            }
        }

        fn start(
            &self,
            session_id: Uuid,
            program: &Path,
            args: &[String],
            record_grant: &mut dyn FnMut(&Path) -> io::Result<()>,
            approve: &dyn Fn(&'static str) -> bool,
        ) -> Result<ServerProcess, ExecutionError> {
            let cwd = Dir::open_ambient_dir(&self.data, ambient_authority()).unwrap();
            ServerProcess::start(
                SessionSpec {
                    session_id,
                    program,
                    args,
                    cwd: &cwd,
                    cwd_path: &self.data,
                    profile: self.profile(),
                    env: &[],
                    record_grant,
                },
                approve,
            )
        }
    }

    #[test]
    fn node_family_servers_need_start_approval_on_windows() {
        let fixture = Fixture::new();
        let node = resolve_server_program("node").expect("node on PATH");
        let args = ["-e".to_owned(), "setInterval(() => {}, 1000)".to_owned()];
        for approve in [false, true] {
            let asked = RefCell::new(Vec::new());
            let mut grants = 0;
            let started = fixture.start(
                Uuid::new_v4(),
                &node,
                &args,
                &mut |_| {
                    grants += 1;
                    Ok(())
                },
                &|reason| {
                    asked.borrow_mut().push(reason);
                    approve
                },
            );
            let asked = asked.into_inner();
            if cfg!(windows) {
                assert_eq!(asked, [sandbox::WINDOWS_NODE_UNSANDBOXED]);
                // Refused before any grant: nothing is logged, nothing is granted.
                assert_eq!(grants, 0);
                match started {
                    Ok(mut process) => {
                        assert!(approve);
                        assert_eq!(
                            process.sandbox(),
                            SessionSandbox::Unsandboxed {
                                reason: sandbox::WINDOWS_NODE_UNSANDBOXED
                            }
                        );
                        assert!(!process.exited());
                        process.stop(&[]).unwrap();
                    }
                    Err(error) => {
                        assert!(!approve);
                        assert_eq!(error, ExecutionError::ProcessUnavailable);
                    }
                }
            } else {
                assert!(!asked.contains(&"Node cannot run in the Windows sandbox"));
                if std::env::var_os("TURING_CI_REQUIRE_SANDBOX").is_some() {
                    assert!(asked.is_empty(), "{asked:?}");
                    started.unwrap().stop(&[]).unwrap();
                }
            }
        }
        for program in ["npx", "npx.cmd", "pnpm", "node.exe"] {
            let preview = sandbox::preview_for_server(&fixture.profile(), None, Path::new(program));
            assert_eq!(
                preview == Err(sandbox::WINDOWS_NODE_UNSANDBOXED),
                cfg!(windows),
                "{program}"
            );
        }
    }

    /// A line server outside the Node family: a renamed copy of node.exe (as in the v0.3
    /// conformance tests) running an inline script, so Node never resolves a script path.
    /// It sits under the fixture root, which on CI is inside the profile and so gets the
    /// program-file read grant. `write <path>` answers `wrote` or the error code.
    #[cfg(windows)]
    fn runner(fixture: &Fixture) -> (PathBuf, Vec<String>) {
        let node = resolve_server_program("node").expect("node on PATH");
        let program = fixture.outside.join("runner.exe");
        fs::copy(node, &program).unwrap();
        let script = "console.log('ready');\
            require('readline').createInterface({ input: process.stdin }).on('line', (line) => {\
              if (!line.startsWith('write ')) return console.log('echo:' + line);\
              try { require('fs').writeFileSync(line.slice(6), 'x'); console.log('wrote'); }\
              catch (error) { console.log(error.code); }\
            });";
        (program, vec!["-e".to_owned(), script.to_owned()])
    }

    /// Reads stdout on its own thread, so a server that never answers fails the test instead
    /// of hanging the single-threaded Windows CI step.
    #[cfg(windows)]
    fn lines(stdout: Box<dyn Read + Send>) -> mpsc::Receiver<String> {
        use std::io::BufRead;
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || {
            for line in io::BufReader::new(stdout).lines() {
                let Ok(line) = line else { return };
                if sender.send(line.trim_end().to_owned()).is_err() {
                    return;
                }
            }
        });
        receiver
    }

    /// The next stdout line within 60 s. On failure the panic drops the session, killing it.
    #[cfg(windows)]
    fn next_line(lines: &mpsc::Receiver<String>, process: &ServerProcess) -> String {
        lines
            .recv_timeout(std::time::Duration::from_secs(60))
            .unwrap_or_else(|error| {
                panic!(
                    "no server output ({error}); stderr: {:?}",
                    process.stderr_tail()
                )
            })
    }

    #[cfg(windows)]
    fn send(stdin: &mut dyn Write, line: &str) {
        writeln!(stdin, "{line}").unwrap();
        stdin.flush().unwrap();
    }

    #[cfg(windows)]
    fn sandboxed(started: Result<ServerProcess, ExecutionError>) -> ServerProcess {
        let process = started.expect("the AppContainer server start");
        assert_eq!(
            process.sandbox(),
            SessionSandbox::Sandboxed {
                label: "Windows AppContainer"
            }
        );
        process
    }

    #[cfg(windows)]
    #[test]
    fn appcontainer_server_keeps_stdin_open_and_is_confined() {
        let fixture = Fixture::new();
        let (program, args) = runner(&fixture);
        let mut process = sandboxed(fixture.start(
            Uuid::new_v4(),
            &program,
            &args,
            &mut |_| Ok(()),
            &|reason| panic!("asked to run unsandboxed: {reason}"),
        ));
        let (mut stdin, stdout) = process.take_io();
        let stdout = lines(stdout);
        assert_eq!(next_line(&stdout, &process), "ready");
        for turn in 0..3 {
            send(&mut stdin, &format!("turn {turn}"));
            assert_eq!(next_line(&stdout, &process), format!("echo:turn {turn}"));
        }
        let [inside, outside] = [&fixture.data, &fixture.outside].map(|dir| dir.join("probe"));
        send(&mut stdin, &format!("write {}", inside.display()));
        assert_eq!(next_line(&stdout, &process), "wrote");
        send(&mut stdin, &format!("write {}", outside.display()));
        let code = next_line(&stdout, &process);
        assert!(["EPERM", "EACCES"].contains(&code.as_str()), "{code}");
        assert!(inside.is_file());
        assert!(!outside.exists());
        assert!(!process.exited());
        process.stop(&[]).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn session_grants_are_logged_before_acl_and_revoked_on_stop() {
        use crate::execution::sandbox::windows::{profile_exists, session_has_allow_ace};
        use crate::mcp::grants::GrantLog;

        let fixture = Fixture::new();
        let logs = fixture.outside.join("grants");
        let session = Uuid::new_v4();
        let mut log = GrantLog::create(&logs, session).unwrap();
        let (program, args) = runner(&fixture);
        let process = sandboxed(fixture.start(
            session,
            &program,
            &args,
            &mut |path| {
                assert!(
                    !session_has_allow_ace(path, session),
                    "{path:?} applied first"
                );
                log.record(path)
            },
            &|reason| panic!("asked to run unsandboxed: {reason}"),
        ));
        let logged: Vec<String> = log.paths().to_vec();
        for dir in [&fixture.data, &fixture.temp] {
            assert!(
                logged.contains(&dir.to_str().unwrap().to_owned()),
                "{logged:?}"
            );
        }
        let home = PathBuf::from(std::env::var_os("USERPROFILE").unwrap())
            .canonicalize()
            .unwrap();
        let toolchain = home.join(".cargo").join("bin");
        if toolchain.canonicalize().is_ok_and(|path| path == toolchain) {
            assert!(
                logged.contains(&toolchain.to_str().unwrap().to_owned()),
                "{logged:?}"
            );
        }
        for path in &logged {
            assert!(session_has_allow_ace(Path::new(path), session), "{path}");
        }
        assert!(profile_exists(session));
        process.stop(&logged).unwrap();
        for path in &logged {
            assert!(!session_has_allow_ace(Path::new(path), session), "{path}");
        }
        assert!(!profile_exists(session));
        log.finish().unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn crash_recovery_revokes_session_grants() {
        use crate::execution::sandbox::windows::{profile_exists, session_has_allow_ace};
        use crate::mcp::grants::{recover_stale, GrantLog};

        let fixture = Fixture::new();
        let logs = fixture.outside.join("grants");
        let session = Uuid::new_v4();
        let mut log = GrantLog::create(&logs, session).unwrap();
        let (program, args) = runner(&fixture);
        let mut process = sandboxed(fixture.start(
            session,
            &program,
            &args,
            &mut |path| log.record(path),
            &|reason| panic!("asked to run unsandboxed: {reason}"),
        ));
        let logged: Vec<String> = log.paths().to_vec();
        // A crash: the server ends (its stdin closes), but no stop or drop runs and the log
        // stays behind.
        drop(process.take_io());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        while !process.exited() {
            assert!(std::time::Instant::now() < deadline, "server did not exit");
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        std::mem::forget(process);
        std::mem::forget(log);
        crate::mcp::grants::simulate_crash(&logs, session);
        assert!(logged
            .iter()
            .all(|path| session_has_allow_ace(Path::new(path), session)));
        assert!(profile_exists(session));

        assert_eq!(recover_stale(&logs).unwrap(), 1);
        for path in &logged {
            assert!(!session_has_allow_ace(Path::new(path), session), "{path}");
        }
        assert!(!profile_exists(session));
        assert!(!logs.join(format!("{session}.json")).exists());
    }
}
