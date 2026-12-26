//! Talking to `vvmux` through its command line.
//!
//! The app has no private channel to a session: everything goes through the documented commands
//! of the selected program, so it works with whatever build the user has installed.

// Rust guideline compliant 2026-10-07

use std::fmt;
use std::process::Command;
use std::time::Duration;

use serde_json::Value;

pub mod exe;
pub mod plan;
pub mod process;
pub mod ssh;
pub mod stream;
pub mod wire;

use exe::Program;
use plan::{Failure, Place, Plan};
use process::{Cancel, Finished, RunError};
use ssh::Disconnected;
use wire::{AgentStatus, Conversation, Inventory, Layout};

/// Longest a scan of every session may take. `vvmux` probes them one by one, allowing 500 ms
/// each, so a few stalled servers must not fail the whole scan.
const INVENTORY_TIMEOUT: Duration = Duration::from_secs(5);
/// Longest a plain read of one session may take.
const READ_TIMEOUT: Duration = Duration::from_secs(2);
/// Longest a navigation or a new tab may take.
const ACTION_TIMEOUT: Duration = Duration::from_secs(5);
/// Longest starting a server may take. Restoring a saved session starts several shells.
const CREATE_TIMEOUT: Duration = Duration::from_secs(15);
/// Added to a server-side wait, so the server's own answer arrives before this side gives up.
const TRANSPORT_MARGIN: Duration = Duration::from_secs(5);

/// Why an operation failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// The command itself could not be completed. The text is safe to show.
    Command {
        /// What went wrong.
        reason: String,
        /// Whether the operation may have taken effect anyway.
        uncertain: bool,
    },
    /// The connection to the other computer failed.
    Disconnected(Disconnected),
    /// The session did not accept the connection, so nothing was asked of it.
    Unreachable,
    /// The session answered, and declined.
    Declined(Failure),
    /// The reply was not in a format this app understands.
    Unsupported,
}

impl Error {
    /// Whether the operation may have taken effect despite the failure.
    #[must_use]
    pub fn is_uncertain(&self) -> bool {
        match self {
            Self::Command { uncertain, .. } => *uncertain,
            Self::Disconnected(failure) => failure.uncertain,
            Self::Declined(failure) => *failure == Failure::Garbled,
            Self::Unreachable | Self::Unsupported => false,
        }
    }
}

impl From<RunError> for Error {
    fn from(error: RunError) -> Self {
        Self::Command {
            reason: error.to_string(),
            uncertain: !matches!(error, RunError::Spawn(_)),
        }
    }
}

impl From<Failure> for Error {
    fn from(failure: Failure) -> Self {
        Self::Declined(failure)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Command { reason, .. } => f.write_str(reason),
            Self::Disconnected(failure) => failure.fmt(f),
            Self::Unreachable => f.write_str("The session is not answering"),
            Self::Declined(failure) => failure.fmt(f),
            Self::Unsupported => {
                f.write_str("This vvmux version answers in a format gvmux cannot read")
            }
        }
    }
}

impl std::error::Error for Error {}

/// List every session on the program's computer.
///
/// # Errors
///
/// Returns an error when the scan failed, which says nothing about whether sessions exist.
pub fn inventory(program: &Program, cancel: &Cancel) -> Result<Inventory, Error> {
    let command = program.command(&["list", "--json"]);
    let finished = run(program, command, None, INVENTORY_TIMEOUT, cancel)?;
    if !finished.status.success() {
        return Err(Error::Command {
            reason: "vvmux could not list its sessions".into(),
            uncertain: false,
        });
    }
    wire::parse_inventory(&finished.stdout).ok_or(Error::Unsupported)
}

/// Read a session's tabs, panes and agents.
///
/// # Errors
///
/// Returns an error when the session did not provide one consistent reading.
pub fn layout(program: &Program, session: &str, cancel: &Cancel) -> Result<Layout, Error> {
    let results = run_plan(program, session, &Plan::read_layout(), READ_TIMEOUT, cancel)?;
    wire::parse_layout(&results[0], &results[1]).ok_or(Error::Unsupported)
}

