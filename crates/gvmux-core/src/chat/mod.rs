//! An agent's conversation, read from the file the agent itself keeps.
//!
//! The only conversation ever opened is the one the agent in the pane reported to `vvmux`. There
//! is no fallback that guesses from the working directory: two agents in one project would trade
//! conversations. Content stays in memory for as long as the chat is open and is never logged.

// Rust guideline compliant 2026-10-07

use std::collections::{HashMap, VecDeque};
use std::io::ErrorKind;
use std::sync::Arc;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use crate::client::exe::Program;
use crate::client::plan::Failure;
use crate::client::process::Cancel;
use crate::client::ssh::Computer;
use crate::client::wire::{AgentStatus, Conversation};
use crate::client::{self, Error};

mod claude;
mod codex;
mod locate;
mod remote;
mod tail;

use remote::Reader;
use tail::Tail;

/// How often an open conversation is checked for new lines. Slower would feel detached from the
/// terminal; faster would not be noticeable.
const FOLLOW_INTERVAL: Duration = Duration::from_millis(400);
/// The same for a conversation on another computer, where each look is a command. Agents write
/// whole messages, so that being half a second later is hard to notice.
const REMOTE_FOLLOW_INTERVAL: Duration = Duration::from_secs(1);
/// How often the pane is asked again which conversation it hosts, on top of agent events.
const IDENTITY_INTERVAL: Duration = Duration::from_secs(5);
/// How much of a long conversation is read at first. It parses in well under a tenth of a second,
/// and holds from dozens to hundreds of entries depending on how much output the tools produced.
const FIRST_WINDOW_BYTES: u64 = 4 * 1024 * 1024;
/// The most that is ever read back.
const MAX_WINDOW_BYTES: u64 = 64 * 1024 * 1024;
/// How much further back each request for earlier messages goes.
const WINDOW_GROWTH: u64 = 4;
/// Most entries kept. The oldest are dropped first.
const MAX_ITEMS: usize = 5_000;
/// Longest message kept, in bytes. A longer one is cut with a visible mark.
const MAX_TEXT_BYTES: usize = 64 * 1024;
/// Longest tool detail or output kept, in bytes.
const MAX_OUTPUT_BYTES: usize = 8 * 1024;

/// One entry in a conversation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    /// Stable across re-reads of the same file.
    pub id: u64,
    /// What to show.
    pub body: Body,
}

/// The content of an entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Body {
    /// Something the user said.
    User(String),
    /// Something the agent said, in Markdown.
    Agent(String),
    /// Something the agent did.
    Tool(Tool),
    /// A turning point, such as a compaction or an interruption.
    Notice(String),
}

/// One use of a tool.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tool {
    /// The tool's name.
    pub name: String,
    /// One line saying what it was asked to do.
    pub summary: String,
    /// The complete request, when the summary leaves something out.
    pub detail: String,
    /// What it answered.
    pub output: String,
    /// How it went.
    pub outcome: Outcome,
}

/// How a tool use went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// No answer has been recorded.
    Pending,
    /// It answered.
    Finished,
    /// It reported an error.
    Failed,
}

/// Why there is no conversation to show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Absent {
    /// No agent is recognized in the pane.
    NoAgent,
    /// Conversations of this kind of agent cannot be read.
    Unsupported,
    /// The agent has not said which conversation it is having.
    NotReported,
    /// The reported file does not exist yet, or not where it should be.
    NotFound,
    /// The file exists but cannot be trusted or read.
    Unreadable,
    /// The session was replaced or ended.
    SessionGone,
}

/// The current view of a conversation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum View {
    /// Still finding out.
    Looking,
    /// Nothing to show, and why.
    Absent(Absent),
    /// The conversation, oldest first.
    Open {
        /// The entries. Unchanged entries keep their allocation between updates.
        items: Vec<Arc<Item>>,
        /// Whether older messages can still be loaded.
        earlier: bool,
    },
}

/// Everything known about a followed pane.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Update {
    /// The agent's provider and what it is doing. `None` when the pane could not be read or has
    /// no agent, in which case nothing may be sent to it.
    pub agent: Option<(String, AgentStatus)>,
    /// What to show.
    pub view: View,
}

/// A request to a running [`Follower`].
#[derive(Debug)]
enum Request {
    /// Ask the pane again right away.
    Identify,
    /// Read further back.
    Earlier,
}

/// A background reader for one pane's conversation, stopped when dropped.
#[derive(Debug)]
pub struct Follower {
    requests: mpsc::Sender<Request>,
    cancel: Cancel,
}

