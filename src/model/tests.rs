use super::*;
use crate::client::process::RunError;
use crate::client::wire::{Agent, Listed, Tab};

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
                Effect::Scan(ticket) => Some(*ticket),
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
                Effect::Read { ticket, session } if session == name => {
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
                    assert_eq!((session.as_str(), to.as_str()), (name, instance));
                    Some(ticket)
                }
                _ => None,
            })
            .expect("a terminal was started")
    }
}

fn program() -> Program {
    Program {
        path: "/bin/vvmux".into(),
        version: "0.5.7".into(),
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
    matches!(effect, Effect::CloseTerminal)
}

#[test]
fn opening_verifies_attaches_moves_and_only_then_allows_typing() {
    let mut desk = Desk::new();
    desk.list(&[("api", "a")]);
    desk.answer_reads("api", &layout("i", 4, 1));

    desk.model.open("api", Place::Tab(2));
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
    desk.model.open("api", Place::Current);
    let first = desk.settle("api", &layout("i", 1, 1));
    assert_eq!(desk.model.typing_terminal(), Some(first));

    desk.model.open("docs", Place::Tab(1));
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

    desk.model.open("docs", Place::Tab(1));
    desk.answer_reads("docs", &layout("j", 1, 1));
    let effects = desk.take();
    assert!(effects.iter().any(is_close));
    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::Attach { .. })),
        "the old terminal has to be gone first"
    );
    desk.tell(Message::TerminalClosed(first));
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
    desk.model.open("a", Place::Current);
    let first = desk.settle("a", &layout("a", 1, 1));

    desk.model.open("b", Place::Current);
    let delayed = desk.take();
    desk.model.open("c", Place::Current);
    for effect in delayed {
        if let Effect::Read { ticket, session } = effect {
            desk.tell(Message::Read(ticket, session, Ok(layout("b", 1, 1))));
        }
    }
    assert!(!desk.take().iter().any(is_close), "b must not take over");
    desk.model.open("c", Place::Current);
    desk.answer_reads("c", &layout("c", 1, 1));
    desk.tell(Message::TerminalClosed(first));
    desk.attached("c", "c");
    assert_eq!(desk.model.open_session(), Some("c"));
}

#[test]
fn a_click_on_a_row_of_a_replaced_session_goes_nowhere() {
    let mut desk = Desk::new();
    desk.list(&[("api", "a"), ("docs", "d")]);
    desk.answer_reads("api", &layout("old", 1, 1));
    desk.answer_reads("docs", &layout("j", 1, 1));
    desk.model.open("docs", Place::Current);
    let docs = desk.settle("docs", &layout("j", 1, 1));
    desk.take();

    desk.model.open("api", Place::Pane { tab: 2, pane: 3 });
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
    desk.model.open("api", Place::Pane { tab: 2, pane: 3 });
    desk.answer_reads("api", &layout("new", 1, 1));
    assert!(desk.take().iter().any(is_close));
}

#[test]
fn moving_within_the_open_session_reuses_its_terminal() {
    let mut desk = Desk::new();
    desk.list(&[("api", "a")]);
    desk.answer_reads("api", &layout("i", 1, 1));
    desk.model.open("api", Place::Current);
    let ticket = desk.settle("api", &layout("i", 1, 1));
    desk.take();

    desk.model.open("api", Place::Tab(2));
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

#[test]
fn a_terminal_that_is_never_accepted_is_given_up() {
    let mut desk = Desk::new();
    desk.list(&[("api", "a")]);
    desk.answer_reads("api", &layout("i", 1, 1));
    desk.model.open("api", Place::Current);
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
    desk.model.open("api", Place::Current);
    let ticket = desk.settle("api", &layout("i", 1, 1));
    desk.tell(Message::TerminalClosed(ticket + 100));
    assert_eq!(
        desk.model.typing_terminal(),
        Some(ticket),
        "some other terminal closed"
    );
    desk.tell(Message::TerminalClosed(ticket));
    assert!(matches!(desk.model.terminal, Terminal::None(Some(_))));
    assert_eq!(desk.model.last_session.as_deref(), Some("api"));
    assert!(desk.model.sessions.contains_key("api"));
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
            Effect::Scan(ticket) => Some(*ticket),
            _ => None,
        })
        .unwrap();
    desk.tell(Message::Scanned(ticket, Err(RunError::TimedOut.into())));
    assert!(desk.model.sessions.contains_key("api"));
    assert!(desk.model.scan_error.is_some());
    desk.wait(SCAN_INTERVAL);
    desk.list(&[]);
    assert!(desk.model.sessions.is_empty());
    assert_eq!(desk.model.scan_error, None);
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
    assert!(desk.model.sessions["api"].layout.is_none());
    assert!(
        desk.model.sessions["docs"].layout.is_some(),
        "the other session is untouched"
    );
    let effects = desk.take();
    assert!(effects.contains(&Effect::Unwatch("api".into())));
    assert!(!effects.contains(&Effect::Unwatch("docs".into())));
}

