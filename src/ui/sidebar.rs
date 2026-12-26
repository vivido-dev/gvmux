//! What the session list shows, row by row.

// Rust guideline compliant 2026-10-07

use crate::chat;
use crate::client::plan::Place;
use crate::client::wire::{AgentStatus, Pane, Tab};
use crate::model::{Model, Session};

/// Identifies a row while the list around it changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Key {
    /// The session.
    pub session: String,
    /// The tab or pane, or `None` for the session itself.
    pub place: Option<Place>,
}

/// One row of the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// The session the row belongs to.
    pub session: String,
    /// Where activating the row goes, or `None` when it cannot go anywhere.
    pub place: Option<Place>,
    /// What the row stands for.
    pub level: Level,
    /// A tab's position, counted from one.
    pub number: Option<usize>,
    /// Its name.
    pub label: String,
    /// More about it.
    pub detail: String,
    /// The agent it leads to.
    pub agent: Option<AgentMark>,
    /// How many agents below it wait for the user.
    pub waiting: usize,
    /// Whether this is where the terminal is.
    pub current: bool,
    /// Whether what it shows may be out of date.
    pub stale: bool,
}

impl Row {
    /// What identifies this row.
    #[must_use]
    pub fn key(&self) -> Key {
        Key {
            session: self.session.clone(),
            place: self
                .place
                .filter(|_| !matches!(self.level, Level::Session { .. })),
        }
    }
}

/// What a row stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    /// A session.
    Session {
        /// Whether the rows below it are shown, or `None` when there are none.
        expanded: Option<bool>,
    },
    /// A tab.
    Tab,
    /// A pane of a tab with several.
    Pane,
}

/// An agent named by a row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentMark {
    /// The tab that holds it.
    pub tab: u64,
    /// The pane that holds it.
    pub pane: u64,
    /// What it is doing.
    pub status: AgentStatus,
    /// Whether its conversation can be shown.
    pub readable: bool,
}

/// List the sessions, tabs and panes that match `filter`.
///
/// A match shows the rows above it too, because a pane means little without its session.
#[must_use]
pub fn rows(model: &Model, filter: &str) -> Vec<Row> {
    let filter = filter.trim().to_lowercase();
    let mut rows = Vec::new();
    for (name, session) in &model.sessions {
        let whole = filter.is_empty() || name.to_lowercase().contains(&filter);
        let below = tab_rows(model, name, session, if whole { "" } else { &filter });
        if !whole && below.is_empty() {
            continue;
        }
        let expanded = session.expanded || !filter.is_empty();
        let open = model.open_session() == Some(name);
        let usable = session.responsive && model.is_compatible(session) != Some(false);
        rows.push(Row {
            session: name.clone(),
            place: usable.then_some(Place::Current),
            level: Level::Session {
                expanded: (!below.is_empty()).then_some(expanded),
            },
            number: None,
            label: name.clone(),
            detail: session_detail(model, session),
            agent: None,
            waiting: session.layout.as_ref().map_or(0, |layout| {
                layout
                    .tabs
                    .iter()
                    .flat_map(|tab| &tab.panes)
                    .filter(|pane| is_waiting(pane))
                    .count()
            }),
            // With its tabs in view, the active one of them is the better marker.
            current: open && (!expanded || below.is_empty()),
            stale: session.stale || !session.responsive,
        });
        if expanded {
            rows.extend(below);
        }
    }
    rows
}

fn session_detail(model: &Model, session: &Session) -> String {
    if model.is_compatible(session) == Some(false) {
        return session.vvmx.map_or_else(
            || "another version".to_owned(),
            |version| format!("needs vvmux for protocol {version}"),
        );
    }
    if !session.responsive {
        return "not answering".to_owned();
    }
    match &session.layout {
        None if session.stale => "cannot be read".to_owned(),
        None => "…".to_owned(),
        Some(layout) => match layout.tabs.len() {
            1 => "1 tab".to_owned(),
            count => format!("{count} tabs"),
        },
    }
}

