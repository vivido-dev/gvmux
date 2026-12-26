//! Typed views of the JSON that `vvmux` prints.
//!
//! Everything here is untrusted: a session's names, titles and messages come from programs
//! running inside it. Parsing keeps only what the app shows, bounds it, and strips control
//! characters.

// Rust guideline compliant 2026-10-07

use serde::Deserialize;
use serde_json::Value;

/// The inventory format this app understands.
const INVENTORY_SCHEMA: u32 = 1;
/// The layout format this app understands.
const LAYOUT_SCHEMA: u32 = 1;
/// Longest label kept, in characters. Longer ones could not be shown anyway.
const MAX_LABEL_CHARS: usize = 200;
/// Longest reason kept from a waiting agent, in characters.
const MAX_MESSAGE_CHARS: usize = 500;
/// Longest identity token kept, in bytes: session instances and nonces are far shorter.
const MAX_TOKEN_BYTES: usize = 256;

/// A session as the inventory lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed {
    /// The exact session name.
    pub name: String,
    /// Changes whenever a different server owns the name. It identifies the listing only:
    /// guards take [`Layout::instance`].
    pub nonce: String,
    /// Protocol version of the server, when it is known.
    pub vvmx: Option<u16>,
    /// Whether the server answered the probe.
    pub responsive: bool,
}

/// The result of one inventory scan.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Inventory {
    /// Protocol version of the selected program.
    pub client_vvmx: Option<u16>,
    /// Every session found, in the order reported.
    pub sessions: Vec<Listed>,
}

/// One consistent reading of a session.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Layout {
    /// The live server's identity, used by every guard.
    pub instance: String,
    /// Revision of the tab and pane tree.
    pub revision: u64,
    /// The tab every full-session client is showing.
    pub active_tab: Option<u64>,
    /// Tabs in display order.
    pub tabs: Vec<Tab>,
}

/// One tab.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Tab {
    /// Stable identity within the instance.
    pub id: u64,
    /// The name the user gave it, if any.
    pub name: Option<String>,
    /// The pane that receives input when the tab is active.
    pub focused_pane: Option<u64>,
    /// Whether typing goes to every pane at once.
    pub sync_input: bool,
    /// Panes in layout order.
    pub panes: Vec<Pane>,
}

/// One pane.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct Pane {
    /// Stable identity within the instance.
    pub id: u64,
    /// The name the user gave it, if any.
    pub name: Option<String>,
    /// The title its program set.
    pub title: Option<String>,
    /// Name of the foreground program.
    pub program: Option<String>,
    /// Last component of the working directory.
    pub directory: Option<String>,
    /// Whether the pane is folded away or an undisplayed float.
    pub collapsed: bool,
    /// The agent running in the pane, if one is recognized.
    pub agent: Option<Agent>,
}

/// An agent recognized in a pane.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Agent {
    /// Provider identifier such as `claude`.
    pub kind: String,
    /// Display name such as `Claude`.
    pub label: String,
    /// The alias the user gave it, if any.
    pub alias: Option<String>,
    /// What it is doing.
    pub status: AgentStatus,
    /// Why it is waiting, when it said so.
    pub message: Option<String>,
}

/// What an agent is doing, as `vvmux` reports it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentStatus {
    /// Waiting for a decision.
    Blocked,
    /// Finished, and nobody has looked yet.
    Done,
    /// Busy.
    Working,
    /// Ready for a prompt.
    Idle,
    /// A status this app does not know.
    #[default]
    Unknown,
}