#[test]
fn an_older_reading_does_not_undo_a_newer_one() {
    let mut desk = Desk::new();
    desk.list(&[("api", "a")]);
    desk.tell(Message::Read(900, "api".into(), Ok(layout("i", 8, 2))));
    desk.tell(Message::Read(901, "api".into(), Ok(layout("i", 7, 1))));
    assert_eq!(
        desk.model.sessions["api"].layout.as_ref().unwrap().revision,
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
    desk.tell(Message::Read(read, "api".into(), Ok(layout("i", 1, 1))));
    desk.tell(Message::Stream(
        watch,
        "api".into(),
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
        desk.tell(Message::Stream(watch, "api".into(), event));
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
    desk.model.open("api", Place::Current);
    let terminal = desk.settle("api", &layout("i", 1, 1));
    desk.tell(Message::Stream(watch, "api".into(), Event::Lost));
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
    desk.tell(Message::Stream(watch, "api".into(), Event::Ended));
    assert!(desk.take().is_empty());
}

#[test]
fn incompatible_and_stalled_sessions_are_listed_but_left_alone() {
    let mut desk = Desk::new();
    let ticket = desk
        .take()
        .iter()
        .find_map(|effect| match effect {
            Effect::Scan(ticket) => Some(*ticket),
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
    assert_eq!(
        desk.model.is_compatible(&desk.model.sessions["old"]),
        Some(false)
    );
}

#[test]
fn a_created_session_opens_once_and_a_doubtful_one_is_not_retried() {
    let mut desk = Desk::new();
    desk.list(&[("main", "m")]);
    assert_eq!(desk.model.suggested_name(), "main-2");
    assert!(desk.model.create("main").is_err());
    assert!(desk.model.create("two words").is_err());
    desk.take();
    desk.model.create("work").unwrap();
    assert!(desk.model.create("work").is_err(), "a second submission");
    let ticket = match desk.take().as_slice() {
        [Effect::Create { ticket, .. }] => *ticket,
        other => panic!("{other:?}"),
    };
    desk.tell(Message::Created(ticket, "work".into(), Ok(())));
    assert_eq!(desk.model.open_session(), Some("work"));
    desk.list(&[("main", "m"), ("work", "w")]);
    assert_eq!(desk.model.open_session(), Some("work"));

    desk.model.create("late").unwrap();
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
        "late".into(),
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
    desk.model.open("api", Place::Current);
    let terminal = desk.settle("api", &layout("i", 1, 1));
    desk.take();
    desk.model.open_chat("docs", 2, 3);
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
        [Effect::Send { ticket, prompt }] => {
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
    desk.tell(Message::Read(990, "docs".into(), Ok(moved)));
    desk.model.open_chat_terminal();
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
    desk.tell(Message::Stream(watches["api"], "api".into(), changed()));
    assert!(
        !desk.take().contains(&Effect::CheckChat),
        "another session's agent"
    );
    desk.tell(Message::Stream(watches["docs"], "docs".into(), changed()));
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
    desk.model.open("api", Place::Current);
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