fn tab_rows(model: &Model, name: &str, session: &Session, filter: &str) -> Vec<Row> {
    let Some(layout) = &session.layout else {
        return Vec::new();
    };
    let open = model.open_session() == Some(name);
    let mut rows = Vec::new();
    for (index, tab) in layout.tabs.iter().enumerate() {
        let several = tab.panes.len() > 1;
        let label = tab_label(tab, index);
        let active = open && layout.active_tab == Some(tab.id);
        let matches = |text: &str| filter.is_empty() || text.to_lowercase().contains(filter);
        let panes = tab
            .panes
            .iter()
            .filter(|_| several)
            .map(|pane| Row {
                session: name.to_owned(),
                place: Some(Place::Pane {
                    tab: tab.id,
                    pane: pane.id,
                }),
                level: Level::Pane,
                number: None,
                label: pane_label(pane),
                detail: pane_detail(pane, false),
                agent: mark(tab, pane),
                waiting: 0,
                current: active && tab.focused_pane == Some(pane.id),
                stale: session.stale,
            })
            .filter(|row| matches(&label) || matches(&row.label) || matches(&row.detail))
            .collect::<Vec<_>>();
        let only = tab.panes.first().filter(|_| !several);
        let detail = only
            .map(|pane| pane_detail(pane, tab.name.is_some()))
            .unwrap_or_default();
        if !matches(&label) && !matches(&detail) && panes.is_empty() {
            continue;
        }
        rows.push(Row {
            session: name.to_owned(),
            place: Some(Place::Tab(tab.id)),
            level: Level::Tab,
            number: Some(index + 1),
            // Saying “claude · claude” would only take up room.
            detail: if detail == label {
                String::new()
            } else {
                detail
            },
            label,
            agent: only.and_then(|pane| mark(tab, pane)),
            waiting: 0,
            current: active && panes.is_empty(),
            stale: session.stale,
        });
        rows.extend(panes);
    }
    rows
}

fn is_waiting(pane: &Pane) -> bool {
    pane.agent
        .as_ref()
        .is_some_and(|agent| agent.status == AgentStatus::Blocked)
}

fn mark(tab: &Tab, pane: &Pane) -> Option<AgentMark> {
    pane.agent.as_ref().map(|agent| AgentMark {
        tab: tab.id,
        pane: pane.id,
        status: agent.status,
        readable: chat::is_supported(&agent.kind),
    })
}

/// What to call a tab: the user's own name for it first, then what is going on inside.
#[must_use]
pub fn tab_label(tab: &Tab, index: usize) -> String {
    let focused = tab
        .panes
        .iter()
        .find(|pane| Some(pane.id) == tab.focused_pane)
        .or(tab.panes.first());
    tab.name
        .clone()
        .or_else(|| focused.and_then(|pane| pane.name.clone()))
        .or_else(|| focused.and_then(agent_label))
        .or_else(|| focused.and_then(activity))
        .unwrap_or_else(|| format!("Tab {}", index + 1))
}

/// What to call a pane.
#[must_use]
pub fn pane_label(pane: &Pane) -> String {
    pane.name
        .clone()
        .or_else(|| agent_label(pane))
        .or_else(|| activity(pane))
        .or_else(|| pane.title.clone())
        .unwrap_or_else(|| format!("Pane {}", pane.id))
}

/// What to call an agent.
#[must_use]
pub fn agent_label(pane: &Pane) -> Option<String> {
    pane.agent
        .as_ref()
        .map(|agent| agent.alias.clone().unwrap_or_else(|| agent.label.clone()))
}

