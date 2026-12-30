//! Carries out the model's effects away from the window's thread.

// Rust guideline compliant 2026-10-07

use std::collections::HashMap;
use std::fmt;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::chat::Follower;
use crate::client;
use crate::client::exe::{self, Program};
use crate::client::process::Cancel;
use crate::client::ssh::Computer;
use crate::client::stream::{self, Subscription};
use crate::model::{Address, Effect, Message};

/// Sessions of one computer read at the same time. More would only make a busy machine busier.
const READERS: usize = 4;
/// Longest quitting waits for commands that are being stopped. They react within milliseconds.
const STOP_TIMEOUT: Duration = Duration::from_millis(500);
/// How often quitting looks whether they have.
const STOP_POLL: Duration = Duration::from_millis(5);

type Job = Box<dyn FnOnce() + Send>;

/// Hands messages to the window's thread and wakes it.
#[derive(Clone)]
pub struct Post {
    messages: Sender<Message>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl fmt::Debug for Post {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Post").finish_non_exhaustive()
    }
}

impl Post {
    /// Create a queue whose reader is woken by `wake`.
    pub fn new(wake: impl Fn() + Send + Sync + 'static) -> (Self, Receiver<Message>) {
        let (messages, receiver) = mpsc::channel();
        let post = Self {
            messages,
            wake: Arc::new(wake),
        };
        (post, receiver)
    }

    /// Queue a message.
    pub fn send(&self, message: Message) {
        // The receiver is gone only while the app is quitting, and then nobody needs the answer.
        if self.messages.send(message).is_ok() {
            (self.wake)();
        }
    }
}

/// Threads working off one queue, in order of arrival.
#[derive(Debug)]
struct Pool {
    jobs: Option<Sender<Job>>,
    threads: Vec<JoinHandle<()>>,
}

impl Pool {
    fn new(size: usize) -> Self {
        let (jobs, queue) = mpsc::channel::<Job>();
        let queue = Arc::new(Mutex::new(queue));
        let threads = (0..size)
            .map(|_| {
                let queue = Arc::clone(&queue);
                thread::spawn(move || {
                    loop {
                        let job = queue.lock().unwrap_or_else(PoisonError::into_inner).recv();
                        let Ok(job) = job else {
                            return;
                        };
                        job();
                    }
                })
            })
            .collect();
        Self {
            jobs: Some(jobs),
            threads,
        }
    }

    fn run(&self, job: impl FnOnce() + Send + 'static) {
        if let Some(jobs) = &self.jobs {
            let _ = jobs.send(Box::new(job));
        }
    }

    fn is_finished(&self) -> bool {
        self.threads.iter().all(JoinHandle::is_finished)
    }
}

/// Everything that runs for one computer. A slow one keeps only its own work waiting.
#[derive(Debug)]
struct Station {
    program: Option<Program>,
    /// Abandons reads that belong to the current program.
    cancel: Cancel,
    /// Finding the program and listing sessions, one at a time.
    discovery: Pool,
    /// Reading sessions.
    readers: Pool,
    /// Changing sessions, strictly in the order the user asked.
    actions: Pool,
    streams: HashMap<String, Subscription>,
}

impl Station {
    fn new() -> Self {
        Self {
            program: None,
            cancel: Cancel::default(),
            discovery: Pool::new(1),
            readers: Pool::new(READERS),
            actions: Pool::new(1),
            streams: HashMap::new(),
        }
    }

    fn is_finished(&self) -> bool {
        self.discovery.is_finished() && self.readers.is_finished()
    }

    /// Stop everything that does not change a session, without waiting for it.
    fn stop(&mut self) {
        self.cancel.cancel();
        self.streams.clear();
        // Reads are worth stopping. Changes are left to finish: they may already have happened.
        self.discovery.jobs = None;
        self.readers.jobs = None;
        self.actions.jobs = None;
    }
}

