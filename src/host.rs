//! The one terminal in the window, from its start to its confirmed end.
//!
//! Vivido draws and drives the terminal; this decides when one exists, where it is, and when the
//! model hears about it. Two terminals never run at the same time, not even during a switch: a
//! new one is started only after the previous one's process has been reaped.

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
use vivido::{Event, LoopHandle, ParentWindowHandle, Processor, WindowOptions};
use winit::event::{Event as WinitEvent, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::window::{Window, WindowId};

use crate::client;
use crate::client::exe::Program;
use crate::model::{Message, Ticket};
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
    terminal: Option<Terminal>,
    /// A terminal to start once the current one is gone.
    waiting: Option<Launch>,
    area: Rect,
    messages: Vec<Message>,
}

impl fmt::Debug for Host {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Host")
            .field("terminal", &self.terminal)
            .field("waiting", &self.waiting)
            .finish_non_exhaustive()
    }
}

/// What to start.
#[derive(Debug)]
struct Launch {
    ticket: Ticket,
    program: Program,
    session: String,
    instance: String,
}

#[derive(Debug)]
struct Terminal {
    ticket: Ticket,
    id: WindowId,
    /// Whether it has been accepted by the session.
    ready: bool,
    shown: bool,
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
            terminal: None,
            waiting: None,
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
        self.terminal
            .as_ref()
            .filter(|terminal| terminal.id == window)
            .map(|terminal| terminal.ticket)
    }

    /// Start a terminal attached to a session, on whatever computer the program runs.
    pub fn attach(
        &mut self,
        event_loop: &ActiveEventLoop,
        ticket: Ticket,
        program: Option<Program>,
        session: String,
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
        if self.terminal.is_some() {
            self.waiting = Some(launch);
            self.close();
        } else {
            self.launch(event_loop, launch);
        }
    }

    fn launch(&mut self, event_loop: &ActiveEventLoop, launch: Launch) {
        match self.create(event_loop, &launch) {
            Ok(id) => {
                self.terminal = Some(Terminal {
                    ticket: launch.ticket,
                    id,
                    ready: false,
                    shown: false,
                    closing: None,
                });
                // Before the program inside starts drawing, so that it never sees another size.
                if let Some(pair) = self.pair() {
                    pair.place(self.area);
                }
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
            .terminal(client::attach_arguments(&launch.session, &launch.instance))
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

    fn pair(&self) -> Option<Pair> {
        let terminal = self.processor.window(self.terminal.as_ref()?.id)?;
        Pair::new(
            self.window.as_ref()?,
            terminal.display.window.raw_window_handle()?,
        )
    }

    /// Close the terminal, answering with [`Message::TerminalClosed`] once it is gone.
    pub fn close_terminal(&mut self) {
        if self.waiting.take().is_none() && self.terminal.is_none() {
            // The model always waits for an answer, also when there was nothing to do.
            self.messages.push(Message::TerminalClosed(0));
        }
        self.close();
    }

    fn close(&mut self) {
        self.show(false);
        let Some(terminal) = &mut self.terminal else {
            return;
        };
        if terminal.closing.is_none() {
            terminal.closing = Some(Instant::now() + CLOSE_TIMEOUT);
            // Vivido closes the window when its process is gone. Closing the window first would
            // wait for the process on this thread, while the process waits for this thread to
            // answer the end of its media connection. Everything would stand still until one of
            // the two gave up.
            if let Some(window) = self.processor.window(terminal.id) {
                let _ = window.signal_process_group(IpcSignalName::Hup);
            }
        }
    }

    /// Show or hide the terminal.
    pub fn show(&mut self, shown: bool) {
        let pair = self.pair();
        let Some(terminal) = &mut self.terminal else {
            return;
        };
        if terminal.shown == shown || (shown && terminal.closing.is_some()) {
            return;
        }
        terminal.shown = shown;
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
        if let Some(pair) = self.pair() {
            pair.place(area);
        }
    }

    /// Give the terminal the keyboard.
    pub fn focus(&self) {
        if let Some(pair) = self.pair() {
            pair.focus_terminal();
        }
    }

    /// Give our own window the keyboard.
    pub fn focus_window(&self) {
        if let Some(window) = &self.window {
            platform::focus_window(window);
        }
    }

    /// Whether the terminal has the keyboard.
    #[must_use]
    pub fn has_keyboard(&self) -> bool {
        self.pair().is_some_and(|pair| pair.terminal_has_keyboard())
    }

    /// Look what became of the terminal, returning what the model should know.
    pub fn poll(&mut self, event_loop: &ActiveEventLoop, now: Instant) -> Vec<Message> {
        // Requests meant for a host with tabs and automation. This one has neither.
        drop(self.processor.take_shell_actions());
        drop(self.processor.take_host_requests());
        if let Some(terminal) = &mut self.terminal {
            match self.processor.window(terminal.id) {
                None => {
                    self.messages.push(Message::TerminalClosed(terminal.ticket));
                    self.terminal = None;
                    if let Some(launch) = self.waiting.take() {
                        self.launch(event_loop, launch);
                    }
                }
                Some(window) => {
                    // `vvmux` switches to the alternate screen right after the session accepted
                    // it, and not before.
                    if !terminal.ready
                        && terminal.closing.is_none()
                        && window.terminal_mode().contains(TermMode::ALT_SCREEN)
                    {
                        terminal.ready = true;
                        self.messages.push(Message::TerminalReady(terminal.ticket));
                    }
                    if terminal.closing.is_some_and(|deadline| deadline <= now) {
                        terminal.closing = Some(now + CLOSE_TIMEOUT);
                        let _ = self.processor.close_window(terminal.id, true);
                    }
                }
            }
        }
        std::mem::take(&mut self.messages)
    }

    /// When [`Self::poll`] has to be called at the latest.
    #[must_use]
    pub fn deadline(&self) -> Option<Instant> {
        self.terminal.as_ref()?.closing
    }

    /// Stop everything because the app is quitting. Sessions keep running.
    pub fn quit(&mut self, event_loop: &ActiveEventLoop) {
        self.show(false);
        if let Some(window) = self
            .terminal
            .as_ref()
            .and_then(|terminal| self.processor.window(terminal.id))
        {
            let _ = window.signal_process_group(IpcSignalName::Hup);
            // Vivido stops reading as it shuts down, and macOS holds back a process that still
            // has something to write. Connections say goodbye, so let them finish first. The
            // signal does nothing but tell whether the process is there.
            let deadline = Instant::now() + QUIT_TIMEOUT;
            while window.signal_process_group(IpcSignalName::Cont).is_ok()
                && Instant::now() < deadline
            {
                std::thread::sleep(QUIT_POLL);
            }
        }
        self.processor
            .handle_winit_event(event_loop, WinitEvent::LoopExiting);
        self.terminal = None;
        self.window = None;
    }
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
