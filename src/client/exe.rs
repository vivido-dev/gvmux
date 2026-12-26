//! Finding the `vvmux` program and preparing the environment it runs in.

// Rust guideline compliant 2026-10-07

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use super::process::{self, Cancel};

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

/// The selected `vvmux` program and what it can do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Program {
    /// Absolute path of the executable.
    pub path: PathBuf,
    /// The version it reports, such as `0.5.7`.
    pub version: String,
    /// Variables set on every command, on top of this app's own environment.
    pub environment: BTreeMap<OsString, OsString>,
}

impl Program {
    /// Start building a command that runs this program.
    #[must_use]
    pub fn command(&self) -> Command {
        let mut command = Command::new(&self.path);
        command.envs(&self.environment);
        command
    }
}

/// Why no usable program was selected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Missing {
    /// Nothing named `vvmux` exists in the searched places.
    NotFound,
    /// This file exists but did not identify itself as `vvmux`.
    Unusable(PathBuf),
    /// This is `vvmux`, but it cannot tie an action to the session the user saw.
    TooOld {
        /// The program.
        path: PathBuf,
        /// Its version.
        version: String,
    },
}

/// Select a program: the user's explicit choice, else the first one that works.
///
/// # Errors
///
/// Returns what is wrong with the explicit choice, which is never silently replaced by another
/// installation, or else with the first program found.
pub fn locate(chosen: Option<&Path>, cancel: &Cancel) -> Result<Program, Missing> {
    let search_path = std::env::var_os("PATH").unwrap_or_default();
    if let Some(path) = chosen {
        return probe(path, cancel);
    }
    first_usable(
        &candidates(&search_path, home::home_dir().as_deref()),
        cancel,
    )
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

/// Every place to look, in order.
///
/// Relative `PATH` entries are skipped: they would resolve against wherever the app was started.
fn candidates(search_path: &OsString, home: Option<&Path>) -> Vec<PathBuf> {
    let home_directories = HOME_DIRECTORIES
        .iter()
        .filter_map(|directory| home.map(|home| home.join(directory)));
    std::env::split_paths(search_path)
        .filter(|directory| directory.is_absolute())
        .chain(home_directories)
        .chain(SYSTEM_DIRECTORIES.iter().map(PathBuf::from))
        .map(|directory| directory.join(format!("vvmux{}", std::env::consts::EXE_SUFFIX)))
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

fn probe(path: &Path, cancel: &Cancel) -> Result<Program, Missing> {
    let ask = |arguments: &[&str]| {
        let mut command = Command::new(path);
        command.args(arguments);
        let finished = process::run(command, None, PROBE_TIMEOUT, cancel).ok()?;
        finished
            .status
            .success()
            .then(|| String::from_utf8_lossy(&finished.stdout).into_owned())
    };
    let version = path
        // The terminal takes the program's path as text.
        .to_str()
        .and_then(|_| ask(&["--version"]))
        .and_then(|output| parse_version(&output))
        .ok_or_else(|| Missing::Unusable(path.to_owned()))?;
    // Everything else gvmux needs is at least as old as this option. The version number would
    // not tell, because it stays the same while the next release is being worked on.
    if !ask(&["attach", "--help"]).is_some_and(|help| help.contains("--expect-instance")) {
        return Err(Missing::TooOld {
            path: path.to_owned(),
            version,
        });
    }
    Ok(Program {
        path: path.to_owned(),
        version,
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
        let paths = candidates(
            &OsString::from("bin:/opt/tools:."),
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
        assert_eq!(locate(Some(&old), &cancel), too_old);
    }

    #[test]
    #[cfg(unix)]
    fn a_broken_choice_is_reported_instead_of_replaced() {
        let chosen = Path::new("/usr/bin/true");
        assert_eq!(
            locate(Some(chosen), &Cancel::default()),
            Err(Missing::Unusable(chosen.to_owned()))
        );
    }
}