/// Runs commands, event streams and the chat reader.
#[derive(Debug)]
pub struct Worker {
    post: Post,
    stations: HashMap<Computer, Station>,
    chat: Option<(Computer, Follower)>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.chat = None;
        for station in self.stations.values_mut() {
            station.stop();
        }
        let deadline = Instant::now() + STOP_TIMEOUT;
        while !self.stations.values().all(Station::is_finished) && Instant::now() < deadline {
            thread::sleep(STOP_POLL);
        }
    }
}

impl Worker {
    /// Prepare to work for the computers that effects will name.
    #[must_use]
    pub fn new(post: Post) -> Self {
        Self {
            post,
            stations: HashMap::new(),
            chat: None,
        }
    }

    /// The program in use for a computer.
    #[must_use]
    pub fn program(&self, computer: &Computer) -> Option<&Program> {
        self.stations.get(computer)?.program.as_ref()
    }

    /// Use this program for its computer. Everything started with another one there is stopped.
    fn select(&mut self, program: Program) {
        let computer = program.computer.clone();
        let station = self.station(&computer);
        if station.program.as_ref() == Some(&program) {
            return;
        }
        station.cancel.cancel();
        station.cancel = Cancel::default();
        station.streams.clear();
        station.program = Some(program);
        self.chat.take_if(|(other, _)| *other == computer);
    }

    /// Stop everything that concerns a computer.
    fn forget(&mut self, computer: &Computer) {
        self.chat.take_if(|(other, _)| other == computer);
        if let Some(mut station) = self.stations.remove(computer) {
            station.stop();
        }
    }

    fn station(&mut self, computer: &Computer) -> &mut Station {
        self.stations
            .entry(computer.clone())
            .or_insert_with(Station::new)
    }

    /// Start the work behind an effect.
    ///
    /// Returns the effect when it concerns the window rather than a command.
    pub fn run(&mut self, effect: Effect) -> Option<Effect> {
        let post = self.post.clone();
        match effect {
            Effect::Locate {
                ticket,
                computer,
                chosen,
            } => {
                let station = self.station(&computer);
                let cancel = station.cancel.clone();
                station.discovery.run(move || {
                    let result = exe::locate(&computer, chosen.as_deref(), &cancel);
                    post.send(Message::Located(ticket, result));
                });
            }
            Effect::Use(program) => self.select(program),
            Effect::Forget(computer) => self.forget(&computer),
            Effect::Unwatch(session) => {
                if let Some(station) = self.stations.get_mut(&session.computer) {
                    station.streams.remove(&session.session);
                }
            }
            Effect::CloseChat => self.chat = None,
            Effect::CheckChat => {
                if let Some((_, chat)) = &self.chat {
                    chat.identify();
                }
            }
            Effect::EarlierChat => {
                if let Some((_, chat)) = &self.chat {
                    chat.earlier();
                }
            }
            effect => return self.run_command(effect),
        }
        None
    }

