//! What the app knows and intends, without any I/O.
//!
//! User actions and results come in, [`Effect`]s go out. Everything that takes time is started by
//! an effect and answered by a [`Message`] carrying the ticket it was started with, so an answer
//! that arrives after the user has moved on is recognized and dropped.

// Rust guideline compliant 2026-10-07

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::chat;
use crate::client::exe::{Missing, Program};
use crate::client::plan::{Failure, Place};
use crate::client::stream::Event;
use crate::client::wire::{AgentStatus, Inventory, Layout, Pane, valid_session_name};
use crate::client::{Error, Prompt};

/// How often sessions are looked for. New ones are usually started by hand, so a few seconds is
/// soon enough, and each scan contacts every server.
const SCAN_INTERVAL: Duration = Duration::from_secs(5);
/// How often the open session is read even without events, in case one was missed.
const OPEN_READ_INTERVAL: Duration = Duration::from_secs(5);
/// How often the other sessions are read without events.
const IDLE_READ_INTERVAL: Duration = Duration::from_secs(30);
/// How often a session without an event stream is read.
const POLL_READ_INTERVAL: Duration = Duration::from_secs(3);
/// How long after an event the session is read, so that a burst costs one read.
const SETTLE: Duration = Duration::from_millis(50);
/// Wait before replacing a lost event stream, doubling up to the maximum.
const FIRST_RETRY: Duration = Duration::from_secs(1);
const MAX_RETRY: Duration = Duration::from_secs(30);
/// Most sessions followed through event streams at once. Each costs a process; the rest are read
/// periodically.
const MAX_STREAMS: usize = 16;
/// Longest attaching may take before the user is told that it is stuck.
const ATTACH_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a passing remark stays on screen.
const REMARK_DURATION: Duration = Duration::from_secs(6);

/// Matches an answer to the request it belongs to.
pub type Ticket = u64;

/// Work for the outside world.
#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    /// Select a `vvmux` program.
    Locate {
        /// The request.
        ticket: Ticket,
        /// The user's explicit choice, if any.
        chosen: Option<PathBuf>,
    },
    /// List every session.
    Scan(Ticket),
    /// Read one session.
    Read {
        /// The request.
        ticket: Ticket,
        /// The session.
        session: String,
    },
    /// Follow one session's events.
    Watch {
        /// The request; repeated in every event.
        ticket: Ticket,
        /// The session.
        session: String,
    },
    /// Stop following a session's events.
    Unwatch(String),
    /// Show a place to everyone attached to a session.
    Go {
        /// The request.
        ticket: Ticket,
        /// The session.
        session: String,
        /// The server the user saw.
        instance: String,
        /// The tree the user saw.
        revision: u64,
        /// Where to go.
        place: Place,
    },
    /// Open a tab.
    NewTab {
        /// The request.
        ticket: Ticket,
        /// The session.
        session: String,
        /// The server the user saw.
        instance: String,
    },
    /// Start a server.
    Create {
        /// The request.
        ticket: Ticket,
        /// The session.
        session: String,
    },
    /// Start a terminal attached to a session.
    Attach {
        /// The request; repeated in everything the terminal reports.
        ticket: Ticket,
        /// The session.
        session: String,
        /// The only server the terminal may attach to.
        instance: String,
    },
    /// Stop the terminal. The session keeps running.
    CloseTerminal,
    /// Give the terminal the keyboard.
    FocusTerminal,
    /// Start reading an agent's conversation.
    OpenChat {
        /// The request; repeated in every update.
        ticket: Ticket,
        /// Whose conversation.
        target: Target,
    },
    /// Stop reading and forget the conversation.
    CloseChat,
    /// Check now whether the pane hosts a different conversation.
    CheckChat,
    /// Read further back in the conversation.
    EarlierChat,
    /// Send a prompt to an agent.
    Send {
        /// The request.
        ticket: Ticket,
        /// The prompt and its destination.
        prompt: Prompt,
    },
    /// An agent took a prompt, so its draft is no longer needed.
    ClearDraft(Target),
}

/// An answer or an occurrence.
#[derive(Debug)]
pub enum Message {
    /// Answers [`Effect::Locate`].
    Located(Ticket, Result<Program, Missing>),
    /// Answers [`Effect::Scan`].
    Scanned(Ticket, Result<Inventory, Error>),
    /// Answers [`Effect::Read`].
    Read(Ticket, String, Result<Layout, Error>),
    /// Something happened in a session followed through [`Effect::Watch`].
    Stream(Ticket, String, Event),
    /// Answers [`Effect::Go`].
    Went(Ticket, Result<(), Error>),
    /// Answers [`Effect::NewTab`].
    TabOpened(Ticket, Result<(), Error>),
    /// Answers [`Effect::Create`].
    Created(Ticket, String, Result<(), Error>),
    /// The terminal has taken over its screen, which it does only once the server accepted it.
    TerminalReady(Ticket),
    /// The terminal is gone.
    TerminalClosed(Ticket),
    /// The conversation changed.
    Chat(Ticket, chat::Update),
    /// Answers [`Effect::Send`].
    Sent(Ticket, Result<(), Error>),
}

