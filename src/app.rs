//! The window and its event loop.
//!
//! Everything meets here and nothing is decided here: input goes to the [`Interface`], results go
//! to the [`Model`], and their effects go to the [`Worker`] or the [`Host`].

// Rust guideline compliant 2026-10-07

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use anyhow::Context;
use vello::Scene;
use vello::kurbo::{Affine, Point, Rect, Size};
use vello::peniko::Color;
use vivido::display::renderer::SceneRenderer;
use vivido::display::window::RenderSource;
use vivido::{Event, EventType, MacOsMenuCommand};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalPosition, LogicalSize};
use winit::event::{
    ElementState, Event as WinitEvent, KeyEvent, MouseButton, MouseScrollDelta, StartCause,
    WindowEvent,
};
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::keyboard::{Key, ModifiersState};
use winit::window::{CursorIcon, Theme as SystemTheme, Window, WindowId};

use crate::client::ssh::{Computer, Remote};
use crate::host::{self, Host};
use crate::model::{Address, Effect, Message, Model};
use crate::platform;
use crate::redraw::{self, Redraw};
use crate::state::{self, Bounds, State};
use crate::ui::theme::Appearance;
use crate::ui::{Action, Focus, Frame, Interface, Pointer, Request};
use crate::worker::{Post, Worker};

/// Size of a window that has not been resized yet.
const WINDOW_SIZE: (f64, f64) = (1180.0, 760.0);
/// Smallest size at which everything stays usable.
const MIN_WINDOW_SIZE: (f64, f64) = (560.0, 320.0);
/// Longest time between two presses that count as a double click.
const MULTI_CLICK: Duration = Duration::from_millis(400);
/// Farthest the pointer may move between them.
const MULTI_CLICK_DISTANCE: f64 = 4.0;
/// Distance scrolled per step of a mouse wheel.
const WHEEL_STEP: f64 = 48.0;
/// Longest time between two questions to a pilot.
pub const PILOT_INTERVAL: Duration = Duration::from_millis(5);

/// Run until the user quits.
///
/// # Errors
///
/// Returns an error when the window could not be created.
pub fn run() -> anyhow::Result<()> {
    start(None)
}

/// Decides what to do next each time the app is about to wait: some actions, or `None` to quit.
pub type Pilot = Box<dyn FnMut(&Model) -> Option<Vec<Action>>>;

/// Run with a program in the user's seat, as the soak test does.
///
/// The pilot acts through the same path as clicks and shortcuts. It is asked at least every
/// [`PILOT_INTERVAL`].
///
/// # Errors
///
/// Returns an error when the window could not be created.
pub fn run_piloted(pilot: Pilot) -> anyhow::Result<()> {
    start(Some(pilot))
}

fn start(pilot: Option<Pilot>) -> anyhow::Result<()> {
    let mut builder = EventLoop::<Event>::with_user_event();
    platform::configure_event_loop(&mut builder);
    let event_loop = builder.build()?;
    let mut app = App::new(&event_loop);
    app.pilot = pilot;
    event_loop.run_app(&mut app)?;
    app.failure.map_or(Ok(()), Err)
}

/// The window's surface and what is needed to draw on it.
struct Canvas {
    window: Arc<Window>,
    renderer: SceneRenderer,
    redraw: Redraw,
    title: String,
    pointer: Pointer,
    ime: bool,
}

struct App {
    state_path: Option<PathBuf>,
    state: State,
    model: Model,
    interface: Interface,
    worker: Option<Worker>,
    host: Host,
    messages: Receiver<Message>,
    canvas: Option<Canvas>,
    frame: Option<Frame>,
    modifiers: ModifiersState,
    last_press: Option<(Instant, Point, u32)>,
    /// Which window was last given the keyboard, if that is still certain.
    keyboard_in_terminal: Option<bool>,
    /// When something is due even if nothing happens.
    wake_at: Instant,
    dirty: bool,
    pilot: Option<Pilot>,
    failure: Option<anyhow::Error>,
}

