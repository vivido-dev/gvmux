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
use crate::client::stream::{self, Subscription};
use crate::model::{Effect, Message};

/// Sessions read at the same time. More would only make a busy machine busier.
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

/// Runs commands, event streams and the chat reader.
#[derive(Debug)]
pub struct Worker {
    post: Post,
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
    chat: Option<Follower>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.cancel.cancel();
        self.streams.clear();
        self.chat = None;
        // Reads are worth stopping. Changes are left to finish: they may already have happened.
        self.discovery.jobs = None;
        self.readers.jobs = None;
        self.actions.jobs = None;
        let deadline = Instant::now() + STOP_TIMEOUT;
        while !(self.discovery.is_finished() && self.readers.is_finished())
            && Instant::now() < deadline
        {
            thread::sleep(STOP_POLL);
        }
    }
}

impl Worker {
    /// Start the threads.
    #[must_use]
    pub fn new(post: Post) -> Self {
        Self {
            post,
            program: None,
            cancel: Cancel::default(),
            discovery: Pool::new(1),
            readers: Pool::new(READERS),
            actions: Pool::new(1),
            streams: HashMap::new(),
            chat: None,
        }
    }

    /// Use this program from now on. Everything started with another one is stopped.
    pub fn select(&mut self, program: Option<&Program>) {
        if self.program.as_ref() == program {
            return;
        }
        self.cancel.cancel();
        self.cancel = Cancel::default();
        self.streams.clear();
        self.chat = None;
        self.program = program.cloned();
    }

    /// Start the work behind an effect.
    ///
    /// Returns the effect when it concerns the window rather than a command.
    pub fn run(&mut self, effect: Effect) -> Option<Effect> {
        let post = self.post.clone();
        let cancel = self.cancel.clone();
        if let Effect::Locate { ticket, chosen } = effect {
            self.discovery.run(move || {
                let result = exe::locate(chosen.as_deref(), &cancel);
                post.send(Message::Located(ticket, result));
            });
            return None;
        }
        let Some(program) = self.program.clone() else {
            return Some(effect);
        };
        match effect {
            Effect::Scan(ticket) => self.discovery.run(move || {
                let result = client::inventory(&program, &cancel);
                post.send(Message::Scanned(ticket, result));
            }),
            Effect::Read { ticket, session } => self.readers.run(move || {
                let result = client::layout(&program, &session, &cancel);
                post.send(Message::Read(ticket, session, result));
            }),
            Effect::Watch { ticket, session } => {
                let name = session.clone();
                let stream = stream::subscribe(program, &session, move |event| {
                    post.send(Message::Stream(ticket, name.clone(), event));
                });
                // Replacing an entry stops the stream it held.
                self.streams.insert(session, stream);
            }
            Effect::Unwatch(session) => {
                self.streams.remove(&session);
            }
            Effect::Go {
                ticket,
                session,
                instance,
                revision,
                place,
            } => self.actions.run(move || {
                let result = client::go_to(&program, &session, &instance, revision, place);
                post.send(Message::Went(ticket, result));
            }),
            Effect::NewTab {
                ticket,
                session,
                instance,
            } => self.actions.run(move || {
                let result = client::new_tab(&program, &session, &instance);
                post.send(Message::TabOpened(ticket, result));
            }),
            Effect::Create { ticket, session } => self.actions.run(move || {
                let result = client::create(&program, &session);
                post.send(Message::Created(ticket, session, result));
            }),
            // Waiting for an agent to react takes seconds and must not hold up navigation.
            Effect::Send { ticket, prompt } => {
                thread::spawn(move || {
                    let result = client::prompt(&program, &prompt);
                    post.send(Message::Sent(ticket, result));
                });
            }
            Effect::OpenChat { ticket, target } => {
                self.chat = Some(Follower::start(
                    program,
                    target.session,
                    target.instance,
                    target.pane,
                    move |update| post.send(Message::Chat(ticket, update)),
                ));
            }
            Effect::CloseChat => self.chat = None,
            Effect::CheckChat => {
                if let Some(chat) = &self.chat {
                    chat.identify();
                }
            }
            Effect::EarlierChat => {
                if let Some(chat) = &self.chat {
                    chat.earlier();
                }
            }
            effect => return Some(effect),
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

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
        assert_eq!(worker.run(Effect::Scan(1)), Some(Effect::Scan(1)));
        assert_eq!(
            worker.run(Effect::CloseTerminal),
            Some(Effect::CloseTerminal)
        );
    }
}