/// Show a tab or pane to everyone attached to the session.
///
/// # Errors
///
/// Returns why nothing moved, or that the outcome is unknown.
pub fn go_to(
    program: &Program,
    session: &str,
    instance: &str,
    revision: u64,
    place: Place,
) -> Result<(), Error> {
    let plan = Plan::go_to(instance, revision, place);
    run_plan(program, session, &plan, ACTION_TIMEOUT, &Cancel::default()).map(drop)
}

/// Open a tab and make it active.
///
/// # Errors
///
/// Returns why no tab was opened, or that the outcome is unknown.
pub fn new_tab(program: &Program, session: &str, instance: &str) -> Result<(), Error> {
    let plan = Plan::new_tab(instance);
    run_plan(program, session, &plan, ACTION_TIMEOUT, &Cancel::default()).map(drop)
}

/// Start a server for a new session, attached to nothing.
///
/// # Errors
///
/// Returns why the server did not start, or that the outcome is unknown.
pub fn create(program: &Program, session: &str) -> Result<(), Error> {
    // One argument, so that a name starting with a hyphen stays a name.
    let name = format!("--session={session}");
    let mut command = program.starting_command(&["new", "-d", &name]);
    if let Some(home) = home::home_dir() {
        // An app opened from Finder runs in the root directory, which is nobody's workspace.
        command.current_dir(home);
    }
    let finished = run(program, command, None, CREATE_TIMEOUT, &Cancel::default())?;
    if finished.status.success() {
        Ok(())
    } else {
        Err(Error::Command {
            reason: format!("vvmux could not create “{session}”"),
            uncertain: false,
        })
    }
}

/// Read which conversation the agent in a pane says it is having.
///
/// Returns `None` when no agent is recognized in the pane.
///
/// # Errors
///
/// Returns an error when the pane could not be read.
pub fn conversation(
    program: &Program,
    session: &str,
    instance: &str,
    pane: u64,
    cancel: &Cancel,
) -> Result<Option<Conversation>, Error> {
    let plan = Plan::read_conversation(instance, pane);
    let results = run_plan(program, session, &plan, READ_TIMEOUT, cancel)?;
    Ok(wire::parse_conversation(&results[1]))
}

/// A prompt addressed to one agent in one pane of one server.
#[derive(Clone, PartialEq, Eq)]
pub struct Prompt {
    /// The session name.
    pub session: String,
    /// The server the user was looking at.
    pub instance: String,
    /// The pane.
    pub pane: u64,
    /// The provider of the agent the user was looking at.
    pub kind: String,
    /// The status the user saw.
    pub status: AgentStatus,
    /// What to send.
    pub text: String,
}

// A prompt is private, so debug output names the destination and never the text.
impl fmt::Debug for Prompt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Prompt")
            .field("session", &self.session)
            .field("pane", &self.pane)
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

/// Send a prompt, returning once the agent has reacted to it.
///
/// # Errors
///
/// Returns why the agent did not get the prompt, or that the outcome is unknown. The caller must
/// not send again on its own: the agent may have received it.
pub fn prompt(program: &Program, prompt: &Prompt) -> Result<(), Error> {
    let plan = Plan::prompt(
        &prompt.instance,
        prompt.pane,
        &prompt.kind,
        prompt.status,
        &prompt.text,
    )
    .ok_or(Failure::AgentChanged)?;
    let timeout = Duration::from_millis(plan::PROMPT_TIMEOUT_MS) + TRANSPORT_MARGIN;
    run_plan(program, &prompt.session, &plan, timeout, &Cancel::default()).map(drop)
}

/// The arguments that attach a terminal to one server.
#[must_use]
pub fn attach_arguments(session: &str, instance: &str) -> Vec<String> {
    vec![
        "attach".to_owned(),
        format!("--target={session}"),
        format!("--expect-instance={instance}"),
        // The sidebar lists the tabs, and other terminals keep the bar they have.
        "--tab-view=hidden".to_owned(),
    ]
}

/// A single pane operation. Input always targets an explicit pane.
#[derive(serde::Deserialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
pub enum PaneOperation {
    Grid {
        since: Option<u64>,
        history: Option<u16>,
    },
    Typing {
        text: String,
    },
    Paste {
        text: String,
    },
    Key {
        key: String,
        #[serde(default)]
        modifiers: Vec<String>,
    },
}

