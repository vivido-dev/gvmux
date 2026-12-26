//! Reaching a `vvmux` on another computer with the user's own `ssh`.
//!
//! Nothing is installed or left running there, and no password, key or prompt passes through this
//! app: a computer counts as reachable when `ssh` connects without asking anything. Commands
//! share one connection per computer. Terminals get their own, so that they neither wait for
//! those commands nor end with them.

// Rust guideline compliant 2026-10-07

use std::ffi::OsStr;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

/// Added to the time a command may take, for connecting and for the way there and back.
pub(super) const ALLOWANCE: Duration = Duration::from_secs(10);
/// How `ssh` reports that it failed itself. Any other status is the remote command's.
const FAILURE_STATUS: i32 = 255;

/// Options for every connection: fail instead of asking, and give up on a silent computer.
const NEVER_ASK: [&str; 2] = ["BatchMode=yes", "ConnectTimeout=8"];
/// Options for commands without a terminal. Their connection carries nothing but them, whatever
/// the user's configuration forwards, and a dead one is noticed within fifteen seconds.
const COMMANDS: [&str; 9] = [
    "ClearAllForwardings=yes",
    "ForwardAgent=no",
    "ForwardX11=no",
    "PermitLocalCommand=no",
    "RemoteCommand=none",
    "RequestTTY=no",
    "ServerAliveInterval=5",
    "ServerAliveCountMax=3",
    // Longer than the pause between two scans, and short enough to be gone soon after quitting.
    "ControlPersist=30",
];
/// Options for a terminal without `vvssh`, which brings its own.
const TERMINAL: [&str; 5] = [
    "ControlMaster=no",
    "ControlPath=none",
    "RemoteCommand=none",
    "ServerAliveInterval=15",
    "ServerAliveCountMax=3",
];
/// What the terminal claims to be over plain `ssh`. Vivido's own name is unknown elsewhere.
const TERMINAL_NAME: &str = "TERM=xterm-256color";

/// Runs its arguments until they end, or until this side goes away.
///
/// `sshd` leaves a command running when its connection is gone, and the command would keep one of
/// the few places that a shared connection has. The end of the input says that nobody listens.
///
/// Like every script here it is a single line without single quotes, which any shell can pass on.
const WATCHED: &str = "exec 3<&0; \"$@\" </dev/null 3<&- & child=$!; \
     { IFS= read -r end <&3; kill \"$child\"; } >/dev/null 2>&1 & watch=$!; \
     wait \"$child\"; status=$?; kill \"$watch\" 2>/dev/null; exit \"$status\"";

/// Runs its arguments with a character encoding, which a new session keeps for good.
const ENCODED: &str = "if [ -z \"$LC_ALL$LC_CTYPE$LANG\" ]; then \
     case $(uname) in Darwin) LC_CTYPE=UTF-8;; *) LC_CTYPE=C.UTF-8;; esac; export LC_CTYPE; fi; \
     exec \"$@\"";

/// A computer that sessions run on.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Computer {
    /// The one this app runs on.
    #[default]
    This,
    /// Another one.
    Remote(Arc<Remote>),
}

impl Computer {
    /// The other computer, unless it is this one.
    #[must_use]
    pub fn remote(&self) -> Option<&Remote> {
        match self {
            Self::This => None,
            Self::Remote(remote) => Some(remote),
        }
    }
}

impl From<Remote> for Computer {
    fn from(remote: Remote) -> Self {
        Self::Remote(Arc::new(remote))
    }
}

/// How to reach another computer, and which `vvmux` to use there.
///
/// Parsed from what one would type into a terminal: `vvssh -p 2222 me@server`, optionally with
/// the path of a `vvmux` at the end. Displaying it gives such a text again.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Remote {
    /// Options for `ssh`, limited to those that say how to connect.
    options: Vec<String>,
    destination: String,
    /// The program to use there, instead of the first one that works.
    program: Option<String>,
    /// Whether terminals use `ssh` even if `vvssh` is there.
    plain: bool,
    /// The `ssh` program here.
    ssh: PathBuf,
}

/// Why a text does not say how to reach a computer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvalidRemote(String);

