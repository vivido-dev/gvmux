use super::*;
use crate::client::process::RunError;
use crate::client::wire::{Agent, Listed, Tab};

fn here(name: &str) -> Address {
    Address::new(Computer::This, name)
}

/// A model with a program selected, driven by a clock that only moves when told to.
struct Desk {
    model: Model,
    now: Instant,
    effects: Vec<Effect>,
}

impl Desk {
    fn new() -> Self {
        let now = Instant::now();
        let mut desk = Self {
            model: Model::new(None, now),
            now,
            effects: Vec::new(),
        };
        let ticket = match desk.take().as_slice() {
            [
                Effect::Locate {
                    ticket,
                    computer: Computer::This,
                    chosen: None,
                },
            ] => *ticket,
            other => panic!("unexpected start: {other:?}"),
        };
        desk.tell(Message::Located(ticket, Ok(program())));
        desk
    }

    /// Everything started since the last call.
    fn take(&mut self) -> Vec<Effect> {
        self.effects.extend(self.model.take_effects());
        std::mem::take(&mut self.effects)
    }

    fn tell(&mut self, message: Message) {
        self.model.handle(message, self.now);
    }

    fn wait(&mut self, duration: Duration) {
        self.now += duration;
        self.model.tick(self.now);
    }

    /// Answer the pending scan with these `(name, nonce)` sessions.
    fn list(&mut self, sessions: &[(&str, &str)]) {
        let ticket = self
            .take()
            .iter()
            .rev()
            .find_map(|effect| match effect {
                Effect::Scan(ticket, _) => Some(*ticket),
                _ => None,
            })
            .expect("a scan is pending");
        let sessions = sessions
            .iter()
            .map(|(name, nonce)| Listed {
                name: (*name).into(),
                nonce: (*nonce).into(),
                vvmx: Some(31),
                responsive: true,
            })
            .collect();
        let inventory = Inventory {
            client_vvmx: Some(31),
            sessions,
        };
        self.tell(Message::Scanned(ticket, Ok(inventory)));
        self.model.tick(self.now);
    }

    /// Answer every pending read of `name` with `layout`.
    fn answer_reads(&mut self, name: &str, layout: &Layout) -> usize {
        let effects = self.take();
        let mut answered = 0;
        for effect in effects {
            match effect {
                Effect::Read { ticket, session } if session == here(name) => {
                    self.tell(Message::Read(ticket, session, Ok(layout.clone())));
                    answered += 1;
                }
                other => self.effects.push(other),
            }
        }
        answered
    }

    /// Open `name` as far as a live terminal, returning the terminal's ticket.
    fn settle(&mut self, name: &str, layout: &Layout) -> Ticket {
        self.answer_reads(name, layout);
        let ticket = self.attached(name, &layout.instance);
        self.tell(Message::TerminalReady(ticket));
        assert_eq!(
            self.model.typing_terminal(),
            None,
            "typing waits for the place"
        );
        self.answer_reads(name, layout);
        ticket
    }

    /// The ticket of the terminal just started, checking where it attaches.
    fn attached(&mut self, name: &str, instance: &str) -> Ticket {
        self.take()
            .into_iter()
            .find_map(|effect| match effect {
                Effect::Attach {
                    ticket,
                    session,
                    instance: to,
                } => {
                    assert_eq!((&session, to.as_str()), (&here(name), instance));
                    Some(ticket)
                }
                _ => None,
            })
            .expect("a terminal was started")
    }
}

fn program() -> Program {
    Program {
        computer: Computer::This,
        path: "/bin/vvmux".into(),
        version: "0.5.7".into(),
        vvssh: None,
        environment: BTreeMap::new(),
    }
}

/// Two tabs, numbered the same in every session. The second one has two panes.
fn layout(instance: &str, revision: u64, active: u64) -> Layout {
    let pane = |id| Pane {
        id,
        ..Pane::default()
    };
    let tab = |id, panes| Tab {
        id,
        name: None,
        focused_pane: Some(id),
        sync_input: false,
        panes,
    };
    Layout {
        instance: instance.into(),
        revision,
        active_tab: Some(active),
        tabs: vec![tab(1, vec![pane(1)]), tab(2, vec![pane(2), pane(3)])],
    }
}

fn update(status: AgentStatus) -> chat::Update {
    chat::Update {
        agent: Some(("claude".into(), status)),
        view: chat::View::Open {
            items: Vec::new(),
            earlier: false,
        },
    }
}

fn is_close(effect: &Effect) -> bool {
    matches!(effect, Effect::CloseTerminal(_))
}

#[test]
fn opening_verifies_attaches_moves_and_only_then_allows_typing() {
    let mut desk = Desk::new();
    desk.list(&[("api", "a")]);
    desk.answer_reads("api", &layout("i", 4, 1));

    desk.model.open(&here("api"), Place::Tab(2), desk.now);
    assert_eq!(desk.model.typing_terminal(), None);
    desk.answer_reads("api", &layout("i", 4, 1));
    let ticket = desk.attached("api", "i");
    assert_eq!(desk.model.visible_terminal(), None);
    desk.tell(Message::TerminalReady(ticket));
    // Attaching resized the session, so its revision moved on.
    assert_eq!(desk.answer_reads("api", &layout("i", 9, 1)), 1);
    let effects = desk.take();
    assert!(
        effects.iter().any(|effect| matches!(
            effect,
            Effect::Go { revision: 9, place: Place::Tab(2), instance, .. } if instance == "i"
        )),
        "{effects:?}"
    );
    assert_eq!(desk.model.typing_terminal(), None);
    desk.tell(Message::Went(ticket, Ok(())));
    assert_eq!(desk.model.typing_terminal(), Some(ticket));
    assert!(desk.take().contains(&Effect::FocusTerminal));
}

