//! Guarded multi-step requests, sent as `vvmux msg run-plan` documents.
//!
//! Every plan that acts on a session starts by asserting which server it is talking to, on the
//! same connection as the action. A session name can be reused between the moment a row was drawn
//! and the moment it was clicked, and this is what keeps the click from reaching the newcomer.

// Rust guideline compliant 2026-10-07

use std::fmt;

use serde_json::{Value, json};

use super::wire::AgentStatus;

/// The plan format this app writes.
const PLAN_VERSION: u16 = 1;
/// Longest a tab or pane switch may take to settle on the server.
const NAVIGATE_TIMEOUT_MS: u64 = 2_000;
/// Longest to wait for an agent to react to a prompt. Agents answer within a second or two, and
/// `vvmux` reports a stalled one earlier than this.
pub const PROMPT_TIMEOUT_MS: u64 = 15_000;

/// Where in a session to go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// Wherever the session already is.
    Current,
    /// This tab.
    Tab(u64),
    /// This pane, in this tab.
    Pane {
        /// The tab that holds the pane.
        tab: u64,
        /// The pane.
        pane: u64,
    },
}

/// An ordered list of steps.
#[derive(Clone, Default)]
pub struct Plan {
    steps: Vec<Value>,
}

impl fmt::Debug for Plan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Plan")
            .field("steps", &self.steps.len())
            .finish_non_exhaustive()
    }
}

impl Plan {
    /// Start a plan that acts on nothing but `instance`.
    #[must_use]
    pub fn on(instance: &str) -> Self {
        Self::default().step(json!({
            "id": "verify",
            "method": "layout",
            "assert": {"result_pointer": "/session_instance", "result_equals": instance},
        }))
    }

    pub(super) fn step(mut self, step: Value) -> Self {
        self.steps.push(step);
        self
    }

    /// Read the whole tree and every pane's details.
    #[must_use]
    pub fn read_layout() -> Self {
        Self::default()
            .step(json!({"id": "layout", "method": "layout"}))
            .step(json!({"id": "panes", "method": "list_panes"}))
    }

    /// Read what an agent says about its own conversation.
    #[must_use]
    pub fn read_conversation(instance: &str, pane: u64) -> Self {
        Self::on(instance).step(json!({"id": "pane", "method": "inspect", "pane_id": pane}))
    }

    /// Show `place` to everyone attached to the session.
    ///
    /// `revision` is the tree the user was looking at. If it has changed, nothing moves.
    #[must_use]
    pub fn go_to(instance: &str, revision: u64, place: Place) -> Self {
        let plan = Self::on(instance);
        let expect = json!({"layout_sequence": revision});
        match place {
            Place::Current => plan,
            Place::Tab(tab) => plan
                .step(json!({
                    "id": "select", "method": "select_tab", "expect": expect,
                    "params": {"tab": {"id": tab}, "wait": null, "timeout_ms": NAVIGATE_TIMEOUT_MS},
                }))
                .step(confirm_tab(tab)),
            Place::Pane { tab, pane } => plan
                .step(json!({
                    "id": "focus", "method": "focus", "pane_id": pane, "expect": expect,
                }))
                .step(confirm_tab(tab)),
        }
    }

    /// Open a tab and make it the active one.
    #[must_use]
    pub fn new_tab(instance: &str) -> Self {
        Self::on(instance)
            .step(json!({
                "id": "create", "method": "new_tab", "params": {}, "bind": {"pane": "/pane_id"},
            }))
            .step(json!({"id": "focus", "method": "focus", "pane_id": {"$ref": "pane"}}))
    }

    /// Give an agent a new prompt, provided it is still the agent the user was looking at.
    ///
    /// The status assertion matters as much as the identity one. An agent that has since asked a
    /// question is showing a dialog, and typed text followed by Enter would answer it.
    ///
    /// Returns `None` for a status in which a prompt must not be sent.
    #[must_use]
    pub fn prompt(
        instance: &str,
        pane: u64,
        kind: &str,
        status: AgentStatus,
        text: &str,
    ) -> Option<Self> {
        let status = status.wire().filter(|_| status.accepts_prompt())?;
        Some(
            Self::on(instance)
                .step(json!({
                    "id": "agent", "method": "inspect", "pane_id": pane,
                    "assert": {"result_pointer": "/pane/agent/kind", "result_equals": kind},
                }))
                .step(json!({
                    "id": "ready", "method": "inspect", "pane_id": pane,
                    "assert": {"result_pointer": "/pane/agent/status", "result_equals": status},
                }))
                .step(json!({
                    "id": "prompt", "method": "agent_prompt", "pane_id": pane,
                    "params": {
                        "text": text, "wait": true, "until": ["working", "blocked"],
                        "timeout_ms": PROMPT_TIMEOUT_MS,
                    },
                })),
        )
    }