impl fmt::Display for InvalidRemote {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for InvalidRemote {}

impl FromStr for Remote {
    type Err = InvalidRemote;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let mut words = text.split_whitespace().peekable();
        let program = words.next_if(|word| matches!(*word, "ssh" | "vvssh"));
        let mut options = Vec::new();
        while let Some(word) = words.next_if(|word| word.starts_with('-')) {
            let name = word.get(..2).unwrap_or(word);
            match name {
                "-4" | "-6" | "-C" if word.len() == 2 => options.push(word.to_owned()),
                "-p" | "-l" | "-i" | "-J" => {
                    let value = Some(&word[2..]).filter(|value| !value.is_empty());
                    let value = value.or_else(|| words.next()).ok_or_else(|| {
                        InvalidRemote(format!("Something is missing after {name}"))
                    })?;
                    check_value(name, value)?;
                    options.extend([name.to_owned(), value.to_owned()]);
                }
                _ => {
                    return Err(InvalidRemote(format!(
                        "{word} cannot be used here. Put it into your SSH configuration, and use \
                         the name from there"
                    )));
                }
            }
        }
        let destination = words
            .next()
            .filter(|word| is_plain(word))
            .ok_or_else(|| InvalidRemote("Enter the address of a server".into()))?;
        let chosen = words.next();
        if words.next().is_some() {
            return Err(InvalidRemote(
                "Only the path of a vvmux can follow the address".into(),
            ));
        }
        if let Some(path) = chosen
            && (!(path.starts_with('/') || path.starts_with("~/"))
                || path.contains(char::is_control))
        {
            return Err(InvalidRemote(format!(
                "{path} is not the full path of a vvmux on the server"
            )));
        }
        Ok(Self {
            options,
            destination: destination.to_owned(),
            program: chosen.map(str::to_owned),
            plain: program == Some("ssh"),
            ssh: "ssh".into(),
        })
    }
}

fn check_value(name: &str, value: &str) -> Result<(), InvalidRemote> {
    let sound = match name {
        "-p" => value.parse::<u16>().is_ok_and(|port| port > 0),
        "-i" => !value.starts_with('-') && !value.contains(char::is_control),
        _ => is_plain(value),
    };
    sound
        .then_some(())
        .ok_or_else(|| InvalidRemote(format!("{value} is not valid after {name}")))
}

/// Text that is a name or an address and cannot be taken for anything else.
fn is_plain(text: &str) -> bool {
    !text.starts_with('-')
        && text.len() <= 255
        && text
            .chars()
            .all(|character| character.is_alphanumeric() || "._-@:[]%/,+".contains(character))
}

impl fmt::Display for Remote {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if self.plain { "ssh" } else { "vvssh" })?;
        for word in self
            .options
            .iter()
            .chain([&self.destination])
            .chain(&self.program)
        {
            write!(f, " {word}")?;
        }
        Ok(())
    }
}

impl Remote {
    /// Use another `ssh` program, as tests do.
    #[must_use]
    pub fn with_ssh(mut self, ssh: PathBuf) -> Self {
        self.ssh = ssh;
        self
    }

    /// What to call the computer.
    #[must_use]
    pub fn label(&self) -> String {
        let name = self
            .destination
            .strip_prefix("ssh://")
            .unwrap_or(&self.destination);
        let port = self
            .options
            .iter()
            .position(|option| option == "-p")
            .and_then(|index| self.options.get(index + 1));
        port.map_or_else(|| name.to_owned(), |port| format!("{name}:{port}"))
    }

    /// Whether both lead to the same place, whichever program they use there.
    #[must_use]
    pub fn is_same_computer(&self, other: &Self) -> bool {
        self.options == other.options && self.destination == other.destination
    }

    /// The program to use there, if the user chose one.
    #[must_use]
    pub fn chosen(&self) -> Option<&str> {
        self.program.as_deref()
    }

    /// Whether terminals should use `vvssh`, which carries pictures, video and sound.
    #[must_use]
    pub fn wants_vvssh(&self) -> bool {
        !self.plain
    }

    /// Start building a command that runs `line` in the user's shell there.
    pub(crate) fn command(&self, line: &str) -> Command {
        let mut command = Command::new(&self.ssh);
        command.arg("-T");
        for option in NEVER_ASK.iter().chain(&COMMANDS) {
            command.args(["-o", option]);
        }
        if let Some(directory) = control_directory() {
            let path = directory.join("%C");
            command.args(["-o", "ControlMaster=auto", "-o"]);
            command.arg(format!("ControlPath={}", path.display()));
        } else {
            command.args(["-o", "ControlMaster=no", "-o", "ControlPath=none"]);
        }
        command.args(&self.options).arg(&self.destination).arg(line);
        // `ssh` passes the encoding on. The name used by macOS means nothing to other systems.
        if std::env::var_os("LC_CTYPE").is_some_and(|value| value == *"UTF-8") {
            command.env_remove("LC_CTYPE");
        }
        command
    }