#[test]
fn switching_keeps_the_old_terminal_until_the_new_target_is_verified() {
    let mut desk = Desk::new();
    desk.list(&[("api", "a"), ("docs", "d")]);
    desk.answer_reads("api", &layout("i", 1, 1));
    desk.answer_reads("docs", &layout("j", 1, 1));
    desk.model.open(&here("api"), Place::Current, desk.now);
    let first = desk.settle("api", &layout("i", 1, 1));
    assert_eq!(desk.model.typing_terminal(), Some(first));

    desk.model.open(&here("docs"), Place::Tab(1), desk.now);
    assert_eq!(desk.model.visible_terminal(), Some(first));
    assert_eq!(
        desk.model.typing_terminal(),
        None,
        "typing must not reach the old session"
    );
    desk.model.cancel();
    assert_eq!(
        desk.model.typing_terminal(),
        Some(first),
        "cancel returns to it"
    );

    desk.model.open(&here("docs"), Place::Tab(1), desk.now);
    desk.answer_reads("docs", &layout("j", 1, 1));
    let effects = desk.take();
    assert!(!effects.iter().any(is_close));
    assert!(effects.contains(&Effect::KeepTerminal(first)));
    assert_eq!(desk.model.visible_terminal(), None);
    desk.effects = effects;
    let second = desk.attached("docs", "j");
    assert_ne!(second, first);
}

#[test]
fn a_late_answer_for_an_abandoned_trip_is_ignored() {
    let mut desk = Desk::new();
    desk.list(&[("a", "1"), ("b", "2"), ("c", "3")]);
    for name in ["a", "b", "c"] {
        desk.answer_reads(name, &layout(name, 1, 1));
    }
    desk.model.open(&here("a"), Place::Current, desk.now);
    let first = desk.settle("a", &layout("a", 1, 1));

    desk.model.open(&here("b"), Place::Current, desk.now);
    let delayed = desk.take();
    desk.model.open(&here("c"), Place::Current, desk.now);
    for effect in delayed {
        if let Effect::Read { ticket, session } = effect {
            desk.tell(Message::Read(ticket, session, Ok(layout("b", 1, 1))));
        }
    }
    assert_eq!(
        desk.model.visible_terminal(),
        Some(first),
        "b must not take over"
    );
    desk.model.open(&here("c"), Place::Current, desk.now);
    desk.answer_reads("c", &layout("c", 1, 1));
    desk.attached("c", "c");
    assert_eq!(desk.model.open_session(), Some(&here("c")));
}

#[test]
fn a_click_on_a_row_of_a_replaced_session_goes_nowhere() {
    let mut desk = Desk::new();
    desk.list(&[("api", "a"), ("docs", "d")]);
    desk.answer_reads("api", &layout("old", 1, 1));
    desk.answer_reads("docs", &layout("j", 1, 1));
    desk.model.open(&here("docs"), Place::Current, desk.now);
    let docs = desk.settle("docs", &layout("j", 1, 1));
    desk.take();

    desk.model
        .open(&here("api"), Place::Pane { tab: 2, pane: 3 }, desk.now);
    // The replacement happens to have a tab and a pane with the same numbers.
    desk.answer_reads("api", &layout("new", 1, 1));
    let effects = desk.take();
    assert!(!effects.iter().any(is_close));
    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::Go { .. } | Effect::Attach { .. }))
    );
    assert_eq!(
        desk.model.typing_terminal(),
        Some(docs),
        "the open session is unaffected"
    );
    assert!(desk.model.remark().unwrap().contains("replaced"));

    // Now that the row shows the new server, the same click is meant for it.
    desk.model
        .open(&here("api"), Place::Pane { tab: 2, pane: 3 }, desk.now);
    desk.answer_reads("api", &layout("new", 1, 1));
    desk.attached("api", "new");
}

#[test]
fn moving_within_the_open_session_reuses_its_terminal() {
    let mut desk = Desk::new();
    desk.list(&[("api", "a")]);
    desk.answer_reads("api", &layout("i", 1, 1));
    desk.model.open(&here("api"), Place::Current, desk.now);
    let ticket = desk.settle("api", &layout("i", 1, 1));
    desk.take();

    desk.model.open(&here("api"), Place::Tab(2), desk.now);
    desk.answer_reads("api", &layout("i", 1, 1));
    let effects = desk.take();
    assert!(!effects.iter().any(is_close));
    let go = effects
        .iter()
        .find_map(|effect| match effect {
            Effect::Go { ticket, .. } => Some(*ticket),
            _ => None,
        })
        .unwrap();
    // Someone else changed the session first. The terminal stays, and the user hears about it.
    desk.tell(Message::Went(go, Err(Failure::Moved.into())));
    assert_eq!(desk.model.typing_terminal(), Some(ticket));
    assert!(desk.model.remark().is_some());
}

/// Two sessions with equal names, instances and numbers, both visited. The one on the server was
/// left last, so its terminal is kept. Returns that terminal and the one on screen.
fn visited() -> (Desk, Address, Address, Ticket, Ticket) {
    let (mut desk, near, far) = networked();
    let kept = desk.enter(&far, &layout("i", 1, 2));
    let shown = desk.enter(&near, &layout("i", 1, 1));
    desk.take();
    (desk, near, far, kept, shown)
}