/// Execute one operation against the displayed instance and revision.
///
/// # Errors
///
/// Fails on stale targets, invalid requests or command failures.
pub fn operate(
    program: &Program,
    session: &str,
    instance: &str,
    revision: u64,
    pane: u64,
    op: PaneOperation,
) -> Result<Value, Error> {
    use serde_json::json;
    let (method, params) = match op {
        PaneOperation::Grid {
            since,
            history: None,
        } => (
            "get_grid",
            json!({"start_line":null,"row_count":null,"since_screen":since}),
        ),
        PaneOperation::Grid {
            since: None,
            history: Some(n @ 1..=100),
        } => (
            "get_grid",
            json!({"start_line":-i32::from(n),"row_count":n,"since_screen":null}),
        ),
        PaneOperation::Typing { text } => ("typing", json!({"text":text,"report":false})),
        PaneOperation::Paste { text } => ("paste", json!({"text":text,"report":false})),
        PaneOperation::Key { key, modifiers } if modifiers.len() <= 4 && key.len() <= 32 => (
            "key",
            json!({"key":key,"modifiers":modifiers,"repeat":1,"report":false}),
        ),
        _ => return Err(Error::Unsupported),
    };
    let plan = Plan::on(instance)
        .step(json!({"id":"pane_operation","method":method,"pane_id":pane,
        "expect":{"layout_sequence":revision},"params":params}));
    let mut result = run_plan(program, session, &plan, READ_TIMEOUT, &Cancel::default())?;
    Ok(result[1].take())
}

/// Send only while the agent is still in the displayed conversation.
///
/// # Errors
///
/// Returns an error if identity or readiness changed, or delivery was uncertain.
pub fn reply(
    program: &Program,
    session: &str,
    instance: &str,
    pane: u64,
    conversation: &Conversation,
    text: &str,
) -> Result<(), Error> {
    let plan = Plan::prompt(
        instance,
        pane,
        &conversation.kind,
        conversation.status,
        text,
    )
    .filter(|_| conversation.id.is_some() || conversation.path.is_some())
    .ok_or(Failure::AgentChanged)?
    .guard_conversation(conversation);
    run_plan(
        program,
        session,
        &plan,
        Duration::from_millis(plan::PROMPT_TIMEOUT_MS) + TRANSPORT_MARGIN,
        &Cancel::default(),
    )
    .map(drop)
}

/// Run a command of `program`, telling its own failures from those of the connection.
fn run(
    program: &Program,
    command: Command,
    input: Option<Vec<u8>>,
    timeout: Duration,
    cancel: &Cancel,
) -> Result<Finished, Error> {
    let finished = process::run(command, input, program.allow(timeout), cancel)?;
    match program.disconnected(&finished) {
        Some(failure) => Err(Error::Disconnected(failure)),
        None => Ok(finished),
    }
}

fn run_plan(
    program: &Program,
    session: &str,
    plan: &Plan,
    timeout: Duration,
    cancel: &Cancel,
) -> Result<Vec<Value>, Error> {
    let command = program.command(&["msg", &format!("--target={session}"), "run-plan"]);
    let finished = run(program, command, Some(plan.to_bytes()), timeout, cancel)?;
    // The first record is printed before any step runs, so its absence means nothing was asked.
    if finished.stdout.is_empty() && !finished.status.success() {
        return Err(Error::Unreachable);
    }
    Ok(plan.check(&finished.stdout)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attaching_never_evicts_and_keeps_odd_names_as_data() {
        assert_eq!(
            attach_arguments("-d", "abc"),
            [
                "attach",
                "--target=-d",
                "--expect-instance=abc",
                "--tab-view=hidden"
            ]
        );
    }

    #[test]
    fn a_prompt_is_never_printed() {
        let prompt = Prompt {
            session: "api".into(),
            instance: "i".into(),
            pane: 1,
            kind: "claude".into(),
            status: AgentStatus::Idle,
            text: "the launch codes".into(),
        };
        assert!(!format!("{prompt:?}").contains("launch"));
    }

    #[test]
    fn only_a_lost_reply_is_uncertain() {
        assert!(Error::from(RunError::TimedOut).is_uncertain());
        assert!(Error::from(Failure::Garbled).is_uncertain());
        assert!(!Error::from(Failure::Replaced).is_uncertain());
        assert!(!Error::Unreachable.is_uncertain());
    }
}