/// The state of the selected `vvmux` program.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Selection {
    /// Looking for one.
    Searching,
    /// Using this one.
    Ready(Program),
    /// None can be used.
    Missing(Missing),
}

/// One session in the sidebar.
#[derive(Clone, Debug)]
pub struct Session {
    /// Identity of this listing. It changes when another server takes the name.
    nonce: String,
    /// Protocol version of the server, when known.
    pub vvmx: Option<u16>,
    /// Whether the server answered the last scan.
    pub responsive: bool,
    /// The last good reading.
    pub layout: Option<Layout>,
    /// Whether the last attempt to read it failed, so that `layout` may be out of date.
    pub stale: bool,
    /// Whether its tabs are listed.
    pub expanded: bool,
    reading: Option<Ticket>,
    read_at: Instant,
    stream: Stream,
    retry: Duration,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stream {
    /// Not started, or waiting to be started again.
    Off {
        again_at: Instant,
    },
    Starting(Ticket),
    On(Ticket),
}

/// The pane whose agent a chat is about.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Target {
    /// The session.
    pub session: String,
    /// The server.
    pub instance: String,
    /// The tab that held the pane when the chat was opened.
    pub tab: u64,
    /// The pane.
    pub pane: u64,
}

/// The terminal in the content area, or the way to one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Terminal {
    /// None. The text says why, if there is something to say.
    None(Option<String>),
    /// Checking where to go. A terminal that is already open stays usable meanwhile.
    Preparing(Journey),
    /// Waiting for the previous terminal to go away.
    Replacing(Journey),
    /// Started, and not yet accepted by the server.
    Attaching {
        /// The destination.
        journey: Journey,
        /// When to say that it is stuck.
        deadline: Instant,
    },
    /// Accepted; moving to the requested place before typing is allowed.
    Settling(Journey),
    /// Ready to use.
    Live(Seat),
}

/// A trip to a session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Journey {
    ticket: Ticket,
    /// The session.
    pub session: String,
    /// Where in the session.
    pub place: Place,
    /// The server the user was looking at when choosing the place, if it had been read.
    seen: Option<String>,
    /// The verified server, once known.
    instance: Option<String>,
    /// The terminal in use until this trip needs its place.
    previous: Option<Seat>,
}

/// An attached terminal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seat {
    ticket: Ticket,
    /// The session.
    pub session: String,
    /// The server.
    pub instance: String,
}

/// An open chat.
#[derive(Clone, Debug)]
pub struct Chat {
    ticket: Ticket,
    /// Whose conversation this is.
    pub target: Target,
    /// The agent as last reported, or `None` when nothing may be sent.
    pub agent: Option<(String, AgentStatus)>,
    /// What to show.
    pub view: chat::View,
    /// The prompt on its way.
    sending: Option<Ticket>,
    /// Why the last prompt did not arrive.
    pub problem: Option<String>,
}

/// Whether the composer can send, and if not, why.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Readiness {
    /// The agent is at its prompt.
    Ready,
    /// A prompt is on its way.
    Sending,
    /// The agent is busy.
    Working,
    /// The agent asked something that only the terminal can answer.
    Blocked,
    /// It is not known what the agent is doing.
    Unknown,
}

impl Chat {
    /// Whether a prompt can be sent now.
    #[must_use]
    pub fn readiness(&self) -> Readiness {
        if self.sending.is_some() {
            return Readiness::Sending;
        }
        match self.agent.as_ref().map(|(_, status)| *status) {
            Some(status) if status.accepts_prompt() => Readiness::Ready,
            Some(AgentStatus::Working) => Readiness::Working,
            Some(AgentStatus::Blocked) => Readiness::Blocked,
            _ => Readiness::Unknown,
        }
    }
}

/// Everything the app knows.
#[derive(Debug)]
pub struct Model {
    /// The selected program.
    pub selection: Selection,
    /// Known sessions by name.
    pub sessions: BTreeMap<String, Session>,
    /// Whether the last scan succeeded; a failed one says nothing about which sessions exist.
    pub scan_error: Option<String>,
    /// Whether any scan has succeeded yet.
    pub scanned: bool,
    /// The terminal.
    pub terminal: Terminal,
    /// The open chat, shown instead of the terminal.
    pub chat: Option<Chat>,
    /// The session being created.
    pub creating: Option<String>,
    /// The session most recently asked for, to offer again after losing it.
    pub last_session: Option<String>,
    remark: Option<(String, Instant)>,
    client_vvmx: Option<u16>,
    locating: Option<Ticket>,
    scanning: Option<Ticket>,
    scan_again: bool,
    scan_at: Instant,
    creation: Option<Ticket>,
    navigation: Option<(Ticket, String)>,
    /// Prompts without an outcome yet. They outlive the chat they were written in.
    sends: BTreeMap<Ticket, Target>,
    next_ticket: Ticket,
    effects: Vec<Effect>,
}