    /// Bind a prompt to the conversation whose messages were displayed.
    pub(super) fn guard_conversation(mut self, conversation: &super::wire::Conversation) -> Self {
        for (field, value) in [("id", &conversation.id), ("path", &conversation.path)] {
            if let Some(value) = value {
                self.steps.insert(1, json!({
                    "id": format!("conversation_{field}"), "method":"inspect",
                    "pane_id": self.steps[1]["pane_id"],
                    "assert":{"result_pointer":format!("/pane/agent/agent_session/{field}"), "result_equals":value}
                }));
            }
        }
        self
    }

    /// The document to hand to `run-plan`.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        json!({"version": PLAN_VERSION, "steps": self.steps})
            .to_string()
            .into_bytes()
    }

    /// Check a complete reply against this plan and return each step's result, in order.
    ///
    /// # Errors
    ///
    /// Returns the step that failed, or [`Failure::Garbled`] when the reply does not account for
    /// every step. Nothing is assumed to have succeeded without its own confirmation.
    pub fn check(&self, reply: &[u8]) -> Result<Vec<Value>, Failure> {
        let mut records = reply
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
            .map(serde_json::from_slice::<Value>);
        let mut next = || records.next().and_then(Result::ok).ok_or(Failure::Garbled);

        let started = next()?;
        if started["type"] != "plan_started" || started["mode"] != "execute" {
            return Err(Failure::Garbled);
        }
        let mut results = Vec::with_capacity(self.steps.len());
        for step in &self.steps {
            let mut record = next()?;
            if record["type"] != "step" || record["id"] != step["id"] {
                return Err(Failure::Garbled);
            }
            if record["status"] != "ok" {
                return Err(Failure::refused(
                    step["id"].as_str().unwrap_or_default(),
                    record["error"].as_str().unwrap_or_default(),
                ));
            }
            results.push(record["result"].take());
        }
        let completed = next()?;
        if completed["type"] == "plan_completed" && completed["status"] == "ok" {
            Ok(results)
        } else {
            Err(Failure::Garbled)
        }
    }
}

fn confirm_tab(tab: u64) -> Value {
    json!({
        "id": "confirm", "method": "layout",
        "assert": {"result_pointer": "/active_tab_id", "result_equals": tab},
    })
}

/// Why a plan did not complete.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    /// Another server owns this session name now. Nothing was done.
    Replaced,
    /// The tree changed since the user looked at it. Nothing was done.
    Moved,
    /// The tab or pane no longer exists. Nothing was done.
    Gone,
    /// The pane no longer hosts the agent, or the agent is no longer at its prompt.
    AgentChanged,
    /// The text was typed but the agent did not react to it.
    Stalled,
    /// `vvmux` refused a step for a reason identified by this code.
    Refused(String),
    /// The reply was incomplete or unreadable, so the outcome is unknown.
    Garbled,
}

impl Failure {
    fn refused(step: &str, error: &str) -> Self {
        // Errors read `code: explanation`. Only the code is stable, and the explanation can quote
        // program-supplied text, so the code alone is kept.
        let code = error.split(':').next().unwrap_or_default().trim();
        match (step, code) {
            ("verify", _) => Self::Replaced,
            ("agent" | "ready", "assertion failed") | (_, "agent_not_ready") => Self::AgentChanged,
            (_, "invalid_state" | "assertion failed") => Self::Moved,
            (_, "pane_not_found" | "tab_not_found") => Self::Gone,
            ("prompt", "agent_prompt_stalled" | "timeout") => Self::Stalled,
            _ => Self::Refused(
                code.chars()
                    .filter(|character| character.is_ascii_alphanumeric() || *character == '_')
                    .take(64)
                    .collect(),
            ),
        }
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Replaced => f.write_str("This session was replaced by a new one"),
            Self::Moved => f.write_str("The session changed. Try again"),
            Self::Gone => f.write_str("That tab or pane is gone"),
            Self::AgentChanged => f.write_str("The agent is no longer at its prompt"),
            Self::Stalled => f.write_str("The agent did not react"),
            Self::Refused(code) if code.is_empty() => f.write_str("vvmux refused the request"),
            Self::Refused(code) => write!(f, "vvmux refused the request ({code})"),
            Self::Garbled => f.write_str("The outcome is unknown"),
        }
    }
}

