use cap_std::fs::{Dir, MetadataExt as _};
use std::{
    ffi::OsString,
    fs,
    os::unix::fs::MetadataExt as _,
    path::{Path, PathBuf},
    process::Command,
};

const PROFILE: &str = r#"
(version 1)
(deny default)
(allow process-exec process-fork sysctl-read)
(allow mach-lookup (global-name "com.apple.system.logger"))
(allow file-read-metadata)
(allow file-read*
    (literal "/")
    (subpath "/System/Library") (subpath "/usr") (subpath "/bin") (subpath "/sbin")
    (subpath "/Library/Apple/System/Library")
    (subpath "/Library/Developer") (subpath "/Library/Java/JavaVirtualMachines")
    (regex #"^/Applications/Xcode(_[0-9]+(\.[0-9]+)*)?\.app/Contents(/|$)")
    (literal "/Library/Preferences/com.apple.dt.Xcode.plist")
    (subpath "/opt/homebrew") (subpath "/opt/local")
    (literal "/private/etc/localtime") (literal "/private/etc/hosts")
    (literal "/private/etc/resolv.conf") (literal "/private/etc/passwd")
    (subpath "/private/etc/ssl")
    (literal "/dev/null") (literal "/dev/random") (literal "/dev/urandom")
    (literal (param "PROGRAM"))
    (subpath (param "WORKSPACE")) (subpath (param "TASK_TMP"))
    (subpath (string-append (param "HOME") "/.cargo/bin"))
    (subpath (string-append (param "HOME") "/.cargo/registry"))
    (subpath (string-append (param "HOME") "/.cargo/git"))
    (subpath (string-append (param "HOME") "/.rustup/toolchains"))
    (literal (string-append (param "HOME") "/.rustup/settings.toml"))
    (subpath (string-append (param "HOME") "/.nvm/versions"))
    (subpath (string-append (param "HOME") "/.npm/_cacache"))
    (subpath (string-append (param "HOME") "/Library/pnpm"))
    (subpath (string-append (param "HOME") "/Library/Caches/pnpm"))
    (subpath (string-append (param "HOME") "/Library/Caches/pip"))
    (subpath (string-append (param "HOME") "/go/pkg/mod")))
(allow file-write*
    (literal "/dev/null") (subpath (param "WORKSPACE")) (subpath (param "TASK_TMP")))
"#;

const NETWORK: &str = r#"
(allow network-outbound network-inbound (remote ip))
(allow network-bind (local ip))
(allow mach-lookup (global-name "com.apple.mDNSResponder"))
"#;

/// Download caches, writable for test runs with network on; never for MCP servers, whose
/// writes there could later run unsandboxed in the developer's own builds.
const CACHE_WRITES: &str = r#"
(allow file-write*
    (subpath (string-append (param "HOME") "/.cargo/registry"))
    (subpath (string-append (param "HOME") "/.cargo/git"))
    (subpath (string-append (param "HOME") "/.npm/_cacache"))
    (subpath (string-append (param "HOME") "/Library/pnpm/store"))
    (subpath (string-append (param "HOME") "/Library/Caches/pnpm"))
    (subpath (string-append (param "HOME") "/Library/Caches/pip"))
    (subpath (string-append (param "HOME") "/go/pkg/mod")))
"#;

// Last, so it overrides the workspace write rule. Every `protected_name` entry at any depth,
// in any case, stays read-only, including against creation and renaming: hooks or config
// planted there would run unsandboxed later.
const PROTECTED: &str = r##"
(deny file-write* (require-all (subpath (param "WORKSPACE")) (regex
    #"/\.([gG][iI][tT]|[hH][uU][sS][kK][yY]|[gG][iI][tT][hH][oO][oO][kK][sS])(/|$)"
    #"/\.?[lL][eE][fF][tT][hH][oO][oO][kK](-[lL][oO][cC][aA][lL])?\.([yY][aA]?[mM][lL]|[jJ][sS][oO][nN]|[tT][oO][mM][lL])(/|$)"
    #"/\.[pP][rR][eE]-[cC][oO][mM][mM][iI][tT]-[cC][oO][nN][fF][iI][gG]\.[yY][aA]?[mM][lL](/|$)"
    #"/\.[hH][uU][sS][kK][yY][rR][cC](\.[^/]*)?(/|$)"
    #"/[hH][uU][sS][kK][yY]\.[cC][oO][nN][fF][iI][gG]\.[^/]*(/|$)")))
"##;

fn directory_id(path: &Path) -> Option<(u64, u64)> {
    let metadata = fs::metadata(path).ok()?;
    metadata.is_dir().then(|| (metadata.dev(), metadata.ino()))
}

pub(super) const UNAVAILABLE: &str = "macOS sandbox-exec self-check failed";

pub(super) fn policies(
    workspace: &Path,
    temp: &Path,
    home: Option<&Path>,
    program: &Path,
    network: bool,
) -> impl Iterator<Item = Policy> {
    Policy::new(workspace, temp, home, program, network).into_iter()
}

/// An MCP server's policy: `data` as the writable root, network on, shared caches read-only.
pub(super) fn server_policies(
    data: &Path,
    temp: &Path,
    home: Option<&Path>,
    program: &Path,
) -> impl Iterator<Item = Policy> {
    policies(data, temp, home, program, true).map(|mut policy| {
        policy.server = true;
        policy
    })
}

pub(super) struct Policy {
    workspace: PathBuf,
    temp: PathBuf,
    workspace_id: (u64, u64),
    temp_id: (u64, u64),
    home: PathBuf,
    program: PathBuf,
    invocation: PathBuf,
    install: Vec<PathBuf>,
    network: bool,
    /// Set for an MCP server, which never writes the shared caches.
    pub(super) server: bool,
}

impl Policy {
    fn new(
        workspace: &Path,
        temp: &Path,
        home: Option<&Path>,
        program: &Path,
        network: bool,
    ) -> Option<Self> {
        let workspace = workspace.canonicalize().ok()?;
        let temp = temp.canonicalize().ok()?;
        let home = home?.canonicalize().ok()?;
        // Refuse overly broad scopes and keep the scratch directory separate.
        if home.starts_with(&workspace)
            || home.starts_with(&temp)
            || workspace.starts_with(&temp)
            || temp.starts_with(&workspace)
        {
            return None;
        }
        Some(Self {
            workspace_id: directory_id(&workspace)?,
            temp_id: directory_id(&temp)?,
            workspace,
            temp,
            install: super::install_roots(program, &home),
            home,
            program: program.canonicalize().ok()?,
            invocation: program.to_path_buf(),
            network,
            server: false,
        })
    }

    pub(super) fn matches(
        &self,
        cwd: &Dir,
        workspace: &Path,
        temp: &Path,
        program: &Path,
        network: bool,
    ) -> bool {
        let handle_id = cwd
            .dir_metadata()
            .ok()
            .map(|metadata| (metadata.dev(), metadata.ino()));
        self.network == network
            && handle_id == Some(self.workspace_id)
            && directory_id(workspace) == Some(self.workspace_id)
            && directory_id(temp) == Some(self.temp_id)
            && self.invocation == program
            && [workspace, temp, program]
                .into_iter()
                .zip([&self.workspace, &self.temp, &self.program])
                .all(|(path, expected)| path.canonicalize().is_ok_and(|path| path == *expected))
    }

    pub(super) fn command(&self, _cwd: &Dir, args: &[String]) -> std::io::Result<Command> {
        let scan = super::scan(&self.workspace, &self.temp)?;
        let mut command = Command::new("/usr/bin/sandbox-exec");
        let mut profile = PROFILE.to_owned();
        if self.network {
            profile.push_str(NETWORK);
            if !self.server {
                profile.push_str(CACHE_WRITES);
            }
        }
        // Paths reach the profile only as parameters, never as profile text.
        let mut parameters = vec![
            ("WORKSPACE".to_owned(), self.workspace.clone()),
            ("TASK_TMP".to_owned(), self.temp.clone()),
            ("HOME".to_owned(), self.home.clone()),
            ("PROGRAM".to_owned(), self.program.clone()),
        ];
        for (index, path) in self.install.iter().enumerate() {
            profile.push_str(&format!(
                "(allow file-read* (subpath (param \"INSTALL{index}\")))\n"
            ));
            parameters.push((format!("INSTALL{index}"), path.clone()));
        }
        profile.push_str(PROTECTED);
        // A literal rule stops matching once an ancestor is renamed, so every directory
        // between a root and a shared file, hooks directory or secret is protected too;
        // renaming one is a write to it. The roots stay writable, and their parents already
        // are not.
        let mut literals = std::collections::BTreeSet::new();
        for path in scan.shared.iter().chain(&scan.hooks).chain(&scan.secrets) {
            let root = [&self.workspace, &self.temp]
                .into_iter()
                .find(|root| path.starts_with(root))
                .ok_or_else(|| std::io::Error::other("protected path outside the roots"))?;
            literals.extend(
                path.ancestors()
                    .take_while(|ancestor| ancestor != root)
                    .map(Path::to_path_buf),
            );
        }
        if literals.len() + scan.hooks.len() + scan.secrets.len() > super::MAX_PROTECTED_PATHS {
            return Err(std::io::Error::other("too many paths to protect"));
        }
        if !literals.is_empty() || !scan.hooks.is_empty() {
            profile.push_str("(deny file-write*");
            for (index, path) in literals.iter().enumerate() {
                profile.push_str(&format!(" (literal (param \"LITERAL{index}\"))"));
                parameters.push((format!("LITERAL{index}"), path.clone()));
            }
            for (index, path) in scan.hooks.iter().enumerate() {
                profile.push_str(&format!(" (subpath (param \"HOOKS{index}\"))"));
                parameters.push((format!("HOOKS{index}"), path.clone()));
            }
            profile.push_str(")\n");
        }
        // Secret contents stay unreadable; stat still works, so a build that walks the tree
        // does not fail. Denying writes also stops renaming or hard-linking them elsewhere.
        if !scan.secrets.is_empty() {
            profile.push_str("(deny file-read-data file-write*");
            for (index, path) in scan.secrets.iter().enumerate() {
                profile.push_str(&format!(" (subpath (param \"SECRET{index}\"))"));
                parameters.push((format!("SECRET{index}"), path.clone()));
            }
            profile.push_str(")\n");
        }
        command.args(["-p", &profile]);
        for (name, path) in parameters {
            let mut parameter = OsString::from(name);
            parameter.push("=");
            parameter.push(path);
            command.arg("-D").arg(parameter);
        }
        command.arg(&self.invocation).args(args);
        Ok(command)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_text_carries_no_paths() {
        let root = tempfile::tempdir().unwrap();
        let [workspace, temp, home] = ["w\")(allow default)", "t", "h"].map(|name| {
            let path = root.path().join(name);
            fs::create_dir(&path).unwrap();
            path
        });
        let shared = root.path().join("store");
        fs::write(&shared, "").unwrap();
        fs::hard_link(&shared, workspace.join("linked")).unwrap();
        let policy = Policy::new(&workspace, &temp, Some(&home), Path::new("/bin/sh"), true)
            .expect("policy");
        let command = policy
            .command(
                &Dir::open_ambient_dir(&workspace, cap_std::ambient_authority()).unwrap(),
                &[],
            )
            .unwrap();
        let args: Vec<_> = command.get_args().collect();
        let profile = args[1].to_str().unwrap();
        assert!(!profile.contains("allow default"));
        assert!(profile.contains("LITERAL0"));
        assert!(args
            .iter()
            .any(|arg| arg.to_str().unwrap().ends_with("/linked")));
    }
}