impl Model {
    /// Start by looking for the program at `chosen`, or anywhere usual.
    #[must_use]
    pub fn new(chosen: Option<PathBuf>, now: Instant) -> Self {
        let mut model = Self {
            selection: Selection::Searching,
            sessions: BTreeMap::new(),
            scan_error: None,
            scanned: false,
            terminal: Terminal::None(None),
            chat: None,
            creating: None,
            last_session: None,
            remark: None,
            client_vvmx: None,
            locating: None,
            scanning: None,
            scan_again: false,
            scan_at: now,
            creation: None,
            navigation: None,
            sends: BTreeMap::new(),
            next_ticket: 1,
            effects: Vec::new(),
        };
        model.locate(chosen);
        model
    }

    /// Take the work that has accumulated.
    pub fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    /// The remark to show, if one is current.
    #[must_use]
    pub fn remark(&self) -> Option<&str> {
        self.remark.as_ref().map(|(text, _)| text.as_str())
    }

    fn ticket(&mut self) -> Ticket {
        let ticket = self.next_ticket;
        self.next_ticket += 1;
        ticket
    }

    fn say(&mut self, text: impl Into<String>, now: Instant) {
        self.remark = Some((text.into(), now + REMARK_DURATION));
    }

    // ---- Actions ----

    /// Look for the program again, at `chosen` if given.
    pub fn locate(&mut self, chosen: Option<PathBuf>) {
        let ticket = self.ticket();
        self.locating = Some(ticket);
        self.selection = Selection::Searching;
        self.effects.push(Effect::Locate { ticket, chosen });
    }

    /// Look at everything again now.
    pub fn refresh(&mut self, now: Instant) {
        if let Selection::Missing(_) = self.selection {
            self.locate(None);
            return;
        }
        self.scan(now);
        for session in self.sessions.values_mut() {
            session.read_at = now;
        }
    }

    /// Show or hide a session's tabs. This never changes the session itself.
    pub fn toggle(&mut self, name: &str) {
        if let Some(session) = self.sessions.get_mut(name) {
            session.expanded = !session.expanded;
        }
    }

    /// Go to a place in a session, attaching if necessary.
    pub fn open(&mut self, name: &str, place: Place) {
        self.close_chat();
        let Some(session) = self.sessions.get(name) else {
            return;
        };
        let seen = session
            .layout
            .as_ref()
            .map(|layout| layout.instance.clone());
        self.last_session = Some(name.to_owned());
        let previous = match &self.terminal {
            Terminal::Live(seat) => Some(seat.clone()),
            Terminal::Preparing(journey) => journey.previous.clone(),
            Terminal::None(_) => None,
            // Its terminal belongs to a trip that is being abandoned.
            Terminal::Replacing(_) | Terminal::Attaching { .. } | Terminal::Settling(_) => {
                let ticket = self.ticket();
                self.effects.push(Effect::CloseTerminal);
                self.terminal = Terminal::Replacing(Journey {
                    ticket,
                    session: name.to_owned(),
                    place,
                    seen,
                    instance: None,
                    previous: None,
                });
                return;
            }
        };
        let ticket = self.ticket();
        self.terminal = Terminal::Preparing(Journey {
            ticket,
            session: name.to_owned(),
            place,
            seen,
            instance: None,
            previous,
        });
        self.effects.push(Effect::Read {
            ticket,
            session: name.to_owned(),
        });
    }

    /// Abandon a trip in progress.
    pub fn cancel(&mut self) {
        match &self.terminal {
            Terminal::Preparing(journey) => {
                self.terminal = journey
                    .previous
                    .clone()
                    .map_or(Terminal::None(None), Terminal::Live);
            }
            Terminal::Replacing(_) | Terminal::Attaching { .. } | Terminal::Settling(_) => {
                self.effects.push(Effect::CloseTerminal);
                self.terminal = Terminal::None(None);
            }
            Terminal::None(_) | Terminal::Live(_) => {}
        }
    }

    /// Close the terminal. The session keeps running.
    pub fn detach(&mut self) {
        if matches!(self.terminal, Terminal::None(_)) {
            return;
        }
        self.effects.push(Effect::CloseTerminal);
        self.terminal = Terminal::None(None);
    }

    /// Start a session and open it.
    ///
    /// # Errors
    ///
    /// Returns what is wrong with the name.
    pub fn create(&mut self, name: &str) -> Result<(), String> {
        if self.creation.is_some() {
            return Err("A session is already being created".into());
        }
        if !valid_session_name(name) {
            return Err("Use letters, digits, “.”, “-” and “_”, up to 64".into());
        }
        if self.sessions.contains_key(name) {
            return Err(format!("“{name}” is already running"));
        }
        let ticket = self.ticket();
        self.creation = Some(ticket);
        self.creating = Some(name.to_owned());
        self.effects.push(Effect::Create {
            ticket,
            session: name.to_owned(),
        });
        Ok(())
    }

