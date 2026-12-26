//! Finding the conversation file an agent reported.

// Rust guideline compliant 2026-10-07

use std::fs;
use std::path::{Path, PathBuf};

use super::Absent;
use crate::client::wire::Conversation;

/// Longest identifier accepted, in bytes. Both providers use 36-byte UUIDs.
const MAX_ID_BYTES: usize = 128;
/// Most directories searched for one conversation. Claude keeps one per project and Codex one per
/// day, so this covers years of use while bounding a search of something unexpected.
const MAX_DIRECTORIES: usize = 20_000;

/// Where the providers keep their conversations.
#[derive(Clone, Debug)]
pub(super) struct Roots {
    pub(super) claude: Option<PathBuf>,
    pub(super) codex: Option<PathBuf>,
}

impl Roots {
    pub(super) fn from_environment() -> Self {
        let root = |variable: &str, directory: &str| {
            std::env::var_os(variable)
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .or_else(|| home::home_dir().map(|home| home.join(directory)))
        };
        Self {
            claude: root("CLAUDE_CONFIG_DIR", ".claude"),
            codex: root("CODEX_HOME", ".codex"),
        }
    }
}

/// Resolve a reported conversation to a file.
///
/// A path the agent gave is used as long as it is consistent with the identifier it gave.
/// Otherwise the identifier is looked up where the provider keeps its files.
pub(super) fn locate(conversation: &Conversation, roots: &Roots) -> Result<PathBuf, Absent> {
    let id = conversation.id.as_deref().filter(|id| is_plain(id));
    if let Some(path) = &conversation.path {
        return reported(Path::new(path), id);
    }
    let id = id.ok_or(Absent::NotReported)?;
    let found = match conversation.kind.as_str() {
        "claude" => roots
            .claude
            .as_ref()
            .and_then(|root| find_claude(&root.join("projects"), id)),
        "codex" => roots
            .codex
            .as_ref()
            .and_then(|root| find_codex(&root.join("sessions"), id)),
        _ => return Err(Absent::Unsupported),
    };
    found
        .and_then(|path| path.canonicalize().ok())
        .ok_or(Absent::NotFound)
}

/// An identifier that cannot be anything but one component of a file name.
fn is_plain(id: &str) -> bool {
    (1..=MAX_ID_BYTES).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

/// What another computer needs to know to find a conversation by the same rules.
pub(super) fn describe(conversation: &Conversation) -> Result<(String, String), Absent> {
    let id = conversation.id.as_deref().filter(|id| is_plain(id));
    if let Some(path) = &conversation.path {
        check(Path::new(path), id)?;
        // It is sent as a line of its own.
        let sound = path.starts_with('/') && !path.contains(char::is_control);
        return sound
            .then(|| (String::new(), path.clone()))
            .ok_or(Absent::Unreadable);
    }
    let id = id.ok_or(Absent::NotReported)?;
    Ok((id.to_owned(), String::new()))
}

/// Check a path that came from inside a pane.
fn check(path: &Path, id: Option<&str>) -> Result<(), Absent> {
    let is_log = path.is_absolute() && path.extension().is_some_and(|kind| kind == "jsonl");
    let names_id = id.is_none_or(|id| {
        path.file_stem()
            .and_then(|stem| stem.to_str())
            .is_some_and(|stem| stem.ends_with(id))
    });
    if is_log && names_id {
        Ok(())
    } else {
        Err(Absent::Unreadable)
    }
}

/// Resolve a path that came from inside a pane.
fn reported(path: &Path, id: Option<&str>) -> Result<PathBuf, Absent> {
    check(path, id)?;
    path.canonicalize().map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            Absent::NotFound
        } else {
            Absent::Unreadable
        }
    })
}

/// Claude: `projects/<project>/<id>.jsonl`.
fn find_claude(projects: &Path, id: &str) -> Option<PathBuf> {
    let name = format!("{id}.jsonl");
    subdirectories(projects)
        .into_iter()
        .take(MAX_DIRECTORIES)
        .map(|project| project.join(&name))
        .find(|path| path.is_file())
}

/// Codex: `sessions/<year>/<month>/<day>/rollout-<time>-<id>.jsonl`, newest day first because the
/// conversation being looked up is live.
fn find_codex(sessions: &Path, id: &str) -> Option<PathBuf> {
    let suffix = format!("-{id}.jsonl");
    let mut budget = MAX_DIRECTORIES;
    for year in subdirectories(sessions) {
        for month in subdirectories(&year) {
            for day in subdirectories(&month) {
                budget = budget.checked_sub(1)?;
                let found = fs::read_dir(&day)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .find(|entry| {
                        entry.file_name().to_str().is_some_and(|name| {
                            name.starts_with("rollout-") && name.ends_with(&suffix)
                        })
                    });
                if let Some(entry) = found {
                    return Some(entry.path());
                }
            }
        }
    }
    None
}

