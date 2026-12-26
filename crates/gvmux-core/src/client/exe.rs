//! Finding the `vvmux` program, here or elsewhere, and preparing the environment it runs in.

// Rust guideline compliant 2026-10-07

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use super::process::{self, Cancel, RunError};
use super::ssh::{self, Computer, Disconnected, Remote};

/// Longest the program may take to describe itself. The first run after an install is slow while
/// macOS checks the signature.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// Install locations searched after `PATH`, most specific to the user first. An app opened from
/// Finder gets only the system directories in `PATH`, so these are where it usually finds one.
const HOME_DIRECTORIES: [&str; 2] = [".cargo/bin", ".local/bin"];
const SYSTEM_DIRECTORIES: [&str; 2] = ["/opt/homebrew/bin", "/usr/local/bin"];

/// Variables that describe the terminal or agent this app was started from.
///
/// They would make a new session or an attached client believe it is nested, or hand it another
/// window's credentials. The prefixes cover whole namespaces so a new member cannot leak through.
const INHERITED_PREFIXES: [&str; 5] = [
    "VIVID_",
    "VVMUX_SESSION",
    "VVMUX_PANE",
    "AGENT_MESH_",
    "VIVIDO_TERMINAL_INPUT",
];
const INHERITED_NAMES: [&str; 9] = [
    "VIVIDO_WINDOW_ID",
    "VIVIDO_SESSION",
    "VIVIDO_SOCKET",
    "VVMUX",
    "VVMIC_PREPARED",
    "VVMIC_LABEL",
    "TMUX",
    "TMUX_PANE",
    "STY",
];

/// The character encoding for programs when nothing else says so.
///
/// An app opened from Finder has no locale at all, and shells would then mangle everything that
/// is not ASCII.
const DEFAULT_ENCODING: &str = if cfg!(target_os = "macos") {
    "UTF-8"
} else {
    "C.UTF-8"
};

/// Make this process's environment a good one for the sessions it starts.
///
/// Removes everything inherited from an enclosing terminal session, and adds a character encoding
/// if there is none.
///
/// # Safety
///
/// Call before any other thread exists: the environment is process-wide and unsynchronized.
pub unsafe fn prepare_environment() {
    let names = std::env::vars_os()
        .map(|(name, _)| name)
        .filter(|name| name.to_str().is_some_and(is_inherited))
        .collect::<Vec<_>>();
    for name in names {
        // SAFETY: the caller guarantees that no other thread reads or writes the environment.
        unsafe { std::env::remove_var(name) };
    }
    let has_locale = ["LC_ALL", "LC_CTYPE", "LANG"]
        .iter()
        .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()));
    if !has_locale {
        // SAFETY: as above.
        unsafe { std::env::set_var("LC_CTYPE", DEFAULT_ENCODING) };
    }
}

fn is_inherited(name: &str) -> bool {
    INHERITED_NAMES.contains(&name)
        || INHERITED_PREFIXES
            .iter()
            .any(|prefix| name.starts_with(prefix))
}

/// Longest a remote computer may take to try every `vvmux` it has, once connected.
const SEARCH_TIMEOUT: Duration = Duration::from_secs(15);
/// Marks the lines that belong to [`SEARCH`], whatever else the login shell prints.
const SEARCH_MARK: &str = "gvmux-program";
/// Finds a `vvmux` on another computer, with the same rules as [`locate`] has here.
///
/// Prints a line for every program tried, with tabs between mark, state, path and version. The
/// last one is the result.
const SEARCH: &str = "probe() { \
     version=$(\"$1\" --version 2>/dev/null </dev/null | head -n 1); \
     case $version in \"vvmux \"*) ;; \
     *) printf \"gvmux-program\\tunusable\\t%s\\t\\n\" \"$1\"; return 1;; esac; \
     state=old; \"$1\" attach --help 2>/dev/null </dev/null \
     | grep -q -e --expect-instance && state=ready; \
     printf \"gvmux-program\\t%s\\t%s\\t%s\\n\" \"$state\" \"$1\" \"$version\"; [ $state = ready ]; }; \
     printf \"gvmux-program\\tnone\\t\\t\\n\"; set -f; \
     case $1 in \"~/\"*) probe \"$HOME/${1#??}\"; exit 0;; ?*) probe \"$1\"; exit 0;; esac; IFS=:; \
     for directory in $PATH $HOME/.cargo/bin $HOME/.local/bin /opt/homebrew/bin /usr/local/bin; do \
     case $directory in /*) ;; *) continue;; esac; \
     if [ -f \"$directory/vvmux\" ] && [ -x \"$directory/vvmux\" ]; then \
     probe \"$directory/vvmux\" && exit 0; fi; done; exit 0";