    /// A name that is free, for the user to accept or change.
    #[must_use]
    pub fn suggested_name(&self) -> String {
        // One more candidate than there are sessions, so at least one of them is free.
        (1..=self.sessions.len() + 1)
            .map(|number| {
                if number == 1 {
                    "main".to_owned()
                } else {
                    format!("main-{number}")
                }
            })
            .find(|name| !self.sessions.contains_key(name))
            .unwrap_or_default()
    }

    /// Open a tab in the session on screen.
    pub fn new_tab(&mut self) {
        let Terminal::Live(seat) = &self.terminal else {
            return;
        };
        let (session, instance) = (seat.session.clone(), seat.instance.clone());
        let ticket = self.ticket();
        self.navigation = Some((ticket, session.clone()));
        self.effects.push(Effect::NewTab {
            ticket,
            session,
            instance,
        });
    }

    /// Show an agent's conversation. Nothing is attached and nobody's view moves.
    pub fn open_chat(&mut self, session: &str, tab: u64, pane: u64) {
        let Some(instance) = self.sessions.get(session).and_then(|session| {
            session
                .layout
                .as_ref()
                .map(|layout| layout.instance.clone())
        }) else {
            return;
        };
        let target = Target {
            session: session.to_owned(),
            instance,
            tab,
            pane,
        };
        if self
            .chat
            .as_ref()
            .is_some_and(|chat| chat.target.pane == pane && chat.target.instance == target.instance)
        {
            return;
        }
        let ticket = self.ticket();
        self.effects.push(Effect::OpenChat {
            ticket,
            target: target.clone(),
        });
        self.chat = Some(Chat {
            ticket,
            target,
            agent: None,
            view: chat::View::Looking,
            sending: None,
            problem: None,
        });
    }

    /// Return to the terminal, forgetting the conversation.
    pub fn close_chat(&mut self) {
        if self.chat.take().is_some() {
            self.effects.push(Effect::CloseChat);
            if matches!(self.terminal, Terminal::Live(_)) {
                self.effects.push(Effect::FocusTerminal);
            }
        }
    }

    /// Go from a chat to the same agent's terminal.
    pub fn open_chat_terminal(&mut self) {
        let Some(target) = self.chat.as_ref().map(|chat| chat.target.clone()) else {
            return;
        };
        // The pane may have been moved to another tab since the chat was opened.
        let tab = self.pane(&target).map_or(target.tab, |(tab, _)| tab);
        self.open(
            &target.session,
            Place::Pane {
                tab,
                pane: target.pane,
            },
        );
    }

    /// Load older messages.
    pub fn earlier_chat(&mut self) {
        if self.chat.is_some() {
            self.effects.push(Effect::EarlierChat);
        }
    }

    /// Send a prompt to the agent whose chat is open.
    pub fn send(&mut self, text: &str) {
        let ticket = self.ticket();
        let Some(chat) = &mut self.chat else {
            return;
        };
        let text = text.trim();
        if text.is_empty() || chat.readiness() != Readiness::Ready {
            return;
        }
        let Some((kind, status)) = chat.agent.clone() else {
            return;
        };
        chat.sending = Some(ticket);
        chat.problem = None;
        self.sends.insert(ticket, chat.target.clone());
        self.effects.push(Effect::Send {
            ticket,
            prompt: Prompt {
                session: chat.target.session.clone(),
                instance: chat.target.instance.clone(),
                pane: chat.target.pane,
                kind,
                status,
                text: text.to_owned(),
            },
        });
    }

    // ---- Questions ----

    /// The session shown or being opened.
    #[must_use]
    pub fn open_session(&self) -> Option<&str> {
        match &self.terminal {
            Terminal::None(_) => None,
            Terminal::Live(seat) => Some(&seat.session),
            Terminal::Preparing(journey)
            | Terminal::Replacing(journey)
            | Terminal::Attaching { journey, .. }
            | Terminal::Settling(journey) => Some(&journey.session),
        }
    }

    /// The terminal that should be on screen, if any.
    #[must_use]
    pub fn visible_terminal(&self) -> Option<Ticket> {
        if self.chat.is_some() {
            return None;
        }
        match &self.terminal {
            Terminal::Live(seat) => Some(seat.ticket),
            Terminal::Preparing(journey) => journey.previous.as_ref().map(|seat| seat.ticket),
            _ => None,
        }
    }

    /// The terminal that may receive input.
    #[must_use]
    pub fn typing_terminal(&self) -> Option<Ticket> {
        match &self.terminal {
            Terminal::Live(seat) if self.chat.is_none() => Some(seat.ticket),
            _ => None,
        }
    }

