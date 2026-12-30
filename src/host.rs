//! The terminals in the window, from their start to their confirmed end.
//!
//! Vivido draws and drives a terminal; this decides when one exists, where it is, and when the
//! model hears about it. At most one is on screen. Others may be kept out of sight, so that going
//! back to them takes no time. A session never has two: the second one is started only after the
//! process of the first has been reaped, because the first would still hold the session's media.

// Rust guideline compliant 2026-10-07

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Context;
use raw_window_handle::HasWindowHandle;
use vello::kurbo::Rect;
use vivido::cli::{IpcSignalName, Options, ParsedOptions};
use vivido::config::ui_config::Program as Command;
use vivido::terminal::term::TermMode;
use vivido::{Event, LoopHandle, ParentWindowHandle, Processor, WindowContext, WindowOptions};
use winit::event::{Event as WinitEvent, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::window::{Window, WindowId};

use crate::client;
use crate::client::exe::Program;
use crate::model::{Address, Message, Ticket};
use crate::platform::{self, Pair};

/// How long a terminal may take to stop before it is killed.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
/// How long quitting waits for a terminal to stop by itself.
const QUIT_TIMEOUT: Duration = Duration::from_secs(1);
/// How often quitting looks whether the terminal has stopped.
const QUIT_POLL: Duration = Duration::from_millis(5);

/// Runs Vivido inside our window.
pub struct Host {
    window: Option<Arc<Window>>,
    processor: Processor,
    /// Keeps the terminal description that the programs inside use on disk.
    _terminfo: vivido::tty::TerminfoGuard,
    terminals: Vec<Terminal>,
    /// Terminals to start once their session's previous one is gone.
    waiting: Vec<Launch>,
    area: Rect,
    messages: Vec<Message>,
}

impl fmt::Debug for Host {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Host")
            .field("terminals", &self.terminals)
            .field("waiting", &self.waiting)
            .finish_non_exhaustive()
    }
}

/// What to start.
#[derive(Debug)]
struct Launch {
    ticket: Ticket,
    program: Program,
    session: Address,
    instance: String,
}

#[derive(Debug)]
struct Terminal {
    ticket: Ticket,
    session: Address,
    id: WindowId,
    /// Whether it has been accepted by the session.
    ready: bool,
    shown: bool,
    /// Whether it waits out of sight for the user to come back.
    kept: bool,
    /// When to stop waiting for its process to leave by itself.
    closing: Option<Instant>,
}

impl Host {
    /// Prepare Vivido with the user's own terminal settings.
    #[must_use]
    pub fn new(event_loop: &EventLoop<Event>) -> Self {
        let mut options = Options::default();
        // Closing the last terminal leaves the app running.
        options.daemon = true;
        // Our window provides the frame, and decides about size to the pixel.
        options
            .config_options
            .extend_from_slice(&ParsedOptions::from_options(&[
                "window.decorations = \"None\"".into(),
                "window.resize_increments = false".into(),
            ]));
        let config = vivido::config::load(&mut options);
        let terminfo = vivido::tty::setup_env();
        Self {
            window: None,
            processor: Processor::new(config, options, event_loop),
            _terminfo: terminfo,
            terminals: Vec::new(),
            waiting: Vec::new(),
            area: Rect::ZERO,
            messages: Vec::new(),
        }
    }

    /// Use this window for every terminal from now on.
    pub fn set_window(&mut self, window: Arc<Window>) {
        self.window = Some(window);
    }

    /// Pass an event on to Vivido.
    pub fn forward(&mut self, event_loop: &ActiveEventLoop, event: WinitEvent<Event>) {
        self.processor.handle_winit_event(event_loop, event);
    }

    /// The terminal behind a window, or `None` when the window is not a terminal.
    #[must_use]
    pub fn ticket(&self, window: WindowId) -> Option<Ticket> {
        self.terminals
            .iter()
            .find(|terminal| terminal.id == window)
            .map(|terminal| terminal.ticket)
    }

    /// Whether a terminal has been told to stop.
    #[must_use]
    pub fn is_closing(&self, ticket: Ticket) -> bool {
        self.terminals
            .iter()
            .any(|terminal| terminal.ticket == ticket && terminal.closing.is_some())
    }

    /// Start a terminal attached to a session, on whatever computer the program runs.
    pub fn attach(
        &mut self,
        event_loop: &ActiveEventLoop,
        ticket: Ticket,
        program: Option<Program>,
        session: Address,
        instance: String,
    ) {
        let Some(program) = program else {
            // The model always waits for an answer.
            self.messages.push(Message::TerminalClosed(ticket));
            return;
        };
        let launch = Launch {
            ticket,
            program,
            session,
            instance,
        };
        if self.is_occupied(&launch.session) {
            self.waiting.push(launch);
        } else {
            self.launch(event_loop, launch);
        }
    }