impl Drop for Follower {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl Follower {
    /// Start following the agent in `pane`, reporting from a background thread on every change.
    pub fn start(
        program: Program,
        session: String,
        instance: String,
        pane: u64,
        mut report: impl FnMut(Update) + Send + 'static,
    ) -> Self {
        Self::start_identified(program, session, instance, pane, move |_, update| {
            report(update)
        })
    }

    /// Report the exact conversation that produced each update.
    ///
    /// The identity is private. Never send paths or provider IDs to clients.
    pub fn start_identified(
        program: Program,
        session: String,
        instance: String,
        pane: u64,
        report: impl FnMut(Option<&Conversation>, Update) + Send + 'static,
    ) -> Self {
        let (requests, receiver) = mpsc::channel();
        let cancel = Cancel::default();
        let mut worker = Worker {
            program,
            session,
            instance,
            pane,
            cancel: cancel.clone(),
            report,
            conversation: None,
            source: Source::Unknown,
            last: None,
        };
        std::thread::spawn(move || worker.run(&receiver));
        Self { requests, cancel }
    }

    /// Check now whether the pane hosts a different conversation.
    pub fn identify(&self) {
        let _ = self.requests.send(Request::Identify);
    }

    /// Load older messages.
    pub fn earlier(&self) {
        let _ = self.requests.send(Request::Earlier);
    }
}

/// Where the worker is reading from.
enum Source {
    Unknown,
    Absent(Absent),
    File {
        tail: Box<Tail>,
        parser: Box<Parser>,
        window: u64,
    },
}

struct Worker<F> {
    program: Program,
    session: String,
    instance: String,
    pane: u64,
    cancel: Cancel,
    report: F,
    conversation: Option<Conversation>,
    source: Source,
    last: Option<Update>,
}

impl<F: FnMut(Option<&Conversation>, Update)> Worker<F> {
    fn run(&mut self, requests: &mpsc::Receiver<Request>) {
        let mut identify_at = Instant::now();
        let interval = match self.program.computer {
            Computer::This => FOLLOW_INTERVAL,
            Computer::Remote(_) => REMOTE_FOLLOW_INTERVAL,
        };
        loop {
            if Instant::now() >= identify_at {
                self.identify();
                identify_at = Instant::now() + IDENTITY_INTERVAL;
            }
            self.follow();
            if self.cancel.is_cancelled() {
                return;
            }
            self.publish();
            match requests.recv_timeout(interval) {
                Ok(Request::Identify) => identify_at = Instant::now(),
                Ok(Request::Earlier) => self.extend(),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    /// Find out what the pane hosts, and switch files if that changed.
    fn identify(&mut self) {
        let result = client::conversation(
            &self.program,
            &self.session,
            &self.instance,
            self.pane,
            &self.cancel,
        );
        let conversation = match result {
            Ok(Some(conversation)) => conversation,
            Ok(None) | Err(Error::Declined(Failure::Gone)) => {
                self.conversation = None;
                self.source = Source::Absent(Absent::NoAgent);
                return;
            }
            Err(Error::Declined(Failure::Replaced)) => {
                self.conversation = None;
                self.source = Source::Absent(Absent::SessionGone);
                return;
            }
            Err(_) => {
                // Keep what is on screen, but forget the status: nothing may be sent to an agent
                // whose state is unknown.
                self.conversation = None;
                return;
            }
        };
        let same = self.conversation.as_ref().is_some_and(|known| {
            known.kind == conversation.kind
                && known.id == conversation.id
                && known.path == conversation.path
        });
        // A file that was missing may have been created since: agents write it with the first
        // message, after reporting its name.
        if !same || !matches!(self.source, Source::File { .. }) {
            self.open(&conversation, FIRST_WINDOW_BYTES);
        }
        self.conversation = Some(conversation);
    }

    /// Read whatever was appended since the last look.
    fn follow(&mut self) {
        let Source::File {
            tail,
            parser,
            window,
        } = &mut self.source
        else {
            return;
        };
        match tail.poll(&mut |offset, line| parser.line(offset, line)) {
            Ok(tail::Progress::Same) => {}
            Ok(tail::Progress::Replaced) => {
                let window = *window;
                if let Some(conversation) = self.conversation.clone() {
                    self.open(&conversation, window);
                }
            }
            // What is on screen is still right as far as it goes.
            Err(error) if error.kind() == ErrorKind::NotConnected => {}
            Err(_) => self.source = Source::Absent(Absent::Unreadable),
        }
    }

    fn extend(&mut self) {
        let Source::File { tail, window, .. } = &self.source else {
            return;
        };
        if !tail.has_earlier() || *window >= MAX_WINDOW_BYTES {
            return;
        }
        let window = window.saturating_mul(WINDOW_GROWTH).min(MAX_WINDOW_BYTES);
        if let Some(conversation) = self.conversation.clone() {
            self.open(&conversation, window);
            self.follow();
        }
    }

    /// Read a conversation from its last `window` bytes on.
    fn open(&mut self, conversation: &Conversation, window: u64) {
        let opened = match self.program.computer {
            Computer::This => open(conversation, window),
            Computer::Remote(_) => open_with(conversation, window, || {
                let reader = Reader::new(self.program.clone(), conversation, self.cancel.clone())?;
                Ok(Tail::open_there(reader, window))
            }),
        };
        // Without a connection there is nothing new to say.
        if let Some(source) = opened {
            self.source = source;
        }
    }

    fn publish(&mut self) {
        let view = match &self.source {
            Source::Unknown => View::Looking,
            Source::Absent(reason) => View::Absent(reason.clone()),
            Source::File {
                tail,
                parser,
                window,
            } => View::Open {
                items: parser.items(),
                earlier: tail.has_earlier() && *window < MAX_WINDOW_BYTES,
            },
        };
        let update = Update {
            agent: self
                .conversation
                .as_ref()
                .map(|conversation| (conversation.kind.clone(), conversation.status)),
            view,
        };
        if self.last.as_ref().is_none_or(|last| !last.same_as(&update)) {
            self.last = Some(update.clone());
            (self.report)(self.conversation.as_ref(), update);
        }
    }
}

impl Update {
    /// Compare entries by allocation: an unchanged entry is never reallocated.
    fn same_as(&self, other: &Self) -> bool {
        self.agent == other.agent
            && match (&self.view, &other.view) {
                (
                    View::Open { items, earlier },
                    View::Open {
                        items: other_items,
                        earlier: other_earlier,
                    },
                ) => {
                    earlier == other_earlier
                        && items.len() == other_items.len()
                        && items
                            .iter()
                            .zip(other_items)
                            .all(|(item, other)| Arc::ptr_eq(item, other))
                }
                (view, other_view) => view == other_view,
            }
    }
}

/// Open a conversation on this computer.
fn open(conversation: &Conversation, window: u64) -> Option<Source> {
    open_with(conversation, window, || {
        let path = locate::locate(conversation, &locate::Roots::from_environment())?;
        Ok(Tail::open(&path, window))
    })
}

/// Combine a parser with a reader, or say why not. `None` says that it is not known.
fn open_with(
    conversation: &Conversation,
    window: u64,
    tail: impl FnOnce() -> Result<std::io::Result<Tail>, Absent>,
) -> Option<Source> {
    let Some(parser) = Parser::for_agent(&conversation.kind) else {
        return Some(Source::Absent(Absent::Unsupported));
    };
    let absent = match tail() {
        Ok(Ok(tail)) => {
            return Some(Source::File {
                tail: Box::new(tail),
                parser: Box::new(parser),
                window,
            });
        }
        Ok(Err(error)) => match error.kind() {
            ErrorKind::NotConnected => return None,
            ErrorKind::NotFound => Absent::NotFound,
            _ => Absent::Unreadable,
        },
        Err(reason) => reason,
    };
    Some(Source::Absent(absent))
}

/// The reader for one provider's file format.
enum Parser {
    Claude(claude::Parser),
    Codex(codex::Parser),
}

impl Parser {
    fn for_agent(kind: &str) -> Option<Self> {
        match kind {
            "claude" => Some(Self::Claude(claude::Parser::default())),
            "codex" => Some(Self::Codex(codex::Parser::default())),
            _ => None,
        }
    }

    fn line(&mut self, offset: u64, line: &[u8]) {
        match self {
            Self::Claude(parser) => parser.line(offset, line),
            Self::Codex(parser) => parser.line(offset, line),
        }
    }

    fn items(&self) -> Vec<Arc<Item>> {
        match self {
            Self::Claude(parser) => parser.items(),
            Self::Codex(parser) => parser.items(),
        }
    }
}

/// Whether conversations of this kind of agent can be read.
#[must_use]
pub fn is_supported(kind: &str) -> bool {
    Parser::for_agent(kind).is_some()
}

/// The entries built so far, with tool answers matched to their requests.
#[derive(Debug, Default)]
struct Entries {
    items: VecDeque<Arc<Item>>,
    /// Requests still waiting for an answer, by the provider's call identifier.
    pending: HashMap<String, u64>,
}

impl Entries {
    fn push(&mut self, id: u64, body: Body) {
        if self.items.len() == MAX_ITEMS {
            self.items.pop_front();
        }
        self.items.push_back(Arc::new(Item { id, body }));
    }

    fn start_tool(&mut self, id: u64, call: &str, name: &str, summary: &str, detail: &str) {
        let line = single_line(summary);
        // Repeating a one-line request below its own summary would add nothing.
        let detail = if detail.trim() == line { "" } else { detail };
        self.push(
            id,
            Body::Tool(Tool {
                name: single_line(name),
                detail: bounded(detail, MAX_OUTPUT_BYTES),
                summary: line,
                output: String::new(),
                outcome: Outcome::Pending,
            }),
        );
        self.pending.insert(call.to_owned(), id);
    }

    fn finish_tool(&mut self, call: &str, output: &str, failed: bool) {
        let Some(id) = self.pending.remove(call) else {
            return;
        };
        // Answers arrive shortly after their requests, so the newest entries are searched first.
        let Some(item) = self.items.iter_mut().rev().find(|item| item.id == id) else {
            return;
        };
        if let Body::Tool(tool) = &item.body {
            let tool = Tool {
                output: bounded(output.trim_end(), MAX_OUTPUT_BYTES),
                outcome: if failed {
                    Outcome::Failed
                } else {
                    Outcome::Finished
                },
                ..tool.clone()
            };
            *item = Arc::new(Item {
                id,
                body: Body::Tool(tool),
            });
        }
    }
}

/// Identity of the `index`th entry on the line at `offset`.
fn entry_id(offset: u64, index: usize) -> u64 {
    /// More blocks than one line ever holds in practice; later ones share the last identity.
    const BLOCKS_PER_LINE: u64 = 256;
    offset
        .wrapping_mul(BLOCKS_PER_LINE)
        .wrapping_add((index as u64).min(BLOCKS_PER_LINE - 1))
}

/// Cut `text` to `limit` bytes with a visible mark, dropping characters that cannot be shown.
fn bounded(text: &str, limit: usize) -> String {
    let mut kept = String::with_capacity(text.len().min(limit));
    for character in text.chars() {
        if character.is_control() && !matches!(character, '\n' | '\t') {
            continue;
        }
        if kept.len() + character.len_utf8() > limit {
            kept.push_str("\n…");
            break;
        }
        kept.push(character);
    }
    kept
}

/// The first line that says something.
fn single_line(text: &str) -> String {
    /// Longest summary kept, in characters; the row shows about a hundred.
    const MAX_SUMMARY_CHARS: usize = 300;
    text.lines()
        .find_map(|line| client::wire::clean(Some(line), MAX_SUMMARY_CHARS))
        .unwrap_or_default()
}

/// Read a bounded window of a conversation on this computer, for an explicit agent identity.
pub fn snapshot(conversation: &Conversation, expanded: bool) -> View {
    let window = if expanded {
        MAX_WINDOW_BYTES
    } else {
        FIRST_WINDOW_BYTES
    };
    match open(conversation, window) {
        Some(Source::File {
            mut tail,
            mut parser,
            ..
        }) => {
            if !matches!(
                tail.poll(&mut |offset, line| parser.line(offset, line)),
                Ok(tail::Progress::Same)
            ) {
                return View::Absent(Absent::Unreadable);
            }
            View::Open {
                items: parser.items(),
                earlier: !expanded && tail.has_earlier(),
            }
        }
        Some(Source::Absent(reason)) => View::Absent(reason),
        Some(Source::Unknown) | None => View::Looking,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_changes_only_its_own_request() {
        let mut entries = Entries::default();
        entries.start_tool(1, "a", "Bash", "ls", "ls");
        entries.start_tool(2, "b", "Bash", "make", "make\nmake test");
        let before = entries.items.clone();
        entries.finish_tool("a", "file\n", false);
        entries.finish_tool("unknown", "x", true);

        assert!(Arc::ptr_eq(&before[1], &entries.items[1]));
        let Body::Tool(first) = &entries.items[0].body else {
            panic!("a tool stays a tool");
        };
        assert_eq!(
            (first.output.as_str(), first.outcome),
            ("file", Outcome::Finished)
        );
        assert_eq!(first.detail, "", "a one-line request needs no detail");
        let Body::Tool(second) = &entries.items[1].body else {
            panic!("a tool stays a tool");
        };
        assert_eq!(second.detail, "make\nmake test");
        assert_eq!(second.outcome, Outcome::Pending);
    }

    #[test]
    fn long_text_is_cut_on_a_character_boundary() {
        assert_eq!(bounded("ééé", 5), "éé\n…");
        assert_eq!(bounded("a\u{1b}[1mb\r\n", 100), "a[1mb\n");
    }

    #[test]
    fn the_oldest_entries_are_dropped_first() {
        let mut entries = Entries::default();
        for id in 0..=MAX_ITEMS as u64 {
            entries.push(id, Body::Notice(String::new()));
        }
        assert_eq!(entries.items.len(), MAX_ITEMS);
        assert_eq!(entries.items[0].id, 1);
    }
}