/// The running program and where it runs.
fn activity(pane: &Pane) -> Option<String> {
    match (&pane.program, &pane.directory) {
        // A shell is what every pane runs when nothing is happening, so its place says more.
        (Some(program), Some(directory)) if is_shell(program) => Some(directory.clone()),
        (Some(program), Some(directory)) => Some(format!("{program} · {directory}")),
        (Some(text), None) | (None, Some(text)) => Some(text.clone()),
        (None, None) => None,
    }
}

fn is_shell(program: &str) -> bool {
    // A login shell's name starts with a hyphen.
    matches!(
        program.trim_start_matches('-'),
        "sh" | "bash" | "zsh" | "fish" | "nu" | "ksh" | "dash" | "tcsh" | "csh" | "pwsh"
    )
}

/// What the label leaves out: why an agent waits, or what goes on under a chosen name.
fn pane_detail(pane: &Pane, named: bool) -> String {
    match &pane.agent {
        Some(agent) if agent.status == AgentStatus::Blocked => agent
            .message
            .clone()
            .unwrap_or_else(|| status_text(agent.status).to_owned()),
        _ if pane.collapsed => "folded".to_owned(),
        Some(_) => pane.directory.clone().unwrap_or_default(),
        None if named || pane.name.is_some() => activity(pane).unwrap_or_default(),
        None => String::new(),
    }
}

/// A status in words.
#[must_use]
pub fn status_text(status: AgentStatus) -> &'static str {
    match status {
        AgentStatus::Blocked => "Needs you",
        AgentStatus::Done => "Done",
        AgentStatus::Working => "Working",
        AgentStatus::Idle => "Idle",
        AgentStatus::Unknown => "Unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::sample;

    fn outline(rows: &[Row]) -> Vec<String> {
        rows.iter()
            .map(|row| {
                let depth = match row.level {
                    Level::Session { .. } => 0,
                    Level::Tab => 1,
                    Level::Pane => 2,
                };
                let current = if row.current { "*" } else { "" };
                format!(
                    "{}{current}{} | {}",
                    "  ".repeat(depth),
                    row.label,
                    row.detail
                )
            })
            .collect()
    }

    #[test]
    fn sessions_unfold_into_tabs_and_shared_tabs_into_panes() {
        let model = sample::model();
        assert_eq!(
            outline(&rows(&model, "")),
            [
                "api | 3 tabs",
                "  editor | vim · api",
                "  review | ",
                "    *reviewer | Run the migration?",
                "    cargo · api | ",
                "  api | ",
                "docs | 1 tab",
                "  Codex | site",
                "old | needs vvmux for protocol 23",
                "stuck | not answering",
            ]
        );
        assert_eq!(rows(&model, "")[0].waiting, 1);
        assert_eq!(rows(&model, "").last().unwrap().place, None);
    }

    #[test]
    fn filtering_keeps_the_way_to_each_match() {
        let model = sample::model();
        assert_eq!(
            outline(&rows(&model, "MIGRATION")),
            [
                "api | 3 tabs",
                "  review | ",
                "    *reviewer | Run the migration?"
            ]
        );
        assert_eq!(
            outline(&rows(&model, "docs")).len(),
            2,
            "a session brings its tabs"
        );
        assert!(rows(&model, "nothing like this").is_empty());
    }

    #[test]
    fn folding_moves_the_marker_to_the_session() {
        let mut model = sample::model();
        model.toggle("api");
        let rows = rows(&model, "");
        assert_eq!(rows[1].session, "docs");
        assert!(rows[0].current);
        assert_eq!(
            rows[0].waiting, 1,
            "a folded session still says that someone waits"
        );
    }

    #[test]
    fn an_unnamed_empty_tab_is_numbered_from_one() {
        let tab = Tab {
            id: 9,
            name: None,
            focused_pane: None,
            sync_input: false,
            panes: vec![],
        };
        assert_eq!(tab_label(&tab, 0), "Tab 1");
        assert_eq!(
            pane_label(&Pane {
                id: 4,
                ..Pane::default()
            }),
            "Pane 4"
        );
    }
}