    /// The tab and pane receiving input in the open session.
    #[must_use]
    pub fn focused(&self) -> Option<(&Session, u64, &Pane)> {
        let session = self.sessions.get(self.open_session()?)?;
        let layout = session.layout.as_ref()?;
        let tab = layout
            .tabs
            .iter()
            .find(|tab| Some(tab.id) == layout.active_tab)?;
        let pane = tab
            .panes
            .iter()
            .find(|pane| Some(pane.id) == tab.focused_pane)?;
        Some((session, tab.id, pane))
    }

    /// The pane a chat is about, with the tab it is in now.
    #[must_use]
    pub fn pane(&self, target: &Target) -> Option<(u64, &Pane)> {
        let layout = self.sessions.get(&target.session)?.layout.as_ref()?;
        if layout.instance != target.instance {
            return None;
        }
        layout.tabs.iter().find_map(|tab| {
            tab.panes
                .iter()
                .find(|pane| pane.id == target.pane)
                .map(|pane| (tab.id, pane))
        })
    }

    /// Whether this program can talk to a session. `None` when the versions are not known.
    #[must_use]
    pub fn is_compatible(&self, session: &Session) -> Option<bool> {
        Some(self.client_vvmx? == session.vvmx?)
    }

    // ---- Time ----

    /// Start whatever is due, and return when to be called again.
    pub fn tick(&mut self, now: Instant) -> Instant {
        if self.remark.as_ref().is_some_and(|(_, until)| *until <= now) {
            self.remark = None;
        }
        if let Terminal::Attaching { journey, deadline } = &self.terminal
            && *deadline <= now
        {
            let text = format!(
                "“{}” did not accept the connection in time",
                journey.session
            );
            self.effects.push(Effect::CloseTerminal);
            self.terminal = Terminal::None(Some(text));
        }
        let mut next = now + SCAN_INTERVAL;
        if let Some((_, until)) = &self.remark {
            next = next.min(*until);
        }
        if let Terminal::Attaching { deadline, .. } = &self.terminal {
            next = next.min(*deadline);
        }
        if !matches!(self.selection, Selection::Ready(_)) {
            return next;
        }
        if self.scan_at <= now {
            self.scan(now);
        }
        next = next.min(self.scan_at);
        self.watch(now);
        let due = self
            .sessions
            .iter()
            .filter(|(_, session)| session.reading.is_none() && self.is_readable(session))
            .filter(|(_, session)| session.read_at <= now)
            .map(|(name, _)| name.clone())
            .collect::<Vec<_>>();
        for name in due {
            self.read(&name, now);
        }
        for session in self.sessions.values() {
            if session.reading.is_none() && self.is_readable(session) {
                next = next.min(session.read_at);
            }
            if let Stream::Off { again_at } = session.stream
                && again_at > now
            {
                next = next.min(again_at);
            }
        }
        next
    }

    fn is_readable(&self, session: &Session) -> bool {
        session.responsive && self.is_compatible(session) != Some(false)
    }

    fn scan(&mut self, now: Instant) {
        self.scan_at = now + SCAN_INTERVAL;
        if self.scanning.is_some() {
            self.scan_again = true;
            return;
        }
        let ticket = self.ticket();
        self.scanning = Some(ticket);
        self.effects.push(Effect::Scan(ticket));
    }

    fn read(&mut self, name: &str, now: Instant) {
        let interval = self.read_interval(name);
        let ticket = self.ticket();
        if let Some(session) = self.sessions.get_mut(name) {
            session.reading = Some(ticket);
            session.read_at = now + interval;
            self.effects.push(Effect::Read {
                ticket,
                session: name.to_owned(),
            });
        }
    }

    fn read_interval(&self, name: &str) -> Duration {
        let followed = self
            .sessions
            .get(name)
            .is_some_and(|session| matches!(session.stream, Stream::On(_)));
        if !followed {
            POLL_READ_INTERVAL
        } else if self.open_session() == Some(name) {
            OPEN_READ_INTERVAL
        } else {
            IDLE_READ_INTERVAL
        }
    }

    /// Start missing event streams, the open session's first.
    fn watch(&mut self, now: Instant) {
        let running = self
            .sessions
            .values()
            .filter(|session| !matches!(session.stream, Stream::Off { .. }))
            .count();
        let open = self.open_session().map(str::to_owned);
        let mut waiting = self
            .sessions
            .iter()
            .filter(|(_, session)| self.is_readable(session))
            .filter(|(_, session)| {
                matches!(session.stream, Stream::Off { again_at } if again_at <= now)
            })
            .map(|(name, _)| name.clone())
            .collect::<Vec<_>>();
        waiting.sort_by_key(|name| Some(name) != open.as_ref());
        waiting.truncate(MAX_STREAMS.saturating_sub(running));
        for name in waiting {
            let ticket = self.ticket();
            if let Some(session) = self.sessions.get_mut(&name) {
                session.stream = Stream::Starting(ticket);
                self.effects.push(Effect::Watch {
                    ticket,
                    session: name,
                });
            }
        }
    }

