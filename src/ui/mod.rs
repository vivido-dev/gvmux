//! The window around the terminal: what it shows and how it reacts.
//!
//! Nothing here touches the operating system. The app passes input in, draws the [`Frame`] and
//! carries out the few [`Request`]s that need a window, so everything can be tested without one.

// Rust guideline compliant 2026-10-07

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use vello::Scene;
use vello::kurbo::{Point, Rect, Size};
use winit::event::Ime;
use winit::keyboard::{Key, ModifiersState, NamedKey};

use crate::chat::{self, Absent};
use crate::client::exe::Missing;
use crate::client::plan::Place;
use crate::client::ssh::{Computer, Remote};
use crate::client::wire::AgentStatus;
use crate::model::{Address, Machine, Model, Readiness, Selection, Target, Terminal};

pub mod conversation;
pub mod field;
#[cfg(test)]
mod gallery;
pub mod markdown;
pub mod paint;
#[cfg(test)]
pub(crate) mod sample;
pub mod sidebar;
pub mod text;
pub mod theme;

use conversation::Conversation;
use field::{Field, Reaction};
use paint::{BUTTON_HEIGHT, Emphasis, Hit, Icon, Painter, RADIUS, SMALL, TEXT};
use sidebar::{Key as RowKey, Level, Row};
use text::{Style, Text};
use theme::{Appearance, Theme};

/// Height of the strip along the top, which doubles as the window's title bar.
pub const BAR_HEIGHT: f64 = 44.0;
/// Width the window's own buttons take up in the strip.
const WINDOW_BUTTONS: f64 = 78.0;
/// Sidebar width limits. Narrower would shorten nearly every name.
const SIDEBAR_WIDTHS: (f64, f64) = (180.0, 480.0);
/// Sidebar width until the user changes it.
const SIDEBAR_WIDTH: f64 = 260.0;
/// Least width left for the terminal when the sidebar is widened.
const MIN_CONTENT: f64 = 320.0;
/// Height of one row in the session list.
const ROW_HEIGHT: f64 = 27.0;
/// Room above a computer's name, for the line that sets it apart from the one before it.
const COMPUTER_GAP: f64 = 13.0;
/// How long a switch may take before the window says what it is doing. Most take less, and text
/// that flashes by is only a distraction.
const PATIENCE: Duration = Duration::from_millis(400);
/// Distance around the sidebar's edge that grabs it.
const GRIP: f64 = 4.0;

/// Something the user asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Go to a place in a session.
    Open {
        /// The session.
        session: Address,
        /// Where in it.
        place: Place,
    },
    /// Show or hide a session's tabs.
    Toggle(Address),
    /// Show or hide a computer's sessions.
    ToggleComputer(Computer),
    /// Read an agent's conversation.
    OpenChat {
        /// The session.
        session: Address,
        /// The agent's tab.
        tab: u64,
        /// The agent's pane.
        pane: u64,
    },
    /// Go from a conversation to the agent's terminal.
    OpenChatTerminal,
    /// Switch between an agent's terminal and conversation.
    SwitchView,
    /// Go to a tab of the open session by position, counted from zero.
    OpenTab(usize),
    /// Stop going where the terminal is going.
    Cancel,
    /// Close the terminal and keep the session.
    Detach,
    /// Ask for the name of a new session on the computer in use.
    NameSession,
    /// Ask for the name of a new session on this computer.
    NameSessionOn(Computer),
    /// Create the session named in the field.
    CreateSession,
    /// Ask how to reach another computer.
    NameServer,
    /// Connect to what is in the field.
    Connect,
    /// Leave the form.
    DismissForm,
    /// Try again to reach a computer.
    Reconnect(Computer),
    /// Take a computer off the list.
    Disconnect(Computer),
    /// Open a tab in the open session.
    NewTab,
    /// Look for sessions now.
    Refresh,
    /// Choose the `vvmux` program.
    Locate,
    /// Open mobile device management on this computer.
    MobileDevices,
    /// Type into the filter.
    FocusFilter,
    /// Empty the filter.
    ClearFilter,
    /// Browse the list with the keyboard.
    FocusList,
    /// Show or hide the sidebar.
    ToggleSidebar,
    /// Go on to the next of light, dark and the system's colors.
    NextAppearance,
    /// Type into the composer.
    FocusComposer,
    /// Send what the composer holds.
    Send,
    /// Load older messages.
    EarlierMessages,
    /// Go to the end of the conversation.
    LatestMessages,
    /// Show or hide an entry's details.
    Fold(u64),
    /// Copy text.
    Copy(String),
    /// Change the sidebar's width.
    GrabSidebar,
    /// Move the window.
    GrabWindow,
}

/// Work only the app can do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// Ask the user where `vvmux` is.
    Locate,
    /// Open mobile device management on this computer.
    MobileDevices,
    /// Keep the list of computers for the next time.
    Remember,
    /// Give the window this appearance and keep it for the next time.
    Appear(Appearance),
    /// Put text on the clipboard.
    Copy(String),
    /// Let the pointer move the window.
    MoveWindow,
    /// Zoom the window, as a double click on its title does.
    ZoomWindow,
}

/// What receives the keyboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    /// The terminal, or nothing while there is none.
    Terminal,
    /// The session list.
    List,
    /// The filter.
    Filter,
    /// The form for a new session or server.
    Form,
    /// The composer.
    Composer,
}

/// The shape the pointer should have.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pointer {
    /// An arrow.
    Arrow,
    /// Over text that can be edited.
    Text,
    /// Over the sidebar's edge.
    Resize,
}

/// The result of drawing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Frame {
    /// Where the terminal belongs.
    pub terminal: Rect,
    /// Where typed text appears, if a field has the keyboard.
    pub caret: Option<Rect>,
    /// When to draw again even if nothing happens.
    pub again_at: Option<Instant>,
}

/// The window's own state: fields, scrolling, focus and hovering.
#[derive(Debug)]
pub struct Interface {
    text: Text,
    /// What receives the keyboard.
    pub focus: Focus,
    /// Light, dark, or like the system.
    pub appearance: Appearance,
    /// Whether the system uses a dark appearance. Current only while `appearance` follows it.
    pub dark: bool,
    /// Whether the window fills its screen and has no buttons of its own.
    pub fullscreen: bool,
    /// The sidebar's width, also while it is hidden.
    pub sidebar_width: f64,
    /// Whether the sidebar is shown.
    pub sidebar_shown: bool,
    filter: Field,
    form: Option<Form>,
    entry: Field,
    entry_error: Option<String>,
    composer: Field,
    /// Unsent prompts of the chats that are not open.
    drafts: BTreeMap<Target, String>,
    chatting: Option<Target>,
    conversation: Conversation,
    cursor: Option<RowKey>,
    list_scroll: f64,
    list_area: Rect,
    reveal_cursor: bool,
    hits: Vec<Hit>,
    fields: Vec<(Focus, Rect)>,
    chat_area: Rect,
    pointer: Option<Point>,
    dragging: Option<Drag>,
    waiting_since: Option<Instant>,
}

/// What the form in the sidebar asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Form {
    /// The name of a new session on this computer.
    Session(Computer),
    /// How to reach another computer.
    Server,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Drag {
    Sidebar,
    Selection(Focus),
}

impl Default for Interface {
    fn default() -> Self {
        Self::new()
    }
}

impl Interface {
    /// The interface as it first appears.
    #[must_use]
    pub fn new() -> Self {
        Self {
            text: Text::new(),
            focus: Focus::List,
            appearance: Appearance::default(),
            dark: true,
            fullscreen: false,
            sidebar_width: SIDEBAR_WIDTH,
            sidebar_shown: true,
            filter: Field::new(TEXT, false),
            form: None,
            entry: Field::new(TEXT, false),
            entry_error: None,
            composer: Field::new(14.0, true),
            drafts: BTreeMap::new(),
            chatting: None,
            conversation: Conversation::default(),
            cursor: None,
            list_scroll: 0.0,
            list_area: Rect::ZERO,
            reveal_cursor: false,
            hits: Vec::new(),
            fields: Vec::new(),
            chat_area: Rect::ZERO,
            pointer: None,
            dragging: None,
            waiting_since: None,
        }
    }

