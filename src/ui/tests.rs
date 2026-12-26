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
    desk.click(|action| matches!(action, Action::Open { session, place: to } if *session == sample::here("api") && *to == place));
    let Terminal::Preparing(journey) = &desk.model.terminal else {
        panic!("{:?}", desk.model.terminal);
    };
    assert_eq!(
        (&journey.session, journey.place),
        (&sample::here("api"), place)
    );
}

#[test]
fn browsing_filtering_and_folding_ask_nothing_of_any_session() {
    let mut desk = Desk::new(sample::closed());
    desk.model.take_effects();
    desk.click(|action| *action == Action::Toggle(sample::here("api")));
    desk.click(|action| *action == Action::Toggle(sample::here("api")));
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
    assert_eq!(desk.model.open_session(), Some(&sample::here("docs")));
}

#[test]
fn unusable_sessions_cannot_be_opened() {
    let mut desk = Desk::new(sample::closed());
    for name in ["old", "stuck"] {
        assert!(
            !desk
                .offers(|action| matches!(action, Action::Open { session, .. } if *session == sample::here(name)))
        );
    }
}

#[test]
fn an_agent_is_read_without_opening_its_terminal() {
    let mut desk = Desk::new(sample::closed());
    desk.model.take_effects();
    // The button appears while the pointer is over the row.
    let row = |action: &Action| matches!(action, Action::Open { session, place: Place::Tab(1) } if *session == sample::here("docs"));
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
    assert_eq!(desk.ui.entry.text(), "main");
    // The suggestion is selected, so typing replaces it.
    desk.write("api");
    desk.press(NamedKey::Enter);
    assert!(desk.ui.entry_error.is_some());
    assert!(desk.model.take_effects().is_empty());
    desk.write("-2");
    assert!(desk.ui.entry_error.is_none());
    desk.press(NamedKey::Enter);
    let effects = desk.model.take_effects();
    assert!(
        matches!(effects.as_slice(), [Effect::Create { session, .. }] if *session == sample::here("api-2"))
    );
    assert!(desk.ui.form.is_none());
}

#[test]
fn a_server_is_added_by_what_one_would_type_into_a_terminal() {
    let mut desk = Desk::new(sample::closed());
    desk.model.take_effects();
    desk.click(|action| *action == Action::NameServer);
    assert!(desk.ui.entry.is_empty());
    desk.write("ssh -A build");
    desk.press(NamedKey::Enter);
    assert!(desk.ui.entry_error.as_ref().unwrap().contains("-A"));
    assert!(desk.model.take_effects().is_empty());

    desk.ui.act(Action::NameServer, &mut desk.model, desk.now);
    let model = &desk.model;
    desk.ui.paste(model, "vvssh -p 2222 me@build\n");
    assert_eq!(desk.press(NamedKey::Enter), Some(Request::Remember));
    assert!(desk.ui.form.is_none());
    let effects = desk.model.take_effects();
    assert!(
        matches!(effects.as_slice(), [Effect::Locate { computer: Computer::Remote(remote), .. }]
            if remote.to_string() == "vvssh -p 2222 me@build"),
        "{effects:?}"
    );
    // The sessions here can be used all the while.
    assert!(desk.offers(
        |action| matches!(action, Action::Open { session, .. } if *session == sample::here("api"))
    ));
}

#[test]
fn a_new_session_goes_to_the_server_it_was_asked_for() {
    let mut desk = Desk::new(sample::networked());
    desk.model.take_effects();
    let build = desk.model.machines[1].computer.clone();
    let over = |desk: &mut Desk, computer: &Computer| {
        let wanted = Action::ToggleComputer(computer.clone());
        desk.draw();
        let hits = &desk.ui.hits;
        let area = hits.iter().find(|hit| hit.action == wanted).unwrap().area;
        desk.ui.point(Some(area.center()), SIZE.width);
    };
    over(&mut desk, &build);
    desk.click(|action| *action == Action::NameSessionOn(build.clone()));
    // “api” is in use there and “main” is free on both, so the computer has to be remembered.
    assert_eq!(desk.ui.entry.text(), "main");
    desk.press(NamedKey::Enter);
    let effects = desk.model.take_effects();
    assert!(
        matches!(effects.as_slice(), [Effect::Create { session, .. }]
            if *session == Address::new(build.clone(), "main")),
        "{effects:?}"
    );

    over(&mut desk, &build);
    let request = desk.click(|action| *action == Action::Disconnect(build.clone()));
    assert_eq!(request, Some(Request::Remember));
    assert!(desk.model.machine(&build).is_none());
    // This computer cannot be removed.
    over(&mut desk, &Computer::This);
    assert!(!desk.offers(|action| *action == Action::Disconnect(Computer::This)));
}