/// The selected `vvmux` program and what it can do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Program {
    /// The computer it runs on.
    pub computer: Computer,
    /// Absolute path of the executable there.
    pub path: PathBuf,
    /// The version it reports, such as `0.5.7`.
    pub version: String,
    /// The `vvssh` here that opens terminals on another computer, if there is one.
    pub vvssh: Option<PathBuf>,
    /// Variables set on every process started here, on top of this app's own environment.
    pub environment: BTreeMap<OsString, OsString>,
}

impl Program {
    /// Build a command that runs this program.
    #[must_use]
    pub fn command(&self, arguments: &[&str]) -> Command {
        self.build(arguments, ssh::run)
    }

    /// Build a command that starts a session, whose programs inherit its environment.
    pub(super) fn starting_command(&self, arguments: &[&str]) -> Command {
        self.build(arguments, ssh::run_encoded)
    }

    /// Build a command that runs until it is killed, and leaves nothing behind then.
    pub(super) fn lasting_command(&self, arguments: &[&str]) -> Command {
        let mut command = self.build(arguments, ssh::run_watched);
        // Elsewhere, the end of the input is what ends the program.
        command.stdin(match self.computer {
            Computer::This => Stdio::null(),
            Computer::Remote(_) => Stdio::piped(),
        });
        command
    }

    fn build<'a>(
        &'a self,
        arguments: &[&'a str],
        line: impl FnOnce(Vec<&'a str>) -> String,
    ) -> Command {
        let mut command = if let Some(remote) = self.computer.remote() {
            // Selecting a program checked that its path is text.
            let path = self.path.to_str().unwrap_or_default();
            let mut words = vec![path];
            words.extend_from_slice(arguments);
            remote.command(&line(words))
        } else {
            let mut command = Command::new(&self.path);
            command.args(arguments);
            command
        };
        command.envs(&self.environment);
        command
    }

    /// The program and arguments of a terminal that runs this program, or `None` if a path is not
    /// text.
    #[must_use]
    pub fn terminal(&self, arguments: Vec<String>) -> Option<(String, Vec<String>)> {
        let path = self.path.to_str()?;
        match self.computer.remote() {
            Some(remote) => remote.terminal(self.vvssh.as_deref(), path, &arguments),
            None => Some((path.to_owned(), arguments)),
        }
    }

    /// The time to give a command that takes `duration` on its own computer.
    pub(crate) fn allow(&self, duration: Duration) -> Duration {
        match self.computer {
            Computer::This => duration,
            Computer::Remote(_) => duration + ssh::ALLOWANCE,
        }
    }

    /// Why a finished command failed, if the connection was the reason.
    pub(crate) fn disconnected(&self, finished: &process::Finished) -> Option<Disconnected> {
        self.computer
            .remote()?
            .failure(finished.status.code(), &finished.stderr)
    }
}

/// Why no usable program was selected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Missing {
    /// Nothing named `vvmux` exists in the searched places.
    NotFound,
    /// This file does not exist, or did not identify itself as `vvmux`.
    Unusable(PathBuf),
    /// This is `vvmux`, but it cannot tie an action to the session the user saw.
    TooOld {
        /// The program.
        path: PathBuf,
        /// Its version.
        version: String,
    },
    /// The other computer could not be reached.
    Disconnected(Disconnected),
    /// The other computer was reached, but did not run the search.
    NoShell,
}