    /// The program and arguments for a terminal that runs `program` there.
    pub(super) fn terminal(
        &self,
        vvssh: Option<&Path>,
        program: &str,
        arguments: &[String],
    ) -> Option<(String, Vec<String>)> {
        let options = |options: &[&str]| {
            options
                .iter()
                .flat_map(|option| ["-o".to_owned(), (*option).to_owned()])
                .collect::<Vec<_>>()
        };
        let mut all = Vec::new();
        if let Some(vvssh) = vvssh {
            // Agents there are not this terminal's business.
            all.push("--no-agent-mesh".to_owned());
            all.extend(options(&NEVER_ASK));
            all.extend(self.options.iter().cloned());
            all.push(self.destination.clone());
            all.push(program.to_owned());
            all.extend_from_slice(arguments);
            return Some((vvssh.to_str()?.to_owned(), all));
        }
        all.extend([TERMINAL_NAME, self.ssh.to_str()?, "-tt"].map(str::to_owned));
        all.extend(options(&NEVER_ASK));
        all.extend(options(&TERMINAL));
        all.extend(self.options.iter().cloned());
        all.push(self.destination.clone());
        let words = std::iter::once(program).chain(arguments.iter().map(String::as_str));
        all.push(run(words));
        Some(("/usr/bin/env".to_owned(), all))
    }

    /// What `ssh` said about a failure, or `None` if the status came from the remote command.
    pub(super) fn failure(&self, status: Option<i32>, stderr: &str) -> Option<Disconnected> {
        (status == Some(FAILURE_STATUS)).then(|| self.explain(stderr))
    }

    fn explain(&self, stderr: &str) -> Disconnected {
        let label = self.label();
        let says = |texts: &[&str]| texts.iter().any(|text| stderr.contains(text));
        let (reason, needs_user, uncertain) = if says(&["IDENTIFICATION HAS CHANGED"]) {
            let text = format!(
                "{label} has a different host key than before. Find out why before you connect \
                 again with ssh in a terminal"
            );
            (text, true, false)
        } else if says(&["Host key verification failed", "host key is known"]) {
            let text = format!(
                "{label} is new to ssh. Connect to it once with ssh in a terminal, to check its \
                 host key"
            );
            (text, true, false)
        } else if says(&["Permission denied", "Too many authentication failures"]) {
            let text = format!(
                "{label} did not accept your SSH key. gvmux needs a login that asks for nothing"
            );
            (text, true, false)
        } else if says(&["onfiguration option", "Bad owner or permissions"]) {
            let text = "ssh does not accept your SSH configuration".to_owned();
            (text, true, false)
        } else if says(&["Could not resolve hostname"]) {
            (format!("{label} cannot be found"), false, false)
        } else if says(&["Connection refused"]) {
            let text = format!("{label} does not take SSH connections");
            (text, false, false)
        } else if says(&["No route to host", "etwork is unreachable", "Host is down"]) {
            let text = if cfg!(target_os = "macos") {
                format!(
                    "{label} cannot be reached. If it is on, allow gvmux in System Settings under \
                     Privacy & Security, Local Network"
                )
            } else {
                format!("{label} cannot be reached")
            };
            (text, false, false)
        } else if says(&["connect to", "during banner exchange", "UNKNOWN port"]) {
            (format!("{label} does not answer"), false, false)
        } else {
            let text = format!("The connection to {label} was lost");
            (text, false, true)
        };
        Disconnected {
            reason,
            needs_user,
            uncertain,
        }
    }
}

/// Why there is no connection to another computer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Disconnected {
    /// What went wrong. The text is safe to show.
    pub reason: String,
    /// Whether trying again is pointless until the user has done something about it.
    pub needs_user: bool,
    /// Whether the command may have run anyway.
    pub uncertain: bool,
}

impl fmt::Display for Disconnected {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.reason)
    }
}

/// A command line that replaces the shell with these words.
pub(crate) fn run<'a>(words: impl IntoIterator<Item = &'a str>) -> String {
    let mut line = "exec".to_owned();
    for word in words {
        line.push(' ');
        line.push_str(&quote(word));
    }
    line
}

