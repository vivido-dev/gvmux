//! A made-up set of sessions for tests and pictures.

// Rust guideline compliant 2026-10-07

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

use crate::chat::{self, Body, Item, Outcome, Tool};
use crate::client::exe::{Missing, Program};
use crate::client::plan::Place;
use crate::client::wire::{Agent, AgentStatus, Inventory, Layout, Listed, Pane, Tab};
use crate::model::{Effect, Message, Model};

fn running(id: u64, program: &str, directory: &str) -> Pane {
    Pane {
        id,
        program: Some(program.into()),
        directory: Some(directory.into()),
        ..Pane::default()
    }
}

fn agent(kind: &str, label: &str, status: AgentStatus) -> Agent {
    Agent {
        kind: kind.into(),
        label: label.into(),
        alias: None,
        status,
        message: None,
    }
}

fn tab(id: u64, name: Option<&str>, panes: Vec<Pane>) -> Tab {
    Tab {
        id,
        name: name.map(str::to_owned),
        focused_pane: panes.first().map(|pane| pane.id),
        sync_input: false,
        panes,
    }
}

fn layouts() -> [(&'static str, Layout); 2] {
    let reviewer = Pane {
        agent: Some(Agent {
            alias: Some("reviewer".into()),
            message: Some("Run the migration?".into()),
            ..agent("claude", "Claude", AgentStatus::Blocked)
        }),
        ..running(2, "claude", "api")
    };
    let codex = Pane {
        agent: Some(agent("codex", "Codex", AgentStatus::Working)),
        ..running(1, "codex", "site")
    };
    [
        (
            "api",
            Layout {
                instance: "aa".into(),
                revision: 3,
                active_tab: Some(2),
                tabs: vec![
                    tab(1, Some("editor"), vec![running(1, "vim", "api")]),
                    tab(
                        2,
                        Some("review"),
                        vec![reviewer, running(3, "cargo", "api")],
                    ),
                    tab(3, None, vec![running(4, "-zsh", "api")]),
                ],
            },
        ),
        (
            "docs",
            Layout {
                instance: "bb".into(),
                revision: 1,
                active_tab: Some(1),
                tabs: vec![tab(1, None, vec![codex])],
            },
        ),
    ]
}

/// A model that has just been started.
pub fn starting() -> Model {
    Model::new(None, Instant::now())
}

/// A model with a program, and these sessions as the only ones.
fn listed(sessions: Vec<Listed>) -> Model {
    let now = Instant::now();
    let mut model = starting();
    let program = Program {
        path: "/usr/local/bin/vvmux".into(),
        version: "0.5.7".into(),
        environment: BTreeMap::new(),
    };
    let mut sessions = Some(sessions);
    let mut program = Some(program);
    while let Some(effect) = model
        .take_effects()
        .into_iter()
        .find(|effect| matches!(effect, Effect::Locate { .. } | Effect::Scan(_)))
    {
        match effect {
            Effect::Locate { ticket, .. } => {
                model.handle(Message::Located(ticket, Ok(program.take().unwrap())), now);
            }
            Effect::Scan(ticket) => {
                let inventory = Inventory {
                    client_vvmx: Some(31),
                    sessions: sessions.take().unwrap(),
                };
                model.handle(Message::Scanned(ticket, Ok(inventory)), now);
            }
            _ => {}
        }
    }
    model
}

/// A model that found only a program it cannot use.
pub fn too_old() -> Model {
    let mut model = starting();
    for effect in model.take_effects() {
        if let Effect::Locate { ticket, .. } = effect {
            let missing = Missing::TooOld {
                path: "/usr/local/bin/vvmux".into(),
                version: "0.5.6".into(),
            };
            model.handle(Message::Located(ticket, Err(missing)), Instant::now());
        }
    }
    model
}

/// A model without any sessions.
pub fn empty() -> Model {
    listed(Vec::new())
}

/// A model with several sessions and none of them open.
pub fn closed() -> Model {
    let session = |name: &str, vvmx, responsive| Listed {
        name: name.into(),
        nonce: name.into(),
        vvmx: Some(vvmx),
        responsive,
    };
    let mut model = listed(vec![
        session("api", 31, true),
        session("docs", 31, true),
        session("old", 23, true),
        session("stuck", 31, false),
    ]);
    for (name, layout) in layouts() {
        model.handle(Message::Read(0, name.into(), Ok(layout)), Instant::now());
    }
    model
}

/// A model with a terminal open on the session `api`.
pub fn model() -> Model {
    let now = Instant::now();
    let mut model = closed();
    model.open("api", Place::Current);
    loop {
        let effects = model.take_effects();
        if effects.is_empty() {
            return model;
        }
        for effect in effects {
            match effect {
                Effect::Read { ticket, session } => {
                    let (_, layout) = layouts()
                        .into_iter()
                        .find(|(name, _)| *name == session)
                        .unwrap();
                    model.handle(Message::Read(ticket, session, Ok(layout)), now);
                }
                Effect::Attach { ticket, .. } => {
                    model.handle(Message::TerminalReady(ticket), now);
                }
                _ => {}
            }
        }
    }
}

/// Open the chat of the agent in `docs`, showing `view`.
pub fn chatting(model: &mut Model, status: AgentStatus, view: chat::View) {
    model.open_chat("docs", 1, 1);
    for effect in model.take_effects() {
        if let Effect::OpenChat { ticket, .. } = effect {
            let update = chat::Update {
                agent: Some(("codex".into(), status)),
                view: view.clone(),
            };
            model.handle(Message::Chat(ticket, update), Instant::now());
        }
    }
}

/// A short conversation with one entry of every kind.
pub fn conversation() -> Vec<Arc<Item>> {
    let bodies = [
        Body::User("The settings page is slow. Find out why, and fix it.\nKeep the layout as it is.".into()),
        Body::Agent("I'll look at what the page loads first.".into()),
        Body::Tool(Tool {
            name: "Read".into(),
            summary: "src/settings/page.tsx".into(),
            detail: String::new(),
            output: "export function Settings() {\n  const all = useQuery(everything);\n}".into(),
            outcome: Outcome::Finished,
        }),
        Body::Tool(Tool {
            name: "Bash".into(),
            summary: "npm run build -- --profile --with-a-long-list-of-flags --that-does-not-fit --in-one-line --at-all".into(),
            detail: "npm run build -- --profile".into(),
            output: "error: missing script".into(),
            outcome: Outcome::Failed,
        }),
        Body::Agent(
            "## What is slow\n\nThe page asks for **every** record, then filters in the browser:\n\n\
             1. `useQuery(everything)` returns 48,000 rows.\n2. Each keystroke filters them again.\n   \
             - That blocks typing for about *300 ms*.\n\n```ts\nconst visible = useQuery(settingsFor(user.id));\n```\n\n\
             | Version | Load | Typing |\n|---|---|---|\n| before | 4.1 s | 300 ms |\n| after | 0.3 s | 2 ms |\n\n\
             > The layout is unchanged."
                .into(),
        ),
        Body::Notice("Conversation compacted".into()),
        Body::Tool(Tool {
            name: "Bash".into(),
            summary: "npm test".into(),
            detail: String::new(),
            output: String::new(),
            outcome: Outcome::Pending,
        }),
    ];
    bodies
        .into_iter()
        .zip(1..)
        .map(|(body, id)| Arc::new(Item { id, body }))
        .collect()
}