impl std::error::Error for Failure {}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(lines: &[Value]) -> Vec<u8> {
        let mut reply = Vec::new();
        for line in lines {
            reply.extend_from_slice(line.to_string().as_bytes());
            reply.push(b'\n');
        }
        reply
    }

    fn started() -> Value {
        json!({"type": "plan_started", "mode": "execute", "version": 1, "steps": 1})
    }

    fn ok(id: &str, result: Value) -> Value {
        json!({"type": "step", "id": id, "status": "ok", "result": result})
    }

    fn failed(id: &str, error: &str) -> Value {
        json!({"type": "step", "id": id, "status": "error", "error": error})
    }

    fn completed(status: &str) -> Value {
        json!({"type": "plan_completed", "status": status, "failures": 0})
    }

    fn document(plan: &Plan) -> Value {
        serde_json::from_slice(&plan.to_bytes()).unwrap()
    }

    #[test]
    fn every_action_starts_by_verifying_the_server() {
        let prompt = Plan::prompt("i", 3, "claude", AgentStatus::Idle, "hi").unwrap();
        for plan in [
            Plan::go_to("i", 4, Place::Tab(7)),
            Plan::go_to("i", 4, Place::Pane { tab: 7, pane: 9 }),
            Plan::new_tab("i"),
            Plan::read_conversation("i", 3),
            prompt,
        ] {
            let first = &document(&plan)["steps"][0];
            assert_eq!(first["assert"]["result_pointer"], "/session_instance");
            assert_eq!(first["assert"]["result_equals"], "i");
        }
    }

    #[test]
    fn navigation_carries_the_revision_the_user_saw() {
        for place in [Place::Tab(7), Place::Pane { tab: 7, pane: 9 }] {
            let steps = document(&Plan::go_to("i", 12, place));
            assert_eq!(steps["steps"][1]["expect"]["layout_sequence"], 12);
            assert_eq!(steps["steps"][2]["assert"]["result_equals"], 7);
        }
    }

    #[test]
    fn a_prompt_is_only_built_for_an_agent_at_its_prompt() {
        for status in [
            AgentStatus::Blocked,
            AgentStatus::Working,
            AgentStatus::Unknown,
        ] {
            assert!(Plan::prompt("i", 3, "claude", status, "yes").is_none());
        }
        let steps = document(&Plan::prompt("i", 3, "claude", AgentStatus::Done, "hi").unwrap());
        assert_eq!(steps["steps"][2]["assert"]["result_equals"], "done");
        assert_eq!(steps["steps"][3]["method"], "agent_prompt");
    }

    #[test]
    fn a_complete_reply_yields_each_result() {
        let plan = Plan::read_layout();
        let results = plan
            .check(&reply(&[
                started(),
                ok("layout", json!({"a": 1})),
                ok("panes", Value::Null),
                completed("ok"),
            ]))
            .unwrap();
        assert_eq!(results, [json!({"a": 1}), Value::Null]);
    }

    #[test]
    fn partial_and_reordered_replies_are_not_success() {
        let plan = Plan::read_layout();
        for lines in [
            vec![],
            vec![started()],
            vec![started(), ok("layout", Value::Null)],
            vec![
                started(),
                ok("panes", Value::Null),
                ok("layout", Value::Null),
                completed("ok"),
            ],
            vec![
                started(),
                ok("layout", Value::Null),
                ok("panes", Value::Null),
            ],
            vec![json!({"type": "plan_started", "mode": "validate"})],
        ] {
            assert_eq!(
                plan.check(&reply(&lines)),
                Err(Failure::Garbled),
                "{lines:?}"
            );
        }
        assert_eq!(plan.check(b"{\"type\":\"plan_sta"), Err(Failure::Garbled));
    }

    #[test]
    fn refusals_say_what_the_user_can_act_on() {
        let assertion =
            "assertion failed: result at \"/x\" differs from result_equals or is absent";
        let go = Plan::go_to("i", 1, Place::Tab(7));
        assert_eq!(
            go.check(&reply(&[started(), failed("verify", assertion)])),
            Err(Failure::Replaced)
        );
        let refused = |plan: &Plan, before: &[&str], id: &str, error: &str| {
            let mut lines = vec![started()];
            lines.extend(before.iter().map(|id| ok(id, Value::Null)));
            lines.push(failed(id, error));
            plan.check(&reply(&lines)).unwrap_err()
        };
        assert_eq!(
            refused(
                &go,
                &["verify"],
                "select",
                "invalid_state: layout sequence is 3"
            ),
            Failure::Moved
        );
        assert_eq!(
            refused(&go, &["verify"], "select", "tab_not_found: no tab 7"),
            Failure::Gone
        );
        let prompt = Plan::prompt("i", 3, "claude", AgentStatus::Idle, "hi").unwrap();
        assert_eq!(
            refused(&prompt, &["verify", "agent"], "ready", assertion),
            Failure::AgentChanged
        );
        assert_eq!(
            refused(
                &prompt,
                &["verify", "agent", "ready"],
                "prompt",
                "agent_prompt_stalled: x"
            ),
            Failure::Stalled
        );
        assert_eq!(
            refused(&go, &["verify"], "select", "lease_held: by \"secret\""),
            Failure::Refused("lease_held".into())
        );
    }
}