    /// Change the sidebar's width, within its limits.
    pub fn set_sidebar_width(&mut self, width: f64) {
        self.sidebar_width = width.clamp(SIDEBAR_WIDTHS.0, SIDEBAR_WIDTHS.1);
    }

    /// Where the pointer is, if it is over the window.
    #[must_use]
    pub fn pointer_position(&self) -> Option<Point> {
        self.pointer
    }

    fn theme(&self) -> Theme {
        match self.appearance {
            Appearance::Dark => Theme::DARK,
            Appearance::System if self.dark => Theme::DARK,
            Appearance::Light | Appearance::System => Theme::LIGHT,
        }
    }

    // ---- Actions ----

    /// Carry out an action, returning what only the app can do.
    pub fn act(&mut self, action: Action, model: &mut Model, now: Instant) -> Option<Request> {
        match action {
            Action::Open { session, place } => {
                self.focus = Focus::Terminal;
                model.open(&session, place, now);
            }
            Action::OpenTab(index) => {
                let place = model
                    .open_session()
                    .and_then(|name| Some((name.clone(), model.sessions.get(name)?)))
                    .and_then(|(name, session)| {
                        Some((name, session.layout.as_ref()?.tabs.get(index)?.id))
                    });
                if let Some((session, tab)) = place {
                    self.focus = Focus::Terminal;
                    model.open(&session, Place::Tab(tab), now);
                }
            }
            Action::Toggle(session) => model.toggle(&session),
            Action::ToggleComputer(computer) => model.toggle_machine(&computer),
            Action::OpenChat { session, tab, pane } => {
                model.open_chat(&session, tab, pane);
                self.focus = Focus::Composer;
            }
            Action::OpenChatTerminal => {
                self.focus = Focus::Terminal;
                model.open_chat_terminal(now);
            }
            Action::SwitchView => return self.switch_view(model, now),
            Action::Cancel => {
                self.focus = Focus::List;
                model.cancel();
            }
            Action::Detach => {
                self.focus = Focus::List;
                model.close_chat();
                model.detach();
            }
            Action::NameSession => {
                let computer = model.current_computer();
                return self.act(Action::NameSessionOn(computer), model, now);
            }
            Action::NameSessionOn(computer) => {
                let name = model.suggested_name(&computer);
                self.open_form(Form::Session(computer), &name);
            }
            Action::NameServer => {
                // What was entered last may only lack the path of the right program.
                let incomplete = model.machines.iter().rev().find_map(|machine| {
                    let fixable = matches!(
                        machine.selection,
                        Selection::Missing(
                            Missing::NotFound | Missing::TooOld { .. } | Missing::Unusable(_)
                        )
                    );
                    machine.computer.remote().filter(|_| fixable)
                });
                let text = incomplete.map(Remote::to_string).unwrap_or_default();
                self.open_form(Form::Server, &text);
            }
            Action::CreateSession => {
                let Some(Form::Session(computer)) = &self.form else {
                    return None;
                };
                match model.create(computer, self.entry.text().trim()) {
                    Ok(()) => {
                        self.form = None;
                        self.focus = Focus::Terminal;
                    }
                    Err(problem) => self.entry_error = Some(problem),
                }
            }
            Action::Connect => match self.entry.text().parse::<Remote>() {
                Ok(remote) => {
                    self.form = None;
                    self.focus = Focus::List;
                    model.connect(remote, now);
                    return Some(Request::Remember);
                }
                Err(problem) => self.entry_error = Some(problem.to_string()),
            },
            Action::DismissForm => {
                self.form = None;
                self.focus = Focus::List;
            }
            Action::Reconnect(computer) => model.reconnect(&computer, now),
            Action::Disconnect(computer) => {
                if self.form == Some(Form::Session(computer.clone())) {
                    self.form = None;
                }
                model.disconnect(&computer);
                return Some(Request::Remember);
            }
            Action::NewTab => model.new_tab(),
            Action::Refresh => model.refresh(now),
            Action::MobileDevices => return Some(Request::MobileDevices),
            Action::Locate => return Some(Request::Locate),
            Action::FocusFilter => {
                self.sidebar_shown = true;
                self.focus = Focus::Filter;
            }
            Action::ClearFilter => {
                self.filter.clear(&mut self.text);
                self.list_scroll = 0.0;
            }
            Action::FocusList => {
                self.sidebar_shown = true;
                self.focus = Focus::List;
                self.move_cursor(model, 0);
            }
            Action::ToggleSidebar => {
                self.sidebar_shown = !self.sidebar_shown;
                if !self.sidebar_shown && self.focus != Focus::Composer {
                    self.focus = Focus::Terminal;
                }
            }
            Action::NextAppearance => {
                self.appearance = self.appearance.next();
                return Some(Request::Appear(self.appearance));
            }
            Action::FocusComposer => self.focus = Focus::Composer,
            Action::Send => {
                model.send(&self.composer.text());
                self.conversation.follow();
            }
            Action::EarlierMessages => model.earlier_chat(),
            Action::LatestMessages => self.conversation.follow(),
            Action::Fold(id) => self.conversation.fold(id),
            Action::Copy(text) => return Some(Request::Copy(text)),
            Action::GrabSidebar => self.dragging = Some(Drag::Sidebar),
            Action::GrabWindow => return Some(Request::MoveWindow),
        }
        None
    }

    fn open_form(&mut self, form: Form, text: &str) {
        self.sidebar_shown = true;
        self.form = Some(form);
        self.entry_error = None;
        self.focus = Focus::Form;
        self.entry.set_text(&mut self.text, text);
    }

    fn switch_view(&mut self, model: &mut Model, now: Instant) -> Option<Request> {
        let action = if model.chat.is_some() {
            Action::OpenChatTerminal
        } else {
            let session = model.open_session()?.to_owned();
            let (_, tab, pane) = model.focused()?;
            let readable = pane
                .agent
                .as_ref()
                .is_some_and(|agent| chat::is_supported(&agent.kind));
            if !readable {
                return None;
            }
            Action::OpenChat {
                session,
                tab,
                pane: pane.id,
            }
        };
        self.act(action, model, now)
    }

    /// Give the terminal the keyboard, unless the user is typing somewhere else by now.
    pub fn terminal_ready(&mut self) {
        if matches!(self.focus, Focus::List) {
            self.focus = Focus::Terminal;
        }
    }

    /// Forget the draft of a prompt that has arrived.
    pub fn clear_draft(&mut self, target: &Target) {
        if self.chatting.as_ref() == Some(target) {
            self.composer.clear(&mut self.text);
        } else {
            self.drafts.remove(target);
        }
    }

    /// Whether pasted and typed text goes to a field of this window.
    #[must_use]
    pub fn has_field(&self) -> bool {
        matches!(self.focus, Focus::Filter | Focus::Form | Focus::Composer)
    }

    fn field(&mut self, focus: Focus) -> Option<&mut Field> {
        match focus {
            Focus::Filter => Some(&mut self.filter),
            Focus::Form => Some(&mut self.entry),
            Focus::Composer => Some(&mut self.composer),
            Focus::Terminal | Focus::List => None,
        }
    }

    /// Run `act` on the field with the keyboard, unless it is locked.
    fn edit<T>(
        &mut self,
        model: &Model,
        act: impl FnOnce(&mut Field, &mut Text) -> T,
    ) -> Option<T> {
        // While a prompt is on its way the draft is what was sent, and must stay that way.
        let sending = model
            .chat
            .as_ref()
            .is_some_and(|chat| chat.readiness() == Readiness::Sending);
        let field = match self.focus {
            Focus::Filter => &mut self.filter,
            Focus::Form => &mut self.entry,
            Focus::Composer if model.chat.is_some() && !sending => &mut self.composer,
            _ => return None,
        };
        let result = act(field, &mut self.text);
        match self.focus {
            Focus::Filter => self.list_scroll = 0.0,
            Focus::Form => self.entry_error = None,
            _ => {}
        }
        Some(result)
    }

