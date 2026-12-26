//! Reading Codex's conversation files.

// Rust guideline compliant 2026-10-07

use std::sync::Arc;

use serde_json::Value;

use super::{Body, Entries, Item, MAX_TEXT_BYTES, bounded, entry_id};

/// Openings of messages Codex sends in the user's name to describe the environment.
const ENVIRONMENT_OPENINGS: [&str; 2] = ["<", "# AGENTS.md instructions"];

/// Builds entries from Codex records.
#[derive(Debug, Default)]
pub(super) struct Parser {
    entries: Entries,
}

impl Parser {
    /// Take in one line of the file.
    pub(super) fn line(&mut self, offset: u64, line: &[u8]) {
        let Ok(record) = serde_json::from_slice::<Value>(line) else {
            return;
        };
        let payload = &record["payload"];
        let id = entry_id(offset, 0);
        match (record["type"].as_str(), payload["type"].as_str()) {
            (Some("response_item"), Some("message")) => {
                if let Some(body) = message(payload) {
                    self.entries.push(id, body);
                }
            }
            (
                Some("response_item"),
                Some("function_call" | "custom_tool_call" | "local_shell_call"),
            ) => {
                let request = request(payload);
                self.entries.start_tool(
                    id,
                    payload["call_id"].as_str().unwrap_or_default(),
                    payload["name"].as_str().unwrap_or("shell"),
                    &request,
                    &request,
                );
            }
            (Some("response_item"), Some("function_call_output" | "custom_tool_call_output")) => {
                self.entries.finish_tool(
                    payload["call_id"].as_str().unwrap_or_default(),
                    &text_of(&payload["output"]),
                    payload["output"]["success"] == false,
                );
            }
            (Some("compacted"), _) => {
                self.entries
                    .push(id, Body::Notice("Conversation compacted".into()));
            }
            (Some("event_msg"), Some("turn_aborted")) => {
                self.entries.push(id, Body::Notice("Interrupted".into()));
            }
            _ => {}
        }
    }

    /// The conversation so far.
    pub(super) fn items(&self) -> Vec<Arc<Item>> {
        self.entries.items.iter().map(Arc::clone).collect()
    }
}

fn message(payload: &Value) -> Option<Body> {
    let text = bounded(text_of(&payload["content"]).trim(), MAX_TEXT_BYTES);
    if text.is_empty() {
        return None;
    }
    match payload["role"].as_str()? {
        "assistant" => Some(Body::Agent(text)),
        "user"
            if !ENVIRONMENT_OPENINGS
                .iter()
                .any(|opening| text.starts_with(opening)) =>
        {
            Some(Body::User(text))
        }
        _ => None,
    }
}

/// What a tool was asked to do, whichever way the call records it.
fn request(payload: &Value) -> String {
    if let Some(input) = payload["input"].as_str() {
        return input.to_owned();
    }
    // Function arguments are a JSON document inside a string.
    let arguments = payload["arguments"].as_str().unwrap_or_default();
    let parsed = serde_json::from_str::<Value>(arguments).unwrap_or_default();
    let command = [
        &parsed["command"],
        &parsed["cmd"],
        &payload["action"]["command"],
    ]
    .into_iter()
    .find(|command| !command.is_null());
    match command {
        Some(Value::String(command)) => command.clone(),
        Some(Value::Array(words)) => {
            let words = words.iter().filter_map(Value::as_str).collect::<Vec<_>>();
            // A shell wrapper hides what is being run behind the same two words every time.
            match words.as_slice() {
                [_, "-lc" | "-c", script] => (*script).to_owned(),
                words => words.join(" "),
            }
        }
        _ => arguments.to_owned(),
    }
}

/// Join the readable parts of a content or output value.
fn text_of(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => {
            let parts = blocks
                .iter()
                .filter_map(|block| match block["type"].as_str()? {
                    "input_text" | "output_text" | "text" => block["text"].as_str(),
                    "input_image" => Some("[Image]"),
                    _ => None,
                })
                .collect::<Vec<_>>();
            parts.join("\n")
        }
        Value::Object(_) => text_of(&content["content"]),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::Outcome;
    use super::*;

    fn read(payloads: &[(&str, Value)]) -> Vec<Body> {
        let mut parser = Parser::default();
        for (index, (kind, payload)) in payloads.iter().enumerate() {
            let line = json!({"type": kind, "payload": payload}).to_string();
            parser.line(index as u64, line.as_bytes());
        }
        parser
            .items()
            .iter()
            .map(|item| item.body.clone())
            .collect()
    }

    fn message(role: &str, text: &str) -> (&'static str, Value) {
        let kind = if role == "assistant" {
            "output_text"
        } else {
            "input_text"
        };
        (
            "response_item",
            json!({"type": "message", "role": role, "content": [{"type": kind, "text": text}]}),
        )
    }

    #[test]
    fn speech_is_separated_from_instructions() {
        let bodies = read(&[
            ("session_meta", json!({"id": "x"})),
            message("developer", "You are Codex."),
            message("user", "# AGENTS.md instructions for /work"),
            message("user", "<environment_context>…</environment_context>"),
            message("user", "Fix the build"),
            message("assistant", "Looking at **CI**."),
            (
                "event_msg",
                json!({"type": "agent_message", "message": "Looking at **CI**."}),
            ),
            ("event_msg", json!({"type": "turn_aborted"})),
            ("compacted", json!({"message": ""})),
        ]);
        assert_eq!(
            bodies,
            [
                Body::User("Fix the build".into()),
                Body::Agent("Looking at **CI**.".into()),
                Body::Notice("Interrupted".into()),
                Body::Notice("Conversation compacted".into())
            ]
        );
    }

    #[test]
    fn each_way_of_calling_a_tool_is_read() {
        let bodies = read(&[
            (
                "response_item",
                json!({"type": "function_call", "name": "shell", "call_id": "1",
                       "arguments": "{\"command\":[\"bash\",\"-lc\",\"cargo test\"]}"}),
            ),
            (
                "response_item",
                json!({"type": "custom_tool_call", "name": "apply_patch", "call_id": "2",
                       "input": "*** Begin Patch\n*** Update File: a.rs"}),
            ),
            (
                "response_item",
                json!({"type": "custom_tool_call_output", "call_id": "2",
                       "output": [{"type": "input_text", "text": "Done"}]}),
            ),
            (
                "response_item",
                json!({"type": "function_call_output", "call_id": "1", "output": "ok"}),
            ),
        ]);
        let tools = bodies
            .iter()
            .map(|body| match body {
                Body::Tool(tool) => (
                    tool.name.as_str(),
                    tool.summary.as_str(),
                    tool.output.as_str(),
                    tool.outcome,
                ),
                other => panic!("{other:?} is not a tool"),
            })
            .collect::<Vec<_>>();
        assert_eq!(
            tools,
            [
                ("shell", "cargo test", "ok", Outcome::Finished),
                ("apply_patch", "*** Begin Patch", "Done", Outcome::Finished)
            ]
        );
    }
}