impl AgentStatus {
    /// The wire spelling, or `None` for a status this app cannot name.
    #[must_use]
    pub fn wire(self) -> Option<&'static str> {
        match self {
            Self::Blocked => Some("blocked"),
            Self::Done => Some("done"),
            Self::Working => Some("working"),
            Self::Idle => Some("idle"),
            Self::Unknown => None,
        }
    }

    fn parse(value: &str) -> Self {
        match value {
            "blocked" => Self::Blocked,
            "done" => Self::Done,
            "working" => Self::Working,
            "idle" => Self::Idle,
            _ => Self::Unknown,
        }
    }

    /// Whether the agent is at its prompt, so that typed text starts a new turn.
    #[must_use]
    pub fn accepts_prompt(self) -> bool {
        matches!(self, Self::Idle | Self::Done)
    }
}

/// The conversation an agent reported for itself.
#[derive(Clone, PartialEq, Eq)]
pub struct Conversation {
    /// Provider identifier such as `claude`.
    pub kind: String,
    /// What the agent is doing.
    pub status: AgentStatus,
    /// The agent's own session identifier.
    pub id: Option<String>,
    /// The agent's own session file.
    pub path: Option<String>,
}

// The identifier and path name a private conversation, so they stay out of any debug output.
impl std::fmt::Debug for Conversation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Conversation")
            .field("kind", &self.kind)
            .field("status", &self.status)
            .field("id", &self.id.as_ref().map(|_| "<private>"))
            .field("path", &self.path.as_ref().map(|_| "<private>"))
            .finish()
    }
}

/// Read the output of `vvmux list --json`.
///
/// Returns `None` for a format this app does not understand, which is different from an empty
/// inventory.
#[must_use]
pub fn parse_inventory(bytes: &[u8]) -> Option<Inventory> {
    #[derive(Deserialize)]
    struct Raw {
        schema_version: u32,
        #[serde(default)]
        client_vvmx_version: Option<u16>,
        sessions: Vec<Row>,
    }
    #[derive(Deserialize)]
    struct Row {
        name: String,
        #[serde(default)]
        instance_nonce: Option<String>,
        #[serde(default)]
        vvmx_version: Option<u16>,
        // Builds that predate this field listed only sessions that had answered.
        #[serde(default = "answered")]
        responsive: bool,
    }
    fn answered() -> bool {
        true
    }

    let raw: Raw = serde_json::from_slice(bytes).ok()?;
    if raw.schema_version != INVENTORY_SCHEMA {
        return None;
    }
    let sessions = raw
        .sessions
        .into_iter()
        .filter(|row| valid_session_name(&row.name))
        .map(|row| Listed {
            name: row.name,
            nonce: row.instance_nonce.unwrap_or_default(),
            vvmx: row.vvmx_version,
            responsive: row.responsive,
        })
        .collect();
    Some(Inventory {
        client_vvmx: raw.client_vvmx_version,
        sessions,
    })
}

/// Whether `name` is acceptable to `vvmux` as a session name.
#[must_use]
pub fn valid_session_name(name: &str) -> bool {
    // The same rule as vvmux's `validate_session_name`.
    (1..=64).contains(&name.len())
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
}

/// Combine a `layout` result and a `list_panes` result read on one connection.
///
/// The layout decides which tabs and panes exist. Details of a pane the layout does not have are
/// dropped, and a pane without details still appears.
#[must_use]
pub fn parse_layout(layout: &Value, panes: &Value) -> Option<Layout> {
    if layout["schema_version"].as_u64()? != u64::from(LAYOUT_SCHEMA) {
        return None;
    }
    let details = panes["panes"].as_array();
    let tabs = layout["tabs"]
        .as_array()?
        .iter()
        .filter_map(|tab| {
            let panes = tab["panes"]
                .as_array()?
                .iter()
                .filter_map(|pane| {
                    let id = pane["pane_id"].as_u64()?;
                    let detail = details.and_then(|details| {
                        details
                            .iter()
                            .find(|detail| detail["pane_id"].as_u64() == Some(id))
                    });
                    Some(parse_pane(id, pane, detail))
                })
                .collect();
            Some(Tab {
                id: tab["tab_id"].as_u64()?,
                name: label(&tab["tab_name"]),
                focused_pane: tab["focused_pane_id"].as_u64(),
                sync_input: tab["sync_input"].as_bool().unwrap_or(false),
                panes,
            })
        })
        .collect();
    Some(Layout {
        instance: token(&layout["session_instance"])?,
        revision: layout["layout_sequence"].as_u64()?,
        active_tab: layout["active_tab_id"].as_u64(),
        tabs,
    })
}