    // ---- Answers ----

    /// Take in an answer or an occurrence.
    pub fn handle(&mut self, message: Message, now: Instant) {
        match message {
            Message::Located(ticket, result) => self.located(ticket, result, now),
            Message::Scanned(ticket, result) => self.scanned(ticket, result, now),
            Message::Read(ticket, name, result) => self.was_read(ticket, &name, result, now),
            Message::Stream(ticket, name, event) => self.streamed(ticket, &name, event, now),
            Message::Went(ticket, result) => self.went(ticket, result, now),
            Message::TabOpened(ticket, result) => self.navigated(ticket, result, now),
            Message::Created(ticket, name, result) => self.created(ticket, &name, result, now),
            Message::TerminalReady(ticket) => self.terminal_ready(ticket),
            Message::TerminalClosed(ticket) => self.terminal_closed(ticket, now),
            Message::Chat(ticket, update) => {
                if let Some(chat) = &mut self.chat
                    && chat.ticket == ticket
                {
                    chat.agent = update.agent;
                    chat.view = update.view;
                }
            }
            Message::Sent(ticket, result) => self.sent(ticket, result, now),
        }
    }

    fn located(&mut self, ticket: Ticket, result: Result<Program, Missing>, now: Instant) {
        if self.locating != Some(ticket) {
            return;
        }
        self.locating = None;
        match result {
            Ok(program) => {
                self.selection = Selection::Ready(program);
                // A different program may see different sessions, so nothing carries over.
                self.scanning = None;
                self.client_vvmx = None;
                self.scan(now);
            }
            Err(missing) => self.selection = Selection::Missing(missing),
        }
    }

    fn scanned(&mut self, ticket: Ticket, result: Result<Inventory, Error>, now: Instant) {
        if self.scanning != Some(ticket) {
            return;
        }
        self.scanning = None;
        if std::mem::take(&mut self.scan_again) {
            self.scan(now);
        }
        let inventory = match result {
            Ok(inventory) => inventory,
            Err(error) => {
                self.scan_error = Some(error.to_string());
                return;
            }
        };
        self.scan_error = None;
        self.scanned = true;
        self.client_vvmx = inventory.client_vvmx;

        let mut known = std::mem::take(&mut self.sessions);
        for listed in inventory.sessions {
            let session = known
                .remove(&listed.name)
                // One without an identity was just created here and is being listed first now.
                .filter(|session| session.nonce == listed.nonce || session.nonce.is_empty());
            let session = if let Some(mut session) = session {
                session.nonce = listed.nonce;
                session.vvmx = listed.vvmx;
                session.responsive = listed.responsive;
                session
            } else {
                self.effects.push(Effect::Unwatch(listed.name.clone()));
                Session {
                    nonce: listed.nonce,
                    vvmx: listed.vvmx,
                    responsive: listed.responsive,
                    layout: None,
                    stale: false,
                    expanded: true,
                    reading: None,
                    read_at: now,
                    stream: Stream::Off { again_at: now },
                    retry: FIRST_RETRY,
                }
            };
            self.sessions.insert(listed.name, session);
        }
        for name in known.into_keys() {
            self.effects.push(Effect::Unwatch(name));
        }
    }

    fn was_read(
        &mut self,
        ticket: Ticket,
        name: &str,
        result: Result<Layout, Error>,
        now: Instant,
    ) {
        if let Some(session) = self.sessions.get_mut(name) {
            if session.reading == Some(ticket) {
                session.reading = None;
            }
            // Any reading is at least as new as what is shown, whoever asked for it. An older
            // one can only overtake within the same instance, where the revision tells.
            if let Ok(layout) = &result {
                let newer = session.layout.as_ref().is_none_or(|known| {
                    known.instance != layout.instance || known.revision <= layout.revision
                });
                if newer {
                    session.layout = Some(layout.clone());
                }
            }
            session.stale = result.is_err();
        }
        self.journey_read(ticket, result, now);
    }

    fn journey_read(&mut self, ticket: Ticket, result: Result<Layout, Error>, now: Instant) {
        let (Terminal::Preparing(journey) | Terminal::Settling(journey)) = &self.terminal else {
            return;
        };
        if journey.ticket != ticket {
            return;
        }
        let journey = journey.clone();
        let arrived = matches!(self.terminal, Terminal::Settling(_));
        // Tab and pane numbers mean something else on another server, and so does a session that
        // took over the name. The user decides about that one after seeing it.
        let expected = journey.instance.as_ref().or(journey.seen.as_ref());
        if let (Ok(layout), Some(expected)) = (&result, expected)
            && *expected != layout.instance
        {
            return self.give_up(&journey, &Failure::Replaced.to_string(), now);
        }
        let layout = match result {
            Ok(layout) if has(&layout, journey.place) => layout,
            Ok(_) => return self.give_up(&journey, &Failure::Gone.to_string(), now),
            Err(error) => return self.give_up(&journey, &error.to_string(), now),
        };
        // The terminal on screen may already show this server, so that only the place changes.
        let here = journey
            .previous
            .as_ref()
            .is_some_and(|seat| seat.instance == layout.instance);
        if arrived || here {
            self.go(journey, &layout);
            return;
        }
        let journey = Journey {
            instance: Some(layout.instance),
            ..journey
        };
        if journey.previous.is_some() {
            self.effects.push(Effect::CloseTerminal);
            self.terminal = Terminal::Replacing(Journey {
                previous: None,
                ..journey
            });
        } else {
            self.attach(journey, now);
        }
    }