impl App {
    fn new(event_loop: &EventLoop<Event>) -> Self {
        let state_path = state::path();
        let state = state_path.as_deref().map(state::load).unwrap_or_default();
        let proxy = event_loop.create_proxy();
        let (post, messages) = Post::new(move || {
            // Vivido defines the loop's event type. This one does nothing except wake it.
            let _ = proxy.send_event(Event::new(EventType::AutomationTick, None));
        });
        let now = Instant::now();
        let mut model = Model::new(state.vvmux.clone(), now);
        for server in &state.servers {
            match server.parse::<Remote>() {
                Ok(remote) => model.connect(remote, now),
                Err(error) => eprintln!("gvmux: a server in the state file is ignored: {error}"),
            }
        }
        model.last_session = state.last_session.as_ref().and_then(|session| {
            let computer = match &state.last_server {
                Some(server) => server.parse::<Remote>().ok()?.into(),
                None => Computer::This,
            };
            Some(Address::new(computer, session.as_str()))
        });
        let mut interface = Interface::new();
        interface.sidebar_shown = !state.sidebar_hidden;
        interface.appearance = state.appearance;
        if let Some(width) = state.sidebar_width.filter(|width| width.is_finite()) {
            interface.set_sidebar_width(width);
        }
        Self {
            state_path,
            state,
            model,
            interface,
            worker: Some(Worker::new(post)),
            host: Host::new(event_loop),
            messages,
            canvas: None,
            frame: None,
            modifiers: ModifiersState::empty(),
            last_press: None,
            keyboard_in_terminal: None,
            wake_at: now,
            dirty: true,
            pilot: None,
            failure: None,
        }
    }

    fn open_window(&mut self, event_loop: &ActiveEventLoop) -> anyhow::Result<()> {
        let mut attributes = platform::configure_window(
            Window::default_attributes()
                .with_title("gvmux")
                .with_inner_size(LogicalSize::new(WINDOW_SIZE.0, WINDOW_SIZE.1))
                .with_min_inner_size(LogicalSize::new(MIN_WINDOW_SIZE.0, MIN_WINDOW_SIZE.1))
                // An empty white window would flash up until the first frame is drawn.
                .with_visible(false),
        );
        let displays = event_loop
            .available_monitors()
            .map(|monitor| {
                let scale = monitor.scale_factor();
                let position = monitor.position().to_logical(scale);
                let size = monitor.size().to_logical(scale);
                Bounds {
                    x: position.x,
                    y: position.y,
                    width: size.width,
                    height: size.height,
                }
            })
            .collect::<Vec<_>>();
        if let Some(bounds) = self
            .state
            .window
            .filter(|bounds| bounds.is_reachable(&displays))
        {
            attributes = attributes
                .with_position(LogicalPosition::new(bounds.x, bounds.y))
                .with_inner_size(LogicalSize::new(
                    bounds.width.max(MIN_WINDOW_SIZE.0),
                    bounds.height.max(MIN_WINDOW_SIZE.1),
                ));
        }
        let window = Arc::new(event_loop.create_window(attributes)?);
        platform::arrange_window(&window);
        let renderer = SceneRenderer::new(
            RenderSource::Surface(Arc::clone(&window)),
            window.inner_size(),
            false,
        )
        .context("the window cannot be drawn")?;
        self.interface.dark = appear(&window, self.interface.appearance);
        self.host.set_window(Arc::clone(&window));
        self.canvas = Some(Canvas {
            window: Arc::clone(&window),
            renderer,
            redraw: Redraw::default(),
            title: "gvmux".into(),
            pointer: Pointer::Arrow,
            ime: false,
        });
        self.paint();
        window.set_visible(true);
        window.focus_window();
        Ok(())
    }

    // ---- State ----

    /// Let everything that has happened take effect.
    fn advance(&mut self, event_loop: &ActiveEventLoop) {
        let now = Instant::now();
        for message in self.host.poll(event_loop, now) {
            self.model.handle(message, now);
            self.dirty = true;
        }
        while let Ok(message) = self.messages.try_recv() {
            self.model.handle(message, now);
            self.dirty = true;
        }
        if self.wake_at <= now {
            self.dirty = true;
        }
        self.wake_at = self.model.tick(now);
        for effect in self.model.take_effects() {
            self.dirty = true;
            self.carry_out(event_loop, effect);
        }
        self.settle();
    }

