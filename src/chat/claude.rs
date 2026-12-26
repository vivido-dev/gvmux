//! Reading Claude Code's conversation files.
//!
//! Each line is one record with a `uuid` and a `parentUuid`. Rewinding a conversation does not
//! delete anything: it continues from an earlier record, which leaves the abandoned turns in the
//! file. Following the parents back from the last record gives the conversation as it stands.

// Rust guideline compliant 2026-10-07

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use serde_json::Value;

use super::{Body, Entries, Item, MAX_TEXT_BYTES, bounded, entry_id};

/// Request fields that best describe a tool use, most telling first.
const SUMMARY_FIELDS: [&str; 10] = [
    "command",
    "file_path",
    "notebook_path",
    "path",
    "pattern",
    "query",
    "url",
    "skill",
    "description",
    "prompt",
];

/// Builds entries from Claude Code records.
#[derive(Debug, Default)]
pub(super) struct Parser {
    entries: Entries,
    /// The record each entry came from.
    origins: HashMap<u64, String>,
    /// Every record's predecessor, including records that show nothing.
    parents: HashMap<String, Option<String>>,
    /// The last record of the main conversation.
    leaf: Option<String>,
}

impl Parser {
    /// Take in one line of the file.
    pub(super) fn line(&mut self, offset: u64, line: &[u8]) {
        let Ok(record) = serde_json::from_slice::<Value>(line) else {
            return;
        };
        // A sidechain is a subagent's own conversation.
        if record["isSidechain"] == true {
            return;
        }
        let Some(uuid) = record["uuid"].as_str() else {
            return;
        };
        let parent = record["parentUuid"]
            .as_str()
            // A compaction starts over but remembers what it continues.
            .or_else(|| record["logicalParentUuid"].as_str());
        self.parents
            .insert(uuid.to_owned(), parent.map(str::to_owned));
        self.leaf = Some(uuid.to_owned());

        let mut bodies = Vec::new();
        match record["type"].as_str() {
            Some("user") => self.user(&record, &mut bodies),
            Some("assistant") => self.assistant(offset, uuid, &record),
            Some("system") if record["subtype"] == "compact_boundary" => {
                bodies.push(Body::Notice("Conversation compacted".into()));
            }
            Some("attachment") => bodies.extend(queued_prompt(&record["attachment"])),
            _ => {}
        }
        for (index, body) in bodies.into_iter().enumerate() {
            self.push(entry_id(offset, index), uuid, body);
        }
    }

    /// The conversation as it stands, without abandoned turns.
    pub(super) fn items(&self) -> Vec<Arc<Item>> {
        let current = self.current();
        // Everything before the oldest record that can be reached is kept: reading started
        // partway through the file, and its beginning is simply unknown.
        let first = self
            .entries
            .items
            .iter()
            .position(|item| self.is_in(item, &current))
            .unwrap_or(0);
        self.entries
            .items
            .iter()
            .enumerate()
            .filter(|(index, item)| *index < first || self.is_in(item, &current))
            .map(|(_, item)| Arc::clone(item))
            .collect()
    }

    fn is_in(&self, item: &Item, records: &HashSet<&str>) -> bool {
        self.origins
            .get(&item.id)
            .is_some_and(|origin| records.contains(origin.as_str()))
    }

    /// The last record and everything it follows from.
    fn current(&self) -> HashSet<&str> {
        let mut current = HashSet::new();
        let mut next = self.leaf.as_deref();
        while let Some(uuid) = next {
            // A cycle cannot happen in a well-formed file, and must not hang on another one.
            if !current.insert(uuid) {
                break;
            }
            next = self.parents.get(uuid).and_then(Option::as_deref);
        }
        current
    }

    fn push(&mut self, id: u64, uuid: &str, body: Body) {
        self.origins.insert(id, uuid.to_owned());
        self.entries.push(id, body);
    }

    fn user(&mut self, record: &Value, bodies: &mut Vec<Body>) {
        let content = &record["message"]["content"];
        if let Some(blocks) = content.as_array() {
            for block in blocks {
                if block["type"] == "tool_result"
                    && let Some(call) = block["tool_use_id"].as_str()
                {
                    self.entries.finish_tool(
                        call,
                        &text_of(&block["content"]),
                        block["is_error"] == true,
                    );
                }
            }
        }
        // Text the program added on the user's behalf is not something the user said.
        if record["isMeta"] == true || record["isCompactSummary"] == true {
            return;
        }
        if record["origin"]["kind"]
            .as_str()
            .is_some_and(|kind| kind != "human")
        {
            return;
        }
        bodies.extend(said(&text_of(content)));
    }