    fn is_occupied(&self, session: &Address) -> bool {
        self.terminals
            .iter()
            .any(|terminal| terminal.session == *session)
    }

    fn launch(&mut self, event_loop: &ActiveEventLoop, launch: Launch) {
        match self.create(event_loop, &launch) {
            Ok(id) => {
                let terminal = Terminal {
                    ticket: launch.ticket,
                    session: launch.session,
                    id,
                    ready: false,
                    shown: false,
                    kept: false,
                    closing: None,
                };
                // Before the program inside starts drawing, so that it never sees another size.
                if let Some(pair) = self.pair(&terminal) {
                    pair.place(self.area);
                }
                self.terminals.push(terminal);
            }
            Err(error) => {
                eprintln!("gvmux: the terminal could not be started: {error:#}");
                self.messages.push(Message::TerminalClosed(launch.ticket));
            }
        }
    }

    fn create(
        &mut self,
        event_loop: &ActiveEventLoop,
        launch: &Launch,
    ) -> anyhow::Result<WindowId> {
        let window = self.window.as_ref().context("there is no window yet")?;
        let (program, args) = launch
            .program
            .terminal(client::attach_arguments(
                &launch.session.session,
                &launch.instance,
            ))
            .context("a program's path is not text")?;
        let mut options = WindowOptions::default();
        options
            .terminal_options
            .set_command(&Command::WithArgs { program, args });
        options.terminal_options.working_directory = home::home_dir();
        options.no_activate = true;
        let parent = window.window_handle()?.as_raw();
        // SAFETY: the window is kept for as long as this host, which outlives every terminal.
        options.parent_window = Some(unsafe { ParentWindowHandle::new(parent) });
        let id = self
            .processor
            .create_hosted_pane(LoopHandle::Winit(event_loop), options)
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        // The terminal floats above our window and would otherwise resize on its own when its
        // edge is dragged.
        if let Some(terminal) = self.processor.window_mut(id) {
            terminal.display.window.set_resizable(false);
        }
        Ok(id)
    }

    fn pair(&self, terminal: &Terminal) -> Option<Pair> {
        let terminal = self.processor.window(terminal.id)?;
        Pair::new(
            self.window.as_ref()?,
            terminal.display.window.raw_window_handle()?,
        )
    }

    /// The terminal on screen.
    fn shown_pair(&self) -> Option<Pair> {
        self.pair(self.terminals.iter().find(|terminal| terminal.shown)?)
    }

    /// Close a terminal. If it was running, [`Message::TerminalClosed`] follows once it is gone.
    pub fn close(&mut self, ticket: Ticket) {
        self.waiting.retain(|launch| launch.ticket != ticket);
        let Some(index) = self
            .terminals
            .iter()
            .position(|terminal| terminal.ticket == ticket && terminal.closing.is_none())
        else {
            return;
        };
        self.set_shown(index, false);
        let terminal = &mut self.terminals[index];
        terminal.closing = Some(Instant::now() + CLOSE_TIMEOUT);
        // Vivido closes the window when its process is gone. Closing the window first would wait
        // for the process on this thread, while the process waits for this thread to answer the
        // end of its media connection. Everything would stand still until one of the two gave up.
        if let Some(window) = self.processor.window(terminal.id) {
            let _ = window.signal_process_group(IpcSignalName::Hup);
        }
    }

    /// Leave a terminal running out of sight until it is shown again.
    ///
    /// It keeps its size meanwhile, so that resizing the window changes only the session on
    /// screen. [`Message::TerminalPlays`] follows if it has sound or video.
    pub fn keep(&mut self, ticket: Ticket) {
        if let Some(terminal) = self
            .terminals
            .iter_mut()
            .find(|terminal| terminal.ticket == ticket)
        {
            terminal.kept = true;
            // Without waiting for the next occasion to look.
            if self.processor.window(terminal.id).is_some_and(plays) {
                self.messages.push(Message::TerminalPlays(ticket));
            }
        }
    }

    /// Show this terminal and no other.
    pub fn show(&mut self, ticket: Option<Ticket>) {
        // The new one first, so that our empty window does not appear between the two.
        for shown in [true, false] {
            for index in 0..self.terminals.len() {
                let terminal = &self.terminals[index];
                let wanted = Some(terminal.ticket) == ticket && terminal.closing.is_none();
                if wanted == shown {
                    self.set_shown(index, shown);
                }
            }
        }
    }

    fn set_shown(&mut self, index: usize, shown: bool) {
        if self.terminals[index].shown == shown {
            return;
        }
        let pair = self.pair(&self.terminals[index]);
        let terminal = &mut self.terminals[index];
        terminal.shown = shown;
        if shown {
            terminal.kept = false;
        }
        if let Some(pair) = pair {
            if shown {
                pair.place(self.area);
                pair.attach();
            } else {
                pair.detach();
            }
        }
        if let Some(window) = self.processor.window_mut(terminal.id) {
            window.set_automation_visible(shown);
        }
    }