    fn carry_out(&mut self, event_loop: &ActiveEventLoop, effect: Effect) {
        let Some(worker) = &mut self.worker else {
            return;
        };
        match worker.run(effect) {
            Some(Effect::Attach {
                ticket,
                session,
                instance,
            }) => {
                let program = worker.program(&session.computer).cloned();
                self.host
                    .attach(event_loop, ticket, program, session, instance);
            }
            Some(Effect::CloseTerminal(ticket)) => self.host.close(ticket),
            Some(Effect::KeepTerminal(ticket)) => self.host.keep(ticket),
            Some(Effect::FocusTerminal) => self.interface.terminal_ready(),
            Some(Effect::ClearDraft(target)) => self.interface.clear_draft(&target),
            _ => {}
        }
    }

    /// Bring the windows in line with the model and the interface.
    fn settle(&mut self) {
        self.interface.follow_chat(&self.model);
        self.host.show(self.model.visible_terminal());
        let in_terminal =
            self.interface.focus == Focus::Terminal && self.model.typing_terminal().is_some();
        if self.keyboard_in_terminal != Some(in_terminal) {
            self.keyboard_in_terminal = Some(in_terminal);
            if in_terminal {
                self.host.focus();
            } else {
                self.host.focus_window();
            }
        }
        let Some(canvas) = &mut self.canvas else {
            return;
        };
        let ime = self.interface.has_field();
        if canvas.ime != ime {
            canvas.ime = ime;
            canvas.window.set_ime_allowed(ime);
        }
        let title = self.model.open_session().map_or_else(
            || "gvmux".to_owned(),
            |address| match address.computer.remote() {
                Some(remote) => {
                    format!("{} on {} — gvmux", address.session, remote.label())
                }
                None => format!("{} — gvmux", address.session),
            },
        );
        if canvas.title != title {
            canvas.window.set_title(&title);
            canvas.title = title;
        }
        if std::mem::take(&mut self.dirty) {
            canvas.redraw.request(&canvas.window);
        }
    }

    fn act(&mut self, event_loop: &ActiveEventLoop, action: Action) {
        let request = self.interface.act(action, &mut self.model, Instant::now());
        self.fulfil(request);
        self.dirty = true;
        self.advance(event_loop);
    }

    fn follow_pilot(&mut self, event_loop: &ActiveEventLoop) {
        let Some(pilot) = &mut self.pilot else {
            return;
        };
        match pilot(&self.model) {
            Some(actions) => {
                for action in actions {
                    self.act(event_loop, action);
                }
            }
            None => event_loop.exit(),
        }
    }

    fn fulfil(&mut self, request: Option<Request>) {
        let Some(canvas) = &self.canvas else {
            return;
        };
        match request {
            Some(Request::MobileDevices) => {
                std::thread::spawn(|| {
                    let Ok(exe) = std::env::current_exe() else {
                        return;
                    };
                    let Some(bin) = exe.parent() else { return };
                    let script = if bin.ends_with("Contents/MacOS") {
                        bin.join("../Resources/Mobile.command")
                    } else {
                        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("macos/Mobile.command")
                    };
                    let _ = std::process::Command::new("/usr/bin/open")
                        .args(["-a", "Terminal"])
                        .arg(script)
                        .status();
                });
            }
            Some(Request::Locate) => {
                if let Some(path) = platform::choose_program() {
                    self.state.vvmux = Some(path.clone());
                    self.save();
                    self.model.choose(path);
                }
            }
            Some(Request::Remember) => self.save(),
            Some(Request::Appear(appearance)) => {
                self.interface.dark = appear(&canvas.window, appearance);
                self.save();
            }
            Some(Request::Copy(text)) => platform::set_clipboard(&text),
            Some(Request::MoveWindow) => {
                let _ = canvas.window.drag_window();
            }
            Some(Request::ZoomWindow) => {
                canvas.window.set_maximized(!canvas.window.is_maximized());
            }
            None => {}
        }
    }

