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
use crate::client::ssh::{Computer, Disconnected, Remote};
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
/// Most sessions of one computer followed through event streams at once. Each costs a process;
/// the rest are read periodically.
const MAX_STREAMS: usize = 16;
/// The same for another computer. `sshd` allows ten commands at a time over a connection by
/// default, and the short ones need room as well.
const MAX_REMOTE_STREAMS: usize = 5;
/// Longest attaching may take before the user is told that it is stuck.
const ATTACH_TIMEOUT: Duration = Duration::from_secs(10);
/// The same for another computer, where several connections are made first.
const REMOTE_ATTACH_TIMEOUT: Duration = Duration::from_secs(25);
/// Wait before connecting again to a computer that could not be reached, doubling up to the
/// maximum. It may be asleep for hours.
const FIRST_RECONNECT: Duration = Duration::from_secs(5);
const MAX_RECONNECT: Duration = Duration::from_secs(60);
/// Terminals kept attached after the user left them, so that going back takes no new login. Each
/// costs a few processes and connections; this covers going back and forth between a handful.
const MAX_KEPT: usize = 3;
/// How long one is kept. It still counts as attached, which can limit the size that other
/// terminals get and keeps others from attaching to a single pane, so it must not stay for good.
const KEEP: Duration = Duration::from_mins(10);
/// How long a passing remark stays on screen.
const REMARK_DURATION: Duration = Duration::from_secs(6);

/// Matches an answer to the request it belongs to.
pub type Ticket = u64;

/// A session on one of the computers. Names repeat from one computer to the next.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Address {
    /// The computer it runs on.
    pub computer: Computer,
    /// Its name there.
    pub session: String,
}

impl Address {
    /// The session `name` on `computer`.
    pub fn new(computer: Computer, name: impl Into<String>) -> Self {
        Self {
            computer,
            session: name.into(),
        }
    }
}

/// What the user is told about, such as “api” or “api” on build.
impl std::fmt::Display for Address {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "“{}”", self.session)?;
        match self.computer.remote() {
            Some(remote) => write!(f, " on {}", remote.label()),
            None => Ok(()),
        }
    }
}

/// Work for the outside world.
#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    /// Select a `vvmux` program.
    Locate {
        /// The request.
        ticket: Ticket,
        /// Where to look.
        computer: Computer,
        /// The user's explicit choice on this computer, if any.
        chosen: Option<PathBuf>,
    },
    /// Use this program for its computer from now on.
    Use(Program),
    /// Stop everything that has to do with a computer.
    Forget(Computer),
    /// List every session of a computer.
    Scan(Ticket, Computer),
    /// Read one session.
    Read {
        /// The request.
        ticket: Ticket,
        /// The session.
        session: Address,
    },
    /// Follow one session's events.
    Watch {
        /// The request; repeated in every event.
        ticket: Ticket,
        /// The session.
        session: Address,
    },
    /// Stop following a session's events.
    Unwatch(Address),
    /// Show a place to everyone attached to a session.
    Go {
        /// The request.
        ticket: Ticket,
        /// The session.
        session: Address,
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
        session: Address,
        /// The server the user saw.
        instance: String,
    },
    /// Start a server.
    Create {
        /// The request.
        ticket: Ticket,
        /// The session.
        session: Address,
    },
    /// Start a terminal attached to a session.
    Attach {
        /// The request; repeated in everything the terminal reports.
        ticket: Ticket,
        /// The session.
        session: Address,
        /// The only server the terminal may attach to.
        instance: String,
    },
    /// Stop a terminal. The session keeps running.
    CloseTerminal(Ticket),
    /// Leave a terminal attached but out of sight, until it is shown again or closed. Answered by
    /// [`Message::TerminalPlays`] if it does more than wait.
    KeepTerminal(Ticket),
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
        /// The agent's computer.
        computer: Computer,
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
    Read(Ticket, Address, Result<Layout, Error>),
    /// Something happened in a session followed through [`Effect::Watch`].
    Stream(Ticket, Address, Event),
    /// Answers [`Effect::Go`].
    Went(Ticket, Result<(), Error>),
    /// Answers [`Effect::NewTab`].
    TabOpened(Ticket, Result<(), Error>),
    /// Answers [`Effect::Create`].
    Created(Ticket, Address, Result<(), Error>),
    /// The terminal has taken over its screen, which it does only once the server accepted it.
    TerminalReady(Ticket),
    /// The terminal is gone.
    TerminalClosed(Ticket),
    /// A terminal out of sight plays sound or video.
    TerminalPlays(Ticket),
    /// The conversation changed.
    Chat(Ticket, chat::Update),
    /// Answers [`Effect::Send`].
    Sent(Ticket, Result<(), Error>),
}

