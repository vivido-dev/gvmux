use super::*;
use crate::model::Effect;

const SIZE: Size = Size::new(1000.0, 640.0);

struct Desk {
    ui: Interface,
    model: Model,
    now: Instant,
    frame: Frame,
}

impl Desk {
    fn new(model: Model) -> Self {
        let mut ui = Interface::new();
        let now = Instant::now();
        let frame = ui.paint(&mut Scene::new(), &model, SIZE, now);
        Self {
            ui,
            model,
            now,
            frame,
        }
    }

    fn draw(&mut self) {
        self.frame = self
            .ui
            .paint(&mut Scene::new(), &self.model, SIZE, self.now);
    }

    /// Press the topmost area with this action, as a pointer would.
    fn click(&mut self, wanted: impl Fn(&Action) -> bool) -> Option<Request> {
        self.draw();
        let hits = self.ui.hits.clone();
        let area = hits
            .iter()
            .rev()
            .find(|hit| wanted(&hit.action))
            .map(|hit| hit.area)
            .expect("nothing like this can be pressed");
        self.ui.point(Some(area.center()), SIZE.width);
        self.draw();
        let request = self.ui.press(1, &mut self.model, self.now);
        self.ui.release();
        self.draw();
        request
    }

    fn offers(&mut self, wanted: impl Fn(&Action) -> bool) -> bool {
        self.draw();
        self.ui.hits.iter().any(|hit| wanted(&hit.action))
    }

    fn press(&mut self, key: NamedKey) -> Option<Request> {
        self.strike(&Key::Named(key), None, ModifiersState::empty())
    }

    fn strike(
        &mut self,
        key: &Key,
        typed: Option<&str>,
        modifiers: ModifiersState,
    ) -> Option<Request> {
        let action = self.ui.key(key, typed, modifiers, &self.model)?;
        self.ui.act(action, &mut self.model, self.now)
    }

    fn write(&mut self, text: &str) {
        for character in text.chars() {
            let text = character.to_string();
            self.strike(
                &Key::Character(text.as_str().into()),
                Some(&text),
                ModifiersState::empty(),
            );
        }
    }
}

#[test]
fn a_click_on_a_pane_opens_exactly_that_pane() {
    let mut desk = Desk::new(sample::closed());
    desk.model.take_effects();
    let place = Place::Pane { tab: 2, pane: 3 };
    desk.click(|action| matches!(action, Action::Open { session, place: to } if session == "api" && *to == place));
    let Terminal::Preparing(journey) = &desk.model.terminal else {
        panic!("{:?}", desk.model.terminal);
    };
    assert_eq!((journey.session.as_str(), journey.place), ("api", place));
}

#[test]
fn browsing_filtering_and_folding_ask_nothing_of_any_session() {
    let mut desk = Desk::new(sample::closed());
    desk.model.take_effects();
    desk.click(|action| *action == Action::Toggle("api".into()));
    desk.click(|action| *action == Action::Toggle("api".into()));
    desk.click(|action| *action == Action::FocusFilter);
    desk.write("codex");
    desk.press(NamedKey::ArrowDown);
    desk.press(NamedKey::ArrowUp);
    desk.draw();
    assert!(desk.model.take_effects().is_empty());
    assert_eq!(desk.model.terminal, Terminal::None(None));
    // Enter then goes to the row that the arrows reached.
    desk.press(NamedKey::ArrowDown);
    desk.press(NamedKey::Enter);
    assert_eq!(desk.model.open_session(), Some("docs"));
}

#[test]
fn unusable_sessions_cannot_be_opened() {
    let mut desk = Desk::new(sample::closed());
    for name in ["old", "stuck"] {
        assert!(
            !desk
                .offers(|action| matches!(action, Action::Open { session, .. } if session == name))
        );
    }
}

#[test]
fn an_agent_is_read_without_opening_its_terminal() {
    let mut desk = Desk::new(sample::closed());
    desk.model.take_effects();
    // The button appears while the pointer is over the row.
    let row = |action: &Action| matches!(action, Action::Open { session, place: Place::Tab(1) } if session == "docs");
    let area = desk
        .ui
        .hits
        .iter()
        .find(|hit| row(&hit.action))
        .unwrap()
        .area;
    desk.ui.point(Some(area.center()), SIZE.width);
    desk.click(|action| matches!(action, Action::OpenChat { .. }));
    assert!(matches!(
        desk.model.take_effects().as_slice(),
        [Effect::OpenChat { .. }]
    ));
    assert_eq!(desk.model.terminal, Terminal::None(None));
    assert_eq!(desk.ui.focus, Focus::Composer);
}

#[test]
fn a_new_session_is_named_checked_and_created_once() {
    let mut desk = Desk::new(sample::closed());
    desk.model.take_effects();
    desk.strike(
        &Key::Character("n".into()),
        Some("n"),
        ModifiersState::SUPER,
    );
    assert_eq!(desk.ui.name.text(), "main");
    // The suggestion is selected, so typing replaces it.
    desk.write("api");
    desk.press(NamedKey::Enter);
    assert!(desk.ui.name_error.is_some());
    assert!(desk.model.take_effects().is_empty());
    desk.write("-2");
    assert!(desk.ui.name_error.is_none());
    desk.press(NamedKey::Enter);
    let effects = desk.model.take_effects();
    assert!(matches!(effects.as_slice(), [Effect::Create { session, .. }] if session == "api-2"));
    assert!(!desk.ui.naming);
}