    /// Move the attached session to the journey's place, or finish if there is none.
    fn go(&mut self, journey: Journey, layout: &Layout) {
        let seat = Seat {
            ticket: journey
                .previous
                .as_ref()
                .map_or(journey.ticket, |seat| seat.ticket),
            session: journey.session.clone(),
            instance: layout.instance.clone(),
        };
        if is_at(layout, journey.place) {
            self.arrive(seat);
            return;
        }
        self.effects.push(Effect::Go {
            ticket: journey.ticket,
            session: journey.session.clone(),
            instance: layout.instance.clone(),
            revision: layout.revision,
            place: journey.place,
        });
        self.navigation = Some((journey.ticket, journey.session.clone()));
        if journey.previous.is_none() {
            self.terminal = Terminal::Settling(Journey {
                instance: Some(layout.instance.clone()),
                ..journey
            });
        }
    }

    fn arrive(&mut self, seat: Seat) {
        self.terminal = Terminal::Live(seat);
        if self.chat.is_none() {
            self.effects.push(Effect::FocusTerminal);
        }
    }

    fn attach(&mut self, journey: Journey, now: Instant) {
        let Some(instance) = journey.instance.clone() else {
            return;
        };
        self.effects.push(Effect::Attach {
            ticket: journey.ticket,
            session: journey.session.clone(),
            instance,
        });
        self.terminal = Terminal::Attaching {
            journey,
            deadline: now + ATTACH_TIMEOUT,
        };
    }

    /// End a trip that failed, keeping a terminal that is still good.
    fn give_up(&mut self, journey: &Journey, reason: &str, now: Instant) {
        self.scan(now);
        if let Some(seat) = &journey.previous {
            self.terminal = Terminal::Live(seat.clone());
            self.say(reason, now);
        } else {
            if !matches!(self.terminal, Terminal::Preparing(_)) {
                self.effects.push(Effect::CloseTerminal);
            }
            self.terminal = Terminal::None(Some(reason.to_owned()));
        }
    }

    fn terminal_ready(&mut self, ticket: Ticket) {
        let Terminal::Attaching { journey, .. } = &self.terminal else {
            return;
        };
        if journey.ticket != ticket {
            return;
        }
        let journey = journey.clone();
        // Attaching can resize the session, which changes its tree. Read it once more, both to
        // navigate from what is there now and to be sure that it is still the intended server.
        self.effects.push(Effect::Read {
            ticket,
            session: journey.session.clone(),
        });
        self.terminal = Terminal::Settling(journey);
    }

    fn terminal_closed(&mut self, ticket: Ticket, now: Instant) {
        match &self.terminal {
            Terminal::Replacing(journey) => {
                let journey = journey.clone();
                if journey.instance.is_some() {
                    self.attach(journey, now);
                } else {
                    self.effects.push(Effect::Read {
                        ticket: journey.ticket,
                        session: journey.session.clone(),
                    });
                    self.terminal = Terminal::Preparing(journey);
                }
            }
            Terminal::Live(seat) if seat.ticket == ticket => {
                let text = format!("Detached from “{}”", seat.session);
                self.terminal = Terminal::None(Some(text));
                self.scan(now);
            }
            Terminal::Preparing(journey)
                if journey
                    .previous
                    .as_ref()
                    .is_some_and(|seat| seat.ticket == ticket) =>
            {
                self.terminal = Terminal::Preparing(Journey {
                    previous: None,
                    ..journey.clone()
                });
            }
            Terminal::Attaching { journey, .. } | Terminal::Settling(journey)
                if journey.ticket == ticket =>
            {
                let text = format!(
                    "“{}” did not accept the connection. It may have been replaced, or be shown \
                     by a terminal attached to a single pane",
                    journey.session
                );
                self.terminal = Terminal::None(Some(text));
                self.scan(now);
            }
            _ => {}
        }
    }