#[test]
fn going_back_shows_the_kept_terminal_at_once_and_types_once_it_is_there() {
    let (mut desk, near, far, kept, shown) = visited();
    let place = Place::Pane { tab: 2, pane: 3 };
    desk.model.open(&far, place, desk.now);
    assert_eq!(desk.model.visible_terminal(), Some(kept), "without waiting");
    assert_eq!(desk.model.typing_terminal(), None);
    desk.read(&far, &layout("i", 1, 2));
    let effects = desk.take();
    assert!(effects.contains(&Effect::KeepTerminal(shown)));
    assert!(
        !effects
            .iter()
            .any(|effect| is_close(effect) || matches!(effect, Effect::Attach { .. })),
        "{effects:?}"
    );
    let go = effects
        .iter()
        .find_map(|effect| match effect {
            Effect::Go {
                ticket, session, ..
            } if *session == far => Some(*ticket),
            _ => None,
        })
        .unwrap();
    desk.tell(Message::Went(go, Ok(())));
    assert_eq!(desk.model.typing_terminal(), Some(kept));

    // And the same the other way, as often as one likes.
    desk.model.open(&near, Place::Current, desk.now);
    assert_eq!(desk.model.visible_terminal(), Some(shown));
    desk.read(&near, &layout("i", 1, 1));
    assert_eq!(desk.model.typing_terminal(), Some(shown));
}

#[test]
fn a_kept_terminal_is_closed_after_a_while() {
    let (mut desk, near, far, kept, shown) = visited();
    desk.wait(KEEP.checked_sub(Duration::from_secs(1)).unwrap());
    assert!(!desk.take().iter().any(is_close));
    let next = desk.model.tick(desk.now);
    assert!(next <= desk.now + Duration::from_secs(1));
    desk.wait(Duration::from_secs(1));
    let closed = desk.take().into_iter().filter(is_close).collect::<Vec<_>>();
    assert_eq!(closed, [Effect::CloseTerminal(kept)]);
    assert_eq!(desk.model.typing_terminal(), Some(shown));
    assert_eq!(desk.model.open_session(), Some(&near));

    // Then it takes a new one.
    desk.tell(Message::TerminalClosed(kept));
    desk.model.open(&far, Place::Current, desk.now);
    assert_eq!(desk.model.visible_terminal(), Some(shown));
}

#[test]
fn only_a_few_terminals_are_kept() {
    let mut desk = Desk::new();
    let names = ["a", "b", "c", "d", "e"];
    desk.list(&names.map(|name| (name, name)));
    let mut tickets = Vec::new();
    for name in &names[..4] {
        tickets.push(desk.enter(&here(name), &layout(name, 1, 1)));
        assert!(!desk.take().iter().any(is_close));
    }
    desk.model.open(&here("e"), Place::Current, desk.now);
    desk.answer_reads("e", &layout("e", 1, 1));
    let closed = desk.take().into_iter().filter(is_close).collect::<Vec<_>>();
    assert_eq!(
        closed,
        [Effect::CloseTerminal(tickets[0])],
        "the one left first"
    );
}

#[test]
fn a_kept_terminal_that_plays_is_closed_and_no_other() {
    let (mut desk, _, _, kept, shown) = visited();
    desk.tell(Message::TerminalPlays(shown));
    assert!(!desk.take().iter().any(is_close), "that one is on screen");
    desk.tell(Message::TerminalPlays(kept));
    assert_eq!(desk.take(), [Effect::CloseTerminal(kept)]);
    assert_eq!(desk.model.typing_terminal(), Some(shown));
}

#[test]
fn a_kept_terminal_that_ends_is_not_missed() {
    let (mut desk, _, far, kept, shown) = visited();
    desk.tell(Message::TerminalClosed(kept));
    assert_eq!(desk.model.typing_terminal(), Some(shown));
    assert!(desk.model.remark().is_none());
    desk.enter(&far, &layout("i", 1, 2));
}

#[test]
fn a_kept_terminal_that_ends_during_the_way_back_is_replaced() {
    let (mut desk, _, far, kept, _) = visited();
    desk.model
        .open(&far, Place::Pane { tab: 2, pane: 3 }, desk.now);
    desk.read(&far, &layout("i", 1, 2));
    let go = desk
        .take()
        .into_iter()
        .find_map(|effect| match effect {
            Effect::Go { ticket, .. } => Some(ticket),
            _ => None,
        })
        .unwrap();
    desk.tell(Message::TerminalClosed(kept));
    desk.tell(Message::Went(go, Ok(())));
    assert_eq!(
        desk.model.typing_terminal(),
        None,
        "there is no terminal to type into"
    );
    desk.read(&far, &layout("i", 1, 2));
    assert!(
        desk.take()
            .iter()
            .any(|effect| matches!(effect, Effect::Attach { session, .. } if *session == far))
    );
}

#[test]
fn a_terminal_of_a_replaced_server_is_not_shown_again() {
    let mut desk = Desk::new();
    desk.list(&[("api", "a"), ("docs", "d")]);
    desk.answer_reads("api", &layout("old", 1, 1));
    let kept = desk.enter(&here("api"), &layout("old", 1, 1));
    let shown = desk.enter(&here("docs"), &layout("j", 1, 1));
    desk.tell(Message::Read(900, here("api"), Ok(layout("new", 1, 1))));
    desk.take();
    desk.model.open(&here("api"), Place::Current, desk.now);
    assert_eq!(desk.model.visible_terminal(), Some(shown));
    desk.answer_reads("api", &layout("new", 1, 1));
    let effects = desk.take();
    assert!(effects.contains(&Effect::CloseTerminal(kept)));
    desk.effects = effects;
    assert_ne!(desk.attached("api", "new"), kept);
}

#[test]
fn equal_instances_on_two_computers_do_not_share_a_terminal() {
    let (mut desk, near, far) = networked();
    let first = desk.enter(&near, &layout("i", 1, 1));
    desk.model.open(&far, Place::Current, desk.now);
    desk.read(&far, &layout("i", 1, 2));
    assert!(
        desk.take()
            .iter()
            .any(|effect| matches!(effect, Effect::Attach { session, .. } if *session == far))
    );
    assert_ne!(desk.model.typing_terminal(), Some(first));
}