fn chatting(status: AgentStatus) -> Desk {
    let mut model = sample::model();
    let view = chat::View::Open {
        items: sample::conversation(),
        earlier: false,
    };
    sample::chatting(&mut model, status, view);
    let mut desk = Desk::new(model);
    desk.ui.focus = Focus::Composer;
    desk
}

#[test]
fn an_unlinked_codex_gets_advice_that_works_for_codex() {
    let (_, codex) = explain(&Absent::NotReported, true);
    let (_, other) = explain(&Absent::NotReported, false);
    assert!(codex.contains("codex --no-daemon"));
    assert!(!other.contains("daemon"));
}

#[test]
fn enter_sends_only_to_an_agent_that_waits_for_a_prompt() {
    for (status, sends) in [
        (AgentStatus::Idle, true),
        (AgentStatus::Done, true),
        (AgentStatus::Working, false),
        (AgentStatus::Blocked, false),
        (AgentStatus::Unknown, false),
    ] {
        let mut desk = chatting(status);
        desk.write("yes");
        assert_eq!(
            desk.offers(|action| *action == Action::Send),
            sends,
            "{status:?}"
        );
        desk.press(NamedKey::Enter);
        let sent = desk
            .model
            .take_effects()
            .iter()
            .any(|effect| matches!(effect, Effect::Send { .. }));
        assert_eq!(sent, sends, "{status:?}");
        assert_eq!(
            desk.ui.composer.text(),
            "yes",
            "the draft stays until it is accepted"
        );
    }
}

#[test]
fn a_draft_on_its_way_cannot_change_and_goes_once_accepted() {
    let mut desk = chatting(AgentStatus::Idle);
    desk.write("go");
    desk.press(NamedKey::Enter);
    desk.write(" on");
    assert_eq!(desk.ui.composer.text(), "go");
    let target = desk.model.chat.as_ref().unwrap().target.clone();
    desk.ui.clear_draft(&target);
    assert_eq!(desk.ui.composer.text(), "");
}

#[test]
fn each_agent_keeps_its_own_draft() {
    let mut desk = chatting(AgentStatus::Working);
    desk.write("for codex");
    desk.model.open_chat("api", 2, 2);
    desk.draw();
    assert_eq!(desk.ui.composer.text(), "");
    desk.ui.focus = Focus::Composer;
    desk.model.open_chat("docs", 1, 1);
    desk.draw();
    assert_eq!(desk.ui.composer.text(), "for codex");
}

#[test]
fn escape_leads_back_to_the_terminal() {
    let mut desk = Desk::new(sample::model());
    assert!(desk.model.typing_terminal().is_some());
    desk.click(|action| *action == Action::FocusFilter);
    desk.write("x");
    desk.press(NamedKey::Escape);
    assert_eq!(desk.ui.focus, Focus::Filter);
    assert!(desk.ui.filter.is_empty());
    desk.press(NamedKey::Escape);
    assert_eq!(desk.ui.focus, Focus::Terminal);
}

#[test]
fn a_terminal_that_becomes_ready_does_not_interrupt_typing() {
    let mut desk = Desk::new(sample::model());
    desk.click(|action| *action == Action::FocusFilter);
    desk.ui.terminal_ready();
    assert_eq!(desk.ui.focus, Focus::Filter);
    desk.ui.focus = Focus::List;
    desk.ui.terminal_ready();
    assert_eq!(desk.ui.focus, Focus::Terminal);
}

#[test]
fn the_terminal_keeps_clear_of_everything_that_can_be_pressed() {
    let mut desk = Desk::new(sample::model());
    desk.draw();
    let terminal = desk.frame.terminal;
    for hit in &desk.ui.hits {
        // The sidebar's edge reaches under the terminal on purpose.
        if hit.action != Action::GrabSidebar {
            assert!(hit.area.intersect(terminal).is_zero_area(), "{hit:?}");
        }
    }
    assert!(terminal.width() >= MIN_CONTENT);
}

#[test]
fn the_sidebar_can_be_resized_within_limits() {
    let mut desk = Desk::new(sample::model());
    desk.ui
        .point(Some(Point::new(SIDEBAR_WIDTH, 300.0)), SIZE.width);
    assert_eq!(desk.ui.pointer(), Pointer::Resize);
    desk.ui.press(1, &mut desk.model, desk.now);
    for (x, width) in [
        (300.0, 300.0),
        (5.0, SIDEBAR_WIDTHS.0),
        (900.0, SIDEBAR_WIDTHS.1),
    ] {
        desk.ui.point(Some(Point::new(x, 300.0)), SIZE.width);
        assert!((desk.ui.sidebar_width - width).abs() < 0.01);
    }
    desk.ui.release();
}

#[test]
fn every_state_can_be_drawn_in_a_tiny_window() {
    for model in [
        sample::starting(),
        sample::empty(),
        sample::closed(),
        sample::model(),
    ] {
        let mut ui = Interface::new();
        let now = Instant::now();
        for size in [Size::new(1.0, 1.0), Size::new(300.0, 120.0)] {
            ui.paint(&mut Scene::new(), &model, size, now);
            ui.paint(&mut Scene::new(), &model, size, now + PATIENCE);
        }
    }
    let mut desk = chatting(AgentStatus::Blocked);
    for size in [Size::new(1.0, 1.0), Size::new(300.0, 120.0)] {
        desk.ui
            .paint(&mut Scene::new(), &desk.model, size, desk.now);
    }
}