    /// Insert pasted text.
    pub fn paste(&mut self, model: &Model, value: &str) {
        self.edit(model, |field, text| field.insert(text, value));
    }

    /// The selected text, removed if `cut`.
    pub fn copy(&mut self, model: &Model, cut: bool) -> Option<String> {
        if cut {
            return self.edit(model, Field::cut)?;
        }
        let focus = self.focus;
        self.field(focus)?.selection()
    }

    /// Select all text in the field.
    pub fn select_all(&mut self, model: &Model) {
        self.edit(model, Field::select_all);
    }

    /// React to an input method.
    pub fn ime(&mut self, model: &Model, ime: &Ime) {
        self.edit(model, |field, text| field.ime(text, ime));
    }

    // ---- Keyboard ----

    /// The action of a keyboard shortcut. These work in the terminal as well.
    #[must_use]
    pub fn shortcut(key: &Key, modifiers: ModifiersState) -> Option<Action> {
        if !modifiers.super_key() || modifiers.control_key() || modifiers.alt_key() {
            return None;
        }
        let Key::Character(key) = key else {
            return None;
        };
        let shift = modifiers.shift_key();
        match key.to_lowercase().as_str() {
            "n" if !shift => Some(Action::NameSession),
            "k" if shift => Some(Action::NameServer),
            "t" if !shift => Some(Action::NewTab),
            "j" if !shift => Some(Action::SwitchView),
            "b" if shift => Some(Action::ToggleSidebar),
            "o" if shift => Some(Action::FocusFilter),
            digit if !shift => digit
                .parse::<usize>()
                .ok()
                .filter(|digit| (1..=9).contains(digit))
                .map(|digit| Action::OpenTab(digit - 1)),
            _ => None,
        }
    }

    /// React to a key press in this window.
    pub fn key(
        &mut self,
        key: &Key,
        typed: Option<&str>,
        modifiers: ModifiersState,
        model: &Model,
    ) -> Option<Action> {
        let composing = self
            .field(self.focus)
            .is_some_and(|field| field.is_composing());
        if !composing {
            if let Some(action) = Self::shortcut(key, modifiers) {
                return Some(action);
            }
            if *key == Key::Named(NamedKey::Escape) {
                return self.escape(model);
            }
        }
        match self.focus {
            Focus::Terminal => None,
            Focus::List => self.list_key(key, model),
            focus => {
                if focus == Focus::Filter && !composing && *key == Key::Named(NamedKey::ArrowDown) {
                    self.focus = Focus::List;
                    self.cursor = None;
                    self.move_cursor(model, 1);
                    return None;
                }
                let reaction =
                    self.edit(model, |field, text| field.key(text, key, typed, modifiers));
                if reaction != Some(Reaction::Submit) {
                    return None;
                }
                match focus {
                    Focus::Form => Some(match self.form {
                        Some(Form::Server) => Action::Connect,
                        _ => Action::CreateSession,
                    }),
                    Focus::Composer => Some(Action::Send),
                    _ => {
                        // The first match is what the filter was typed for.
                        let row = self
                            .rows(model)
                            .into_iter()
                            .find(|row| matches!(row.key, RowKey::Place(..)))
                            .or_else(|| self.rows(model).into_iter().next())?;
                        Self::activate(row)
                    }
                }
            }
        }
    }

    fn escape(&mut self, model: &Model) -> Option<Action> {
        match self.focus {
            Focus::Form => Some(Action::DismissForm),
            Focus::Filter if !self.filter.is_empty() => Some(Action::ClearFilter),
            Focus::Filter | Focus::List => {
                self.focus = Focus::Terminal;
                None
            }
            Focus::Composer => Some(Action::OpenChatTerminal),
            Focus::Terminal => {
                let going = !matches!(model.terminal, Terminal::Live(_) | Terminal::None(_));
                going.then_some(Action::Cancel)
            }
        }
    }

    fn rows(&self, model: &Model) -> Vec<Row> {
        sidebar::rows(model, &self.filter.text())
    }

    fn list_key(&mut self, key: &Key, model: &Model) -> Option<Action> {
        let Key::Named(key) = key else {
            return None;
        };
        match key {
            NamedKey::ArrowDown => self.move_cursor(model, 1),
            NamedKey::ArrowUp => self.move_cursor(model, -1),
            NamedKey::ArrowLeft | NamedKey::ArrowRight => {
                let cursor = self.cursor.clone()?;
                let unfold = *key == NamedKey::ArrowRight;
                let (above, fold, expanded) = match cursor {
                    RowKey::Place(session, _) => (Some(RowKey::Session(session)), None, true),
                    RowKey::Session(session) => (
                        (model.machines.len() > 1)
                            .then(|| RowKey::Computer(session.computer.clone())),
                        Some(Action::Toggle(session.clone())),
                        model.sessions.get(&session)?.expanded,
                    ),
                    RowKey::Computer(computer) => (
                        None,
                        Some(Action::ToggleComputer(computer.clone())),
                        model.machine(&computer)?.expanded,
                    ),
                };
                if expanded != unfold && fold.is_some() {
                    return fold;
                }
                if unfold {
                    self.move_cursor(model, 1);
                } else if above.is_some() {
                    self.cursor = above;
                    self.reveal_cursor = true;
                }
            }
            NamedKey::Enter | NamedKey::Space => {
                let cursor = self.cursor.clone()?;
                let row = self.rows(model).into_iter().find(|row| row.key == cursor)?;
                if *key == NamedKey::Enter {
                    return Self::activate(row);
                }
                let agent = row.agent.filter(|agent| agent.readable)?;
                return Some(Action::OpenChat {
                    session: row.key.session()?.clone(),
                    tab: agent.tab,
                    pane: agent.pane,
                });
            }
            _ => {}
        }
        None
    }

    fn activate(row: Row) -> Option<Action> {
        match (row.key, row.level) {
            (RowKey::Computer(computer), Level::Computer { connected, .. }) => Some(if connected {
                Action::ToggleComputer(computer)
            } else {
                Action::Reconnect(computer)
            }),
            (key, _) => Some(Action::Open {
                session: key.session()?.clone(),
                place: row.place?,
            }),
        }
    }

    /// Move the keyboard's row, starting from where the terminal is.
    fn move_cursor(&mut self, model: &Model, step: isize) {
        let rows = self.rows(model);
        if rows.is_empty() {
            self.cursor = None;
            return;
        }
        let current = self
            .cursor
            .as_ref()
            .and_then(|cursor| rows.iter().position(|row| row.key == *cursor));
        let index = match current {
            Some(index) => index.saturating_add_signed(step).min(rows.len() - 1),
            None => rows.iter().position(|row| row.current).unwrap_or(0),
        };
        self.cursor = Some(rows[index].key.clone());
        self.reveal_cursor = true;
    }

    // ---- Pointer ----

    fn hit(&self, point: Point) -> Option<&Hit> {
        self.hits.iter().rev().find(|hit| hit.area.contains(point))
    }

    fn field_at(&self, point: Point) -> Option<(Focus, Rect)> {
        self.fields
            .iter()
            .copied()
            .find(|(_, area)| area.contains(point))
    }