#[test]
fn a_terminal_that_is_never_accepted_is_given_up() {
    let mut desk = Desk::new();
    desk.list(&[("api", "a")]);
    desk.answer_reads("api", &layout("i", 1, 1));
    desk.model.open(&here("api"), Place::Current, desk.now);
    desk.answer_reads("api", &layout("i", 1, 1));
    let ticket = desk.attached("api", "i");
    desk.wait(ATTACH_TIMEOUT);
    assert!(desk.take().iter().any(is_close));
    assert!(matches!(desk.model.terminal, Terminal::None(Some(_))));
    desk.tell(Message::TerminalReady(ticket));
    assert!(matches!(desk.model.terminal, Terminal::None(_)), "too late");
}

#[test]
fn a_terminal_that_closes_on_its_own_leaves_a_way_back() {
    let mut desk = Desk::new();
    desk.list(&[("api", "a")]);
    desk.answer_reads("api", &layout("i", 1, 1));
    desk.model.open(&here("api"), Place::Current, desk.now);
    let ticket = desk.settle("api", &layout("i", 1, 1));
    desk.tell(Message::TerminalClosed(ticket + 100));
    assert_eq!(
        desk.model.typing_terminal(),
        Some(ticket),
        "some other terminal closed"
    );
    desk.tell(Message::TerminalClosed(ticket));
    assert!(matches!(desk.model.terminal, Terminal::None(Some(_))));
    assert_eq!(desk.model.last_session, Some(here("api")));
    assert!(desk.model.sessions.contains_key(&here("api")));
}

#[test]
fn a_failed_scan_is_not_an_empty_one() {
    let mut desk = Desk::new();
    desk.list(&[("api", "a")]);
    desk.wait(SCAN_INTERVAL);
    let ticket = desk
        .take()
        .iter()
        .find_map(|effect| match effect {
            Effect::Scan(ticket, _) => Some(*ticket),
            _ => None,
        })
        .unwrap();
    desk.tell(Message::Scanned(ticket, Err(RunError::TimedOut.into())));
    assert!(desk.model.sessions.contains_key(&here("api")));
    assert!(desk.model.this_machine().scan_error.is_some());
    desk.wait(SCAN_INTERVAL);
    desk.list(&[]);
    assert!(desk.model.sessions.is_empty());
    assert_eq!(desk.model.this_machine().scan_error, None);
}

#[test]
fn a_replaced_session_drops_everything_known_about_the_old_one() {
    let mut desk = Desk::new();
    desk.list(&[("api", "a"), ("docs", "d")]);
    desk.answer_reads("api", &layout("i", 5, 1));
    desk.answer_reads("docs", &layout("j", 5, 1));
    desk.take();
    desk.wait(SCAN_INTERVAL);
    desk.list(&[("api", "other"), ("docs", "d")]);
    assert!(desk.model.sessions[&here("api")].layout.is_none());
    assert!(
        desk.model.sessions[&here("docs")].layout.is_some(),
        "the other session is untouched"
    );
    let effects = desk.take();
    assert!(effects.contains(&Effect::Unwatch(here("api"))));
    assert!(!effects.contains(&Effect::Unwatch(here("docs"))));
}

#[test]
fn an_older_reading_does_not_undo_a_newer_one() {
    let mut desk = Desk::new();
    desk.list(&[("api", "a")]);
    desk.tell(Message::Read(900, here("api"), Ok(layout("i", 8, 2))));
    desk.tell(Message::Read(901, here("api"), Ok(layout("i", 7, 1))));
    assert_eq!(
        desk.model.sessions[&here("api")]
            .layout
            .as_ref()
            .unwrap()
            .revision,
        8
    );
}

#[test]
fn a_burst_of_events_costs_one_reading() {
    let mut desk = Desk::new();
    desk.list(&[("api", "a")]);
    let effects = desk.take();
    let (mut watch, mut read) = (0, 0);
    for effect in effects {
        match effect {
            Effect::Watch { ticket, .. } => watch = ticket,
            Effect::Read { ticket, .. } => read = ticket,
            _ => {}
        }
    }
    desk.tell(Message::Read(read, here("api"), Ok(layout("i", 1, 1))));
    desk.tell(Message::Stream(
        watch,
        here("api"),
        Event::Ready { instance: None },
    ));
    desk.model.tick(desk.now);
    assert_eq!(
        desk.answer_reads("api", &layout("i", 1, 1)),
        1,
        "read once connected"
    );
    desk.take();
    for _ in 0..50 {
        let event = Event::Changed {
            instance: None,
            agent: false,
        };
        desk.tell(Message::Stream(watch, here("api"), event));
    }
    desk.model.tick(desk.now);
    assert!(desk.take().is_empty());
    desk.wait(SETTLE);
    let reads = desk
        .take()
        .into_iter()
        .filter(|effect| matches!(effect, Effect::Read { .. }))
        .count();
    assert_eq!(reads, 1);
}

#[test]
fn a_lost_stream_is_retried_without_touching_the_terminal() {
    let mut desk = Desk::new();
    desk.list(&[("api", "a")]);
    let watch = desk
        .take()
        .iter()
        .find_map(|effect| match effect {
            Effect::Watch { ticket, .. } => Some(*ticket),
            _ => None,
        })
        .unwrap();
    desk.model.open(&here("api"), Place::Current, desk.now);
    let terminal = desk.settle("api", &layout("i", 1, 1));
    desk.tell(Message::Stream(watch, here("api"), Event::Lost));
    assert_eq!(desk.model.typing_terminal(), Some(terminal));
    desk.take();
    desk.model.tick(desk.now);
    assert!(
        !desk
            .take()
            .iter()
            .any(|effect| matches!(effect, Effect::Watch { .. }))
    );
    desk.wait(FIRST_RETRY);
    let effects = desk.take();
    assert!(
        effects
            .iter()
            .any(|effect| matches!(effect, Effect::Watch { ticket, .. } if *ticket != watch))
    );
    // A straggler from the stream that was given up changes nothing.
    desk.tell(Message::Stream(watch, here("api"), Event::Ended));
    assert!(desk.take().is_empty());
}