    fn save(&mut self) {
        self.state.servers = self.model.remotes().map(Remote::to_string).collect();
        let last = self.model.last_session.as_ref();
        self.state.last_session = last.map(|address| address.session.clone());
        self.state.last_server = last
            .and_then(|address| address.computer.remote())
            .map(Remote::to_string);
        self.state.sidebar_width = Some(self.interface.sidebar_width);
        self.state.sidebar_hidden = !self.interface.sidebar_shown;
        self.state.appearance = self.interface.appearance;
        if let Some(canvas) = &self.canvas
            && canvas.window.fullscreen().is_none()
            && let Ok(position) = canvas.window.outer_position()
        {
            let scale = canvas.window.scale_factor();
            let position = position.to_logical::<f64>(scale);
            let size = canvas.window.inner_size().to_logical::<f64>(scale);
            self.state.window = Some(Bounds {
                x: position.x,
                y: position.y,
                width: size.width,
                height: size.height,
            });
        }
        if let Some(path) = &self.state_path
            && let Err(error) = state::save(path, &self.state)
        {
            eprintln!("gvmux: the window's state could not be saved: {error}");
        }
    }

    // ---- Drawing ----

    fn paint(&mut self) {
        let Some(canvas) = &mut self.canvas else {
            return;
        };
        let now = Instant::now();
        let scale = canvas.window.scale_factor();
        let size = canvas.window.inner_size().to_logical::<f64>(scale);
        let mut inner = Scene::new();
        let size = Size::new(size.width, size.height);
        let frame = self.interface.paint(&mut inner, &self.model, size, now);
        let mut scene = Scene::new();
        scene.append(&inner, Some(Affine::scale(scale)));
        let presented = match canvas.renderer.render(&scene, Color::BLACK) {
            Ok(presented) => presented,
            Err(error) => {
                eprintln!("gvmux: the window could not be drawn: {error}");
                false
            }
        };
        canvas.redraw.complete(presented, now);
        if let Some(caret) = frame.caret {
            canvas.window.set_ime_cursor_area(
                LogicalPosition::new(caret.x0, caret.y0),
                LogicalSize::new(caret.width(), caret.height()),
            );
        }
        self.host.place(pixels(frame.terminal, scale));
        self.frame = Some(frame);
        self.update_pointer();
    }

    fn update_pointer(&mut self) {
        let Some(canvas) = &mut self.canvas else {
            return;
        };
        let pointer = self.interface.pointer();
        if canvas.pointer != pointer {
            canvas.pointer = pointer;
            canvas.window.set_cursor(match pointer {
                Pointer::Arrow => CursorIcon::Default,
                Pointer::Text => CursorIcon::Text,
                Pointer::Resize => CursorIcon::ColResize,
            });
        }
    }

    // ---- Input ----