/// The state of a computer's `vvmux` program.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Selection {
    /// Looking for one.
    Searching,
    /// Using this one.
    Ready(Program),
    /// None can be used.
    Missing(Missing),
}

/// A computer whose sessions are listed.
#[derive(Clone, Debug)]
pub struct Machine {
    /// Which one.
    pub computer: Computer,
    /// Its program.
    pub selection: Selection,
    /// Why the last scan failed; a failed one says nothing about which sessions exist.
    pub scan_error: Option<String>,
    /// Whether any scan has succeeded yet.
    pub scanned: bool,
    /// Whether the connection failed after it had worked. It is being tried again.
    pub lost: bool,
    /// Whether its sessions are listed.
    pub expanded: bool,
    /// The user's explicit choice of a program on this computer.
    chosen: Option<PathBuf>,
    client_vvmx: Option<u16>,
    locating: Option<Ticket>,
    scanning: Option<Ticket>,
    scan_again: bool,
    /// When to scan next, or to connect again.
    due: Instant,
    reconnect: Duration,
}

impl Machine {
    fn new(computer: Computer, chosen: Option<PathBuf>, now: Instant) -> Self {
        Self {
            computer,
            selection: Selection::Searching,
            scan_error: None,
            scanned: false,
            lost: false,
            expanded: true,
            chosen,
            client_vvmx: None,
            locating: None,
            scanning: None,
            scan_again: false,
            due: now,
            reconnect: FIRST_RECONNECT,
        }
    }

    /// Whether its sessions can be used now.
    #[must_use]
    pub fn is_connected(&self) -> bool {
        matches!(self.selection, Selection::Ready(_)) && !self.lost
    }

    /// Whether another attempt to connect is worthwhile without the user doing something first.
    fn may_reconnect(&self) -> bool {
        matches!(&self.selection, Selection::Missing(Missing::Disconnected(failure)) if !failure.needs_user)
    }

    /// The time until the next attempt to connect, which grows with each.
    fn back_off(&mut self) -> Duration {
        let wait = self.reconnect;
        self.reconnect = (wait * 2).min(MAX_RECONNECT);
        wait
    }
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
    pub session: Address,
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
    /// Checking where to go. A terminal that is already open stays on screen meanwhile.
    Preparing(Journey),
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
    pub session: Address,
    /// Where in the session.
    pub place: Place,
    /// The server the user was looking at when choosing the place, if it had been read.
    seen: Option<String>,
    /// The verified server, once known.
    instance: Option<String>,
    /// The terminal on screen until this trip needs its place. It is the destination's own if
    /// that one is still attached.
    previous: Option<Seat>,
}

/// An attached terminal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seat {
    ticket: Ticket,
    /// The session.
    pub session: Address,
    /// The server.
    pub instance: String,
}