#[test]
fn incompatible_and_stalled_sessions_are_listed_but_left_alone() {
    let mut desk = Desk::new();
    let ticket = desk
        .take()
        .iter()
        .find_map(|effect| match effect {
            Effect::Scan(ticket, _) => Some(*ticket),
            _ => None,
        })
        .unwrap();
    let listed = |name: &str, vvmx, responsive| Listed {
        name: name.into(),
        nonce: name.into(),
        vvmx,
        responsive,
    };
    let inventory = Inventory {
        client_vvmx: Some(31),
        sessions: vec![
            listed("old", Some(23), true),
            listed("stuck", Some(31), false),
        ],
    };
    desk.tell(Message::Scanned(ticket, Ok(inventory)));
    desk.model.tick(desk.now);
    let effects = desk.take();
    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::Read { .. } | Effect::Watch { .. }))
    );
    assert_eq!(desk.model.sessions.len(), 2);
    assert_eq!(desk.model.is_compatible(&here("old")), Some(false));
}

#[test]
fn a_created_session_opens_once_and_a_doubtful_one_is_not_retried() {
    let mut desk = Desk::new();
    desk.list(&[("main", "m")]);
    assert_eq!(desk.model.suggested_name(&Computer::This), "main-2");
    assert!(desk.model.create(&Computer::This, "main").is_err());
    assert!(desk.model.create(&Computer::This, "two words").is_err());
    desk.take();
    desk.model.create(&Computer::This, "work").unwrap();
    assert!(
        desk.model.create(&Computer::This, "work").is_err(),
        "a second submission"
    );
    let ticket = match desk.take().as_slice() {
        [Effect::Create { ticket, .. }] => *ticket,
        other => panic!("{other:?}"),
    };
    desk.tell(Message::Created(ticket, here("work"), Ok(())));
    assert_eq!(desk.model.open_session(), Some(&here("work")));
    desk.list(&[("main", "m"), ("work", "w")]);
    assert_eq!(desk.model.open_session(), Some(&here("work")));

    desk.model.create(&Computer::This, "late").unwrap();
    let ticket = desk
        .take()
        .iter()
        .find_map(|effect| match effect {
            Effect::Create { ticket, .. } => Some(*ticket),
            _ => None,
        })
        .unwrap();
    desk.tell(Message::Created(
        ticket,
        here("late"),
        Err(RunError::TimedOut.into()),
    ));
    let effects = desk.take();
    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::Create { .. }))
    );
    assert!(desk.model.remark().unwrap().contains("may still appear"));
}

/// A desk with an open terminal in `api` and a chat with pane 3 of `docs`.
fn chatting() -> (Desk, Ticket, Ticket) {
    let mut desk = Desk::new();
    desk.list(&[("api", "a"), ("docs", "d")]);
    desk.answer_reads("api", &layout("i", 1, 1));
    desk.answer_reads("docs", &layout("j", 1, 1));
    desk.model.open(&here("api"), Place::Current, desk.now);
    let terminal = desk.settle("api", &layout("i", 1, 1));
    desk.take();
    desk.model.open_chat(&here("docs"), 2, 3);
    let chat = match desk.take().as_slice() {
        [Effect::OpenChat { ticket, target }] => {
            assert_eq!((target.instance.as_str(), target.pane), ("j", 3));
            *ticket
        }
        other => panic!("reading a chat did more than that: {other:?}"),
    };
    (desk, terminal, chat)
}

#[test]
fn a_chat_covers_the_terminal_without_moving_any_session() {
    let (mut desk, terminal, chat) = chatting();
    assert_eq!(desk.model.visible_terminal(), None);
    assert_eq!(desk.model.typing_terminal(), None);
    desk.tell(Message::Chat(chat + 50, update(AgentStatus::Idle)));
    assert_eq!(desk.model.chat.as_ref().unwrap().view, chat::View::Looking);
    desk.tell(Message::Chat(chat, update(AgentStatus::Idle)));
    assert_eq!(
        desk.model.chat.as_ref().unwrap().readiness(),
        Readiness::Ready
    );
    desk.model.close_chat();
    assert_eq!(desk.model.typing_terminal(), Some(terminal));
    assert_eq!(desk.take(), [Effect::CloseChat, Effect::FocusTerminal]);
}

#[test]
fn a_prompt_goes_out_once_and_only_to_an_agent_at_its_prompt() {
    let (mut desk, _, chat) = chatting();
    for status in [
        AgentStatus::Working,
        AgentStatus::Blocked,
        AgentStatus::Unknown,
    ] {
        desk.tell(Message::Chat(chat, update(status)));
        desk.model.send("yes");
        assert!(desk.take().is_empty(), "{status:?}");
    }
    desk.tell(Message::Chat(chat, update(AgentStatus::Done)));
    desk.model.send("  \n ");
    assert!(desk.take().is_empty(), "nothing to say");
    desk.model.send(" go on ");
    desk.model.send(" go on ");
    let ticket = match desk.take().as_slice() {
        [
            Effect::Send {
                ticket,
                computer: Computer::This,
                prompt,
            },
        ] => {
            assert_eq!(prompt.text, "go on");
            assert_eq!(
                (prompt.session.as_str(), prompt.instance.as_str()),
                ("docs", "j")
            );
            assert_eq!((prompt.pane, prompt.status), (3, AgentStatus::Done));
            *ticket
        }
        other => panic!("{other:?}"),
    };
    desk.tell(Message::Sent(ticket, Err(RunError::TimedOut.into())));
    let effects = desk.take();
    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::Send { .. })),
        "never resent"
    );
    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::ClearDraft(_))),
        "the draft stays"
    );
    let chat = desk.model.chat.as_ref().unwrap();
    assert!(
        chat.problem
            .as_ref()
            .unwrap()
            .contains("Check the terminal")
    );
}