    /// Start a command of the program that is in use where the effect belongs.
    fn run_command(&mut self, effect: Effect) -> Option<Effect> {
        let computer = match &effect {
            Effect::Scan(_, computer) | Effect::Send { computer, .. } => computer,
            Effect::Read { session, .. }
            | Effect::Watch { session, .. }
            | Effect::Go { session, .. }
            | Effect::NewTab { session, .. }
            | Effect::Create { session, .. } => &session.computer,
            Effect::OpenChat { target, .. } => &target.session.computer,
            _ => return Some(effect),
        };
        let Some(station) = self.stations.get_mut(computer) else {
            return Some(effect);
        };
        let Some(program) = station.program.clone() else {
            return Some(effect);
        };
        let post = self.post.clone();
        let cancel = station.cancel.clone();
        match effect {
            Effect::Scan(ticket, _) => station.discovery.run(move || {
                let result = client::inventory(&program, &cancel);
                post.send(Message::Scanned(ticket, result));
            }),
            Effect::Read { ticket, session } => station.readers.run(move || {
                let result = client::layout(&program, &session.session, &cancel);
                post.send(Message::Read(ticket, session, result));
            }),
            Effect::Watch { ticket, session } => {
                let name = session.session.clone();
                let stream = stream::subscribe(program, &name, move |event| {
                    post.send(Message::Stream(ticket, session.clone(), event));
                });
                // Replacing an entry stops the stream it held.
                station.streams.insert(name, stream);
            }
            Effect::Go {
                ticket,
                session: Address { session, .. },
                instance,
                revision,
                place,
            } => station.actions.run(move || {
                let result = client::go_to(&program, &session, &instance, revision, place);
                post.send(Message::Went(ticket, result));
            }),
            Effect::NewTab {
                ticket,
                session: Address { session, .. },
                instance,
            } => station.actions.run(move || {
                let result = client::new_tab(&program, &session, &instance);
                post.send(Message::TabOpened(ticket, result));
            }),
            Effect::Create { ticket, session } => station.actions.run(move || {
                let result = client::create(&program, &session.session);
                post.send(Message::Created(ticket, session, result));
            }),
            // Waiting for an agent to react takes seconds and must not hold up navigation.
            Effect::Send { ticket, prompt, .. } => {
                thread::spawn(move || {
                    let result = client::prompt(&program, &prompt);
                    post.send(Message::Sent(ticket, result));
                });
            }
            Effect::OpenChat { ticket, target } => {
                let computer = program.computer.clone();
                let follower = Follower::start(
                    program,
                    target.session.session,
                    target.instance,
                    target.pane,
                    move |update| post.send(Message::Chat(ticket, update)),
                );
                self.chat = Some((computer, follower));
            }
            effect => return Some(effect),
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use std::collections::BTreeMap;

    use super::*;
    use crate::client::ssh::Remote;

    #[test]
    fn a_computer_that_hangs_keeps_only_its_own_work_waiting() {
        let (post, _messages) = Post::new(|| {});
        let mut worker = Worker::new(post);
        let program = |computer: Computer| Program {
            computer,
            path: "/bin/vvmux".into(),
            version: "0.5.7".into(),
            vvssh: None,
            environment: BTreeMap::new(),
        };
        let there = Computer::from("server".parse::<Remote>().unwrap());
        worker.select(program(Computer::This));
        worker.select(program(there.clone()));
        let (release, blocked) = mpsc::channel::<()>();
        worker.station(&there).discovery.run(move || {
            let _ = blocked.recv();
        });
        let (done, finished) = mpsc::channel();
        worker
            .station(&Computer::This)
            .discovery
            .run(move || done.send(()).unwrap());
        finished.recv_timeout(Duration::from_secs(10)).unwrap();

        // Letting go of it does not wait for it either, and the other one stays usable.
        let begun = Instant::now();
        worker.forget(&there);
        assert!(begun.elapsed() < STOP_TIMEOUT);
        assert_eq!(worker.program(&there), None);
        assert!(worker.program(&Computer::This).is_some());
        assert!(!worker.stations[&Computer::This].cancel.is_cancelled());
        drop(release);
    }

    #[test]
    fn a_pool_with_one_thread_keeps_the_order() {
        let pool = Pool::new(1);
        let (done, order) = mpsc::channel();
        for number in 0..20 {
            let done = done.clone();
            pool.run(move || done.send(number).unwrap());
        }
        drop(done);
        assert_eq!(
            order.iter().collect::<Vec<_>>(),
            (0..20).collect::<Vec<_>>()
        );
    }

    #[test]
    fn every_message_wakes_the_window_after_it_is_queued() {
        let wakes = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&wakes);
        let (post, messages) = Post::new(move || {
            count.fetch_add(1, Ordering::SeqCst);
        });
        post.send(Message::TerminalReady(1));
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
        messages.try_recv().unwrap();
        drop(messages);
        post.send(Message::TerminalReady(2));
        assert_eq!(
            wakes.load(Ordering::SeqCst),
            1,
            "nobody is listening any more"
        );
    }

    #[test]
    fn effects_without_a_program_or_for_the_window_are_handed_back() {
        let (post, _messages) = Post::new(|| {});
        let mut worker = Worker::new(post);
        let scan = Effect::Scan(1, Computer::This);
        assert_eq!(worker.run(scan.clone()), Some(scan));
        assert_eq!(
            worker.run(Effect::CloseTerminal(1)),
            Some(Effect::CloseTerminal(1))
        );
    }
}
