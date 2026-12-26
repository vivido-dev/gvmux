//! Bounded, cancellable runs of short `vvmux` commands.

// Rust guideline compliant 2026-10-07

use std::fmt;
use std::io::{self, Read, Write};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

/// Largest reply kept from a short command: the bulk pane listing of a very busy session fits
/// well within it, and a runaway child cannot grow the app past it.
pub const MAX_REPLY_BYTES: usize = 8 * 1024 * 1024;
/// Diagnostic text kept from a failing command. It is summarized for the user, never logged.
const MAX_STDERR_BYTES: usize = 16 * 1024;
/// How often a waiting run looks at its cancellation flag and its child.
const POLL_INTERVAL: Duration = Duration::from_millis(20);
/// How often it looks for the end of a child that has closed its output, which is imminent.
const EXIT_POLL_INTERVAL: Duration = Duration::from_millis(1);
/// Read size for child output.
const CHUNK_BYTES: usize = 32 * 1024;

/// A shared request to abandon work.
#[derive(Clone, Debug, Default)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    /// Ask every holder of this flag to stop.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    /// Whether the work has been abandoned.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// What a finished command produced.
#[derive(Debug)]
pub struct Finished {
    /// How the child exited.
    pub status: ExitStatus,
    /// Complete standard output.
    pub stdout: Vec<u8>,
    /// The leading part of standard error.
    pub stderr: String,
}

/// Why a command produced no usable result.
#[derive(Debug)]
pub enum RunError {
    /// The executable could not be started.
    Spawn(io::Error),
    /// The deadline passed. Whether the command took effect is unknown.
    TimedOut,
    /// The caller abandoned the command.
    Cancelled,
    /// The reply exceeded its size limit.
    TooLarge,
    /// The child could not be observed.
    Io(io::Error),
}

impl fmt::Display for RunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Spawn(error) if error.kind() == io::ErrorKind::NotFound => {
                f.write_str("the vvmux program is missing")
            }
            Self::Spawn(_) => f.write_str("the vvmux program could not be started"),
            Self::TimedOut => f.write_str("vvmux did not answer in time"),
            Self::Cancelled => f.write_str("canceled"),
            Self::TooLarge => f.write_str("vvmux sent an oversized reply"),
            Self::Io(_) => f.write_str("the reply from vvmux could not be read"),
        }
    }
}

impl std::error::Error for RunError {}

/// Run `command` to completion within `timeout`, feeding it `input`.
///
/// The child is killed and reaped on every path that does not observe it exiting.
///
/// # Errors
///
/// Returns why the run produced no result. A child that exits unsuccessfully is not an error
/// here: its status is part of [`Finished`].
pub fn run(
    mut command: Command,
    input: Option<Vec<u8>>,
    timeout: Duration,
    cancel: &Cancel,
) -> Result<Finished, RunError> {
    if cancel.is_cancelled() {
        return Err(RunError::Cancelled);
    }
    let deadline = Instant::now() + timeout;
    command
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = Reaped(command.spawn().map_err(RunError::Spawn)?);

    // A plan can exceed the pipe's capacity, and the child may fail before reading any of it, so
    // the write happens off this thread and a broken pipe is left for the exit status to explain.
    if let (Some(input), Some(mut stdin)) = (input, child.0.stdin.take()) {
        std::thread::spawn(move || {
            let _ = stdin.write_all(&input);
        });
    }
    let stdout = child.0.stdout.take();
    let stderr = child.0.stderr.take();
    let (out_sender, out_receiver) = mpsc::channel();
    let (err_sender, err_receiver) = mpsc::channel();
    if let Some(stdout) = stdout {
        std::thread::spawn(move || {
            let _ = out_sender.send(read_bounded(stdout, MAX_REPLY_BYTES));
        });
    }
    if let Some(stderr) = stderr {
        std::thread::spawn(move || {
            let _ = err_sender.send(read_head(stderr, MAX_STDERR_BYTES));
        });
    }

    let stdout = wait_for(&out_receiver, deadline, cancel)??;
    let status = loop {
        if let Some(status) = child.0.try_wait().map_err(RunError::Io)? {
            break status;
        }
        check(deadline, cancel)?;
        std::thread::sleep(EXIT_POLL_INTERVAL);
    };
    let stderr = wait_for(&err_receiver, deadline, cancel).unwrap_or_default();
    Ok(Finished {
        status,
        stdout,
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
    })
}