#[test]
fn going_to_the_agents_terminal_follows_a_moved_pane() {
    let (mut desk, _, _) = chatting();
    let mut moved = layout("j", 2, 1);
    let pane = moved.tabs[1].panes.pop().unwrap();
    moved.tabs[0].panes.push(pane);
    desk.tell(Message::Read(990, here("docs"), Ok(moved)));
    desk.model.open_chat_terminal(desk.now);
    assert!(desk.model.chat.is_none());
    let Terminal::Preparing(journey) = &desk.model.terminal else {
        panic!("{:?}", desk.model.terminal);
    };
    assert_eq!(journey.place, Place::Pane { tab: 1, pane: 3 });
}

#[test]
fn an_agent_event_in_the_chats_session_checks_the_conversation() {
    let (mut desk, _, _) = chatting();
    // Connect both streams.
    desk.wait(FIRST_RETRY);
    let mut watches = BTreeMap::new();
    for (name, session) in &desk.model.sessions {
        if let Stream::Starting(ticket) | Stream::On(ticket) = session.stream {
            watches.insert(name.clone(), ticket);
        }
    }
    desk.take();
    let changed = || Event::Changed {
        instance: None,
        agent: true,
    };
    desk.tell(Message::Stream(
        watches[&here("api")],
        here("api"),
        changed(),
    ));
    assert!(
        !desk.take().contains(&Effect::CheckChat),
        "another session's agent"
    );
    desk.tell(Message::Stream(
        watches[&here("docs")],
        here("docs"),
        changed(),
    ));
    assert!(desk.take().contains(&Effect::CheckChat));
}

#[test]
fn the_focused_pane_is_the_one_the_terminal_types_into() {
    let mut desk = Desk::new();
    desk.list(&[("api", "a")]);
    let mut current = layout("i", 1, 2);
    current.tabs[1].panes[0].agent = Some(Agent {
        kind: "claude".into(),
        label: "Claude".into(),
        alias: None,
        status: AgentStatus::Idle,
        message: None,
    });
    desk.answer_reads("api", &current);
    assert!(desk.model.focused().is_none(), "nothing is open");
    desk.model.open(&here("api"), Place::Current, desk.now);
    let (_, tab, pane) = desk.model.focused().unwrap();
    assert_eq!((tab, pane.id), (2, 2));
    assert!(pane.agent.is_some());
}

#[test]
fn a_prompt_reports_its_outcome_after_its_chat_was_closed() {
    for accepted in [true, false] {
        let (mut desk, _, chat) = chatting();
        desk.tell(Message::Chat(chat, update(AgentStatus::Idle)));
        desk.model.send("go on");
        let ticket = match desk.take().as_slice() {
            [Effect::Send { ticket, .. }] => *ticket,
            other => panic!("{other:?}"),
        };
        desk.model.close_chat();
        desk.take();
        let result = if accepted {
            Ok(())
        } else {
            Err(Failure::AgentChanged.into())
        };
        desk.tell(Message::Sent(ticket, result));
        let cleared = desk.take().iter().any(
            |effect| matches!(effect, Effect::ClearDraft(target) if target.instance == "j" && target.pane == 3),
        );
        assert_eq!(cleared, accepted);
        assert_eq!(desk.model.remark().is_some(), !accepted);
    }
}

fn there() -> Computer {
    remote("vvssh -p 2222 me@build").into()
}

fn remote(text: &str) -> Remote {
    text.parse().unwrap()
}

fn failure(needs_user: bool) -> Disconnected {
    Disconnected {
        reason: "build does not answer".into(),
        needs_user,
        uncertain: false,
    }
}

impl Desk {
    /// The pending search on `computer`.
    fn located(&mut self, computer: &Computer) -> Option<Ticket> {
        let effects = self.take();
        let found = effects.iter().find_map(|effect| match effect {
            Effect::Locate {
                ticket,
                computer: asked,
                ..
            } if asked == computer => Some(*ticket),
            _ => None,
        });
        self.effects = effects;
        self.effects
            .retain(|effect| !matches!(effect, Effect::Locate { .. }));
        found
    }

    /// Answer the pending scan of `computer` with the session `api`, or with a failure.
    fn scanned(&mut self, computer: &Computer, result: Result<(), Error>) {
        let mut answered = false;
        for effect in self.take() {
            match effect {
                Effect::Scan(ticket, asked) if asked == *computer => {
                    let listed = Listed {
                        name: "api".into(),
                        nonce: "same everywhere".into(),
                        vvmx: Some(31),
                        responsive: true,
                    };
                    let inventory = Inventory {
                        client_vvmx: Some(31),
                        sessions: vec![listed],
                    };
                    self.tell(Message::Scanned(ticket, result.clone().map(|()| inventory)));
                    answered = true;
                }
                other => self.effects.push(other),
            }
        }
        assert!(answered, "a scan of {computer:?} is pending");
        self.model.tick(self.now);
    }

    fn read(&mut self, session: &Address, layout: &Layout) -> usize {
        let mut answered = 0;
        for effect in self.take() {
            match effect {
                Effect::Read {
                    ticket,
                    session: asked,
                } if asked == *session => {
                    self.tell(Message::Read(ticket, asked, Ok(layout.clone())));
                    answered += 1;
                }
                other => self.effects.push(other),
            }
        }
        answered
    }