    /// The pointer moved, or left the window. Returns whether to draw again.
    pub fn point(&mut self, point: Option<Point>, width: f64) -> bool {
        let before = self
            .pointer
            .and_then(|point| self.hit(point))
            .map(|hit| hit.area);
        let was_inside = self
            .pointer
            .is_some_and(|point| self.chat_area.contains(point));
        self.pointer = point;
        let Some(point) = point else {
            return before.is_some() || was_inside;
        };
        match self.dragging {
            Some(Drag::Sidebar) => {
                let widest = SIDEBAR_WIDTHS
                    .1
                    .min(width - MIN_CONTENT)
                    .max(SIDEBAR_WIDTHS.0);
                self.sidebar_width = point.x.clamp(SIDEBAR_WIDTHS.0, widest);
                return true;
            }
            Some(Drag::Selection(focus)) => {
                let area = self.fields.iter().find(|(field, _)| *field == focus);
                if let Some((_, area)) = area.copied() {
                    let (x, y) = (point.x - area.x0, point.y - area.y0);
                    let field = match focus {
                        Focus::Filter => &mut self.filter,
                        Focus::Form => &mut self.entry,
                        _ => &mut self.composer,
                    };
                    field.point(&mut self.text, x, y, true);
                }
                return true;
            }
            None => {}
        }
        // Messages react to hovering without being pressable as a whole.
        self.chat_area.contains(point) || self.hit(point).map(|hit| hit.area) != before
    }

    /// The shape for the pointer.
    #[must_use]
    pub fn pointer(&self) -> Pointer {
        if self.dragging == Some(Drag::Sidebar) {
            return Pointer::Resize;
        }
        let Some(point) = self.pointer else {
            return Pointer::Arrow;
        };
        match self.hit(point).map(|hit| &hit.action) {
            Some(Action::GrabSidebar) => Pointer::Resize,
            Some(Action::FocusFilter | Action::FocusComposer) => Pointer::Text,
            _ if self.field_at(point).is_some() => Pointer::Text,
            _ => Pointer::Arrow,
        }
    }

    /// The main button went down. `clicks` counts quick presses in one place.
    pub fn press(&mut self, clicks: u32, model: &mut Model, now: Instant) -> Option<Request> {
        let point = self.pointer?;
        if let Some((focus, area)) = self.field_at(point) {
            self.focus = focus;
            let (x, y) = (point.x - area.x0, point.y - area.y0);
            self.edit(model, |field, text| match clicks {
                0 | 1 => field.point(text, x, y, false),
                2 => field.point_word(text, x, y),
                _ => field.select_all(text),
            });
            self.dragging = Some(Drag::Selection(focus));
            return None;
        }
        let action = self.hit(point)?.action.clone();
        if action == Action::GrabWindow && clicks == 2 {
            return Some(Request::ZoomWindow);
        }
        self.act(action, model, now)
    }

    /// The main button went up.
    pub fn release(&mut self) {
        self.dragging = None;
    }

    /// The wheel turned; positive values move towards the end.
    pub fn wheel(&mut self, distance: f64) {
        let Some(point) = self.pointer else {
            return;
        };
        if self.list_area.contains(point) {
            self.list_scroll += distance;
        } else if self.chat_area.contains(point) {
            self.conversation.scroll(distance);
        }
    }

    // ---- Drawing ----

    /// Exchange the composer's draft when another chat was opened, and put the keyboard back where
    /// it belongs when a chat was closed. Call after every change of the model.
    pub fn follow_chat(&mut self, model: &Model) {
        let target = model.chat.as_ref().map(|chat| &chat.target);
        if self.chatting.as_ref() == target {
            return;
        }
        let draft = self.composer.text();
        if let Some(previous) = self.chatting.take()
            && !draft.trim().is_empty()
        {
            self.drafts.insert(previous, draft);
        }
        self.composer.clear(&mut self.text);
        self.conversation = Conversation::default();
        self.chatting = target.cloned();
        match target {
            Some(target) => {
                if let Some(draft) = self.drafts.remove(target) {
                    self.composer.insert(&mut self.text, &draft);
                }
            }
            None if self.focus == Focus::Composer => self.focus = Focus::Terminal,
            None => {}
        }
        // A replaced or ended session never comes back, and neither do its panes.
        self.drafts.retain(|target, _| {
            model.sessions.get(&target.session).is_some_and(|session| {
                session
                    .layout
                    .as_ref()
                    .is_none_or(|layout| layout.instance == target.instance)
            })
        });
    }

    /// Draw everything in logical pixels.
    pub fn paint(&mut self, scene: &mut Scene, model: &Model, size: Size, now: Instant) -> Frame {
        self.follow_chat(model);
        let theme = self.theme();
        let mut text = std::mem::take(&mut self.text);
        let mut painter = Painter::new(scene, &mut text, theme, self.pointer);
        self.fields.clear();
        self.list_area = Rect::ZERO;
        self.chat_area = Rect::ZERO;

        let edge = if self.sidebar_shown {
            self.sidebar_width
                .min((size.width - MIN_CONTENT).max(SIDEBAR_WIDTHS.0))
        } else {
            0.0
        };
        let bar = Rect::new(edge, 0.0, size.width, BAR_HEIGHT);
        let content = Rect::new(
            edge + f64::from(u8::from(self.sidebar_shown)),
            BAR_HEIGHT + 1.0,
            size.width.max(edge + 2.0),
            size.height.max(BAR_HEIGHT + 2.0),
        );
        painter.fill(Rect::from_origin_size((0.0, 0.0), size), 0.0, theme.canvas);

        let mut caret = None;
        let mut again_at = None;
        self.paint_bar(&mut painter, bar, model);
        if model.chat.is_some() {
            self.waiting_since = None;
            caret = self.paint_chat(&mut painter, content, model);
        } else if model.visible_terminal().is_none() {
            again_at = self.paint_message(&mut painter, content, model, now);
        } else {
            self.waiting_since = None;
        }
        painter.fill(
            Rect::new(edge, BAR_HEIGHT, size.width, BAR_HEIGHT + 1.0),
            0.0,
            theme.border,
        );
        if self.sidebar_shown {
            let area = Rect::new(0.0, 0.0, edge, size.height);
            let typed = self.paint_sidebar(&mut painter, area, model);
            caret = caret.or(typed);
            painter.fill(
                Rect::new(edge, 0.0, edge + 1.0, size.height),
                0.0,
                theme.border,
            );
            // The terminal is a window of its own and covers this strip's right half.
            painter.hit(
                Rect::new(edge - GRIP, 0.0, edge + GRIP, size.height),
                Action::GrabSidebar,
            );
        }
        self.hits = painter.finish();
        self.text = text;
        Frame {
            terminal: content,
            caret,
            again_at,
        }
    }

    fn paint_bar(&mut self, painter: &mut Painter<'_>, area: Rect, model: &Model) {
        let theme = painter.theme;
        painter.hit(area, Action::GrabWindow);
        let middle = area.center().y;
        let mut left = area.x0 + 14.0;
        if !self.sidebar_shown {
            left += if self.fullscreen {
                0.0
            } else {
                WINDOW_BUTTONS - 14.0
            };
            painter.icon_button(
                Icon::Sidebar,
                Point::new(left + 10.0, middle),
                theme.muted,
                Action::ToggleSidebar,
            );
            left += 30.0;
        }
        let right = Self::paint_bar_buttons(painter, area, model);

        // Without the sidebar this is the only place left for a passing remark.
        if !self.sidebar_shown
            && let Some(remark) = model.remark()
        {
            let style = Style::plain(TEXT, theme.warning);
            painter.label(remark, style, left, middle, right - left);
            return;
        }
        let (parts, note) = heading(model);
        let note_style = Style::plain(
            SMALL,
            note.as_ref().map_or(theme.muted, |note| note.1.ink(theme)),
        );
        let note_width = note
            .as_ref()
            .map_or(0.0, |note| painter.text.measure(&note.0, note_style) + 14.0);
        let room = (right - left - note_width).max(0.0);
        let mut x = left;
        for (index, part) in parts.iter().enumerate() {
            let remaining = left + room - x;
            if index > 0 {
                if remaining < 40.0 {
                    break;
                }
                painter.icon(Icon::Right, Point::new(x + 9.0, middle), theme.muted);
                x += 18.0;
            }
            let style = if index + 1 == parts.len() {
                Style::plain(TEXT, theme.text).strong()
            } else {
                Style::plain(TEXT, theme.muted)
            };
            x += painter.label(part, style, x, middle, left + room - x);
        }
        if let Some((note, _)) = note {
            painter.label(&note, note_style, x + 14.0, middle, right - x - 14.0);
        }
    }