/// Select a program: the user's explicit choice, else the first one that works.
///
/// For another computer, the choice is part of how it is reached and `chosen` is not used.
///
/// # Errors
///
/// Returns what is wrong with the explicit choice, which is never silently replaced by another
/// installation, or else with the first program found.
pub fn locate(
    computer: &Computer,
    chosen: Option<&Path>,
    cancel: &Cancel,
) -> Result<Program, Missing> {
    if let Computer::Remote(remote) = computer {
        return locate_there(remote, cancel).map(|(path, version)| Program {
            computer: computer.clone(),
            path,
            version,
            vvssh: remote.wants_vvssh().then(|| find_vvssh(cancel)).flatten(),
            environment: BTreeMap::new(),
        });
    }
    if let Some(path) = chosen {
        return probe(path, cancel);
    }
    first_usable(&candidates(OsStr::new("vvmux")), cancel)
}

fn locate_there(remote: &Remote, cancel: &Cancel) -> Result<(PathBuf, String), Missing> {
    let chosen = remote.chosen().unwrap_or_default();
    let command = remote.command(&ssh::run(["sh", "-c", SEARCH, "sh", chosen]));
    let timeout = SEARCH_TIMEOUT + ssh::ALLOWANCE;
    let finished = process::run(command, None, timeout, cancel).map_err(|error| {
        Missing::Disconnected(Disconnected {
            reason: match error {
                RunError::Spawn(_) => "ssh could not be started".to_owned(),
                _ => format!("{} does not answer", remote.label()),
            },
            needs_user: false,
            uncertain: false,
        })
    })?;
    if let Some(failure) = remote.failure(finished.status.code(), &finished.stderr) {
        return Err(Missing::Disconnected(failure));
    }
    read_search(&String::from_utf8_lossy(&finished.stdout))
}

/// Read what [`SEARCH`] printed.
fn read_search(output: &str) -> Result<(PathBuf, String), Missing> {
    let mut problem = Missing::NoShell;
    for line in output.lines() {
        let fields = line.split('\t').collect::<Vec<_>>();
        let [SEARCH_MARK, state, path, version] = fields[..] else {
            continue;
        };
        let version = parse_version(version);
        let problem_here = match (state, version) {
            ("none", _) => Missing::NotFound,
            _ if !path.starts_with('/') || path.contains(char::is_control) => continue,
            ("ready", Some(version)) => return Ok((path.into(), version)),
            ("old", Some(version)) => Missing::TooOld {
                path: path.into(),
                version,
            },
            _ => Missing::Unusable(path.into()),
        };
        // The first program is the one the user expects to be used.
        if matches!(problem, Missing::NoShell | Missing::NotFound) {
            problem = problem_here;
        }
    }
    Err(problem)
}

fn find_vvssh(cancel: &Cancel) -> Option<PathBuf> {
    candidates(ssh::vvssh_name())
        .into_iter()
        .filter(|path| is_executable(path))
        .find(|path| ask(path, &["--help"], cancel).is_some_and(|help| ssh::is_vvssh(&help)))
}

fn first_usable(candidates: &[PathBuf], cancel: &Cancel) -> Result<Program, Missing> {
    let mut problem = Missing::NotFound;
    for path in candidates.iter().filter(|path| is_executable(path)) {
        match probe(path, cancel) {
            Ok(program) => return Ok(program),
            Err(error) if problem == Missing::NotFound => problem = error,
            Err(_) => {}
        }
    }
    Err(problem)
}

/// Every place where `program` may be on this computer.
fn candidates(program: &OsStr) -> Vec<PathBuf> {
    let search_path = std::env::var_os("PATH").unwrap_or_default();
    candidates_in(program, &search_path, home::home_dir().as_deref())
}