    /// Open a session as far as a terminal that takes input.
    fn enter(&mut self, session: &Address, layout: &Layout) -> Ticket {
        self.model.open(session, Place::Current, self.now);
        self.read(session, layout);
        let attached = |effect| match effect {
            Effect::Attach {
                ticket,
                session: to,
                ..
            } => {
                assert_eq!(to, *session);
                Some(ticket)
            }
            _ => None,
        };
        let ticket = self.take().into_iter().find_map(attached).unwrap();
        self.tell(Message::TerminalReady(ticket));
        self.read(session, layout);
        assert_eq!(self.model.typing_terminal(), Some(ticket));
        ticket
    }
}

/// This computer and a server, each with a session `api` whose identities and numbers are equal.
fn networked() -> (Desk, Address, Address) {
    let mut desk = Desk::new();
    desk.scanned(&Computer::This, Ok(()));
    desk.model
        .connect(remote("vvssh -p 2222 me@build"), desk.now);
    let ticket = desk.located(&there()).unwrap();
    let found = Program {
        computer: there(),
        ..program()
    };
    desk.tell(Message::Located(ticket, Ok(found.clone())));
    let effects = desk.take();
    assert!(effects.contains(&Effect::Use(found)));
    desk.effects = effects;
    desk.scanned(&there(), Ok(()));
    let near = here("api");
    let far = Address::new(there(), "api");
    desk.read(&near, &layout("i", 1, 1));
    desk.read(&far, &layout("i", 1, 2));
    desk.take();
    (desk, near, far)
}