/// A terminal that stays attached after the user went elsewhere.
#[derive(Clone, Debug)]
struct Kept {
    seat: Seat,
    until: Instant,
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
    /// The computers, this one first and the others as the user added them.
    pub machines: Vec<Machine>,
    /// Known sessions.
    pub sessions: BTreeMap<Address, Session>,
    /// The terminal.
    pub terminal: Terminal,
    /// Terminals to come back to, the one left first at the front. None is of the session that
    /// `terminal` is about.
    kept: Vec<Kept>,
    /// The open chat, shown instead of the terminal.
    pub chat: Option<Chat>,
    /// The session being created.
    pub creating: Option<Address>,
    /// The session most recently asked for, to offer again after losing it.
    pub last_session: Option<Address>,
    remark: Option<(String, Instant)>,
    creation: Option<Ticket>,
    navigation: Option<(Ticket, Address)>,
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
            machines: vec![Machine::new(Computer::This, chosen, now)],
            sessions: BTreeMap::new(),
            terminal: Terminal::None(None),
            kept: Vec::new(),
            chat: None,
            creating: None,
            last_session: None,
            remark: None,
            creation: None,
            navigation: None,
            sends: BTreeMap::new(),
            next_ticket: 1,
            effects: Vec::new(),
        };
        model.locate(0);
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

    /// Use the program at this path for the sessions of this computer.
    pub fn choose(&mut self, program: PathBuf) {
        self.machines[0].chosen = Some(program);
        self.locate(0);
    }

    /// Look for a computer's program, connecting to it first if necessary.
    fn locate(&mut self, index: usize) {
        let ticket = self.ticket();
        let machine = &mut self.machines[index];
        machine.locating = Some(ticket);
        machine.selection = Selection::Searching;
        self.effects.push(Effect::Locate {
            ticket,
            computer: machine.computer.clone(),
            chosen: machine.chosen.clone(),
        });
    }

    /// List the sessions of another computer as well.
    ///
    /// Adding one that is listed already starts over with what is said about it now.
    pub fn connect(&mut self, remote: Remote, now: Instant) {
        let index = self.machines.iter().position(|machine| {
            machine
                .computer
                .remote()
                .is_some_and(|known| known.is_same_computer(&remote))
        });
        let machine = Machine::new(Computer::from(remote), None, now);
        let index = if let Some(index) = index {
            self.leave(index);
            self.machines[index] = machine;
            index
        } else {
            self.machines.push(machine);
            self.machines.len() - 1
        };
        self.locate(index);
    }

    /// Stop listing the sessions of another computer. They keep running there.
    pub fn disconnect(&mut self, computer: &Computer) {
        if let Some(index) = self.index(computer).filter(|index| *index > 0) {
            self.leave(index);
            self.machines.remove(index);
        }
    }

    /// Let go of everything on a computer.
    fn leave(&mut self, index: usize) {
        let computer = self.machines[index].computer.clone();
        if (self.chat.as_ref()).is_some_and(|chat| chat.target.session.computer == computer) {
            self.close_chat();
        }
        let is_open = |model: &Self| {
            let session = model.open_session();
            session.is_some_and(|session| session.computer == computer)
        };
        if is_open(self) {
            // A trip there ends where it began, which may be on another computer.
            self.cancel();
        }
        if is_open(self) {
            self.detach();
        }
        // The other way around, the terminal in use during a trip may be on this computer.
        if let Terminal::Preparing(journey) = &mut self.terminal
            && let Some(seat) = (journey.previous).take_if(|seat| seat.session.computer == computer)
        {
            self.effects.push(Effect::CloseTerminal(seat.ticket));
        }
        self.discard(|kept| kept.seat.session.computer == computer);
        if (self.creating.as_ref()).is_some_and(|session| session.computer == computer) {
            self.creation = None;
            self.creating = None;
        }
        self.navigation
            .take_if(|(_, session)| session.computer == computer);
        self.last_session
            .take_if(|session| session.computer == computer);
        self.sessions
            .retain(|session, _| session.computer != computer);
        self.effects.push(Effect::Forget(computer));
    }

    /// Connect again now to a computer that cannot be used, whatever the reason was.
    pub fn reconnect(&mut self, computer: &Computer, now: Instant) {
        if let Some(index) = self.index(computer) {
            self.look(index, now);
        }
    }

    /// Look at everything again now.
    pub fn refresh(&mut self, now: Instant) {
        for index in 0..self.machines.len() {
            self.look(index, now);
        }
    }

    /// Look again because the user came back, who may have changed anything meanwhile.
    ///
    /// A computer that refused the login is left alone: servers lock out who tries too often.
    pub fn revisit(&mut self, now: Instant) {
        for index in 0..self.machines.len() {
            let refused = matches!(
                &self.machines[index].selection,
                Selection::Missing(Missing::Disconnected(failure)) if failure.needs_user
            );
            if !refused {
                self.look(index, now);
            }
        }
    }

    fn look(&mut self, index: usize, now: Instant) {
        match self.machines[index].selection {
            Selection::Searching => {}
            Selection::Missing(_) => {
                self.machines[index].chosen = None;
                self.locate(index);
            }
            Selection::Ready(_) => {
                self.scan(index, now);
                let computer = &self.machines[index].computer;
                for (address, session) in &mut self.sessions {
                    if address.computer == *computer {
                        session.read_at = now;
                    }
                }
            }
        }
    }

    /// Show or hide the sessions of a computer.
    pub fn toggle_machine(&mut self, computer: &Computer) {
        if let Some(index) = self.index(computer) {
            self.machines[index].expanded = !self.machines[index].expanded;
        }
    }

    /// Show or hide a session's tabs. This never changes the session itself.
    pub fn toggle(&mut self, session: &Address) {
        if let Some(session) = self.sessions.get_mut(session) {
            session.expanded = !session.expanded;
        }
    }

    /// Go to a place in a session, attaching if necessary.
    ///
    /// A terminal still attached to the session is on screen right away, and going there is the
    /// same as moving within the open session.
    pub fn open(&mut self, name: &Address, place: Place, now: Instant) {
        self.close_chat();
        let Some(session) = self.sessions.get(name) else {
            return;
        };
        let seen = session
            .layout
            .as_ref()
            .map(|layout| layout.instance.clone());
        self.last_session = Some(name.clone());
        let mut previous = match &self.terminal {
            Terminal::Live(seat) => Some(seat.clone()),
            Terminal::Preparing(journey) => journey.previous.clone(),
            Terminal::None(_) => None,
            // Its terminal belongs to a trip that is being abandoned.
            Terminal::Attaching { journey, .. } | Terminal::Settling(journey) => {
                self.effects.push(Effect::CloseTerminal(journey.ticket));
                None
            }
        };
        if let Some(seat) = self.take_kept(name, seen.as_deref())
            && let Some(left) = previous.replace(seat)
        {
            self.keep(left, now);
        }
        let ticket = self.ticket();
        self.terminal = Terminal::Preparing(Journey {
            ticket,
            session: name.clone(),
            place,
            seen,
            instance: None,
            previous,
        });
        self.effects.push(Effect::Read {
            ticket,
            session: name.clone(),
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
            Terminal::Attaching { .. } | Terminal::Settling(_) => self.detach(),
            Terminal::None(_) | Terminal::Live(_) => {}
        }
    }

    /// Close the terminal. The session keeps running.
    pub fn detach(&mut self) {
        let ticket = match &self.terminal {
            Terminal::None(_) => return,
            Terminal::Live(seat) => Some(seat.ticket),
            Terminal::Preparing(journey) => journey.previous.as_ref().map(|seat| seat.ticket),
            Terminal::Attaching { journey, .. } | Terminal::Settling(journey) => {
                Some(journey.ticket)
            }
        };
        self.effects.extend(ticket.map(Effect::CloseTerminal));
        self.terminal = Terminal::None(None);
    }

    /// Leave a terminal attached for a while, in case the user comes back.
    fn keep(&mut self, seat: Seat, now: Instant) {
        self.effects.push(Effect::KeepTerminal(seat.ticket));
        self.kept.push(Kept {
            seat,
            until: now + KEEP,
        });
        if self.kept.len() > MAX_KEPT {
            let oldest = self.kept.remove(0);
            self.effects.push(Effect::CloseTerminal(oldest.seat.ticket));
        }
    }

    /// The terminal kept for a session, unless it belongs to another server than the one `seen`.
    fn take_kept(&mut self, session: &Address, seen: Option<&str>) -> Option<Seat> {
        let index = (self.kept.iter()).position(|kept| kept.seat.session == *session)?;
        let seat = self.kept.remove(index).seat;
        if seen.is_some_and(|seen| seen != seat.instance) {
            self.effects.push(Effect::CloseTerminal(seat.ticket));
            return None;
        }
        Some(seat)
    }

    /// Close the kept terminals that match.
    fn discard(&mut self, matches: impl Fn(&Kept) -> bool) {
        let closed = self.kept.extract_if(.., |kept| matches(kept));
        self.effects
            .extend(closed.map(|kept| Effect::CloseTerminal(kept.seat.ticket)));
    }

    /// Start a session and open it.
    ///
    /// # Errors
    ///
    /// Returns what is wrong with the name.
    pub fn create(&mut self, computer: &Computer, name: &str) -> Result<(), String> {
        if self.creation.is_some() {
            return Err("A session is already being created".into());
        }
        if !valid_session_name(name) {
            return Err("Use letters, digits, “.”, “-” and “_”, up to 64".into());
        }
        let session = Address::new(computer.clone(), name);
        if self.sessions.contains_key(&session) {
            return Err(format!("{session} is already running"));
        }
        if !self.machine(computer).is_some_and(Machine::is_connected) {
            return Err("There is no connection to the server".into());
        }
        let ticket = self.ticket();
        self.creation = Some(ticket);
        self.creating = Some(session.clone());
        self.effects.push(Effect::Create { ticket, session });
        Ok(())
    }

    /// A name that is free, for the user to accept or change.
    #[must_use]
    pub fn suggested_name(&self, computer: &Computer) -> String {
        // One more candidate than there are sessions, so at least one of them is free.
        (1..=self.sessions.len() + 1)
            .map(|number| {
                if number == 1 {
                    "main".to_owned()
                } else {
                    format!("main-{number}")
                }
            })
            .find(|name| {
                let session = Address::new(computer.clone(), name.as_str());
                !self.sessions.contains_key(&session)
            })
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
    pub fn open_chat(&mut self, session: &Address, tab: u64, pane: u64) {
        let Some(instance) = self.sessions.get(session).and_then(|session| {
            session
                .layout
                .as_ref()
                .map(|layout| layout.instance.clone())
        }) else {
            return;
        };
        let target = Target {
            session: session.clone(),
            instance,
            tab,
            pane,
        };
        if self.chat.as_ref().is_some_and(|chat| {
            chat.target.pane == pane
                && chat.target.instance == target.instance
                && chat.target.session == target.session
        }) {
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
    pub fn open_chat_terminal(&mut self, now: Instant) {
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
            now,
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
            computer: chat.target.session.computer.clone(),
            prompt: Prompt {
                session: chat.target.session.session.clone(),
                instance: chat.target.instance.clone(),
                pane: chat.target.pane,
                kind,
                status,
                text: text.to_owned(),
            },
        });
    }

    // ---- Questions ----

    fn index(&self, computer: &Computer) -> Option<usize> {
        self.machines
            .iter()
            .position(|machine| machine.computer == *computer)
    }

    /// What is known about a computer, or `None` if its sessions are not listed.
    #[must_use]
    pub fn machine(&self, computer: &Computer) -> Option<&Machine> {
        self.machines
            .iter()
            .find(|machine| machine.computer == *computer)
    }

    /// The computer this app runs on.
    #[must_use]
    pub fn this_machine(&self) -> &Machine {
        // It is there from the start and never removed.
        &self.machines[0]
    }

    /// The other computers, in the order in which they were added.
    pub fn remotes(&self) -> impl Iterator<Item = &Remote> {
        self.machines
            .iter()
            .filter_map(|machine| machine.computer.remote())
    }

    /// The computer that a new session belongs on: the one in use.
    #[must_use]
    pub fn current_computer(&self) -> Computer {
        self.open_session()
            .or(self.last_session.as_ref())
            .map(|session| session.computer.clone())
            .filter(|computer| self.machine(computer).is_some_and(Machine::is_connected))
            .unwrap_or_default()
    }

    /// The session shown or being opened.
    #[must_use]
    pub fn open_session(&self) -> Option<&Address> {
        match &self.terminal {
            Terminal::None(_) => None,
            Terminal::Live(seat) => Some(&seat.session),
            Terminal::Preparing(journey)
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
    pub fn is_compatible(&self, address: &Address) -> Option<bool> {
        let client = self.machine(&address.computer)?.client_vvmx?;
        Some(client == self.sessions.get(address)?.vvmx?)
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
            let text = format!("{} did not accept the connection in time", journey.session);
            self.effects.push(Effect::CloseTerminal(journey.ticket));
            self.terminal = Terminal::None(Some(text));
        }
        self.discard(|kept| kept.until <= now);
        let mut next = now + SCAN_INTERVAL;
        for kept in &self.kept {
            next = next.min(kept.until);
        }
        if let Some((_, until)) = &self.remark {
            next = next.min(*until);
        }
        if let Terminal::Attaching { deadline, .. } = &self.terminal {
            next = next.min(*deadline);
        }
        for index in 0..self.machines.len() {
            let machine = &self.machines[index];
            let (ready, again) = (
                matches!(machine.selection, Selection::Ready(_)),
                machine.may_reconnect(),
            );
            if !ready && !again {
                continue;
            }
            if machine.due <= now {
                if ready {
                    self.scan(index, now);
                } else {
                    self.locate(index);
                    continue;
                }
            }
            next = next.min(self.machines[index].due);
        }
        self.watch(now);
        let due = self
            .sessions
            .iter()
            .filter(|(_, session)| session.reading.is_none() && session.read_at <= now)
            .map(|(address, _)| address)
            .filter(|address| self.is_readable(address))
            .cloned()
            .collect::<Vec<_>>();
        for address in due {
            self.read(&address, now);
        }
        for (address, session) in &self.sessions {
            if !self.is_readable(address) {
                continue;
            }
            if session.reading.is_none() {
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

    fn is_readable(&self, address: &Address) -> bool {
        let connected = self
            .machine(&address.computer)
            .is_some_and(Machine::is_connected);
        connected
            && self
                .sessions
                .get(address)
                .is_some_and(|session| session.responsive)
            && self.is_compatible(address) != Some(false)
    }

    fn scan(&mut self, index: usize, now: Instant) {
        let machine = &mut self.machines[index];
        machine.due = now + SCAN_INTERVAL;
        if machine.scanning.is_some() {
            machine.scan_again = true;
            return;
        }
        let ticket = self.ticket();
        let machine = &mut self.machines[index];
        machine.scanning = Some(ticket);
        self.effects
            .push(Effect::Scan(ticket, machine.computer.clone()));
    }

    /// Scan the computer of a session.
    fn scan_around(&mut self, address: &Address, now: Instant) {
        if let Some(index) = self.index(&address.computer) {
            // A lost connection is tried again at its own pace.
            if self.machines[index].is_connected() {
                self.scan(index, now);
            }
        }
    }

    fn read(&mut self, name: &Address, now: Instant) {
        let interval = self.read_interval(name);
        let ticket = self.ticket();
        if let Some(session) = self.sessions.get_mut(name) {
            session.reading = Some(ticket);
            session.read_at = now + interval;
            self.effects.push(Effect::Read {
                ticket,
                session: name.clone(),
            });
        }
    }

    fn read_interval(&self, name: &Address) -> Duration {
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
        let mut running = BTreeMap::<&Computer, usize>::new();
        for (address, session) in &self.sessions {
            if !matches!(session.stream, Stream::Off { .. }) {
                *running.entry(&address.computer).or_default() += 1;
            }
        }
        let open = self.open_session();
        let mut waiting = self
            .sessions
            .iter()
            .filter(|(_, session)| {
                matches!(session.stream, Stream::Off { again_at } if again_at <= now)
            })
            .map(|(address, _)| address)
            .filter(|address| self.is_readable(address))
            .collect::<Vec<_>>();
        waiting.sort_by_key(|address| Some(*address) != open);
        waiting.retain(|address| {
            let running = running.entry(&address.computer).or_default();
            let most = match address.computer {
                Computer::This => MAX_STREAMS,
                Computer::Remote(_) => MAX_REMOTE_STREAMS,
            };
            let starts = *running < most;
            *running += usize::from(starts);
            starts
        });
        for address in waiting.into_iter().cloned().collect::<Vec<_>>() {
            let ticket = self.ticket();
            if let Some(session) = self.sessions.get_mut(&address) {
                session.stream = Stream::Starting(ticket);
                self.effects.push(Effect::Watch {
                    ticket,
                    session: address,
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
            // Nobody would know where the sound comes from, or see the video.
            Message::TerminalPlays(ticket) => self.discard(|kept| kept.seat.ticket == ticket),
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
        let index = (self.machines.iter()).position(|machine| machine.locating == Some(ticket));
        let Some(index) = index else {
            return;
        };
        let machine = &mut self.machines[index];
        machine.locating = None;
        match result {
            Ok(program) => {
                machine.selection = Selection::Ready(program.clone());
                machine.lost = false;
                // A different program may see different sessions, so nothing carries over.
                machine.scanning = None;
                machine.client_vvmx = None;
                self.effects.push(Effect::Use(program));
                self.scan(index, now);
            }
            Err(missing) => {
                machine.selection = Selection::Missing(missing);
                machine.due = now + machine.back_off();
            }
        }
    }

    fn scanned(&mut self, ticket: Ticket, result: Result<Inventory, Error>, now: Instant) {
        let index = (self.machines.iter()).position(|machine| machine.scanning == Some(ticket));
        let Some(index) = index else {
            return;
        };
        let machine = &mut self.machines[index];
        machine.scanning = None;
        let again = std::mem::take(&mut machine.scan_again);
        let computer = machine.computer.clone();
        let inventory = match result {
            Ok(inventory) => inventory,
            Err(Error::Disconnected(failure)) => return self.lost(index, failure, now),
            Err(error) => {
                machine.scan_error = Some(error.to_string());
                if again {
                    self.scan(index, now);
                }
                return;
            }
        };
        machine.scan_error = None;
        machine.scanned = true;
        machine.client_vvmx = inventory.client_vvmx;
        machine.reconnect = FIRST_RECONNECT;
        let returned = std::mem::take(&mut machine.lost);
        if again {
            self.scan(index, now);
        }

        let mut known = self
            .sessions
            .extract_if(.., |address, _| address.computer == computer)
            .map(|(address, session)| (address.session, session))
            .collect::<BTreeMap<_, _>>();
        for listed in inventory.sessions {
            let address = Address::new(computer.clone(), listed.name.as_str());
            let session = known
                .remove(&listed.name)
                // One without an identity was just created here and is being listed first now.
                .filter(|session| session.nonce == listed.nonce || session.nonce.is_empty());
            let session = if let Some(mut session) = session {
                session.nonce = listed.nonce;
                session.vvmx = listed.vvmx;
                session.responsive = listed.responsive;
                if returned {
                    // Whatever happened meanwhile was missed.
                    session.read_at = now;
                    session.retry = FIRST_RETRY;
                    if let Stream::Off { again_at } = &mut session.stream {
                        *again_at = now;
                    }
                }
                session
            } else {
                self.effects.push(Effect::Unwatch(address.clone()));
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
            self.sessions.insert(address, session);
        }
        for name in known.into_keys() {
            let address = Address::new(computer.clone(), name);
            self.effects.push(Effect::Unwatch(address));
        }
    }

    /// The connection to a computer failed. What was known stays listed, and may be out of date.
    fn lost(&mut self, index: usize, failure: Disconnected, now: Instant) {
        let machine = &mut self.machines[index];
        machine.scan_error = Some(failure.reason.clone());
        machine.due = now + machine.back_off();
        machine.lost = true;
        if failure.needs_user {
            // Only the user can help, for example after the host key changed.
            machine.selection = Selection::Missing(Missing::Disconnected(failure));
        }
        let computer = machine.computer.clone();
        for (address, session) in &mut self.sessions {
            if address.computer == computer {
                session.stale = true;
                // A read that still waits for the connection must not hold up the next one.
                session.reading = None;
                session.stream = Stream::Off { again_at: now };
                self.effects.push(Effect::Unwatch(address.clone()));
            }
        }
    }

    fn was_read(
        &mut self,
        ticket: Ticket,
        name: &Address,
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
        let here = journey.previous.as_ref().is_some_and(|seat| {
            seat.session == journey.session && seat.instance == layout.instance
        });
        if arrived || here {
            self.go(journey, &layout);
            return;
        }
        let mut journey = Journey {
            instance: Some(layout.instance),
            ..journey
        };
        if let Some(seat) = journey.previous.take() {
            if seat.session == journey.session {
                // The server it was attached to has been replaced.
                self.effects.push(Effect::CloseTerminal(seat.ticket));
            } else {
                self.keep(seat, now);
            }
        }
        self.attach(journey, now);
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
        let timeout = match journey.session.computer {
            Computer::This => ATTACH_TIMEOUT,
            Computer::Remote(_) => REMOTE_ATTACH_TIMEOUT,
        };
        self.terminal = Terminal::Attaching {
            journey,
            deadline: now + timeout,
        };
    }

    /// End a trip that failed, keeping a terminal that is still good.
    fn give_up(&mut self, journey: &Journey, reason: &str, now: Instant) {
        self.scan_around(&journey.session, now);
        if let Some(seat) = &journey.previous {
            self.terminal = Terminal::Live(seat.clone());
            self.say(reason, now);
        } else {
            if !matches!(self.terminal, Terminal::Preparing(_)) {
                self.effects.push(Effect::CloseTerminal(journey.ticket));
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
        self.kept.retain(|kept| kept.seat.ticket != ticket);
        match &self.terminal {
            Terminal::Live(seat) if seat.ticket == ticket => {
                let session = seat.session.clone();
                let lost = (self.machine(&session.computer)).is_some_and(|machine| machine.lost);
                self.terminal = Terminal::None(Some(if lost {
                    format!("The connection was lost. {session} keeps running")
                } else {
                    format!("Detached from {session}")
                }));
                self.scan_around(&session, now);
            }
            Terminal::Preparing(journey)
                if journey
                    .previous
                    .as_ref()
                    .is_some_and(|seat| seat.ticket == ticket) =>
            {
                // It may have been about to show the place. Start over with a new ticket, so that
                // an answer about the old terminal does not pass for an arrival.
                let journey = Journey {
                    ticket: self.next_ticket,
                    previous: None,
                    ..journey.clone()
                };
                self.next_ticket += 1;
                self.effects.push(Effect::Read {
                    ticket: journey.ticket,
                    session: journey.session.clone(),
                });
                self.terminal = Terminal::Preparing(journey);
            }
            Terminal::Attaching { journey, .. } | Terminal::Settling(journey)
                if journey.ticket == ticket =>
            {
                let session = journey.session.clone();
                let connection = match session.computer {
                    Computer::This => "",
                    Computer::Remote(_) => "The network may have failed. ",
                };
                self.terminal = Terminal::None(Some(format!(
                    "{session} did not accept the connection. {connection}It may have been \
                     replaced, or be shown by a terminal attached to a single pane"
                )));
                self.scan_around(&session, now);
            }
            _ => {}
        }
    }

    fn streamed(&mut self, ticket: Ticket, name: &Address, event: Event, now: Instant) {
        let chat_is_here = self
            .chat
            .as_ref()
            .is_some_and(|chat| chat.target.session == *name);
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
                self.effects.push(Effect::Unwatch(name.clone()));
                self.scan_around(name, now);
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
                let mut journey = journey.clone();
                if let Some(seat) = journey.previous.take() {
                    self.effects.push(Effect::CloseTerminal(seat.ticket));
                }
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

    fn created(&mut self, ticket: Ticket, name: &Address, result: Result<(), Error>, now: Instant) {
        if self.creation != Some(ticket) {
            return;
        }
        self.creation = None;
        self.creating = None;
        let Some(index) = self.index(&name.computer) else {
            return;
        };
        // A scan already under way may have looked before the session existed.
        self.machines[index].scanning = None;
        self.machines[index].scan_again = false;
        self.scan_around(name, now);
        match result {
            Ok(()) => {
                // The next scan will list it. Until then this stands in, so that it can be opened
                // right away; the trip verifies the server before attaching to it.
                let vvmx = self.machines[index].client_vvmx;
                self.sessions.entry(name.clone()).or_insert(Session {
                    nonce: String::new(),
                    vvmx,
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
                self.open(name, Place::Current, now);
            }
            Err(error) if error.is_uncertain() => {
                self.say(format!("{error}. {name} may still appear in the list"), now);
            }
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
            self.say(format!("Prompt to {}: {problem}", target.session), now);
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