/// Every place to look, in order.
///
/// Relative `PATH` entries are skipped: they would resolve against wherever the app was started.
fn candidates_in(program: &OsStr, search_path: &OsStr, home: Option<&Path>) -> Vec<PathBuf> {
    let mut name = program.to_owned();
    name.push(std::env::consts::EXE_SUFFIX);
    let home_directories = HOME_DIRECTORIES
        .iter()
        .filter_map(|directory| home.map(|home| home.join(directory)));
    std::env::split_paths(search_path)
        .filter(|directory| directory.is_absolute())
        .chain(home_directories)
        .chain(SYSTEM_DIRECTORIES.iter().map(PathBuf::from))
        .map(|directory| directory.join(&name))
        .collect()
}

fn is_executable(path: &Path) -> bool {
    let Ok(metadata) = path.metadata() else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        metadata.is_file()
    }
}

/// What a program here prints, or `None` if it fails.
fn ask(path: &Path, arguments: &[&str], cancel: &Cancel) -> Option<String> {
    let mut command = Command::new(path);
    command.args(arguments);
    let finished = process::run(command, None, PROBE_TIMEOUT, cancel).ok()?;
    finished
        .status
        .success()
        .then(|| String::from_utf8_lossy(&finished.stdout).into_owned())
}

fn probe(path: &Path, cancel: &Cancel) -> Result<Program, Missing> {
    let version = path
        // The terminal takes the program's path as text.
        .to_str()
        .and_then(|_| ask(path, &["--version"], cancel))
        .and_then(|output| parse_version(&output))
        .ok_or_else(|| Missing::Unusable(path.to_owned()))?;
    // Everything else gvmux needs is at least as old as this option. The version number would
    // not tell, because it stays the same while the next release is being worked on.
    if !ask(path, &["attach", "--help"], cancel)
        .is_some_and(|help| help.contains("--expect-instance"))
    {
        return Err(Missing::TooOld {
            path: path.to_owned(),
            version,
        });
    }
    Ok(Program {
        computer: Computer::This,
        path: path.to_owned(),
        version,
        vvssh: None,
        environment: BTreeMap::new(),
    })
}