    /// Draw the buttons at the right end of the bar, returning where they begin.
    fn paint_bar_buttons(painter: &mut Painter<'_>, area: Rect, model: &Model) -> f64 {
        let theme = painter.theme;
        let y = area.center().y - BUTTON_HEIGHT / 2.0;
        let mut right = area.x1 - 10.0;
        let live = matches!(model.terminal, Terminal::Live(_));
        let going = !live && !matches!(model.terminal, Terminal::None(_));
        if going {
            right -= painter.button_width("Cancel");
            painter.button("Cancel", Emphasis::Plain, right, y, Action::Cancel);
            right -= 8.0;
        } else if live && model.chat.is_none() {
            right -= painter.button_width("Detach");
            painter.button("Detach", Emphasis::Plain, right, y, Action::Detach);
            right -= 8.0 + BUTTON_HEIGHT;
            let center = Point::new(right + BUTTON_HEIGHT / 2.0, area.center().y);
            painter.icon_button(Icon::Plus, center, theme.muted, Action::NewTab);
            right -= 8.0;
        }
        let readable = live
            && model.focused().is_some_and(|(_, _, pane)| {
                pane.agent
                    .as_ref()
                    .is_some_and(|agent| chat::is_supported(&agent.kind))
            });
        if model.chat.is_some() || readable {
            let chatting = model.chat.is_some();
            let widths = ["Terminal", "Chat"].map(|label| painter.button_width(label));
            right -= widths[0] + widths[1];
            let frame = Rect::new(right, y, right + widths[0] + widths[1], y + BUTTON_HEIGHT);
            painter.fill(frame, RADIUS, theme.raised);
            let mut x = right;
            for ((label, width), chosen) in ["Terminal", "Chat"]
                .into_iter()
                .zip(widths)
                .zip([!chatting, chatting])
            {
                let part = Rect::new(x, y, x + width, y + BUTTON_HEIGHT);
                if chosen {
                    painter.fill(part, RADIUS, theme.selected);
                }
                let ink = if chosen { theme.text } else { theme.muted };
                painter.label(
                    label,
                    Style::plain(TEXT, ink),
                    x + 12.0,
                    part.center().y,
                    width,
                );
                if !chosen {
                    painter.hit(part, Action::SwitchView);
                }
                x += width;
            }
            painter.outline(frame, RADIUS, 1.0, theme.border);
            right -= 12.0;
        }
        right
    }

    // ---- Sidebar ----

    fn paint_sidebar(
        &mut self,
        painter: &mut Painter<'_>,
        area: Rect,
        model: &Model,
    ) -> Option<Rect> {
        let theme = painter.theme;
        painter.fill(area, 0.0, theme.sidebar);
        painter.hit(area, Action::FocusList);
        painter.hit(
            Rect::new(area.x0, area.y0, area.x1, BAR_HEIGHT),
            Action::GrabWindow,
        );
        let middle = BAR_HEIGHT / 2.0;
        painter.icon_button(
            Icon::Sidebar,
            Point::new(area.x1 - 54.0, middle),
            theme.muted,
            Action::ToggleSidebar,
        );
        painter.icon_button(
            Icon::Plus,
            Point::new(area.x1 - 23.0, middle),
            theme.muted,
            Action::NameSession,
        );
        let inner = Rect::new(area.x0 + 10.0, BAR_HEIGHT, area.x1 - 10.0, area.y1);
        let mut y = inner.y0;
        let mut caret = None;
        if let Some(form) = self.form.clone() {
            let (bottom, typed) = self.paint_form(painter, inner, y, model, &form);
            y = bottom;
            caret = typed;
        }
        let frame = Rect::new(inner.x0, y, inner.x1, y + 28.0);
        let typed = self.paint_filter(painter, frame);
        let top = frame.y1 + 8.0;
        let bottom = self.paint_footer(painter, inner, model);
        self.paint_rows(
            painter,
            Rect::new(area.x0, top, area.x1, bottom.max(top)),
            model,
        );
        caret.or(typed)
    }

    fn paint_field(
        &mut self,
        painter: &mut Painter<'_>,
        focus: Focus,
        frame: Rect,
        area: Rect,
        placeholder: &str,
    ) -> Option<Rect> {
        let theme = painter.theme;
        let focused = self.focus == focus;
        painter.fill(frame, RADIUS, theme.raised);
        let (width, ink) = if focused {
            (1.5, theme.accent)
        } else {
            (1.0, theme.border)
        };
        painter.outline(frame, RADIUS, width, ink);
        self.fields.push((focus, area));
        let field = match focus {
            Focus::Filter => &mut self.filter,
            Focus::Form => &mut self.entry,
            _ => &mut self.composer,
        };
        let caret = field.paint(
            painter.scene,
            painter.text,
            &theme,
            area,
            focused,
            placeholder,
        );
        focused.then_some(caret)
    }

    fn paint_filter(&mut self, painter: &mut Painter<'_>, frame: Rect) -> Option<Rect> {
        let theme = painter.theme;
        painter.hit(frame, Action::FocusFilter);
        let area = Rect::new(
            frame.x0 + 28.0,
            frame.y0 + 4.5,
            frame.x1 - 26.0,
            frame.y1 - 4.5,
        );
        let caret = self.paint_field(painter, Focus::Filter, frame, area, "Filter");
        painter.icon(
            Icon::Search,
            Point::new(frame.x0 + 14.0, frame.center().y),
            theme.muted,
        );
        if !self.filter.is_empty() {
            let center = Point::new(frame.x1 - 14.0, frame.center().y);
            painter.icon_button(Icon::Cross, center, theme.muted, Action::ClearFilter);
        }
        caret
    }

    fn paint_form(
        &mut self,
        painter: &mut Painter<'_>,
        inner: Rect,
        top: f64,
        model: &Model,
        form: &Form,
    ) -> (f64, Option<Rect>) {
        let theme = painter.theme;
        let mut y = top + 4.0;
        let (title, placeholder, hint, label, action) = match form {
            Form::Session(computer) => {
                let title = if model.machines.len() > 1 {
                    format!("New session on {}", sidebar::computer_label(computer))
                } else {
                    "New session".to_owned()
                };
                (title, "Name", None, "Create", Action::CreateSession)
            }
            Form::Server => (
                "Connect to a server".to_owned(),
                "vvssh -p 22 me@server",
                Some(
                    "An address or a name from your SSH configuration. The login must work \
                     without a password.",
                ),
                "Connect",
                Action::Connect,
            ),
        };
        painter.label(
            &title,
            Style::plain(TEXT, theme.text).strong(),
            inner.x0 + 2.0,
            y + 9.0,
            inner.width(),
        );
        y += 24.0;
        let frame = Rect::new(inner.x0, y, inner.x1, y + 28.0);
        let area = Rect::new(
            frame.x0 + 10.0,
            frame.y0 + 4.5,
            frame.x1 - 10.0,
            frame.y1 - 4.5,
        );
        let caret = self.paint_field(painter, Focus::Form, frame, area, placeholder);
        y = frame.y1 + 6.0;
        let problem = (self.entry_error.as_deref()).map(|text| (text, theme.danger));
        if let Some((text, ink)) = problem.or(hint.map(|text| (text, theme.muted))) {
            let style = Style::plain(SMALL, ink);
            let shaped = painter
                .text
                .paragraph(text, &[], style, inner.width() - 2.0);
            text::draw(painter.scene, &shaped, inner.x0 + 2.0, y);
            y += f64::from(shaped.height()) + 6.0;
        }
        let busy = *form != Form::Server && model.creating.is_some();
        let main = if busy || self.entry.is_empty() {
            Emphasis::Disabled
        } else {
            Emphasis::Main
        };
        let button = painter.button(label, main, inner.x0, y, action);
        painter.button(
            "Cancel",
            Emphasis::Plain,
            button.x1 + 8.0,
            y,
            Action::DismissForm,
        );
        (y + BUTTON_HEIGHT + 16.0, caret)
    }