fn parse_pane(id: u64, pane: &Value, detail: Option<&Value>) -> Pane {
    let null = Value::Null;
    let detail = detail.unwrap_or(&null);
    let process = &detail["process"];
    Pane {
        id,
        name: label(&pane["pane_name"]),
        title: label(&pane["title"]),
        // The last process of the foreground group is the one the user is looking at.
        program: process["foreground"]
            .as_array()
            .and_then(|group| group.last())
            .and_then(|program| basename(&program["name"])),
        directory: basename(&process["cwd"]).or_else(|| basename(&process["spawn_cwd"])),
        collapsed: pane["collapsed"].as_bool().unwrap_or(false),
        agent: parse_agent(&detail["agent"]),
    }
}

fn parse_agent(agent: &Value) -> Option<Agent> {
    let kind = token(&agent["kind"])?;
    Some(Agent {
        label: label(&agent["label"]).unwrap_or_else(|| kind.clone()),
        alias: label(&agent["alias"]),
        status: AgentStatus::parse(agent["status"].as_str().unwrap_or_default()),
        message: clean(agent["message"].as_str(), MAX_MESSAGE_CHARS),
        kind,
    })
}

/// Read the agent's own account of its conversation from an `inspect` result.
///
/// Returns `None` when no agent is recognized in the pane.
#[must_use]
pub fn parse_conversation(inspect: &Value) -> Option<Conversation> {
    let agent = &inspect["pane"]["agent"];
    Some(Conversation {
        kind: token(&agent["kind"])?,
        status: AgentStatus::parse(agent["status"].as_str().unwrap_or_default()),
        id: token(&agent["agent_session"]["id"]),
        path: agent["agent_session"]["path"]
            .as_str()
            .filter(|path| !path.is_empty() && !path.contains('\0'))
            .map(str::to_owned),
    })
}

fn token(value: &Value) -> Option<String> {
    let text = value.as_str()?;
    (!text.is_empty()
        && text.len() <= MAX_TOKEN_BYTES
        && text.bytes().all(|byte| byte.is_ascii_graphic()))
    .then(|| text.to_owned())
}

fn label(value: &Value) -> Option<String> {
    clean(value.as_str(), MAX_LABEL_CHARS)
}

fn basename(value: &Value) -> Option<String> {
    let path = value.as_str()?;
    let name = path.trim_end_matches('/').rsplit('/').next()?;
    // The root directory has no last component but is still worth naming.
    clean(
        Some(if name.is_empty() { "/" } else { name }),
        MAX_LABEL_CHARS,
    )
}

