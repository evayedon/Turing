//! A long-lived MCP server process: sandboxed where the OS allows, stdin and stdout piped and
//! kept open, a bounded and redacted stderr tail, and its process tree killed on stop or drop.

use super::{
    argv, baseline_env_with, is_executable, process,
    sandbox::{self, Availability, ServerProfile, TaskGrants},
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
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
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

pub(crate) struct ServerProcess {
    /// `None` once stopped, so the reaped pid is never signalled again.
    child: Option<Child>,
    io: Option<(ChildStdin, ChildStdout)>,
    sandbox: SessionSandbox,
    session_id: Uuid,
    stderr: Arc<Mutex<VecDeque<String>>>,
    secrets: Vec<String>,
    /// Dropping it lets the thread that spawned the server exit.
    _owner: mpsc::Sender<()>,
}

impl ServerProcess {
    /// Starts `spec` sandboxed, or unsandboxed only when `approve_unsandboxed(reason)` agrees.
    pub(crate) fn start(
        spec: SessionSpec<'_>,
        approve_unsandboxed: &dyn Fn(&'static str) -> bool,
    ) -> Result<Self, ExecutionError> {
        Self::start_with(spec, approve_unsandboxed, sandbox::detect_for_server)
    }

    fn start_with(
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
        let (mut command, sandbox) = match detect(&profile, home, program, args, grants) {
            #[cfg(any(target_os = "macos", target_os = "linux", windows))]
            Availability::Available(sandbox) => (
                sandbox.server_command(cwd, &profile, program, args)?,
                SessionSandbox::Sandboxed {
                    label: sandbox.label(),
                },
            ),
            Availability::Unavailable(reason) => {
                if !approve_unsandboxed(reason) {
                    return Err(ExecutionError::ProcessUnavailable);
                }
                let mut command = Command::new(program);
                command.args(args);
                (command, SessionSandbox::Unsandboxed { reason })
            }
        };
        server_env(&mut command, &profile, env, |key| std::env::var_os(key))?;
        process::prepare(&mut command, cwd, cwd_path);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let stderr = Arc::default();
        let logs = Arc::clone(&stderr);
        let (spawned, child) = mpsc::channel();
        let (owner, released) = mpsc::channel::<()>();
        // bubblewrap's --die-with-parent fires when the spawning *thread* exits, so a thread
        // that lives as long as the session spawns the server, then reads its stderr.
        thread::Builder::new()
            .name("mcp-server".into())
            .spawn(move || {
                let mut child = match command.spawn() {
                    Ok(child) => child,
                    Err(_) => {
                        let _ = spawned.send(None);
                        return;
                    }
                };
                let stderr = child.stderr.take();
                if spawned.send(Some(child)).is_err() {
                    return;
                }
                if let Some(stderr) = stderr {
                    capture_stderr(stderr, &logs);
                }
                let _ = released.recv();
            })
            .map_err(|_| ExecutionError::ProcessUnavailable)?;
        // The working-directory handle `prepare` uses stays borrowed until spawn has returned.
        let mut child = child
            .recv()
            .ok()
            .flatten()
            .ok_or(ExecutionError::ProcessUnavailable)?;
        let io = child.stdin.take().zip(child.stdout.take());
        let process = Self {
            child: Some(child),
            io,
            sandbox,
            session_id,
            stderr,
            secrets: env.iter().map(|(_, value)| value.clone()).collect(),
            _owner: owner,
        };
        if process.io.is_none() {
            return Err(ExecutionError::Internal);
        }
        Ok(process)
    }

    /// The server's stdin and stdout. A second call gets a closed pair.
    pub(crate) fn take_io(&mut self) -> (Box<dyn Write + Send>, Box<dyn Read + Send>) {
        match self.io.take() {
            Some((stdin, stdout)) => (Box::new(stdin), Box::new(stdout)),
            None => (Box::new(io::sink()), Box::new(io::empty())),
        }
    }

    pub(crate) fn sandbox(&self) -> SessionSandbox {
        self.sandbox
    }

    /// The last 100 stderr lines, with secret-looking lines and declared secret values redacted.
    pub(crate) fn stderr_tail(&self) -> Vec<String> {
        let secrets: Vec<&str> = self.secrets.iter().map(String::as_str).collect();
        self.stderr
            .lock()
            .map(|lines| {
                lines
                    .iter()
                    .map(|line| redact_text(line, &secrets))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Leaves the exited leader unreaped, so its process group id cannot be reused before stop.
    pub(crate) fn exited(&mut self) -> bool {
        self.child.as_mut().is_none_or(has_exited)
    }

    /// Kills the process tree, then revokes the session's logged sandbox grants.
    pub(crate) fn stop(mut self, grants: &[String]) -> io::Result<()> {
        if let Some(mut child) = self.child.take() {
            kill_tree(&mut child);
        }
        sandbox::revoke_grants(self.session_id, grants)
    }
}

impl Drop for ServerProcess {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            kill_tree(&mut child);
        }
    }
}

fn kill_tree(child: &mut Child) {
    // The group first, while the unreaped leader still reserves its id.
    kill_group(child);
    let _ = child.kill();
    let _ = child.wait();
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
        for key in seen.keys() {
            assert!(allowed.contains(key), "unexpected variable {key}");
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
