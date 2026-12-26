//! Following one session's events through `vvmux msg subscribe`.
//!
//! Events only say that something changed. The app always reads the session again rather than
//! patching what it shows, so a missed or reordered event costs a refresh and never correctness.

// Rust guideline compliant 2026-10-07

use std::io::{self, BufRead, BufReader};
use std::process::{Child, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde_json::Value;

use super::exe::Program;
use super::process::{self, Cancel};

/// Events that change what the sidebar or a chat shows. High-volume output events are left out
/// on purpose: they would turn a busy build into constant refreshing.
const WANTED: [&str; 13] = [
    "pane.opened",
    "pane.closed",
    "pane.exited",
    "pane.renamed",
    "pane.title_changed",
    "pane.directory_changed",
    "agent.status_changed",
    "agent.renamed",
    "tab.renamed",
    "layout.changed",
    "focus.changed",
    "config.changed",
    "session.started",
];
/// Largest event kept. A longer one is skipped as if it had been missed.
const MAX_RECORD_BYTES: usize = 2 * 1024 * 1024;
/// Longest a session may take to say which events it supports.
const CAPABILITIES_TIMEOUT: Duration = Duration::from_secs(2);

/// Something a session's event stream reported.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// The stream is connected to this instance; changes from now on will be reported.
    Ready {
        /// The connected server, when the build announces it.
        instance: Option<String>,
    },
    /// The session changed in a way worth reading again.
    Changed {
        /// The server that sent the event.
        instance: Option<String>,
        /// Whether an agent's status was what changed.
        agent: bool,
    },
    /// The session ended normally.
    Ended,
    /// The stream stopped for another reason. The session may be perfectly healthy.
    Lost,
}

/// A running event stream, stopped when dropped.
#[derive(Debug)]
pub struct Subscription {
    cancel: Cancel,
    child: Arc<Mutex<Option<Child>>>,
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.cancel.cancel();
        stop(&self.child);
    }
}

/// Follow `session`, calling `report` from a background thread.
///
/// `report` is called with [`Event::Ended`] or [`Event::Lost`] exactly once, unless the
/// subscription is dropped first.
pub fn subscribe(
    program: Program,
    session: &str,
    mut report: impl FnMut(Event) + Send + 'static,
) -> Subscription {
    let cancel = Cancel::default();
    let child = Arc::new(Mutex::new(None));
    let subscription = Subscription {
        cancel: cancel.clone(),
        child: Arc::clone(&child),
    };
    let target = format!("--target={session}");
    std::thread::spawn(move || {
        let last = follow(&program, &target, &cancel, &child, &mut report).unwrap_or(Event::Lost);
        stop(&child);
        if !cancel.is_cancelled() {
            report(last);
        }
    });
    subscription
}

/// Read events until the stream stops, returning how it did.
fn follow(
    program: &Program,
    target: &str,
    cancel: &Cancel,
    slot: &Mutex<Option<Child>>,
    report: &mut impl FnMut(Event),
) -> io::Result<Event> {
    let kinds = supported_events(program, target, cancel);
    if kinds.is_empty() {
        return Ok(Event::Lost);
    }
    let mut command = program.command();
    command.args(["msg", target, "subscribe", "--ready"]);
    for kind in &kinds {
        command.args(["--name", kind]);
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let stdout = child.stdout.take();
    // Publish the child before checking for cancellation. A drop that ran before this point found
    // an empty slot, so the check below has to be the one that catches it.
    slot.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .replace(child);
    if cancel.is_cancelled() {
        return Ok(Event::Lost);
    }
    let Some(stdout) = stdout else {
        return Ok(Event::Lost);
    };

    let mut reader = BufReader::new(stdout);
    let mut line = Vec::new();
    while let Some(complete) = read_record(&mut reader, &mut line, MAX_RECORD_BYTES)? {
        if cancel.is_cancelled() {
            return Ok(Event::Lost);
        }
        // An oversized or unreadable event still means that something happened.
        let event = if complete {
            parse(&line)
        } else {
            Some(Event::Changed {
                instance: None,
                agent: true,
            })
        };
        match event {
            Some(Event::Ended) => return Ok(Event::Ended),
            Some(event) => report(event),
            None => {}
        }
    }
    Ok(Event::Lost)
}

/// The wanted events this server knows. Asking for an unknown one would be refused outright.
fn supported_events(program: &Program, target: &str, cancel: &Cancel) -> Vec<&'static str> {
    let mut command = program.command();
    command.args(["msg", target, "capabilities"]);
    let Ok(finished) = process::run(command, None, CAPABILITIES_TIMEOUT, cancel) else {
        return Vec::new();
    };
    let Ok(capabilities) = serde_json::from_slice::<Value>(&finished.stdout) else {
        return Vec::new();
    };
    let offered = capabilities["event_kinds"].as_array();
    WANTED
        .into_iter()
        .filter(|wanted| {
            offered.is_some_and(|offered| offered.iter().any(|kind| kind.as_str() == Some(wanted)))
        })
        .collect()
}

