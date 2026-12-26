//! Reading a conversation that is kept on another computer.
//!
//! Every look is one short command there, which finds the file, says what it is and prints what
//! is new. Nothing keeps running in between, so there is nothing to restart after an interruption.

// Rust guideline compliant 2026-10-07

use std::fmt;
use std::io::{self, ErrorKind};
use std::time::Duration;

use super::{Absent, locate};
use crate::client::exe::Program;
use crate::client::process::{self, Cancel};
use crate::client::ssh;
use crate::client::wire::Conversation;

/// Longest a look at a file may take, once connected. Reading a full part of a long conversation
/// over a slow connection takes the longest.
const TIMEOUT: Duration = Duration::from_secs(20);
/// Most content taken with one command. It stays well below what a command may print.
const PART_BYTES: u64 = 4 * 1024 * 1024;
/// Marks the line before the content, whatever else the login shell prints.
const MARK: &str = "gvmux-conversation";

/// Finds and reads the file.
///
/// The input says which one, and what is known about it: agent, identifier, path, identity,
/// offset, window and limit, on a line each. They are private and therefore no arguments, which
/// everybody on a computer can see. The answer is a line with state, identity, size, start and
/// path, followed by the content.
const SCRIPT: &str = "answer() { printf \"gvmux-conversation\\t%s\\t%s\\t%s\\t%s\\t%s\\n\" \"$@\"; }; \
     IFS= read -r agent; IFS= read -r id; IFS= read -r file; IFS= read -r known; \
     read -r offset; read -r window; read -r limit; \
     if [ -z \"$file\" ]; then case $agent in \
     claude) set -- \"${CLAUDE_CONFIG_DIR:-$HOME/.claude}\"/projects/*/\"$id.jsonl\";; \
     *) set -- \"${CODEX_HOME:-$HOME/.codex}\"/sessions/*/*/*/rollout-*-\"$id.jsonl\";; esac; \
     for file; do [ -f \"$file\" ] && break; done; fi; \
     if ! [ -f \"$file\" ]; then answer none 0 0 0 -; exit 0; fi; \
     set -f; set -- $(ls -Lldin -- \"$file\"); \
     if [ \"$4\" != \"$(id -u)\" ] || ! [ -r \"$file\" ]; then answer denied 0 0 0 -; exit 0; fi; \
     size=$6; if [ -z \"$known\" ]; then start=$((size > window ? size - window : 0)); \
     elif [ \"$known\" = \"$1\" ] && [ \"$offset\" -le \"$size\" ]; then start=$offset; \
     else answer replaced 0 0 0 -; exit 0; fi; \
     count=$((size - start)); [ $count -gt \"$limit\" ] && count=$limit; \
     answer open \"$1\" \"$size\" \"$start\" \"$file\"; \
     [ $count -gt 0 ] && tail -c \"+$((start + 1))\" -- \"$file\" | head -c $count; exit 0";

/// Reads one conversation file through commands on its computer.
pub(super) struct Reader {
    program: Program,
    cancel: Cancel,
    agent: String,
    id: String,
    /// The file, once it is known.
    path: String,
    /// What the file was when it was opened, or nothing before that.
    identity: String,
}

// Paths and identifiers of conversations are private.
impl fmt::Debug for Reader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Reader")
            .field("agent", &self.agent)
            .finish_non_exhaustive()
    }
}

/// What the script found.
#[derive(Debug, PartialEq, Eq)]
struct Answer<'a> {
    identity: &'a str,
    size: u64,
    start: u64,
    path: &'a str,
    content: &'a [u8],
}

impl Reader {
    /// Prepare reading the conversation that an agent reported.
    pub(super) fn new(
        program: Program,
        conversation: &Conversation,
        cancel: Cancel,
    ) -> Result<Self, Absent> {
        let (id, path) = locate::describe(conversation)?;
        Ok(Self {
            program,
            cancel,
            agent: conversation.kind.clone(),
            id,
            path,
            identity: String::new(),
        })
    }

    /// Find the file, returning where its last `window` bytes begin.
    pub(super) fn open(&mut self, window: u64) -> io::Result<u64> {
        let output = self.ask(0, window, 0)?;
        let answer = read_answer(&output)?.ok_or(ErrorKind::InvalidData)?;
        let (identity, path) = (answer.identity.to_owned(), answer.path.to_owned());
        self.identity = identity;
        self.path = path;
        Ok(answer.start)
    }