/// Real subdirectories, last name first.
fn subdirectories(directory: &Path) -> Vec<PathBuf> {
    let mut found = fs::read_dir(directory)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.path())
        .collect::<Vec<_>>();
    found.sort_unstable_by(|left, right| right.cmp(left));
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::wire::AgentStatus;

    fn conversation(kind: &str, id: Option<&str>, path: Option<&Path>) -> Conversation {
        Conversation {
            kind: kind.into(),
            status: AgentStatus::Idle,
            id: id.map(str::to_owned),
            path: path.map(|path| path.to_str().unwrap().to_owned()),
        }
    }

    fn write(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "{}\n").unwrap();
    }

    #[test]
    fn two_agents_in_one_project_keep_their_own_conversations() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().canonicalize().unwrap();
        let project = root.join("projects/-work-api");
        write(&project.join("aaa.jsonl"));
        write(&project.join("bbb.jsonl"));
        write(&root.join("sessions/2026/12/24/rollout-2026-12-24T10-00-00-ccc.jsonl"));
        write(&root.join("sessions/2026/12/25/rollout-2026-12-25T10-00-00-ddd.jsonl"));
        let roots = Roots {
            claude: Some(root.clone()),
            codex: Some(root.clone()),
        };

        let find = |kind, id| locate(&conversation(kind, Some(id), None), &roots);
        assert_eq!(find("claude", "aaa"), Ok(project.join("aaa.jsonl")));
        assert_eq!(find("claude", "bbb"), Ok(project.join("bbb.jsonl")));
        assert_eq!(find("claude", "zzz"), Err(Absent::NotFound));
        assert!(
            find("codex", "ccc")
                .unwrap()
                .ends_with("rollout-2026-12-24T10-00-00-ccc.jsonl")
        );
        assert_eq!(find("hermes", "aaa"), Err(Absent::Unsupported));
        assert_eq!(
            locate(&conversation("claude", None, None), &roots),
            Err(Absent::NotReported),
            "nothing is guessed when nothing was reported"
        );
    }

    #[test]
    fn a_reported_path_must_be_this_conversation() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().canonicalize().unwrap();
        let roots = Roots {
            claude: None,
            codex: None,
        };
        let path = root.join("abc.jsonl");
        write(&path);
        write(&root.join("secret.txt"));
        let check = |id, path: &Path| locate(&conversation("claude", Some(id), Some(path)), &roots);
        assert_eq!(check("abc", &path), Ok(path.clone()));
        assert_eq!(check("other", &path), Err(Absent::Unreadable));
        assert_eq!(
            check("secret", &root.join("secret.txt")),
            Err(Absent::Unreadable)
        );
        assert_eq!(
            check("abc", Path::new("abc.jsonl")),
            Err(Absent::Unreadable)
        );
        assert_eq!(
            check("gone", &root.join("gone.jsonl")),
            Err(Absent::NotFound)
        );
    }

    #[test]
    fn another_computer_is_told_no_more_than_would_be_opened_here() {
        let describe =
            |id, path: Option<&str>| describe(&conversation("claude", id, path.map(Path::new)));
        assert_eq!(
            describe(Some("abc"), None),
            Ok(("abc".into(), String::new()))
        );
        let path = "/home/me/.claude/projects/p/abc.jsonl";
        assert_eq!(
            describe(Some("abc"), Some(path)),
            Ok((String::new(), path.into()))
        );
        assert_eq!(describe(None, None), Err(Absent::NotReported));
        assert_eq!(describe(Some("../abc"), None), Err(Absent::NotReported));
        for path in [
            "/etc/passwd",
            "abc.jsonl",
            "/tmp/other.jsonl",
            "/tmp/x\n/abc.jsonl",
        ] {
            assert_eq!(
                describe(Some("abc"), Some(path)),
                Err(Absent::Unreadable),
                "{path:?}"
            );
        }
    }

    #[test]
    fn an_identifier_cannot_climb_out_of_its_directory() {
        let roots = Roots {
            claude: Some("/tmp".into()),
            codex: Some("/tmp".into()),
        };
        for id in ["../../etc/passwd", "a/b", "", ".", "a b"] {
            assert_eq!(
                locate(&conversation("claude", Some(id), None), &roots),
                Err(Absent::NotReported),
                "{id:?}"
            );
        }
    }
}