/// Make program-supplied text safe to show on one line.
#[must_use]
pub fn clean(text: Option<&str>, limit: usize) -> Option<String> {
    let text = text?
        .chars()
        .map(|character| {
            if character.is_whitespace() {
                ' '
            } else {
                character
            }
        })
        .filter(|character| !character.is_control() && !is_direction_override(*character))
        .take(limit)
        .collect::<String>();
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// Characters that reorder surrounding text, letting a title disguise the row it sits in.
fn is_direction_override(character: char) -> bool {
    matches!(character, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn current_and_older_inventories_are_understood() {
        let current = parse_inventory(
            br#"{"schema_version":1,"client_vvmx_version":31,"sessions":[
                {"name":"api","instance_nonce":"aa","pid":1,"responsive":true,"vvmx_version":31},
                {"name":"old","instance_nonce":"bb","pid":2,"responsive":false,"vvmx_version":23,
                 "error":"incompatible"}]}"#,
        )
        .unwrap();
        assert_eq!(current.client_vvmx, Some(31));
        assert_eq!(current.sessions[1].vvmx, Some(23));
        assert!(!current.sessions[1].responsive);

        let older = parse_inventory(
            br#"{"schema_version":1,"sessions":[{"name":"api","instance_nonce":"aa","pid":1}]}"#,
        )
        .unwrap();
        assert_eq!(older.client_vvmx, None);
        assert!(older.sessions[0].responsive);
    }

    #[test]
    fn an_unknown_inventory_is_not_mistaken_for_an_empty_one() {
        assert_eq!(
            parse_inventory(br#"{"schema_version":2,"sessions":[]}"#),
            None
        );
        assert_eq!(parse_inventory(b"no sessions"), None);
        assert_eq!(
            parse_inventory(br#"{"schema_version":1,"sessions":[]}"#),
            Some(Inventory::default())
        );
    }

    #[test]
    fn a_pane_without_details_still_appears() {
        let layout = json!({
            "schema_version": 1, "session_instance": "i", "layout_sequence": 4,
            "active_tab_id": 2,
            "tabs": [{"tab_id": 2, "tab_name": "build", "focused_pane_id": 9, "sync_input": true,
                "panes": [{"pane_id": 8, "pane_name": null, "title": null, "collapsed": true},
                          {"pane_id": 9, "pane_name": "tests", "title": "x", "collapsed": false}]}],
        });
        let panes = json!({"panes": [
            {"pane_id": 9,
             "process": {"cwd": "/Users/me/api", "foreground": [{"name": "/bin/zsh"}, {"name": "cargo"}]},
             "agent": {"kind": "claude", "label": "Claude", "status": "blocked", "alias": null,
                       "message": "Run\nit?"}},
            {"pane_id": 77, "process": {}, "agent": null},
        ]});
        let layout = parse_layout(&layout, &panes).unwrap();
        let tab = &layout.tabs[0];
        assert_eq!(tab.panes.len(), 2);
        assert!(tab.sync_input);
        assert_eq!(
            tab.panes[0],
            Pane {
                id: 8,
                collapsed: true,
                ..Pane::default()
            }
        );
        assert_eq!(tab.panes[1].program.as_deref(), Some("cargo"));
        assert_eq!(tab.panes[1].directory.as_deref(), Some("api"));
        let agent = tab.panes[1].agent.as_ref().unwrap();
        assert_eq!(agent.status, AgentStatus::Blocked);
        assert_eq!(agent.message.as_deref(), Some("Run it?"));
    }

    #[test]
    fn hostile_text_cannot_leave_its_row() {
        assert_eq!(
            clean(Some("\u{1b}[31mred\u{7}\n\u{202e}evil"), 50).as_deref(),
            Some("[31mred evil")
        );
        assert_eq!(clean(Some(" \n\t "), 50), None);
        assert_eq!(clean(Some(&"x".repeat(900)), 10).unwrap().len(), 10);
    }

    #[test]
    fn a_reported_conversation_is_never_printed() {
        let conversation = parse_conversation(&json!({"pane": {"agent": {
            "kind": "claude", "status": "idle",
            "agent_session": {"id": "secret-id", "path": "/home/me/secret-id.jsonl"}}}}))
        .unwrap();
        assert_eq!(conversation.id.as_deref(), Some("secret-id"));
        let printed = format!("{conversation:?}");
        assert!(!printed.contains("secret-id"), "{printed}");
        assert_eq!(parse_conversation(&json!({"pane": {"agent": null}})), None);
    }

    #[test]
    fn session_names_follow_the_vvmux_rule() {
        for name in ["api", "-dash", "a.b_c-1", &"x".repeat(64)] {
            assert!(valid_session_name(name), "{name}");
        }
        for name in ["", ".hidden", "two words", "a/b", "é", &"x".repeat(65)] {
            assert!(!valid_session_name(name), "{name}");
        }
    }
}