    /// Read on from `offset`, returning whether that was all there is.
    ///
    /// Returns `None` if the file is not the one that was opened any more.
    pub(super) fn read(&mut self, offset: u64) -> io::Result<Option<(Vec<u8>, bool)>> {
        let output = self.ask(offset, 0, PART_BYTES)?;
        let Some(answer) = read_answer(&output)? else {
            return Ok(None);
        };
        if answer.start != offset {
            return Err(ErrorKind::InvalidData.into());
        }
        let end = offset.saturating_add(answer.content.len() as u64);
        // Nothing although there should be something: the file has just been shortened. The next
        // look will notice.
        let finished = answer.content.is_empty() || end >= answer.size;
        Ok(Some((answer.content.to_vec(), finished)))
    }

    fn ask(&self, offset: u64, window: u64, limit: u64) -> io::Result<Vec<u8>> {
        let Some(remote) = self.program.computer.remote() else {
            return Err(ErrorKind::Unsupported.into());
        };
        let mut command = remote.command(&ssh::run(["sh", "-c", SCRIPT]));
        command.envs(&self.program.environment);
        let input = format!(
            "{}\n{}\n{}\n{}\n{offset}\n{window}\n{limit}\n",
            self.agent, self.id, self.path, self.identity
        );
        let timeout = self.program.allow(TIMEOUT);
        let finished = process::run(command, Some(input.into_bytes()), timeout, &self.cancel)
            // Neither a slow nor an absent connection says anything about the file.
            .map_err(|_| io::Error::from(ErrorKind::NotConnected))?;
        if self.program.disconnected(&finished).is_some() {
            return Err(ErrorKind::NotConnected.into());
        }
        Ok(finished.stdout)
    }
}

/// Take the script's output apart. `None` stands for a replaced file.
fn read_answer(output: &[u8]) -> io::Result<Option<Answer<'_>>> {
    let mut rest = output;
    while let Some(end) = rest.iter().position(|byte| *byte == b'\n') {
        let (line, content) = (&rest[..end], &rest[end + 1..]);
        rest = content;
        let Ok(line) = std::str::from_utf8(line) else {
            continue;
        };
        let fields = line.splitn(6, '\t').collect::<Vec<_>>();
        let [MARK, state, identity, size, start, path] = fields[..] else {
            continue;
        };
        return match (state, size.parse(), start.parse()) {
            ("open", Ok(size), Ok(start)) => Ok(Some(Answer {
                identity,
                size,
                start,
                path,
                content,
            })),
            ("replaced", ..) => Ok(None),
            ("none", ..) => Err(ErrorKind::NotFound.into()),
            ("denied", ..) => Err(ErrorKind::PermissionDenied.into()),
            _ => Err(ErrorKind::InvalidData.into()),
        };
    }
    Err(ErrorKind::InvalidData.into())
}