#[test]
fn equal_names_and_numbers_on_two_computers_are_not_mixed_up() {
    let (mut desk, near, far) = networked();
    assert_eq!(desk.model.sessions.len(), 2);
    let active = |desk: &Desk, session| {
        let session: &Session = &desk.model.sessions[session];
        session.layout.as_ref().unwrap().active_tab
    };
    assert_eq!(
        (active(&desk, &near), active(&desk, &far)),
        (Some(1), Some(2))
    );

    desk.enter(&far, &layout("i", 1, 2));
    assert_eq!(desk.model.open_session(), Some(&far));
    assert_eq!(desk.model.current_computer(), there());
    desk.model.new_tab();
    assert!(matches!(
        desk.take().as_slice(),
        [.., Effect::NewTab { session, .. }] if *session == far
    ));
    // The same pane of the same server identity is still another chat on another computer.
    desk.model.open_chat(&near, 1, 1);
    desk.model.open_chat(&far, 1, 1);
    let chats = desk
        .take()
        .into_iter()
        .filter_map(|effect| match effect {
            Effect::OpenChat { target, .. } => Some(target.session),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(chats, [near, far]);
}

#[test]
fn losing_a_server_keeps_its_rows_and_leaves_the_rest_alone() {
    let (mut desk, near, far) = networked();
    let terminal = desk.enter(&near, &layout("i", 1, 1));
    desk.wait(SCAN_INTERVAL);
    desk.scanned(&Computer::This, Ok(()));
    desk.scanned(&there(), Err(Error::Disconnected(failure(false))));

    let machine = desk.model.machine(&there()).unwrap();
    assert!(machine.lost && !machine.is_connected());
    assert!(desk.model.sessions[&far].stale && desk.model.sessions[&far].layout.is_some());
    assert!(!desk.model.sessions[&near].stale);
    assert_eq!(desk.model.typing_terminal(), Some(terminal));
    assert_eq!(desk.model.current_computer(), Computer::This);
    assert!(desk.model.create(&there(), "new").is_err());

    // Nothing but the connection is tried meanwhile, less often each time.
    let mut attempts = Vec::new();
    desk.take();
    for second in 1..=60 {
        desk.wait(Duration::from_secs(1));
        for effect in desk.take() {
            match effect {
                Effect::Scan(ticket, computer) if computer == there() => {
                    attempts.push(second);
                    let result = Err(Error::Disconnected(failure(false)));
                    desk.tell(Message::Scanned(ticket, result));
                }
                Effect::Read { session, .. } | Effect::Watch { session, .. } => {
                    assert_eq!(session, near);
                }
                _ => {}
            }
        }
    }
    assert_eq!(attempts, [5, 15, 35], "after 5, 10, 20 and then 40 seconds");

    // Everything is read again once it is back, because anything may have happened.
    desk.model.reconnect(&there(), desk.now);
    desk.scanned(&there(), Ok(()));
    assert!(desk.model.machine(&there()).unwrap().is_connected());
    assert_eq!(desk.read(&far, &layout("i", 2, 1)), 1);
    assert!(!desk.model.sessions[&far].stale);
    assert!(
        desk.take()
            .iter()
            .any(|effect| matches!(effect, Effect::Watch { session, .. } if *session == far))
    );
}

#[test]
fn a_terminal_cut_off_from_its_server_says_so_and_waits_for_the_user() {
    let (mut desk, _, far) = networked();
    let terminal = desk.enter(&far, &layout("i", 1, 2));
    desk.wait(SCAN_INTERVAL);
    desk.scanned(&there(), Err(Error::Disconnected(failure(false))));
    // It has a connection of its own, which may well have survived.
    assert_eq!(desk.model.typing_terminal(), Some(terminal));
    desk.tell(Message::TerminalClosed(terminal));
    let Terminal::None(Some(notice)) = &desk.model.terminal else {
        panic!("{:?}", desk.model.terminal);
    };
    assert!(notice.contains("connection was lost") && notice.contains("keeps running"));

    desk.model.reconnect(&there(), desk.now);
    desk.scanned(&there(), Ok(()));
    desk.read(&far, &layout("i", 1, 2));
    assert!(
        !desk
            .take()
            .iter()
            .any(|effect| matches!(effect, Effect::Attach { .. })),
        "somebody may be typing something else by now"
    );
}

#[test]
fn a_server_that_refuses_the_login_is_asked_again_only_by_the_user() {
    let mut desk = Desk::new();
    desk.model
        .connect(remote("vvssh -p 2222 me@build"), desk.now);
    let ticket = desk.located(&there()).unwrap();
    let refused = Missing::Disconnected(failure(true));
    desk.tell(Message::Located(ticket, Err(refused.clone())));
    for _ in 0..10 {
        desk.wait(MAX_RECONNECT);
        desk.model.revisit(desk.now);
        assert_eq!(desk.located(&there()), None);
    }
    desk.model.reconnect(&there(), desk.now);
    let ticket = desk.located(&there()).unwrap();

    // One that is only asleep is tried again without anybody's help.
    let asleep = Missing::Disconnected(failure(false));
    desk.tell(Message::Located(ticket, Err(asleep)));
    desk.wait(MAX_RECONNECT);
    let ticket = desk.located(&there()).unwrap();
    desk.tell(Message::Located(ticket, Err(refused)));

    // Being refused later, such as after its key changed, ends the attempts just as well.
    let (mut desk, _, far) = networked();
    desk.wait(SCAN_INTERVAL);
    desk.scanned(&there(), Err(Error::Disconnected(failure(true))));
    desk.take();
    desk.wait(MAX_RECONNECT);
    assert!(!desk.take().iter().any(|effect| matches!(
        effect,
        Effect::Scan(_, computer) | Effect::Locate { computer, .. } if *computer == there()
    )));
    assert!(desk.model.sessions[&far].stale);
}

#[test]
fn removing_a_server_lets_go_of_everything_there_and_nothing_else() {
    let (mut desk, near, far) = networked();
    let terminal = desk.enter(&near, &layout("i", 1, 1));
    // A trip to the server ends where it began.
    desk.model.open(&far, Place::Current, desk.now);
    desk.model.disconnect(&there());
    let effects = desk.take();
    assert!(effects.contains(&Effect::Forget(there())));
    assert!(!effects.iter().any(is_close));
    assert_eq!(desk.model.typing_terminal(), Some(terminal));
    assert_eq!(desk.model.sessions.keys().collect::<Vec<_>>(), [&near]);
    assert_eq!(desk.model.machines.len(), 1);

    // Nor does a terminal there stay behind out of sight.
    let (mut desk, near, far) = networked();
    let kept = desk.enter(&far, &layout("i", 1, 2));
    let terminal = desk.enter(&near, &layout("i", 1, 1));
    desk.model.disconnect(&there());
    assert!(desk.take().contains(&Effect::CloseTerminal(kept)));
    assert_eq!(desk.model.typing_terminal(), Some(terminal));

    let (mut desk, near, far) = networked();
    let terminal = desk.enter(&far, &layout("i", 1, 2));
    desk.model.open_chat(&far, 1, 1);
    desk.model.disconnect(&there());
    let effects = desk.take();
    assert!(
        effects.contains(&Effect::CloseChat) && effects.contains(&Effect::CloseTerminal(terminal))
    );
    assert_eq!(desk.model.terminal, Terminal::None(None));
    assert!(desk.model.chat.is_none());

    // On the way from the server to this computer, only the terminal has to go.
    let (mut desk, ..) = networked();
    let old = desk.enter(&far, &layout("i", 1, 2));
    desk.model.open(&near, Place::Current, desk.now);
    desk.model.disconnect(&there());
    let effects = desk.take();
    assert!(effects.contains(&Effect::CloseTerminal(old)));
    desk.effects = effects;
    desk.tell(Message::TerminalClosed(old));
    desk.read(&near, &layout("i", 1, 1));
    assert!(
        desk.take()
            .iter()
            .any(|effect| matches!(effect, Effect::Attach { session, .. } if *session == near))
    );

    // This computer stays.
    desk.model.disconnect(&Computer::This);
    assert_eq!(desk.model.machines.len(), 1);
}

#[test]
fn adding_a_server_again_replaces_what_was_said_about_it() {
    let (mut desk, near, _) = networked();
    let better = remote("ssh -p 2222 me@build /opt/vvmux");
    desk.model.connect(better.clone(), desk.now);
    assert_eq!(desk.model.remotes().collect::<Vec<_>>(), [&better]);
    assert_eq!(desk.model.sessions.keys().collect::<Vec<_>>(), [&near]);
    let effects = desk.take();
    let forgotten = effects
        .iter()
        .position(|effect| *effect == Effect::Forget(there()))
        .unwrap();
    let searched = effects
        .iter()
        .position(|effect| matches!(effect, Effect::Locate { computer, .. } if *computer == better.clone().into()))
        .unwrap();
    assert!(forgotten < searched);
    desk.model.connect(remote("other"), desk.now);
    assert_eq!(desk.model.remotes().count(), 2);
}

#[test]
fn few_enough_streams_leave_room_on_a_shared_connection() {
    let (mut desk, ..) = networked();
    desk.wait(SCAN_INTERVAL);
    let ticket = desk
        .take()
        .into_iter()
        .find_map(|effect| match effect {
            Effect::Scan(ticket, computer) if computer == there() => Some(ticket),
            _ => None,
        })
        .unwrap();
    let sessions = (0..20)
        .map(|number| Listed {
            name: format!("s{number}"),
            nonce: "n".into(),
            vvmx: Some(31),
            responsive: true,
        })
        .collect();
    let inventory = Inventory {
        client_vvmx: Some(31),
        sessions,
    };
    desk.tell(Message::Scanned(ticket, Ok(inventory)));
    desk.model.tick(desk.now);
    let watched = desk
        .take()
        .iter()
        .filter(
            |effect| matches!(effect, Effect::Watch { session, .. } if session.computer == there()),
        )
        .count();
    assert_eq!(watched, MAX_REMOTE_STREAMS);
}