fn parse(line: &[u8]) -> Option<Event> {
    let record = serde_json::from_slice::<Value>(line).ok()?;
    let instance = |value: &Value| value.as_str().map(str::to_owned);
    match record["type"].as_str()? {
        "ready" => Some(Event::Ready {
            instance: instance(&record["session_instance"]),
        }),
        "event" => Some(Event::Changed {
            instance: instance(&record["context"]["session_instance"]),
            agent: record["name"] == "agent.status_changed",
        }),
        // Some events were dropped before they reached us; anything may have changed.
        "gap" => Some(Event::Changed {
            instance: None,
            agent: true,
        }),
        "end" => Some(Event::Ended),
        _ => None,
    }
}

/// Read one line into `line`, without its terminator.
///
/// Returns whether the line fit within `limit`; the rest of a longer one is consumed and
/// discarded. Returns `None` at the end of the stream, where an unterminated line is not a
/// record.
fn read_record(
    reader: &mut impl BufRead,
    line: &mut Vec<u8>,
    limit: usize,
) -> io::Result<Option<bool>> {
    line.clear();
    let mut fits = true;
    loop {
        let available = match reader.fill_buf() {
            Ok(available) => available,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        if available.is_empty() {
            return Ok(None);
        }
        let end = available.iter().position(|byte| *byte == b'\n');
        let part = &available[..end.unwrap_or(available.len())];
        fits &= line.len() + part.len() <= limit;
        if fits {
            line.extend_from_slice(part);
        }
        let consumed = part.len() + usize::from(end.is_some());
        reader.consume(consumed);
        if end.is_some() {
            return Ok(Some(fits));
        }
    }
}

fn stop(slot: &Mutex<Option<Child>>) {
    let child = slot.lock().unwrap_or_else(PoisonError::into_inner).take();
    if let Some(mut child) = child {
        let _ = child.kill();
        let _ = child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_say_what_kind_of_change_happened() {
        assert_eq!(
            parse(br#"{"type":"ready","latest_sequence":15,"session_instance":"i"}"#),
            Some(Event::Ready {
                instance: Some("i".into())
            })
        );
        assert_eq!(
            parse(
                br#"{"type":"event","sequence":16,"name":"tab.renamed","payload":{},
                    "context":{"session_instance":"i"}}"#
            ),
            Some(Event::Changed {
                instance: Some("i".into()),
                agent: false
            })
        );
        assert_eq!(
            parse(br#"{"type":"end","reason":"session_ended"}"#),
            Some(Event::Ended)
        );
        assert_eq!(parse(br#"{"type":"heartbeat"}"#), None);
        assert_eq!(parse(b"not json"), None);
    }

    #[test]
    fn an_oversized_record_does_not_swallow_the_next_one() {
        let mut reader = BufReader::with_capacity(4, &b"short\nmuch too long\nnext\ncut off"[..]);
        let mut line = Vec::new();
        assert_eq!(read_record(&mut reader, &mut line, 6).unwrap(), Some(true));
        assert_eq!(line, b"short");
        assert_eq!(read_record(&mut reader, &mut line, 6).unwrap(), Some(false));
        assert_eq!(read_record(&mut reader, &mut line, 6).unwrap(), Some(true));
        assert_eq!(line, b"next");
        assert_eq!(read_record(&mut reader, &mut line, 6).unwrap(), None);
    }
}