    /// Draw the footer, returning where it begins.
    fn paint_footer(&self, painter: &mut Painter<'_>, inner: Rect, model: &Model) -> f64 {
        let theme = painter.theme;
        let middle = inner.y1 - 20.0;
        let (label, ink) = match &model.this_machine().selection {
            Selection::Searching => ("Looking for vvmux…".to_owned(), theme.muted),
            Selection::Missing(_) => ("No usable vvmux".to_owned(), theme.danger),
            Selection::Ready(program) => (format!("vvmux {}", program.version), theme.muted),
        };
        let row = Rect::new(
            inner.x0 - 4.0,
            middle - 13.0,
            inner.x1 - 58.0,
            middle + 13.0,
        );
        if painter.hovers(row) {
            painter.fill(row, RADIUS, theme.hover);
        }
        painter.label(
            &label,
            Style::plain(SMALL, ink),
            inner.x0 + 4.0,
            middle,
            row.width() - 8.0,
        );
        painter.hit(row, Action::Locate);
        painter.icon_button(
            Icon::Refresh,
            Point::new(inner.x1 - 13.0, middle),
            theme.muted,
            Action::Refresh,
        );
        let icon = match self.appearance {
            Appearance::Light => Icon::Sun,
            Appearance::Dark => Icon::Moon,
            Appearance::System => Icon::Display,
        };
        painter.icon_button(
            icon,
            Point::new(inner.x1 - 41.0, middle),
            theme.muted,
            Action::NextAppearance,
        );
        let mut middle = middle;
        for (label, action) in [
            ("Mobile devices…", Action::MobileDevices),
            ("Connect to a server…", Action::NameServer),
        ] {
            middle -= 28.0;
            let row = Rect::new(row.x0, middle - 13.0, inner.x1, middle + 13.0);
            if painter.hovers(row) {
                painter.fill(row, RADIUS, theme.hover);
            }
            let style = Style::plain(SMALL, theme.accent);
            painter.label(label, style, inner.x0 + 4.0, middle, row.width() - 8.0);
            painter.hit(row, action);
        }
        let mut top = middle - 20.0;
        let creating = model
            .creating
            .as_ref()
            .map(|session| format!("Creating {session}…"));
        // The server added last is the one the user is most likely to be waiting for.
        let trouble = model.machines.iter().rev().find_map(sidebar::trouble);
        let stale = trouble.or_else(|| {
            let error = model.this_machine().scan_error.as_ref()?;
            Some(format!("The list may be out of date. {error}"))
        });
        let note = model
            .remark()
            .map(|remark| (remark.to_owned(), theme.warning))
            .or(creating.map(|text| (text, theme.muted)))
            .or(stale.map(|text| (text, theme.warning)));
        if let Some((note, ink)) = note {
            let shaped =
                painter
                    .text
                    .paragraph(&note, &[], Style::plain(SMALL, ink), inner.width() - 8.0);
            // A few lines are enough to say what happened, whatever an error text contains.
            let height = f64::from(shaped.height()).min(68.0);
            top -= height + 8.0;
            let area = Rect::new(inner.x0, top, inner.x1, top + height + 2.0);
            painter.clip(area);
            text::draw(painter.scene, &shaped, inner.x0 + 4.0, top);
            painter.unclip();
            top -= 8.0;
        }
        painter.fill(
            Rect::new(inner.x0, top, inner.x1, top + 1.0),
            0.0,
            theme.border,
        );
        top - 4.0
    }

    fn paint_rows(&mut self, painter: &mut Painter<'_>, area: Rect, model: &Model) {
        let theme = painter.theme;
        self.list_area = area;
        let rows = self.rows(model);
        if rows.is_empty() {
            let text = if !self.filter.is_empty() {
                "No matches"
            } else if model.this_machine().scanned && model.this_machine().is_connected() {
                "No sessions"
            } else {
                ""
            };
            painter.centered(
                text,
                Style::plain(TEXT, theme.muted),
                area.inset(-12.0),
                area.y0 + 20.0,
            );
            return;
        }
        let is_apart =
            |index: usize, row: &Row| index > 0 && matches!(row.level, Level::Computer { .. });
        let mut end = 0.0;
        let tops = rows
            .iter()
            .enumerate()
            .map(|(index, row)| {
                if is_apart(index, row) {
                    end += COMPUTER_GAP;
                }
                end += ROW_HEIGHT;
                end - ROW_HEIGHT
            })
            .collect::<Vec<_>>();
        let height = end + 8.0;
        if std::mem::take(&mut self.reveal_cursor)
            && let Some(cursor) = &self.cursor
            && let Some(index) = rows.iter().position(|row| row.key == *cursor)
        {
            let top = tops[index];
            self.list_scroll = self
                .list_scroll
                .min(top)
                .max(top + ROW_HEIGHT - area.height());
        }
        self.list_scroll = self
            .list_scroll
            .clamp(0.0, (height - area.height()).max(0.0));
        painter.clip(area);
        for (index, (row, top)) in rows.iter().zip(tops).enumerate() {
            let top = area.y0 + top - self.list_scroll;
            if top + ROW_HEIGHT < area.y0 || top - COMPUTER_GAP > area.y1 {
                continue;
            }
            if is_apart(index, row) {
                let line = (top - COMPUTER_GAP / 2.0).floor();
                painter.fill(
                    Rect::new(area.x0 + 10.0, line, area.x1 - 10.0, line + 1.0),
                    0.0,
                    theme.border,
                );
            }
            let frame = Rect::new(area.x0 + 6.0, top, area.x1 - 6.0, top + ROW_HEIGHT - 1.0);
            self.paint_row(painter, frame, row, model);
        }
        painter.unclip();
    }