#[test]
fn servers_are_set_apart_from_what_is_above_them() {
    let mut desk = Desk::new(sample::networked());
    // Without its tabs, everything fits into the window.
    desk.model.toggle(&sample::here("api"));
    desk.draw();
    let computers = (desk.model.machines.iter())
        .map(|machine| machine.computer.clone())
        .collect::<Vec<_>>();
    // Pressing the name of one that cannot be used tries it again instead of folding it.
    let top = |desk: &Desk, computer: &Computer| {
        let names = [
            Action::ToggleComputer(computer.clone()),
            Action::Reconnect(computer.clone()),
        ];
        let hits = desk.ui.hits.iter();
        hits.filter(|hit| names.contains(&hit.action))
            .map(|hit| hit.area.y0)
            .next()
            .unwrap()
    };
    let list = desk.ui.list_area;
    let rows = desk.ui.rows(&desk.model);
    for (gaps, computer) in computers.iter().enumerate() {
        let key = RowKey::Computer(computer.clone());
        let above = rows.iter().position(|row| row.key == key).unwrap();
        let expected = list.y0 + above as f64 * ROW_HEIGHT + gaps as f64 * COMPUTER_GAP;
        let top = top(&desk, computer);
        assert!((top - expected).abs() < 0.5, "{top} instead of {expected}");
        if gaps > 0 {
            let line = Point::new(list.center().x, top - COMPUTER_GAP / 2.0);
            let under = desk.ui.hit(line).map(|hit| &hit.action);
            assert_eq!(under, Some(&Action::FocusList), "only the background");
        }
    }

    // The keyboard still reaches the end of a list that does not fit.
    let small = Size::new(SIZE.width, 330.0);
    desk.ui.act(Action::FocusList, &mut desk.model, desk.now);
    for _ in 0..20 {
        desk.press(NamedKey::ArrowDown);
    }
    let last = computers.last().unwrap();
    assert_eq!(desk.ui.cursor, Some(RowKey::Computer(last.clone())));
    desk.ui.reveal_cursor = true;
    desk.ui
        .paint(&mut Scene::new(), &desk.model, small, desk.now);
    let (list, top) = (desk.ui.list_area, top(&desk, last));
    assert!(desk.ui.list_scroll > 0.0, "it has to be scrolled");
    assert!(top >= list.y0 && top + ROW_HEIGHT <= list.y1 + 1.0);
}

#[test]
fn a_server_without_a_usable_program_can_be_corrected_and_tried_again() {
    let mut desk = Desk::new(sample::networked());
    desk.model.toggle(&sample::here("api"));
    desk.model.take_effects();
    let attic = desk.model.machines[2].computer.clone();
    assert!(!desk.offers(|action| *action == Action::NameSessionOn(attic.clone())));
    desk.click(|action| *action == Action::Reconnect(attic.clone()));
    assert!(matches!(
        desk.model.take_effects().as_slice(),
        [Effect::Locate { computer, .. }] if *computer == attic
    ));

    // Its address is there again, so that only the path has to be added.
    let mut desk = Desk::new(sample::networked());
    desk.click(|action| *action == Action::NameServer);
    assert_eq!(desk.ui.entry.text(), "vvssh attic");
}

#[test]
fn the_list_is_browsed_across_computers_with_the_keyboard() {
    let mut desk = Desk::new(sample::networked());
    desk.model.take_effects();
    let build = desk.model.machines[1].computer.clone();
    let there = Address::new(build.clone(), "api");
    desk.ui.act(Action::FocusList, &mut desk.model, desk.now);
    assert_eq!(
        desk.ui.cursor,
        Some(RowKey::Place(there.clone(), Place::Tab(1)))
    );
    desk.press(NamedKey::ArrowLeft);
    assert_eq!(desk.ui.cursor, Some(RowKey::Session(there.clone())));
    desk.press(NamedKey::ArrowLeft);
    desk.press(NamedKey::ArrowLeft);
    assert_eq!(desk.ui.cursor, Some(RowKey::Computer(build.clone())));
    desk.press(NamedKey::ArrowLeft);
    assert!(!desk.model.machine(&build).unwrap().expanded);
    desk.press(NamedKey::ArrowRight);
    assert!(desk.model.machine(&build).unwrap().expanded);
    assert!(
        desk.model.take_effects().is_empty(),
        "nothing was asked of anybody"
    );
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
    desk.model.open_chat(&sample::here("api"), 2, 2);
    desk.draw();
    assert_eq!(desk.ui.composer.text(), "");
    desk.ui.focus = Focus::Composer;
    desk.model.open_chat(&sample::here("docs"), 1, 1);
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
fn the_colors_go_around_and_follow_the_system_only_when_asked_to() {
    let mut desk = Desk::new(sample::model());
    let focus = desk.ui.focus;
    assert_eq!(desk.ui.appearance, Appearance::System);
    for (appearance, on_dark, on_light) in [
        (Appearance::Light, Theme::LIGHT, Theme::LIGHT),
        (Appearance::Dark, Theme::DARK, Theme::DARK),
        (Appearance::System, Theme::DARK, Theme::LIGHT),
    ] {
        let request = desk.click(|action| *action == Action::NextAppearance);
        assert_eq!(request, Some(Request::Appear(appearance)));
        for (dark, theme) in [(false, on_light), (true, on_dark)] {
            desk.ui.dark = dark;
            assert_eq!(desk.ui.theme(), theme, "{appearance:?}");
        }
    }
    assert_eq!(desk.ui.focus, focus, "typing goes on where it was");
}

#[test]
fn every_state_can_be_drawn_in_a_tiny_window() {
    for model in [
        sample::starting(),
        sample::empty(),
        sample::closed(),
        sample::model(),
        sample::networked(),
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