/// A command line that ends what it runs when this side goes away.
pub(super) fn run_watched<'a>(words: impl IntoIterator<Item = &'a str>) -> String {
    run(["sh", "-c", WATCHED, "sh"].into_iter().chain(words))
}

/// A command line that makes sure that what it runs has a character encoding.
pub(super) fn run_encoded<'a>(words: impl IntoIterator<Item = &'a str>) -> String {
    run(["sh", "-c", ENCODED, "sh"].into_iter().chain(words))
}

/// One word for a shell, whatever it contains.
fn quote(word: &str) -> String {
    format!("'{}'", word.replace('\'', r"'\''"))
}

/// Where shared connections are kept, or `None` if there is no safe place.
///
/// The path has to be short: with the name of a connection, little more than a hundred bytes fit.
fn control_directory() -> Option<PathBuf> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt};

        // SAFETY: `geteuid` takes no arguments, cannot fail, and touches no memory.
        let user = unsafe { libc::geteuid() };
        let directory = PathBuf::from(format!("/tmp/gvmux-{user}"));
        // If it exists already, the check below decides.
        let _ = std::fs::DirBuilder::new().mode(0o700).create(&directory);
        let metadata = directory.symlink_metadata().ok()?;
        let private = metadata.is_dir() && metadata.uid() == user && metadata.mode() & 0o077 == 0;
        private.then_some(directory)
    }
    #[cfg(not(unix))]
    None
}

/// Whether a program describes itself as a `vvssh` that can start terminals for this app.
pub(super) fn is_vvssh(help: &str) -> bool {
    help.contains("--no-agent-mesh")
}