    /// Keep the terminal over this part of the window, in logical pixels.
    pub fn place(&mut self, area: Rect) {
        self.area = area;
        for terminal in self.terminals.iter().filter(|terminal| !terminal.kept) {
            if let Some(pair) = self.pair(terminal) {
                pair.place(area);
            }
        }
    }

    /// Give the terminal on screen the keyboard.
    pub fn focus(&self) {
        if let Some(pair) = self.shown_pair() {
            pair.focus_terminal();
        }
    }

    /// Give our own window the keyboard.
    pub fn focus_window(&self) {
        if let Some(window) = &self.window {
            platform::focus_window(window);
        }
    }

    /// Whether the terminal on screen has the keyboard.
    #[must_use]
    pub fn has_keyboard(&self) -> bool {
        self.shown_pair()
            .is_some_and(|pair| pair.terminal_has_keyboard())
    }

    /// Look what became of the terminals, returning what the model should know.
    pub fn poll(&mut self, event_loop: &ActiveEventLoop, now: Instant) -> Vec<Message> {
        // Requests meant for a host with tabs and automation. This one has neither.
        drop(self.processor.take_shell_actions());
        drop(self.processor.take_host_requests());
        self.terminals.retain_mut(|terminal| {
            let Some(window) = self.processor.window(terminal.id) else {
                self.messages.push(Message::TerminalClosed(terminal.ticket));
                return false;
            };
            if let Some(deadline) = terminal.closing {
                if deadline <= now {
                    terminal.closing = Some(now + CLOSE_TIMEOUT);
                    let _ = self.processor.close_window(terminal.id, true);
                }
                return true;
            }
            // `vvmux` switches to the alternate screen right after the session accepted it, and
            // not before.
            if !terminal.ready && window.terminal_mode().contains(TermMode::ALT_SCREEN) {
                terminal.ready = true;
                self.messages.push(Message::TerminalReady(terminal.ticket));
            }
            if terminal.kept && plays(window) {
                self.messages.push(Message::TerminalPlays(terminal.ticket));
            }
            true
        });
        for launch in std::mem::take(&mut self.waiting) {
            if self.is_occupied(&launch.session) {
                self.waiting.push(launch);
            } else {
                self.launch(event_loop, launch);
            }
        }
        std::mem::take(&mut self.messages)
    }

    /// When [`Self::poll`] has to be called at the latest.
    #[must_use]
    pub fn deadline(&self, now: Instant) -> Option<Instant> {
        if !self.messages.is_empty() {
            return Some(now);
        }
        self.terminals
            .iter()
            .filter_map(|terminal| terminal.closing)
            .min()
    }

    /// Stop everything because the app is quitting. Sessions keep running.
    pub fn quit(&mut self, event_loop: &ActiveEventLoop) {
        self.show(None);
        let windows = self
            .terminals
            .iter()
            .filter_map(|terminal| self.processor.window(terminal.id))
            .collect::<Vec<_>>();
        for window in &windows {
            let _ = window.signal_process_group(IpcSignalName::Hup);
        }
        // Vivido stops reading as it shuts down, and macOS holds back a process that still has
        // something to write. Connections say goodbye, so let them finish first. The signal does
        // nothing but tell whether the process is there.
        let deadline = Instant::now() + QUIT_TIMEOUT;
        while Instant::now() < deadline
            && windows
                .iter()
                .any(|window| window.signal_process_group(IpcSignalName::Cont).is_ok())
        {
            std::thread::sleep(QUIT_POLL);
        }
        self.processor
            .handle_winit_event(event_loop, WinitEvent::LoopExiting);
        self.terminals.clear();
        self.waiting.clear();
        self.window = None;
    }
}

/// Whether a terminal has sound or video, which goes on out of sight.
fn plays(window: &WindowContext) -> bool {
    let tracks = window.automation_vivid_tracks();
    tracks["tracks"].as_array().is_some_and(|tracks| {
        tracks
            .iter()
            .any(|track| matches!(track["kind"].as_str(), Some("audio" | "video")))
    })
}

/// Whether an event is the user operating a terminal.
#[must_use]
pub fn is_input(event: &WindowEvent) -> bool {
    matches!(
        event,
        WindowEvent::KeyboardInput { .. }
            | WindowEvent::Ime(_)
            | WindowEvent::MouseInput { .. }
            | WindowEvent::MouseWheel { .. }
            | WindowEvent::DroppedFile(_)
            | WindowEvent::Touch(_)
            | WindowEvent::PinchGesture { .. }
            | WindowEvent::DoubleTapGesture { .. }
    )
}