    fn window_input(&mut self, event_loop: &ActiveEventLoop, event: WindowEvent) {
        let Some(canvas) = &mut self.canvas else {
            return;
        };
        if !canvas.redraw.handle_event(&canvas.window, &event) {
            return;
        }
        match event {
            WindowEvent::CloseRequested => {
                event_loop.exit();
                return;
            }
            WindowEvent::RedrawRequested => {
                self.paint();
                return;
            }
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                platform::arrange_window(&canvas.window);
                canvas.renderer.resize(canvas.window.inner_size());
                self.interface.fullscreen = canvas.window.fullscreen().is_some();
                // Following the frame that is drawn next would let the terminal lag behind.
                self.paint();
            }
            // The displays may have changed underneath, which can move the two windows apart.
            WindowEvent::Moved(_) => {
                if let Some(frame) = &self.frame {
                    let area = pixels(frame.terminal, canvas.window.scale_factor());
                    self.host.place(area);
                }
            }
            WindowEvent::ThemeChanged(theme) => {
                self.interface.dark = theme == SystemTheme::Dark;
                self.dirty = true;
            }
            // The app was activated, or the user clicked the bar. If the terminal is meant to have
            // the keyboard, this window passes it on.
            WindowEvent::Focused(true) => {
                self.keyboard_in_terminal = None;
                self.model.revisit(Instant::now());
            }
            WindowEvent::ModifiersChanged(modifiers) => self.modifiers = modifiers.state(),
            WindowEvent::CursorMoved { position, .. } => {
                let scale = canvas.window.scale_factor();
                let position = position.to_logical::<f64>(scale);
                let width = canvas.window.inner_size().to_logical::<f64>(scale).width;
                let point = Point::new(position.x, position.y);
                self.dirty |= self.interface.point(Some(point), width);
                self.update_pointer();
            }
            WindowEvent::CursorLeft { .. } => self.dirty |= self.interface.point(None, 0.0),
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Left,
                ..
            } => {
                let clicks = self.count_clicks();
                let request = self
                    .interface
                    .press(clicks, &mut self.model, Instant::now());
                self.fulfil(request);
                self.dirty = true;
            }
            WindowEvent::MouseInput {
                state: ElementState::Released,
                button: MouseButton::Left,
                ..
            } => self.interface.release(),
            WindowEvent::MouseWheel { delta, .. } => {
                let distance = match delta {
                    MouseScrollDelta::LineDelta(_, lines) => f64::from(lines) * WHEEL_STEP,
                    MouseScrollDelta::PixelDelta(position) => {
                        position.to_logical::<f64>(canvas.window.scale_factor()).y
                    }
                };
                self.interface.wheel(-distance);
                self.dirty = true;
            }
            WindowEvent::Ime(ime) => {
                self.interface.ime(&self.model, &ime);
                self.dirty = true;
            }
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                self.key(event_loop, &event);
            }
            _ => {}
        }
        self.advance(event_loop);
    }

    fn count_clicks(&mut self) -> u32 {
        let now = Instant::now();
        let point = self.interface.pointer_position().unwrap_or_default();
        let clicks = match self.last_press {
            Some((at, place, clicks))
                if now.duration_since(at) <= MULTI_CLICK
                    && place.distance(point) <= MULTI_CLICK_DISTANCE =>
            {
                clicks + 1
            }
            _ => 1,
        };
        self.last_press = Some((now, point, clicks));
        clicks
    }

    fn key(&mut self, event_loop: &ActiveEventLoop, event: &KeyEvent) {
        self.dirty = true;
        if self.modifiers.super_key()
            && let Key::Character(key) = &event.logical_key
        {
            match key.to_lowercase().as_str() {
                "a" => return self.interface.select_all(&self.model),
                "x" => return self.copy(true),
                _ => {}
            }
        }
        let action = self.interface.key(
            &event.logical_key,
            event.text.as_deref(),
            self.modifiers,
            &self.model,
        );
        // A held key would create one tab or session after another.
        if let Some(action) = action
            && !(event.repeat && self.modifiers.super_key())
        {
            self.act(event_loop, action);
        }
    }

    fn copy(&mut self, cut: bool) {
        if let Some(text) = self.interface.copy(&self.model, cut) {
            platform::set_clipboard(&text);
        }
    }

    fn menu(&mut self, event_loop: &ActiveEventLoop, command: MacOsMenuCommand) {
        match command {
            MacOsMenuCommand::NewWindow => self.act(event_loop, Action::NameSession),
            MacOsMenuCommand::NewTab => self.act(event_loop, Action::NewTab),
            MacOsMenuCommand::CheckForUpdates => {}
            // With a single terminal running, Vivido would send these to it no matter where the
            // keyboard is.
            _ if self.host.has_keyboard() => {
                if self.model.typing_terminal().is_some() {
                    let event = Event::new(EventType::MacOsMenu(command), None);
                    self.host.forward(event_loop, WinitEvent::UserEvent(event));
                }
            }
            MacOsMenuCommand::Copy => self.copy(false),
            MacOsMenuCommand::Paste => {
                if let Some(text) = platform::clipboard() {
                    self.interface.paste(&self.model, &text);
                }
            }
            MacOsMenuCommand::Find => self.act(event_loop, Action::FocusFilter),
            MacOsMenuCommand::Clear => {}
        }
        self.dirty = true;
        self.advance(event_loop);
    }

    fn terminal_input(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        let Some(ticket) = self.host.ticket(id) else {
            // A window that is already gone still gets its last events.
            let event = WinitEvent::WindowEvent {
                window_id: id,
                event,
            };
            return self.host.forward(event_loop, event);
        };
        match &event {
            // Closing a terminal takes the keyboard from it, and Vivido would tell the program
            // inside. If that has ended by then, writing fails, and Vivido no longer notices the
            // end: the terminal would be there until it is killed.
            WindowEvent::Focused(_) if self.host.is_closing(ticket) => return,
            WindowEvent::CloseRequested => return self.act(event_loop, Action::Detach),
            WindowEvent::ModifiersChanged(modifiers) => self.modifiers = modifiers.state(),
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                ..
            } => {
                self.interface.focus = Focus::Terminal;
                self.dirty = true;
            }
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                if let Some(action) = Interface::shortcut(&event.logical_key, self.modifiers) {
                    if !event.repeat {
                        self.act(event_loop, action);
                    }
                    return;
                }
            }
            _ => {}
        }
        // Until the right session shows the right place, nothing typed may reach any session.
        if host::is_input(&event) && self.model.typing_terminal() != Some(ticket) {
            return;
        }
        let event = WinitEvent::WindowEvent {
            window_id: id,
            event,
        };
        self.host.forward(event_loop, event);
    }
}