    fn paint_row(&self, painter: &mut Painter<'_>, frame: Rect, row: &Row, model: &Model) {
        let theme = painter.theme;
        let middle = frame.center().y;
        let chatting = model.chat.as_ref().is_some_and(|chat| {
            Some(&chat.target.session) == row.key.session()
                && row
                    .agent
                    .as_ref()
                    .is_some_and(|agent| agent.pane == chat.target.pane)
        });
        let hovered = painter.hovers(frame);
        if chatting || (row.current && model.chat.is_none()) {
            painter.fill(frame, RADIUS, theme.selected);
        } else if hovered && (row.place.is_some() || matches!(row.level, Level::Computer { .. })) {
            painter.fill(frame, RADIUS, theme.hover);
        }
        let cursor = self.focus == Focus::List && self.cursor.as_ref() == Some(&row.key);
        if cursor {
            painter.outline(frame, RADIUS, 1.5, theme.accent);
        }
        if let Some(action) = Self::activate(row.clone()) {
            painter.hit(frame, action);
        }

        let mut left;
        let mut right = frame.x1 - 8.0;
        let ink = if row.place.is_none() || row.stale {
            theme.muted
        } else {
            theme.text
        };
        let mut style = Style::plain(TEXT, ink);
        match row.level {
            Level::Computer {
                expanded,
                connected,
            } => {
                style = Style::plain(SMALL, theme.muted).strong();
                let icon = if expanded { Icon::Down } else { Icon::Right };
                painter.icon(icon, Point::new(frame.x0 + 11.0, middle), theme.muted);
                left = frame.x0 + 24.0;
                if let RowKey::Computer(computer) = &row.key {
                    let arrow = Rect::new(frame.x0, frame.y0, frame.x0 + 22.0, frame.y1);
                    painter.hit(arrow, Action::ToggleComputer(computer.clone()));
                    let removable = computer.remote().is_some();
                    for (icon, offered, action) in [
                        (
                            Icon::Plus,
                            connected,
                            Action::NameSessionOn(computer.clone()),
                        ),
                        (Icon::Cross, removable, Action::Disconnect(computer.clone())),
                    ] {
                        if offered && (hovered || cursor) {
                            let center = Point::new(right - 7.0, middle);
                            painter.icon_button(icon, center, theme.muted, action);
                            right -= 24.0;
                        }
                    }
                }
            }
            Level::Session { expanded } => {
                style = style.strong();
                let arrow = Rect::new(frame.x0, frame.y0, frame.x0 + 22.0, frame.y1);
                if let Some(expanded) = expanded {
                    let icon = if expanded { Icon::Down } else { Icon::Right };
                    painter.icon(icon, Point::new(frame.x0 + 11.0, middle), theme.muted);
                    if let Some(session) = row.key.session() {
                        painter.hit(arrow, Action::Toggle(session.clone()));
                    }
                }
                left = frame.x0 + 24.0;
            }
            Level::Tab => {
                left = frame.x0 + 24.0;
                if let Some(number) = row.number {
                    let number = number.to_string();
                    let small = Style::plain(SMALL, theme.muted);
                    painter.label_right(&number, small, left + 12.0, middle, 20.0);
                }
                left += 20.0;
            }
            Level::Pane => left = frame.x0 + 58.0,
        }
        if let Some(agent) = &row.agent {
            painter.status(agent.status, Point::new(left + 6.0, middle));
            left += 18.0;
            if agent.readable
                && (hovered || cursor || chatting)
                && let Some(session) = row.key.session()
            {
                let ink = if chatting { theme.accent } else { theme.muted };
                painter.icon_button(
                    Icon::Chat,
                    Point::new(right - 7.0, middle),
                    ink,
                    Action::OpenChat {
                        session: session.clone(),
                        tab: agent.tab,
                        pane: agent.pane,
                    },
                );
                right -= 24.0;
            }
        }
        if row.waiting > 0 {
            let count = row.waiting.to_string();
            let warning = Style::plain(SMALL, theme.warning).strong();
            right -= painter.label_right(&count, warning, right, middle, 40.0) + 10.0;
            painter.status(AgentStatus::Blocked, Point::new(right, middle));
            right -= 12.0;
        }
        let waits = row
            .agent
            .as_ref()
            .is_some_and(|agent| agent.status == AgentStatus::Blocked);
        let broken = matches!(row.level, Level::Computer { .. }) && row.stale;
        let detail_ink = if waits || broken {
            theme.warning
        } else {
            theme.muted
        };
        let detail_style = Style::plain(SMALL, detail_ink);
        let room = (right - left).max(0.0);
        let label_width = painter.text.measure(&row.label, style);
        let detail_width = painter.text.measure(&row.detail, detail_style);
        // The name goes first, but never so far that the detail disappears altogether.
        let reserved = if row.detail.is_empty() {
            0.0
        } else {
            (detail_width + 10.0)
                .min(room * 0.45)
                .min((room - label_width).max(room * 0.3))
        };
        let used = painter.label(&row.label, style, left, middle, room - reserved);
        let rest = room - used - 10.0;
        if rest > 16.0 {
            painter.label_right(&row.detail, detail_style, right, middle, rest);
        }
    }

    // ---- Content ----

    /// Draw what is shown instead of a terminal, returning when to look again.
    fn paint_message(
        &mut self,
        painter: &mut Painter<'_>,
        area: Rect,
        model: &Model,
        now: Instant,
    ) -> Option<Instant> {
        let theme = painter.theme;
        painter.hit(area, Action::FocusList);
        let since = *self.waiting_since.get_or_insert(now);
        let patient = now.duration_since(since) < PATIENCE;
        let mut buttons: Vec<(String, Emphasis, Action)> = Vec::new();
        // A server is enough to work with, and then this computer needs no vvmux.
        let usable = (model.machines.iter()).any(Machine::is_connected);
        let selection = &model.this_machine().selection;
        let blocked = !usable && matches!(model.terminal, Terminal::None(_));
        let (title, body) = match (selection, &model.terminal) {
            (Selection::Searching, _) if blocked && patient => return Some(since + PATIENCE),
            (Selection::Searching, _) if blocked => {
                ("Looking for vvmux…".to_owned(), String::new())
            }
            (Selection::Missing(missing), _) if blocked => {
                buttons.push(("Locate…".into(), Emphasis::Main, Action::Locate));
                buttons.push(("Try again".into(), Emphasis::Plain, Action::Refresh));
                match missing {
                    // The last two happen only elsewhere.
                    Missing::NotFound | Missing::Disconnected(_) | Missing::NoShell => (
                        "vvmux is not installed where gvmux looks".to_owned(),
                        "Install vvmux, or show gvmux where the program is.".to_owned(),
                    ),
                    Missing::Unusable(path) => (
                        "This vvmux cannot be used".to_owned(),
                        format!(
                            "{}\ndoes not answer like a version of vvmux that gvmux supports.",
                            path.display()
                        ),
                    ),
                    Missing::TooOld { path, version } => (
                        format!("vvmux {version} is too old for gvmux"),
                        format!(
                            "{}\nUpdate it, or choose another vvmux. Your sessions are not affected.",
                            path.display()
                        ),
                    ),
                }
            }
            (_, Terminal::None(reason)) => {
                self.waiting_since = None;
                let last = model
                    .last_session
                    .as_ref()
                    .filter(|session| model.sessions.contains_key(*session));
                if let Some(session) = last {
                    let action = Action::Open {
                        session: session.clone(),
                        place: Place::Current,
                    };
                    buttons.push((format!("Open {session}"), Emphasis::Main, action));
                }
                let main = if last.is_none() && model.sessions.is_empty() {
                    Emphasis::Main
                } else {
                    Emphasis::Plain
                };
                buttons.push(("New session".into(), main, Action::NameSession));
                let title = if !model.machines.iter().any(|machine| machine.scanned) {
                    "Looking for sessions…"
                } else if model.sessions.is_empty() {
                    "No sessions are running"
                } else {
                    "No session is open"
                };
                let body = reason.clone().unwrap_or_else(|| {
                    if model.sessions.is_empty() {
                        "A session keeps its programs running after this window is closed."
                    } else {
                        "Choose one in the list. Sessions keep running when they are not open."
                    }
                    .to_owned()
                });
                (title.to_owned(), body)
            }
            _ if patient => return Some(since + PATIENCE),
            _ => {
                buttons.push(("Cancel".into(), Emphasis::Plain, Action::Cancel));
                let session = model.open_session().map(Address::to_string);
                let session = session.unwrap_or_default();
                (format!("Opening {session}…"), String::new())
            }
        };
        let column = (area.width() - 48.0).clamp(1.0, 440.0);
        let text = Rect::from_center_size(area.center(), (column, area.height()));
        let mut y = (area.center().y - 70.0).max(area.y0 + 16.0);
        y += painter.centered(&title, Style::plain(17.0, theme.text).strong(), text, y) + 8.0;
        if !body.is_empty() {
            y += painter.centered(&body, Style::plain(TEXT, theme.muted), text, y);
        }
        y += 18.0;
        let total = buttons
            .iter()
            .map(|(label, ..)| painter.button_width(label) + 8.0)
            .sum::<f64>()
            - 8.0;
        let mut x = area.center().x - total / 2.0;
        for (label, emphasis, action) in buttons {
            x = painter.button(&label, emphasis, x, y, action).x1 + 8.0;
        }
        None
    }