    fn streamed(&mut self, ticket: Ticket, name: &str, event: Event, now: Instant) {
        let chat_is_here = self
            .chat
            .as_ref()
            .is_some_and(|chat| chat.target.session == name);
        let Some(session) = self.sessions.get_mut(name) else {
            return;
        };
        if !matches!(session.stream, Stream::Starting(current) | Stream::On(current) if current == ticket)
        {
            return;
        }
        match event {
            Event::Ready { .. } => {
                session.stream = Stream::On(ticket);
                session.retry = FIRST_RETRY;
                session.read_at = now;
            }
            Event::Changed { agent, .. } => {
                session.read_at = session.read_at.min(now + SETTLE);
                if agent && chat_is_here {
                    self.effects.push(Effect::CheckChat);
                }
            }
            Event::Ended | Event::Lost => {
                session.stream = Stream::Off {
                    again_at: now + session.retry,
                };
                session.retry = (session.retry * 2).min(MAX_RETRY);
                self.effects.push(Effect::Unwatch(name.to_owned()));
                self.scan(now);
            }
        }
    }

    fn went(&mut self, ticket: Ticket, result: Result<(), Error>, now: Instant) {
        if let Terminal::Preparing(journey) | Terminal::Settling(journey) = &self.terminal
            && journey.ticket == ticket
        {
            // Even when the move was refused the terminal is good, and showing where the session
            // really is beats throwing the attachment away.
            let seat = journey.previous.clone().unwrap_or_else(|| Seat {
                ticket,
                session: journey.session.clone(),
                instance: journey.instance.clone().unwrap_or_default(),
            });
            if matches!(result, Err(Error::Declined(Failure::Replaced))) {
                let journey = Journey {
                    previous: None,
                    ..journey.clone()
                };
                self.effects.push(Effect::CloseTerminal);
                self.give_up(&journey, &Failure::Replaced.to_string(), now);
                return;
            }
            self.arrive(seat);
        }
        self.navigated(ticket, result, now);
    }

    fn navigated(&mut self, ticket: Ticket, result: Result<(), Error>, now: Instant) {
        let Some((_, name)) = self
            .navigation
            .take_if(|(navigation, _)| *navigation == ticket)
        else {
            return;
        };
        if let Err(error) = result {
            self.say(error.to_string(), now);
        }
        if let Some(session) = self.sessions.get_mut(&name) {
            session.read_at = now;
        }
    }

    fn created(&mut self, ticket: Ticket, name: &str, result: Result<(), Error>, now: Instant) {
        if self.creation != Some(ticket) {
            return;
        }
        self.creation = None;
        self.creating = None;
        // A scan already under way may have looked before the session existed.
        self.scanning = None;
        self.scan_again = false;
        self.scan(now);
        match result {
            Ok(()) => {
                // The next scan will list it. Until then this stands in, so that it can be opened
                // right away; the trip verifies the server before attaching to it.
                self.sessions.entry(name.to_owned()).or_insert(Session {
                    nonce: String::new(),
                    vvmx: self.client_vvmx,
                    responsive: true,
                    layout: None,
                    stale: false,
                    expanded: true,
                    reading: None,
                    read_at: now,
                    stream: Stream::Off {
                        again_at: now + FIRST_RETRY,
                    },
                    retry: FIRST_RETRY,
                });
                self.open(name, Place::Current);
            }
            Err(error) if error.is_uncertain() => self.say(
                format!("{error}. “{name}” may still appear in the list"),
                now,
            ),
            Err(error) => self.say(error.to_string(), now),
        }
    }

    fn sent(&mut self, ticket: Ticket, result: Result<(), Error>, now: Instant) {
        let Some(target) = self.sends.remove(&ticket) else {
            return;
        };
        let problem = match result {
            Ok(()) => None,
            Err(error) if error.is_uncertain() => Some(format!(
                "{error}. Check the terminal before sending it again"
            )),
            Err(error @ Error::Declined(Failure::Stalled)) => Some(format!(
                "{error}. The text may be waiting in its input; check the terminal"
            )),
            Err(error) => Some(format!("{error}. Nothing was sent")),
        };
        if problem.is_none() {
            self.effects.push(Effect::ClearDraft(target.clone()));
        }
        if let Some(chat) = &mut self.chat
            && chat.sending == Some(ticket)
        {
            chat.sending = None;
            chat.problem = problem;
            self.effects.push(Effect::CheckChat);
        } else if let Some(problem) = problem {
            self.say(format!("Prompt to “{}”: {problem}", target.session), now);
        }
    }
}

fn has(layout: &Layout, place: Place) -> bool {
    match place {
        Place::Current => true,
        Place::Tab(tab) => layout.tabs.iter().any(|known| known.id == tab),
        Place::Pane { tab, pane } => layout
            .tabs
            .iter()
            .any(|known| known.id == tab && known.panes.iter().any(|known| known.id == pane)),
    }
}

fn is_at(layout: &Layout, place: Place) -> bool {
    match place {
        Place::Current => true,
        Place::Tab(tab) => layout.active_tab == Some(tab),
        // A focused pane can still be folded away, so this is only settled by the server.
        Place::Pane { .. } => false,
    }
}

#[cfg(test)]
mod tests;