/// Give what the system draws of the window this appearance, returning whether it is dark now.
///
/// The system reports its own changes only to windows that follow it, so whoever goes back to
/// following it has to look what it uses by then.
fn appear(window: &Window, appearance: Appearance) -> bool {
    window.set_theme(match appearance {
        Appearance::Light => Some(SystemTheme::Light),
        Appearance::Dark => Some(SystemTheme::Dark),
        Appearance::System => None,
    });
    window.theme() != Some(SystemTheme::Light)
}

/// Align an area with the display's pixels, so that the terminal's edges and text stay sharp.
fn pixels(area: Rect, scale: f64) -> Rect {
    let align = |value: f64| (value * scale).round() / scale;
    Rect::new(
        align(area.x0),
        align(area.y0),
        align(area.x1),
        align(area.y1),
    )
}

impl ApplicationHandler<Event> for App {
    fn resumed(&mut self, _event_loop: &ActiveEventLoop) {}

    fn new_events(&mut self, event_loop: &ActiveEventLoop, cause: StartCause) {
        if cause == StartCause::Init
            && let Err(error) = self.open_window(event_loop)
        {
            self.failure = Some(error);
            event_loop.exit();
            return;
        }
        self.host.forward(event_loop, WinitEvent::NewEvents(cause));
        if cause == StartCause::Init {
            platform::adapt_menus();
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        event: WindowEvent,
    ) {
        if self
            .canvas
            .as_ref()
            .is_some_and(|canvas| canvas.window.id() == window_id)
        {
            self.window_input(event_loop, event);
        } else {
            self.terminal_input(event_loop, window_id, event);
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: Event) {
        match event.payload() {
            EventType::MacOsMenu(command) => self.menu(event_loop, *command),
            // Vivido asks for a window when the Dock icon is clicked. There is always one.
            EventType::CreateWindow(_) => {
                if let Some(canvas) = &self.canvas {
                    canvas.window.set_minimized(false);
                    canvas.window.focus_window();
                }
            }
            _ => self.host.forward(event_loop, WinitEvent::UserEvent(event)),
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        self.host.forward(event_loop, WinitEvent::AboutToWait);
        self.advance(event_loop);
        self.follow_pilot(event_loop);
        let now = Instant::now();
        let retry = self
            .canvas
            .as_mut()
            .and_then(|canvas| canvas.redraw.pump(&canvas.window, now));
        let due = self.frame.and_then(|frame| frame.again_at);
        if due.is_some_and(|due| due <= now) {
            if let Some(canvas) = &self.canvas {
                canvas.redraw.request(&canvas.window);
            }
            self.frame = self.frame.map(|frame| Frame {
                again_at: None,
                ..frame
            });
        }
        let wake = [retry, due.filter(|due| *due > now), self.host.deadline(now)]
            .into_iter()
            .flatten()
            .chain(self.pilot.as_ref().map(|_| now + PILOT_INTERVAL))
            .fold(self.wake_at, Instant::min);
        event_loop.set_control_flow(redraw::earlier_wake(event_loop.control_flow(), wake));
    }

    fn exiting(&mut self, event_loop: &ActiveEventLoop) {
        // The process may end right after this without running any destructor.
        self.save();
        self.host.quit(event_loop);
        self.worker = None;
        self.canvas = None;
    }
}