    fn assistant(&mut self, offset: u64, uuid: &str, record: &Value) {
        let Some(blocks) = record["message"]["content"].as_array() else {
            return;
        };
        for (index, block) in blocks.iter().enumerate() {
            let id = entry_id(offset, index);
            match block["type"].as_str() {
                Some("text") => {
                    let text = bounded(block["text"].as_str().unwrap_or_default(), MAX_TEXT_BYTES);
                    if !text.trim().is_empty() {
                        self.push(id, uuid, Body::Agent(text));
                    }
                }
                Some("tool_use") => {
                    let input = &block["input"];
                    let request = SUMMARY_FIELDS
                        .iter()
                        .find_map(|field| input[field].as_str())
                        .unwrap_or_default();
                    self.origins.insert(id, uuid.to_owned());
                    self.entries.start_tool(
                        id,
                        block["id"].as_str().unwrap_or_default(),
                        block["name"].as_str().unwrap_or("Tool"),
                        request,
                        request,
                    );
                }
                _ => {}
            }
        }
    }
}

/// A prompt typed while the agent was busy, recorded when the agent took it up.
fn queued_prompt(attachment: &Value) -> Option<Body> {
    let typed = attachment["type"] == "queued_command"
        && attachment["commandMode"] == "prompt"
        && attachment["origin"]["kind"]
            .as_str()
            .is_none_or(|kind| kind == "human");
    typed
        .then(|| said(&text_of(&attachment["prompt"])))
        .flatten()
}

/// Turn a user record's text into what to show for it.
fn said(text: &str) -> Option<Body> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with("[Request interrupted") {
        return Some(Body::Notice("Interrupted".into()));
    }
    if let Some(command) = tagged(trimmed, "command-name") {
        let arguments = tagged(trimmed, "command-args").unwrap_or_default();
        return Some(Body::Notice(
            bounded(&format!("{command} {arguments}"), MAX_TEXT_BYTES)
                .trim()
                .to_owned(),
        ));
    }
    if let Some(command) = tagged(trimmed, "bash-input") {
        return Some(Body::Notice(format!(
            "! {}",
            bounded(command, MAX_TEXT_BYTES)
        )));
    }
    // What remains in these is output and bookkeeping that the terminal does not show as speech.
    let machine = [
        "<local-command-",
        "<bash-stdout>",
        "<bash-stderr>",
        "<task-notification>",
        "<system-reminder>",
    ];
    if machine.iter().any(|prefix| trimmed.starts_with(prefix)) {
        return None;
    }
    Some(Body::User(bounded(trimmed, MAX_TEXT_BYTES)))
}

fn tagged<'text>(text: &'text str, tag: &str) -> Option<&'text str> {
    let after = text.split_once(&format!("<{tag}>"))?.1;
    Some(after.split_once(&format!("</{tag}>"))?.0.trim())
}