fn parse_version(output: &str) -> Option<String> {
    let version = output.trim().strip_prefix("vvmux ")?;
    let version = version.split_whitespace().next()?;
    (version.len() <= 64 && version.starts_with(|first: char| first.is_ascii_digit()))
        .then(|| version.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enclosing_sessions_are_scrubbed_but_user_roots_are_kept() {
        for name in [
            "VIVID_ROOT_SECRET",
            "VIVID_ENDPOINT_CONTROL",
            "VVMUX_SESSION",
            "VVMUX_PANE_ID",
            "AGENT_MESH_ADDRESS",
            "VIVIDO_TERMINAL_INPUT_ROOT_SECRET",
            "TMUX",
        ] {
            assert!(is_inherited(name), "{name} must be removed");
        }
        for name in [
            "HOME",
            "PATH",
            "XDG_CONFIG_HOME",
            "XDG_RUNTIME_DIR",
            "VVMUX_CONFIG",
            "CLAUDE_CONFIG_DIR",
            "VIVIDO_CONFIG",
        ] {
            assert!(!is_inherited(name), "{name} must be kept");
        }
    }

    #[test]
    fn relative_path_entries_are_not_searched() {
        let paths = candidates_in(
            OsStr::new("vvmux"),
            OsStr::new("bin:/opt/tools:."),
            Some(Path::new("/home/me")),
        );
        assert!(paths.iter().all(|path| path.is_absolute()));
        assert_eq!(paths[0].parent(), Some(Path::new("/opt/tools")));
        assert_eq!(paths[1].parent(), Some(Path::new("/home/me/.cargo/bin")));
    }

    #[test]
    fn a_program_must_identify_itself() {
        assert_eq!(parse_version("vvmux 0.5.7\n").as_deref(), Some("0.5.7"));
        assert_eq!(parse_version("tmux 3.4"), None);
        assert_eq!(parse_version("vvmux "), None);
    }

    #[test]
    #[cfg(unix)]
    fn an_older_program_is_passed_over_for_one_that_works() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().unwrap();
        let install = |name: &str, version: &str, help: &str| {
            let path = directory.path().join(name);
            let script = format!(
                "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 'vvmux {version}'; else echo '{help}'; fi\n"
            );
            std::fs::write(&path, script).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
            path
        };
        let old = install("old", "0.5.6", "--target");
        let new = install("new", "0.5.7", "--target --expect-instance");
        let absent = directory.path().join("absent");
        let cancel = Cancel::default();
        let too_old = Err(Missing::TooOld {
            path: old.clone(),
            version: "0.5.6".into(),
        });

        let found = first_usable(&[absent.clone(), old.clone(), new.clone()], &cancel).unwrap();
        assert_eq!((found.path, found.version), (new, "0.5.7".into()));
        assert_eq!(
            first_usable(&[absent.clone(), old.clone()], &cancel),
            too_old
        );
        assert_eq!(first_usable(&[absent], &cancel), Err(Missing::NotFound));
        // What the user chose is not replaced, even if something better is around.
        assert_eq!(locate(&Computer::This, Some(&old), &cancel), too_old);
    }

    #[test]
    #[cfg(unix)]
    fn a_broken_choice_is_reported_instead_of_replaced() {
        let chosen = Path::new("/usr/bin/true");
        assert_eq!(
            locate(&Computer::This, Some(chosen), &Cancel::default()),
            Err(Missing::Unusable(chosen.to_owned()))
        );
    }

    #[test]
    #[cfg(unix)]
    fn another_computer_is_searched_by_the_same_rules() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let install = |path: &str, script: &str| {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
            path
        };
        let vvmux = |version: &str, help: &str| {
            format!(
                "if [ \"$1\" = --version ]; then echo 'vvmux {version}'; else echo '{help}'; fi"
            )
        };
        // Runs the command here, with this directory as the home and nothing else of ours.
        let ssh = install(
            "ssh",
            &format!(
                "for line; do :; done\necho Welcome\nHOME='{0}' PATH=\"{0}/bin:relative:/usr/bin:/bin\" \
                 exec /bin/sh -c \"$line\"",
                root.display()
            ),
        );
        let find = |address: &str| {
            let remote = address.parse::<Remote>().unwrap().with_ssh(ssh.clone());
            locate_there(&remote, &Cancel::default())
        };
        let old = install("bin/vvmux", &vvmux("0.5.6", "--target"));
        let too_old = Err(Missing::TooOld {
            path: old,
            version: "0.5.6".into(),
        });
        assert_eq!(find("server"), too_old);
        let new = install(".cargo/bin/vvmux", &vvmux("0.5.7", "--expect-instance"));
        assert_eq!(find("server"), Ok((new, "0.5.7".into())));
        // What the user chose is not replaced, even if something better is around.
        assert_eq!(find("server ~/bin/vvmux"), too_old);
        let other = install("bin/other", "exit 1");
        assert_eq!(
            find(&format!("server {}", other.display())),
            Err(Missing::Unusable(other))
        );
        assert_eq!(
            find("server /no/vvmux"),
            Err(Missing::Unusable("/no/vvmux".into()))
        );
    }

    #[test]
    fn only_marked_lines_of_a_search_count() {
        assert_eq!(read_search("Welcome\n"), Err(Missing::NoShell));
        assert_eq!(
            read_search("gvmux-program\tnone\t\t\nready\t/bin/vvmux\tvvmux 1.0"),
            Err(Missing::NotFound)
        );
        assert_eq!(
            read_search("gvmux-program\tready\tbin/vvmux\tvvmux 1.0"),
            Err(Missing::NoShell),
            "a path that depends on a directory is not one"
        );
    }
}