#[cfg(all(test, unix))]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    use super::*;
    use crate::chat::tail::{Progress, Tail};
    use crate::client::ssh::{Computer, Remote};
    use crate::client::wire::AgentStatus;

    /// An `ssh` that runs the command in a home directory here, after some noise.
    const SSH: &str = "#!/bin/sh\nfor line; do :; done\n[ -e \"$HOME/down\" ] && exit 255\n\
                       echo 'Welcome!'\nexec /bin/sh -c \"$line\"\n";

    fn write(path: &Path, content: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn there(home: &Path) -> Program {
        let ssh = home.join("ssh");
        write(&ssh, SSH);
        fs::set_permissions(&ssh, fs::Permissions::from_mode(0o700)).unwrap();
        let remote = "server".parse::<Remote>().unwrap().with_ssh(ssh);
        Program {
            computer: Computer::from(remote),
            path: "/bin/vvmux".into(),
            version: "0.5.7".into(),
            vvssh: None,
            environment: [
                ("HOME".into(), home.into()),
                ("CLAUDE_CONFIG_DIR".into(), "".into()),
                ("CODEX_HOME".into(), "".into()),
            ]
            .into(),
        }
    }

    fn conversation(kind: &str, id: &str, path: Option<&Path>) -> Conversation {
        Conversation {
            kind: kind.into(),
            status: AgentStatus::Idle,
            id: Some(id.into()),
            path: path.map(|path| path.to_str().unwrap().to_owned()),
        }
    }

    fn open(program: &Program, conversation: &Conversation, window: u64) -> io::Result<Tail> {
        let reader = Reader::new(program.clone(), conversation, Cancel::default()).unwrap();
        Tail::open_there(reader, window)
    }

    fn lines(tail: &mut Tail) -> Vec<(u64, String)> {
        let mut lines = Vec::new();
        let progress = tail
            .poll(&mut |offset, line| {
                lines.push((offset, String::from_utf8(line.to_vec()).unwrap()));
            })
            .unwrap();
        assert_eq!(progress, Progress::Same);
        lines
    }

    #[test]
    fn a_conversation_there_reads_like_one_here() {
        let home = tempfile::tempdir().unwrap();
        let program = there(home.path());
        let path = home.path().join(".claude/projects/-it's a $HOME/aaa.jsonl");
        write(&path, "first line\nsecond\nthi");
        write(&path.with_file_name("bbb.jsonl"), "other\n");

        let mut tail = open(&program, &conversation("claude", "aaa", None), 16).unwrap();
        assert!(tail.has_earlier());
        assert_eq!(lines(&mut tail), [(11, "second".into())]);
        assert_eq!(lines(&mut tail), []);
        let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
        io::Write::write_all(&mut file, "rd é\n".as_bytes()).unwrap();
        assert_eq!(lines(&mut tail), [(18, "third é".into())]);

        // The agent of the neighboring pane has a file of its own, whose content is not mixed up.
        let mut other = open(&program, &conversation("claude", "bbb", None), 1024).unwrap();
        assert_eq!(lines(&mut other), [(0, "other".into())]);
        assert!(!other.has_earlier());

        fs::write(&path, "short\n").unwrap();
        assert_eq!(tail.poll(&mut |_, _| {}).unwrap(), Progress::Replaced);
        assert_eq!(lines(&mut other), [], "the other one goes on");
    }

    #[test]
    fn content_larger_than_one_answer_arrives_completely() {
        let home = tempfile::tempdir().unwrap();
        let program = there(home.path());
        let path = home.path().join("log-aaa.jsonl");
        let line = "x".repeat(99_999);
        write(&path, &format!("{line}\n").repeat(100));
        let mut tail = open(
            &program,
            &conversation("claude", "aaa", Some(&path)),
            u64::MAX / 2,
        )
        .unwrap();
        let read = lines(&mut tail);
        assert_eq!(read.len(), 100);
        assert_eq!(read[99], (9_900_000, line));
    }

    #[test]
    fn a_lost_connection_says_nothing_about_the_file() {
        let home = tempfile::tempdir().unwrap();
        let program = there(home.path());
        let path = home
            .path()
            .join(".codex/sessions/2026/12/25/rollout-2026-12-25T10-00-00-aaa.jsonl");
        write(&path, "one\n");
        let conversation = conversation("codex", "aaa", None);
        let mut tail = open(&program, &conversation, 1024).unwrap();
        assert_eq!(lines(&mut tail), [(0, "one".into())]);

        write(&home.path().join("down"), "");
        let kind = |error: io::Error| error.kind();
        assert_eq!(
            tail.poll(&mut |_, _| {}).map_err(kind),
            Err(ErrorKind::NotConnected)
        );
        assert_eq!(
            open(&program, &conversation, 1024).map(drop).map_err(kind),
            Err(ErrorKind::NotConnected)
        );

        fs::remove_file(home.path().join("down")).unwrap();
        write(&path, "one\ntwo\n");
        assert_eq!(
            lines(&mut tail),
            [(4, "two".into())],
            "it goes on where it was"
        );
    }

    #[test]
    fn what_cannot_be_read_is_told_apart() {
        let home = tempfile::tempdir().unwrap();
        let program = there(home.path());
        let kind = |id: &str, path: Option<&Path>| {
            open(&program, &conversation("claude", id, path), 1024)
                .map(drop)
                .map_err(|error| error.kind())
        };
        assert_eq!(kind("aaa", None), Err(ErrorKind::NotFound));
        // A directory is no conversation, and neither is somebody else's file.
        fs::create_dir_all(home.path().join("aaa.jsonl")).unwrap();
        assert_eq!(
            kind("aaa", Some(&home.path().join("aaa.jsonl"))),
            Err(ErrorKind::NotFound)
        );
        let link = home.path().join("bbb.jsonl");
        std::os::unix::fs::symlink("/etc/hosts", &link).unwrap();
        assert_eq!(kind("bbb", Some(&link)), Err(ErrorKind::PermissionDenied));
    }

    #[test]
    fn an_answer_is_found_behind_noise_and_never_guessed() {
        let output = b"motd\ngvmux-conversation\topen\t7\t5\t2\t/a\tb.jsonl\nx\ny";
        let answer = read_answer(output).unwrap().unwrap();
        assert_eq!((answer.identity, answer.size, answer.start), ("7", 5, 2));
        assert_eq!((answer.path, answer.content), ("/a\tb.jsonl", &b"x\ny"[..]));
        for output in ["", "x\n", "gvmux-conversation\topen\t7\tmany\t0\t/a\n"] {
            assert_eq!(
                read_answer(output.as_bytes()).unwrap_err().kind(),
                ErrorKind::InvalidData
            );
        }
    }
}