/// Join the readable parts of a content value.
fn text_of(content: &Value) -> String {
    if let Some(text) = content.as_str() {
        return text.to_owned();
    }
    let parts = content
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|block| match block["type"].as_str()? {
            "text" => block["text"].as_str(),
            "image" => Some("[Image]"),
            "document" => Some("[Document]"),
            _ => None,
        })
        .collect::<Vec<_>>();
    parts.join("\n")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::Outcome;
    use super::*;

    fn read(records: &[Value]) -> Vec<Body> {
        let mut parser = Parser::default();
        for (index, record) in records.iter().enumerate() {
            parser.line(index as u64, record.to_string().as_bytes());
        }
        parser
            .items()
            .iter()
            .map(|item| item.body.clone())
            .collect()
    }

    fn user(uuid: &str, parent: &str, content: Value) -> Value {
        json!({"type": "user", "uuid": uuid, "parentUuid": parent, "isSidechain": false,
               "message": {"role": "user", "content": content}})
    }

    fn agent(uuid: &str, parent: &str, content: Value) -> Value {
        json!({"type": "assistant", "uuid": uuid, "parentUuid": parent, "isSidechain": false,
               "message": {"role": "assistant", "content": [content]}})
    }

    fn says(text: &str) -> Value {
        json!({"type": "text", "text": text})
    }

    fn uses(call: &str, command: &str) -> Value {
        json!({"type": "tool_use", "id": call, "name": "Bash", "input": {"command": command}})
    }

    fn answers(call: &str, text: &str, failed: bool) -> Value {
        json!([{"type": "tool_result", "tool_use_id": call, "content": text, "is_error": failed}])
    }

    fn tools(bodies: &[Body]) -> Vec<(&str, &str, Outcome)> {
        bodies
            .iter()
            .filter_map(|body| match body {
                Body::Tool(tool) => {
                    Some((tool.summary.as_str(), tool.output.as_str(), tool.outcome))
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn parallel_tools_each_get_their_own_answer() {
        // The second answer is what the next message follows, so the first one is off the main
        // line of parents and still has to arrive.
        let bodies = read(&[
            user("1", "", json!("build it")),
            agent("2", "1", uses("a", "make")),
            agent("3", "2", uses("b", "make test")),
            user("4", "2", answers("a", "built", false)),
            user("5", "3", answers("b", "2 failed", true)),
            agent("6", "5", says("Two tests fail.")),
        ]);
        assert_eq!(bodies[0], Body::User("build it".into()));
        assert_eq!(
            tools(&bodies),
            [
                ("make", "built", Outcome::Finished),
                ("make test", "2 failed", Outcome::Failed)
            ]
        );
        assert_eq!(bodies[3], Body::Agent("Two tests fail.".into()));
    }

    #[test]
    fn a_rewound_turn_disappears() {
        let bodies = read(&[
            user("1", "", json!("first")),
            agent("2", "1", says("ok")),
            user("3", "2", json!("wrong turn")),
            agent("4", "3", says("sure")),
            user("5", "2", json!("better question")),
        ]);
        assert_eq!(
            bodies,
            [
                Body::User("first".into()),
                Body::Agent("ok".into()),
                Body::User("better question".into())
            ]
        );
    }

    #[test]
    fn a_conversation_joined_partway_keeps_its_beginning() {
        let bodies = read(&[
            agent("8", "7", says("tail of an earlier turn")),
            json!({"type": "system", "subtype": "compact_boundary", "uuid": "9",
                   "parentUuid": null, "logicalParentUuid": "missing"}),
            user("10", "9", json!("go on")),
        ]);
        assert_eq!(
            bodies,
            [
                Body::Agent("tail of an earlier turn".into()),
                Body::Notice("Conversation compacted".into()),
                Body::User("go on".into())
            ]
        );
    }

    #[test]
    fn only_the_users_own_words_are_shown_as_theirs() {
        let mut meta = user("2", "1", json!("Caveat: added by the program"));
        meta["isMeta"] = json!(true);
        let mut notification = user("3", "2", json!("a task finished"));
        notification["origin"] = json!({"kind": "task-notification"});
        let mut subagent = user("4", "3", json!("research this"));
        subagent["isSidechain"] = json!(true);
        let bodies = read(&[
            user(
                "1",
                "",
                json!("<command-name>/model</command-name>\n<command-args>opus</command-args>"),
            ),
            meta,
            notification,
            subagent,
            user(
                "5",
                "3",
                json!("<local-command-stdout>set</local-command-stdout>"),
            ),
            user("6", "5", json!("[Request interrupted by user]")),
            user(
                "7",
                "6",
                json!([{"type": "text", "text": "look"}, {"type": "image"}]),
            ),
            json!({"type": "attachment", "uuid": "8", "parentUuid": "7", "attachment": {
                "type": "queued_command", "commandMode": "prompt", "prompt": "and this"}}),
        ]);
        assert_eq!(
            bodies,
            [
                Body::Notice("/model opus".into()),
                Body::Notice("Interrupted".into()),
                Body::User("look\n[Image]".into()),
                Body::User("and this".into())
            ]
        );
    }

    #[test]
    fn damaged_and_circular_records_are_survived() {
        let mut parser = Parser::default();
        parser.line(0, b"{\"type\":\"user\",\"uuid\":");
        parser.line(1, b"[]");
        parser.line(2, b"null");
        parser.line(3, user("a", "b", json!("hello")).to_string().as_bytes());
        parser.line(4, agent("b", "a", says("hi")).to_string().as_bytes());
        assert_eq!(parser.items().len(), 2);
    }
}