/// The name of the program that runs terminals with media.
pub(super) fn vvssh_name() -> &'static OsStr {
    OsStr::new("vvssh")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn remote(text: &str) -> Remote {
        text.parse().unwrap()
    }

    #[test]
    fn what_one_types_into_a_terminal_is_understood() {
        for (text, canonical, label) in [
            (
                "vvssh -p 2222 192.0.2.7",
                "vvssh -p 2222 192.0.2.7",
                "192.0.2.7:2222",
            ),
            (
                "ssh -p2222 me@server",
                "ssh -p 2222 me@server",
                "me@server:2222",
            ),
            ("  build  ", "vvssh build", "build"),
            ("ssh://me@server", "vvssh ssh://me@server", "me@server"),
            (
                "-6 -J gate -i ~/.ssh/id me@[::1]",
                "vvssh -6 -J gate -i ~/.ssh/id me@[::1]",
                "me@[::1]",
            ),
            (
                "vvssh build ~/bin/vvmux",
                "vvssh build ~/bin/vvmux",
                "build",
            ),
        ] {
            let remote = remote(text);
            assert_eq!(remote.to_string(), canonical);
            assert_eq!(remote.label(), label);
            assert_eq!(canonical.parse(), Ok(remote), "it survives being saved");
        }
        assert!(remote("server").wants_vvssh());
        assert!(!remote("ssh server").wants_vvssh());
        assert_eq!(remote("a /opt/vvmux").chosen(), Some("/opt/vvmux"));
        assert!(remote("a /opt/vvmux").is_same_computer(&remote("ssh a")));
        assert!(!remote("-p 1 a").is_same_computer(&remote("-p 2 a")));
    }

    #[test]
    fn what_could_do_more_than_connect_is_refused() {
        for text in [
            "",
            "ssh",
            "-p",
            "-p 0 a",
            "-p 70000 a",
            "-A a",
            "-oProxyCommand=evil a",
            "-o ProxyCommand=evil a",
            "-4L1:a:1 a",
            "-J -oProxyCommand=evil a",
            "-l -x a",
            "a b",
            "a /bin/vvmux list",
            "a;reboot",
            "$(reboot)",
            "'a'",
            "-é a",
        ] {
            assert!(text.parse::<Remote>().is_err(), "{text:?}");
        }
    }

    #[test]
    #[cfg(unix)]
    fn a_shell_gets_back_exactly_the_words_it_was_given() {
        let words = [
            "printf", "%s|", "it's", "a b", "$HOME", "`id`", "*", "", "\\", "-n",
        ];
        for line in [run(words), run_watched(words), run_encoded(words)] {
            let output = Command::new("/bin/sh")
                .args(["-c", &line])
                .output()
                .unwrap();
            assert_eq!(
                String::from_utf8_lossy(&output.stdout),
                "it's|a b|$HOME|`id`|*||\\|-n|"
            );
        }
    }

    #[test]
    #[cfg(unix)]
    fn a_watched_command_ends_with_its_input_and_reports_its_own_end() {
        use std::process::Stdio;
        use std::time::Instant;

        let start = |words: &[&str]| {
            Command::new("/bin/sh")
                .args(["-c", &run_watched(words.iter().copied())])
                .stdin(Stdio::piped())
                .spawn()
                .unwrap()
        };
        let begun = Instant::now();
        let mut endless = start(&["sleep", "30"]);
        drop(endless.stdin.take());
        assert!(!endless.wait().unwrap().success());
        assert!(begun.elapsed() < Duration::from_secs(10));

        let mut short = start(&["sh", "-c", "exit 7"]);
        let input = short.stdin.take();
        assert_eq!(short.wait().unwrap().code(), Some(7));
        drop(input);
    }

    #[test]
    fn commands_never_ask_and_forward_nothing() {
        let command = remote("vvssh -p 2222 me@server").command("exec 'true'");
        let arguments = command
            .get_args()
            .map(|argument| argument.to_str().unwrap())
            .collect::<Vec<_>>();
        for option in [
            "BatchMode=yes",
            "ClearAllForwardings=yes",
            "ForwardAgent=no",
        ] {
            assert!(arguments.contains(&option), "{option}");
        }
        // The first value counts, so ours have to come before anything the user gave.
        assert!(arguments.ends_with(&["-p", "2222", "me@server", "exec 'true'"]));
    }

    #[test]
    fn a_terminal_uses_vvssh_if_it_can() {
        let arguments = ["attach".to_owned(), "--target=it's".to_owned()];
        let vvssh = Path::new("/usr/local/bin/vvssh");
        let (program, with) = remote("-p 2222 me@server")
            .terminal(Some(vvssh), "/bin/vvmux", &arguments)
            .unwrap();
        assert_eq!(program, "/usr/local/bin/vvssh");
        assert!(with.contains(&"BatchMode=yes".to_owned()));
        // Each word stays an argument of its own, because `vvssh` does the quoting.
        assert!(
            with.ends_with(
                &[
                    "-p",
                    "2222",
                    "me@server",
                    "/bin/vvmux",
                    "attach",
                    "--target=it's"
                ]
                .map(str::to_owned)
            )
        );

        let (program, without) = remote("me@server")
            .terminal(None, "/bin/vvmux", &arguments)
            .unwrap();
        assert_eq!(program, "/usr/bin/env");
        assert_eq!(without[..3], ["TERM=xterm-256color", "ssh", "-tt"]);
        assert_eq!(
            without.last().unwrap(),
            r"exec '/bin/vvmux' 'attach' '--target=it'\''s'"
        );
    }

    #[test]
    fn failures_say_what_to_do_and_whether_to_try_again() {
        let remote = remote("-p 2222 server");
        let explain = |text: &str| remote.failure(Some(255), text).unwrap();
        for (text, needs_user, uncertain) in [
            (
                "@ WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED! @\nHost key verification failed.",
                true,
                false,
            ),
            ("Host key verification failed.", true, false),
            ("me@server: Permission denied (publickey).", true, false),
            (
                "ssh: Could not resolve hostname server: nodename nor servname",
                false,
                false,
            ),
            (
                "ssh: connect to host server port 2222: Connection refused",
                false,
                false,
            ),
            (
                "ssh: connect to host server port 2222: Operation timed out",
                false,
                false,
            ),
            (
                "ssh: connect to host server port 2222: No route to host",
                false,
                false,
            ),
            ("Connection timed out during banner exchange", false, false),
            ("client_loop: send disconnect: Broken pipe", false, true),
            ("Connection to server closed by remote host.", false, true),
            ("", false, true),
        ] {
            let failure = explain(text);
            assert_eq!(
                (failure.needs_user, failure.uncertain),
                (needs_user, uncertain),
                "{text}"
            );
            assert!(failure.reason.contains("server:2222"), "{failure}");
        }
        assert!(
            explain("IDENTIFICATION HAS CHANGED")
                .reason
                .contains("different host key")
        );
        assert_eq!(remote.failure(Some(1), "Permission denied"), None);
        assert_eq!(remote.failure(None, ""), None);
    }
}