    fn paint_chat(&mut self, painter: &mut Painter<'_>, area: Rect, model: &Model) -> Option<Rect> {
        let open = model.chat.as_ref()?;
        let theme = painter.theme;
        let width = (area.width() - 2.0 * conversation::MARGIN).clamp(1.0, conversation::MAX_WIDTH);
        let left = area.x0 + (area.width() - width) / 2.0;
        let column = Rect::new(left, area.y0, left + width, area.y1);

        let items = match &open.view {
            chat::View::Open { items, earlier } => Some((items, *earlier)),
            chat::View::Looking => {
                painter.centered(
                    "Looking for the conversation…",
                    Style::plain(TEXT, theme.muted),
                    column,
                    area.center().y - 30.0,
                );
                None
            }
            chat::View::Absent(absent) => {
                let codex = open.agent.as_ref().is_some_and(|(kind, _)| kind == "codex");
                let (title, body) = explain(absent, codex);
                let mut y = area.center().y - 80.0;
                y += painter.centered(title, Style::plain(15.0, theme.text).strong(), column, y)
                    + 6.0;
                let text =
                    Rect::from_center_size(column.center(), (column.width().min(440.0), 1.0));
                y += painter.centered(body, Style::plain(TEXT, theme.muted), text, y) + 16.0;
                let label = "Open terminal";
                let x = area.center().x - painter.button_width(label) / 2.0;
                painter.button(label, Emphasis::Main, x, y, Action::OpenChatTerminal);
                None
            }
        };
        let (items, earlier) = items?;

        // The composer grows upwards from the bottom edge.
        let send = painter.button_width("Send");
        let field_width = (width - 24.0 - send - 10.0).max(40.0);
        let field_height = self.composer.height(painter.text, field_width);
        let frame = Rect::new(
            column.x0,
            area.y1 - 16.0 - field_height - 20.0,
            column.x1,
            area.y1 - 16.0,
        );
        painter.hit(frame, Action::FocusComposer);
        let field = Rect::new(
            frame.x0 + 12.0,
            frame.y0 + 10.0,
            frame.x0 + 12.0 + field_width,
            frame.y1 - 10.0,
        );
        let agent = agent_name(model, &open.target);
        let placeholder = format!("Message {agent}");
        let caret = self.paint_field(painter, Focus::Composer, frame, field, &placeholder);
        let readiness = open.readiness();
        let emphasis = if readiness == Readiness::Ready && !self.composer.is_empty() {
            Emphasis::Main
        } else {
            Emphasis::Disabled
        };
        painter.button(
            "Send",
            emphasis,
            frame.x1 - send - 7.0,
            frame.y1 - BUTTON_HEIGHT - 7.0,
            Action::Send,
        );

        let note = open
            .problem
            .clone()
            .map(|text| (text, theme.danger))
            .or(match readiness {
                Readiness::Ready => None,
                Readiness::Sending => Some(("Sending…".to_owned(), theme.muted)),
                Readiness::Working => Some((
                    format!("{agent} is working. You can send this when it is done."),
                    theme.muted,
                )),
                Readiness::Blocked => Some((
                    format!("{agent} is waiting for a decision that only the terminal can answer."),
                    theme.warning,
                )),
                Readiness::Unknown => Some((
                    format!("It is not clear what {agent} is doing, so nothing can be sent."),
                    theme.muted,
                )),
            });
        let mut bottom = frame.y0 - 10.0;
        if let Some((note, ink)) = note {
            let answer = readiness == Readiness::Blocked;
            let button = if answer {
                painter.button_width("Open terminal") + 10.0
            } else {
                0.0
            };
            let shaped =
                painter
                    .text
                    .paragraph(&note, &[], Style::plain(SMALL, ink), width - button - 4.0);
            let height = f64::from(shaped.height()).max(if answer { BUTTON_HEIGHT } else { 0.0 });
            bottom -= height;
            let y = bottom + (height - f64::from(shaped.height())) / 2.0;
            text::draw(painter.scene, &shaped, column.x0 + 2.0, y);
            if answer {
                painter.button(
                    "Open terminal",
                    Emphasis::Main,
                    column.x1 - button + 10.0,
                    bottom,
                    Action::OpenChatTerminal,
                );
            }
            bottom -= 10.0;
        }
        self.chat_area = Rect::new(area.x0, area.y0, area.x1, bottom.max(area.y0 + 1.0));
        self.conversation
            .paint(painter, self.chat_area, items, earlier);
        caret
    }
}

/// How strongly a note in the bar is worded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tone {
    Calm,
    Warning,
}

impl Tone {
    fn ink(self, theme: Theme) -> text::Ink {
        match self {
            Self::Calm => theme.muted,
            Self::Warning => theme.warning,
        }
    }
}

/// Where the user is, from the outside in, and what to know about it.
fn heading(model: &Model) -> (Vec<String>, Option<(String, Tone)>) {
    if let Some(chat) = &model.chat {
        let status = chat.agent.as_ref().map(|(_, status)| {
            let tone = if *status == AgentStatus::Blocked {
                Tone::Warning
            } else {
                Tone::Calm
            };
            (sidebar::status_text(*status).to_owned(), tone)
        });
        let agent = agent_name(model, &chat.target);
        let mut parts = path(&chat.target.session);
        parts.push(agent);
        return (parts, status);
    }
    let Some(session) = model.open_session() else {
        return (vec!["gvmux".to_owned()], None);
    };
    let mut parts = path(session);
    if !matches!(model.terminal, Terminal::Live(_)) {
        return (parts, Some(("Opening…".to_owned(), Tone::Calm)));
    }
    let Some((session, tab, pane)) = model.focused() else {
        return (parts, None);
    };
    let tabs = session.layout.iter().flat_map(|layout| &layout.tabs);
    let mut note = None;
    if let Some((index, tab)) = tabs.enumerate().find(|(_, other)| other.id == tab) {
        let label = sidebar::tab_label(tab, index);
        let inner = sidebar::pane_label(pane);
        let several = tab.panes.len() > 1 && inner != label;
        parts.push(label);
        if several {
            parts.push(inner);
        }
        if tab.sync_input {
            let text = "Typing goes to every pane of this tab".to_owned();
            note = Some((text, Tone::Warning));
        }
    }
    if note.is_none() && session.stale {
        note = Some(("Not up to date".to_owned(), Tone::Calm));
    }
    (parts, note)
}

/// A session with its computer, unless that is this one.
fn path(address: &Address) -> Vec<String> {
    let computer = address.computer.remote().map(Remote::label);
    computer
        .into_iter()
        .chain([address.session.clone()])
        .collect()
}

/// What to call the agent of a chat.
fn agent_name(model: &Model, target: &Target) -> String {
    model
        .pane(target)
        .and_then(|(_, pane)| sidebar::agent_label(pane))
        .unwrap_or_else(|| "the agent".to_owned())
}

fn explain(absent: &Absent, codex: bool) -> (&'static str, &'static str) {
    match absent {
        Absent::NoAgent => (
            "No agent here",
            "The agent in this pane has ended, or is not recognized any more.",
        ),
        Absent::Unsupported => (
            "This agent has no chat view",
            "gvmux can show conversations with Claude and Codex.",
        ),
        // Codex runs hooks in a server that all its windows share, which cannot know their panes.
        Absent::NotReported if codex => (
            "Codex has not said which conversation it is having",
            "Its shared background server cannot tell vvmux. Quit Codex and start it with \
             “codex --no-daemon”. It also needs its vvmux plugin, with the hook trusted in Codex.",
        ),
        Absent::NotReported => (
            "The agent has not said which conversation it is having",
            "vvmux learns this from the agent's integration. Set it up in vvmux, then start the \
             agent again.",
        ),
        Absent::NotFound => (
            "Nothing to read yet",
            "The conversation appears here once the agent has saved it.",
        ),
        Absent::Unreadable => (
            "This conversation cannot be read",
            "Its file is not where the agent keeps conversations, or belongs to someone else.",
        ),
        Absent::SessionGone => (
            "This session has ended",
            "Another session may be using its name by now.",
        ),
    }
}

#[cfg(test)]
mod tests;