/// A child that cannot outlive the scope that started it.
struct Reaped(Child);

impl Drop for Reaped {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(Some(_))) {
            return;
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn check(deadline: Instant, cancel: &Cancel) -> Result<(), RunError> {
    if cancel.is_cancelled() {
        Err(RunError::Cancelled)
    } else if Instant::now() >= deadline {
        Err(RunError::TimedOut)
    } else {
        Ok(())
    }
}

fn wait_for<T>(
    receiver: &mpsc::Receiver<T>,
    deadline: Instant,
    cancel: &Cancel,
) -> Result<T, RunError> {
    loop {
        check(deadline, cancel)?;
        match receiver.recv_timeout(POLL_INTERVAL) {
            Ok(value) => return Ok(value),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                return Err(RunError::Io(io::Error::other("the reader stopped")));
            }
        }
    }
}

/// Read to the end, failing rather than truncating past `limit`.
fn read_bounded(mut source: impl Read, limit: usize) -> Result<Vec<u8>, RunError> {
    let mut bytes = Vec::new();
    let mut chunk = vec![0; CHUNK_BYTES];
    loop {
        let read = match source.read(&mut chunk) {
            Ok(0) => return Ok(bytes),
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(RunError::Io(error)),
        };
        if bytes.len().saturating_add(read) > limit {
            return Err(RunError::TooLarge);
        }
        bytes.extend_from_slice(&chunk[..read]);
    }
}

/// Keep the first `limit` bytes and drain the rest, so a chatty child never blocks on the pipe.
fn read_head(mut source: impl Read, limit: usize) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut chunk = vec![0; CHUNK_BYTES];
    loop {
        match source.read(&mut chunk) {
            Ok(0) => return bytes,
            Ok(read) => {
                let room = limit.saturating_sub(bytes.len()).min(read);
                bytes.extend_from_slice(&chunk[..room]);
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return bytes,
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn shell(script: &str) -> Command {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script]);
        command
    }

    #[test]
    fn output_and_failure_are_both_reported() {
        let finished = run(
            shell("cat; echo problem >&2; exit 3"),
            Some(b"plan".to_vec()),
            Duration::from_secs(5),
            &Cancel::default(),
        )
        .unwrap();
        assert_eq!(finished.status.code(), Some(3));
        assert_eq!(finished.stdout, b"plan");
        assert_eq!(finished.stderr, "problem\n");
    }

    #[test]
    fn a_stalled_child_is_killed_at_the_deadline() {
        let started = Instant::now();
        let error = run(
            shell("exec sleep 30"),
            None,
            Duration::from_millis(150),
            &Cancel::default(),
        )
        .unwrap_err();
        assert!(matches!(error, RunError::TimedOut));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn cancelling_stops_a_run_before_its_deadline() {
        let cancel = Cancel::default();
        let trigger = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(60));
            trigger.cancel();
        });
        let started = Instant::now();
        let error = run(
            shell("exec sleep 30"),
            None,
            Duration::from_secs(20),
            &cancel,
        )
        .unwrap_err();
        assert!(matches!(error, RunError::Cancelled));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn oversized_output_is_refused_and_noisy_errors_are_trimmed() {
        assert!(matches!(
            read_bounded(&[0_u8; 100][..], 99),
            Err(RunError::TooLarge)
        ));
        assert_eq!(read_head(&[7_u8; 100][..], 10), vec![7; 10]);
    }
}
