//! The client against real `vvmux` servers in a private runtime directory.
//!
//! Every scenario runs two sessions, because their tabs and panes reuse the same numbers and a
//! mix-up would otherwise go unnoticed.

#![cfg(unix)]

// Rust guideline compliant 2026-10-07

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use gvmux::chat::{Absent, Body, Follower, Update, View};
use gvmux::client::exe::{self, Program};
use gvmux::client::plan::{Failure, Place};
use gvmux::client::process::Cancel;
use gvmux::client::ssh::{Computer, Remote};
use gvmux::client::stream::{self, Event};
use gvmux::client::wire::{AgentStatus, Layout};
use gvmux::client::{self, Error, Prompt};
use gvmux::model::{Address, Effect, Message, Model, Readiness, Target};
use gvmux::worker::{Post, Worker};

/// Longest any single condition may take on a loaded machine.
const PATIENCE: Duration = Duration::from_secs(20);

/// A private world for `vvmux`, torn down with every session in it.
struct World {
    directory: tempfile::TempDir,
    program: Program,
}

impl World {
    fn new() -> Self {
        // Unix socket paths are limited to about a hundred bytes, which the default temporary
        // directory on macOS nearly uses up on its own.
        let directory = tempfile::Builder::new()
            .prefix("gvmux-")
            .tempdir_in("/tmp")
            .unwrap();
        fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let root = directory.path().canonicalize().unwrap();
        for name in ["run", "config", "state", "home"] {
            fs::create_dir(root.join(name)).unwrap();
            fs::set_permissions(root.join(name), fs::Permissions::from_mode(0o700)).unwrap();
        }
        fs::create_dir(root.join("config/vvmux")).unwrap();
        fs::set_permissions(root.join("config/vvmux"), fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(
            root.join("config/vvmux/vvmux.toml"),
            "[general]\nshell = \"/bin/sh\"\n",
        )
        .unwrap();

        let mut program = exe::locate(&Computer::This, Some(&vvmux()), &Cancel::default()).unwrap();
        program.environment = BTreeMap::from(
            [
                ("XDG_RUNTIME_DIR", root.join("run")),
                ("XDG_CONFIG_HOME", root.join("config")),
                ("XDG_STATE_HOME", root.join("state")),
                ("HOME", root.join("home")),
                ("AGENT_MESH_WATCH", "off".into()),
            ]
            .map(|(name, value)| (name.into(), value.into())),
        );
        Self { directory, program }
    }

    fn root(&self) -> PathBuf {
        self.directory.path().canonicalize().unwrap()
    }

    /// Reach this world as if it were another computer.
    ///
    /// The `ssh` behind it runs commands right here, but like the real one it hands them to a
    /// shell as text and leaves them alone when its connection breaks. A file breaks it.
    fn as_server(&self) -> Remote {
        let root = self.root();
        let variables = self
            .program
            .environment
            .iter()
            .map(|(name, value)| {
                format!(
                    "export {}='{}'\n",
                    name.to_str().unwrap(),
                    value.to_str().unwrap()
                )
            })
            .collect::<Vec<_>>()
            .concat();
        let script = format!(
            "#!/bin/sh\nfor line; do :; done\n\
             if [ -e '{root}/down' ]; then\n\
               echo 'ssh: connect to host build port 22: Operation timed out' >&2; exit 255\nfi\n\
             {variables}exec 3<&0\n/bin/sh -c \"$line\" <&3 3<&- &\nchild=$!\nexec 3<&-\n\
             while kill -0 $child 2>/dev/null; do\n\
               if [ -e '{root}/down' ]; then\n\
                 kill $child; echo 'client_loop: send disconnect: Broken pipe' >&2; exit 255\n\
               fi\n  sleep 0.02\ndone\nwait $child\n",
            root = root.display()
        );
        let ssh = root.join("ssh");
        fs::write(&ssh, script).unwrap();
        fs::set_permissions(&ssh, fs::Permissions::from_mode(0o700)).unwrap();
        // Its name tells the commands of this server from all others in a list of processes.
        let program = root.join("vvmux");
        std::os::unix::fs::symlink(&self.program.path, &program).unwrap();
        format!("vvssh build {}", program.display())
            .parse::<Remote>()
            .unwrap()
            .with_ssh(ssh)
    }

    fn set_connected(&self, connected: bool) {
        let down = self.root().join("down");
        if connected {
            fs::remove_file(down).unwrap();
        } else {
            fs::write(down, "").unwrap();
        }
    }

    fn vvmux(&self, arguments: &[&str]) -> Output {
        self.program.command(arguments).output().unwrap()
    }

    fn msg(&self, session: &str, arguments: &[&str]) {
        let mut all = vec!["msg", "-t", session];
        all.extend(arguments);
        let output = self.vvmux(&all);
        assert!(
            output.status.success(),
            "{arguments:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn layout(&self, session: &str) -> Layout {
        client::layout(&self.program, session, &Cancel::default()).unwrap()
    }
}

impl Drop for World {
    fn drop(&mut self) {
        if let Ok(inventory) = client::inventory(&self.program, &Cancel::default()) {
            for session in inventory.sessions {
                self.vvmux(&["kill-session", &format!("--target={}", session.name)]);
            }
        }
        // A server saves its session on the way out, and must not find its directory gone.
        let deadline = Instant::now() + PATIENCE;
        let sockets = self.root().join("run/vvmux");
        while Instant::now() < deadline
            && fs::read_dir(&sockets).is_ok_and(|mut entries| entries.next().is_some())
        {
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

/// The build under test: an explicit choice, else the sibling checkout's.
fn vvmux() -> PathBuf {
    if let Some(path) = std::env::var_os("GVMUX_TEST_VVMUX") {
        return path.into();
    }
    let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("../vvmux/target");
    ["debug/vvmux", "release/vvmux"]
        .iter()
        .map(|path| target.join(path))
        .find(|path| path.is_file())
        .expect("build ../vvmux first, or set GVMUX_TEST_VVMUX to a vvmux executable")
}

fn wait_for<T>(what: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + PATIENCE;
    loop {
        if let Some(value) = check() {
            return value;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Receive until `accept` takes a value.
fn receive<T: std::fmt::Debug, R>(
    receiver: &Receiver<T>,
    what: &str,
    mut accept: impl FnMut(&T) -> Option<R>,
) -> R {
    let deadline = Instant::now() + PATIENCE;
    let mut last = None;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match receiver.recv_timeout(left) {
            Ok(value) => {
                if let Some(result) = accept(&value) {
                    return result;
                }
                last = Some(value);
            }
            Err(error) => panic!("{error} waiting for {what}; last was {last:?}"),
        }
    }
}

#[test]
fn navigation_reaches_the_server_the_user_saw_and_no_other() {
    let world = World::new();
    client::create(&world.program, "api").unwrap();
    client::create(&world.program, "-docs").unwrap();
    let inventory = client::inventory(&world.program, &Cancel::default()).unwrap();
    let mut names = inventory
        .sessions
        .iter()
        .map(|session| session.name.as_str())
        .collect::<Vec<_>>();
    names.sort_unstable();
    assert_eq!(names, ["-docs", "api"]);

    let first = world.layout("api").instance;
    client::new_tab(&world.program, "api", &first).unwrap();
    client::new_tab(&world.program, "-docs", &world.layout("-docs").instance).unwrap();
    let seen = world.layout("api");
    let other = world.layout("-docs");
    assert_eq!(seen.active_tab, Some(2), "a new tab becomes the active one");
    assert_eq!(
        seen.tabs[0].id, other.tabs[0].id,
        "the sessions reuse numbers"
    );

    let go = |instance: &str, revision, place| {
        client::go_to(&world.program, "api", instance, revision, place)
    };
    go(&first, seen.revision, Place::Tab(1)).unwrap();
    let moved = world.layout("api");
    assert_eq!(moved.active_tab, Some(1));
    assert_eq!(
        world.layout("-docs"),
        other,
        "the other session did not move"
    );

    assert_eq!(
        go(&first, seen.revision, Place::Tab(2)),
        Err(Error::Declined(Failure::Moved)),
        "a stale view must not navigate"
    );
    let pane = seen.tabs[1].panes[0].id;
    go(&first, moved.revision, Place::Pane { tab: 2, pane }).unwrap();
    assert_eq!(world.layout("api").active_tab, Some(2));
    assert_eq!(
        go(&first, world.layout("api").revision, Place::Tab(99)),
        Err(Error::Declined(Failure::Gone))
    );

    // The same name, a different server.
    assert!(world.vvmux(&["kill-session", "-t", "api"]).status.success());
    wait_for("the old server to exit", || {
        client::create(&world.program, "api").ok()
    });
    let replacement = world.layout("api");
    assert_ne!(replacement.instance, first);
    assert_eq!(
        go(&first, replacement.revision, Place::Tab(1)),
        Err(Error::Declined(Failure::Replaced))
    );
    assert_eq!(
        client::new_tab(&world.program, "api", &first),
        Err(Error::Declined(Failure::Replaced))
    );
    assert_eq!(
        world.layout("api"),
        replacement,
        "the newcomer was not touched"
    );
    assert_eq!(world.layout("-docs"), other);

    assert_eq!(
        client::layout(&world.program, "missing", &Cancel::default()),
        Err(Error::Unreachable)
    );
}

#[test]
fn a_stream_announces_changes_and_a_clean_end_for_its_own_session() {
    let world = World::new();
    let follow = |session: &str| {
        client::create(&world.program, session).unwrap();
        let (sender, receiver) = mpsc::channel();
        let subscription = stream::subscribe(world.program.clone(), session, move |event| {
            let _ = sender.send(event);
        });
        let instance = world.layout(session).instance;
        receive(&receiver, "the stream to connect", |event| {
            (*event
                == Event::Ready {
                    instance: Some(instance.clone()),
                })
            .then_some(())
        });
        (subscription, receiver, instance)
    };
    let (_api, api_events, api) = follow("api");
    let (docs_subscription, docs_events, _) = follow("docs");

    world.msg("api", &["rename-tab", "--tab-id", "1", "--name", "build"]);
    receive(&api_events, "the rename", |event| {
        matches!(event, Event::Changed { instance: Some(instance), .. } if *instance == api)
            .then_some(())
    });
    assert!(world.vvmux(&["kill-session", "-t", "api"]).status.success());
    receive(&api_events, "the end", |event| {
        assert_ne!(*event, Event::Lost, "a clean end is not a lost stream");
        (*event == Event::Ended).then_some(())
    });

    world.msg("docs", &["rename-tab", "--tab-id", "1", "--name", "text"]);
    receive(&docs_events, "the other session's rename", |event| {
        assert_ne!(*event, Event::Ended);
        matches!(event, Event::Changed { .. }).then_some(())
    });
    drop(docs_subscription);
    assert!(
        docs_events
            .recv_timeout(Duration::from_millis(300))
            .is_err(),
        "a dropped stream reports nothing"
    );
}

/// A stand-in for Claude Code: it records what is typed at it and says that it started working.
const AGENT: &str = include_str!("fake-claude.sh");

struct FakeAgent {
    session: &'static str,
    instance: String,
    log: PathBuf,
    updates: Receiver<Update>,
    follower: Follower,
}

fn start_agent(world: &World, session: &'static str) -> FakeAgent {
    client::create(&world.program, session).unwrap();
    let instance = world.layout(session).instance;
    // Both conversations live in one directory, as two agents in one project would have them.
    let log = world.root().join(format!("home/{session}-log.jsonl"));
    fs::write(
        &log,
        format!(
            "{{\"type\":\"assistant\",\"uuid\":\"hello\",\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"I am {session}\"}}]}}}}\n"
        ),
    )
    .unwrap();
    let agent = world.root().join("home/claude");
    fs::write(&agent, AGENT).unwrap();
    fs::set_permissions(&agent, fs::Permissions::from_mode(0o700)).unwrap();
    world.msg(
        session,
        &[
            "submit",
            "--pane-id",
            "1",
            &format!(
                "VVMUX_TEST_BIN='{}' exec '{}' '{}' {session} 1",
                world.program.path.display(),
                agent.display(),
                log.display(),
            ),
        ],
    );
    wait_for("the agent to start", || {
        let text = world.vvmux(&["msg", "-t", session, "get-text", "--pane-id", "1"]);
        String::from_utf8_lossy(&text.stdout)
            .contains("ready")
            .then_some(())
    });
    report(world, session, "idle", 1);
    let (sender, updates) = mpsc::channel();
    let follower = Follower::start(
        world.program.clone(),
        session.into(),
        instance.clone(),
        1,
        move |update| {
            let _ = sender.send(update);
        },
    );
    FakeAgent {
        session,
        instance,
        log,
        updates,
        follower,
    }
}

fn report(world: &World, session: &str, state: &str, sequence: u32) {
    let log = world.root().join(format!("home/{session}-log.jsonl"));
    world.msg(
        session,
        &[
            "report-agent",
            "--pane-id",
            "1",
            "--agent",
            "claude",
            "--state",
            state,
            "--source",
            "fake",
            "--sequence",
            &sequence.to_string(),
            "--agent-session-id",
            &format!("{session}-log"),
            "--agent-session-path",
            log.to_str().unwrap(),
        ],
    );
}

fn says(update: &Update, text: &str) -> bool {
    let View::Open { items, .. } = &update.view else {
        return false;
    };
    items.iter().any(|item| match &item.body {
        Body::User(said) | Body::Agent(said) => said == text,
        _ => false,
    })
}

fn here(name: &str) -> Address {
    Address::new(Computer::This, name)
}

/// The whole app except for its window.
struct Desk {
    model: Model,
    worker: Worker,
    messages: Receiver<Message>,
    program: Program,
    cleared: Vec<Target>,
}

impl Desk {
    fn new(world: &World) -> Self {
        let (post, messages) = Post::new(|| {});
        Self {
            model: Model::new(None, Instant::now()),
            worker: Worker::new(post),
            messages,
            program: world.program.clone(),
            cleared: Vec::new(),
        }
    }

    /// Run until the model is in the wanted state.
    fn until<T>(&mut self, what: &str, check: impl Fn(&Model) -> Option<T>) -> T {
        let deadline = Instant::now() + PATIENCE;
        loop {
            let now = Instant::now();
            self.model.tick(now);
            for effect in self.model.take_effects() {
                // The program of the test comes with an environment that no search would find.
                if let Effect::Locate {
                    ticket,
                    computer: Computer::This,
                    ..
                } = effect
                {
                    let found = Message::Located(ticket, Ok(self.program.clone()));
                    self.model.handle(found, now);
                } else if let Some(Effect::ClearDraft(target)) = self.worker.run(effect) {
                    self.cleared.push(target);
                }
            }
            if let Some(value) = check(&self.model) {
                return value;
            }
            assert!(
                now < deadline,
                "timed out waiting for {what}: {:?}",
                self.model
            );
            if let Ok(message) = self.messages.recv_timeout(Duration::from_millis(20)) {
                self.model.handle(message, Instant::now());
            }
        }
    }

    fn until_chat_says(&mut self, text: &str, readiness: Readiness) {
        self.until(text, |model| {
            let chat = model.chat.as_ref()?;
            let update = Update {
                agent: chat.agent.clone(),
                view: chat.view.clone(),
            };
            (says(&update, text) && chat.readiness() == readiness).then_some(())
        });
    }
}

fn install_provider(world: &World) {
    let provider = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../vvmux/tests/fixtures/agent-providers/claude");
    let installed = world.vvmux(&["plugin", "install", provider.to_str().unwrap(), "--yes"]);
    assert!(
        installed.status.success(),
        "{}",
        String::from_utf8_lossy(&installed.stderr)
    );
}

#[test]
fn the_app_talks_to_the_agent_on_screen() {
    let world = World::new();
    install_provider(&world);
    let api = start_agent(&world, "api");
    let docs = start_agent(&world, "docs");
    let mut desk = Desk::new(&world);
    let tab = desk.until("both agents in the list", |model| {
        let agents = ["api", "docs"].map(|name| {
            let layout = model.sessions.get(&here(name))?.layout.as_ref()?;
            let tab = &layout.tabs[0];
            tab.panes[0].agent.as_ref().map(|_| tab.id)
        });
        let (api, docs) = (agents[0]?, agents[1]?);
        assert_eq!(api, docs);
        Some(api)
    });

    desk.model.open_chat(&here("api"), tab, 1);
    desk.until_chat_says("I am api", Readiness::Ready);
    desk.model.send("for api");
    desk.until_chat_says("for api", Readiness::Working);
    assert_eq!(desk.cleared.len(), 1);
    assert_eq!(desk.cleared[0].session, here("api"));

    // The other agent has the same tab and pane numbers.
    desk.model.open_chat(&here("docs"), tab, 1);
    desk.until_chat_says("I am docs", Readiness::Ready);
    assert!(!fs::read_to_string(&docs.log).unwrap().contains("for api"));
    desk.model.send("for docs");
    desk.until_chat_says("for docs", Readiness::Working);
    assert_eq!(desk.cleared[1].session, here("docs"));
    assert!(!fs::read_to_string(&api.log).unwrap().contains("for docs"));

    // Nothing can be sent while a question is open, and nothing is.
    report(&world, "docs", "blocked", 200);
    desk.until("the question", |model| {
        (model.chat.as_ref()?.readiness() == Readiness::Blocked).then_some(())
    });
    let before = fs::read_to_string(&docs.log).unwrap();
    desk.model.send("yes");
    std::thread::sleep(Duration::from_millis(300));
    desk.until("nothing", |_| Some(()));
    assert_eq!(fs::read_to_string(&docs.log).unwrap(), before);
    assert_eq!(desk.cleared.len(), 2);
}

#[test]
fn a_server_with_the_same_names_is_used_lost_and_found_without_touching_this_computer() {
    let (near, far) = (World::new(), World::new());
    let agents = [&near, &far].map(|world| {
        install_provider(world);
        start_agent(world, "api")
    });
    // The numbers are equal as well, so that only the computer tells the two apart.
    fs::write(
        &agents[1].log,
        fs::read_to_string(&agents[1].log)
            .unwrap()
            .replace("I am api", "I am far away"),
    )
    .unwrap();
    let mut desk = Desk::new(&near);
    let remote = far.as_server();
    let there = Address::new(Computer::from(remote.clone()), "api");
    desk.model.connect(remote, Instant::now());
    let instance = |model: &Model, session: &Address| {
        let layout = model.sessions.get(session)?.layout.as_ref()?;
        layout.tabs[0].panes[0].agent.as_ref()?;
        Some(layout.instance.clone())
    };
    let seen = desk.until("both agents in the list", |model| {
        Some([instance(model, &here("api"))?, instance(model, &there)?])
    });
    assert_eq!(seen, agents.each_ref().map(|agent| agent.instance.clone()));

    // A new session and a chat, over there only.
    desk.model.create(&there.computer, "new").unwrap();
    let new = Address::new(there.computer.clone(), "new");
    desk.until("the new session", |model| {
        let session = model.sessions.get(&new)?;
        session.layout.is_some().then_some(())
    });
    let names = |world: &World| {
        let inventory = client::inventory(&world.program, &Cancel::default()).unwrap();
        inventory.sessions.len()
    };
    assert_eq!((names(&near), names(&far)), (1, 2));
    desk.model.cancel();
    desk.model.open_chat(&there, 1, 1);
    desk.until_chat_says("I am far away", Readiness::Ready);
    desk.model.send("it's for you, not $HOME");
    desk.until_chat_says("it's for you, not $HOME", Readiness::Working);
    assert_eq!(desk.cleared.len(), 1);
    assert_eq!(desk.cleared[0].session, there);
    assert!(
        !fs::read_to_string(&agents[0].log)
            .unwrap()
            .contains("for you")
    );

    // The connection breaks. This computer goes on, and what was known stays in view.
    let place = far.root().display().to_string();
    let streams = || {
        let output = Command::new("/bin/ps")
            .args(["-A", "-o", "command="])
            .output();
        String::from_utf8_lossy(&output.unwrap().stdout)
            .lines()
            .filter(|line| line.contains(" subscribe ") && line.contains(&*place))
            .count()
    };
    far.set_connected(false);
    let since = Instant::now();
    desk.until("the loss to be noticed", |model| {
        model.machine(&there.computer)?.lost.then_some(())
    });
    assert!(since.elapsed() < Duration::from_secs(5));
    assert!(desk.model.sessions[&there].stale && desk.model.sessions[&there].layout.is_some());
    assert!(!desk.model.sessions[&here("api")].stale);
    near.msg(
        "api",
        &["rename-tab", "--tab-id", "1", "--name", "still here"],
    );
    far.msg(
        "api",
        &["rename-tab", "--tab-id", "1", "--name", "changed meanwhile"],
    );
    let named = |model: &Model, session: &Address, name: &str| {
        let layout = model.sessions[session].layout.as_ref()?;
        (layout.tabs[0].name.as_deref() == Some(name)).then_some(())
    };
    desk.until("a change here", |model| {
        named(model, &here("api"), "still here")
    });
    assert!(named(&desk.model, &there, "changed meanwhile").is_none());
    let chat = desk.model.chat.as_ref().unwrap();
    assert!(
        matches!(&chat.view, View::Open { items, .. } if items.len() == 2),
        "it stays readable"
    );

    // It comes back by itself, to the same server and with everything that was missed.
    far.set_connected(true);
    desk.until("a change that was missed", |model| {
        named(model, &there, "changed meanwhile")
    });
    assert!(desk.model.machine(&there.computer).unwrap().is_connected());
    desk.until_chat_says("I am far away", Readiness::Working);

    // Letting go of it stops everything that ran for it there, and nothing else.
    desk.model.disconnect(&there.computer);
    desk.until("the server to be gone", |model| {
        (model.machines.len() == 1).then_some(())
    });
    assert!(desk.model.chat.is_none());
    wait_for("the streams there to end", || {
        (streams() == 0).then_some(())
    });
    assert_eq!(names(&far), 2, "its sessions keep running");
    near.msg(
        "api",
        &["rename-tab", "--tab-id", "1", "--name", "and still"],
    );
    desk.until("another change here", |model| {
        named(model, &here("api"), "and still")
    });
}

/// A private directory on a real server, with a `vvmux` that keeps to it.
struct Server {
    /// What to give `ssh` before a command.
    login: Vec<String>,
    root: String,
    remote: Remote,
}

impl Server {
    /// Use the server from `GVMUX_TEST_SERVER`, such as `vvssh -p 2222 me@server /opt/vvmux`.
    fn new() -> Self {
        let address = std::env::var("GVMUX_TEST_SERVER").expect("set GVMUX_TEST_SERVER");
        let words = address.split_whitespace().collect::<Vec<_>>();
        let [how, login @ .., vvmux] = words.as_slice() else {
            panic!("expected `vvssh`, the server and the path of its vvmux");
        };
        let mut server = Self {
            login: login.iter().map(|&word| word.to_owned()).collect(),
            root: String::new(),
            remote: address.parse().unwrap(),
        };
        let root = server.shell("mktemp -d /tmp/gvmux-test.XXXXXX", b"");
        root.trim().clone_into(&mut server.root);
        assert!(server.root.starts_with("/tmp/gvmux-test."));
        let root = &server.root;
        let script = format!(
            "#!/bin/sh\nexport XDG_RUNTIME_DIR={root}/run XDG_STATE_HOME={root}/state \
             XDG_CONFIG_HOME={root}/config HOME={root}/home SHELL=/bin/sh AGENT_MESH_WATCH=off\n\
             exec {vvmux} \"$@\"\n"
        );
        server.shell(
            &format!(
                "cd {root} && mkdir -m 700 run state config home && cat > vvmux && chmod 700 vvmux"
            ),
            script.as_bytes(),
        );
        server.remote = format!("{how} {} {root}/vvmux", login.join(" "))
            .parse()
            .unwrap();
        server
    }

    fn shell(&self, line: &str, input: &[u8]) -> String {
        use std::io::Write;
        let mut child = Command::new("ssh")
            .args(["-o", "BatchMode=yes"])
            .args(&self.login)
            .arg(line)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input).unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "`{line}` failed there");
        String::from_utf8(output.stdout).unwrap()
    }

    /// The processes that run for this test, besides the servers of its sessions.
    fn helpers(&self) -> Vec<String> {
        // Written so that the search does not find itself.
        let hidden = self.root.replace("gvmux-test", "[g]vmux-test");
        self.shell(&format!("ps -eo args= | grep \"{hidden}\" || true"), b"")
            .lines()
            .filter(|line| line.contains("subscribe") || line.contains("-log.jsonl"))
            .filter(|line| !line.contains("/home/claude"))
            .map(str::to_owned)
            .collect()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let root = &self.root;
        if root.starts_with("/tmp/gvmux-test.") {
            let end = format!("{root}/vvmux kill-session --target=live; sleep 0.5; rm -rf {root}");
            let _ = self.shell(&end, b"");
        }
    }
}

#[test]
#[ignore = "needs a server, named by GVMUX_TEST_SERVER"]
fn a_real_server_is_used_from_the_list_to_the_chat() {
    let world = World::new();
    let server = Server::new();
    let root = &server.root;
    let mut desk = Desk::new(&world);
    let computer = Computer::from(server.remote.clone());
    let live = Address::new(computer.clone(), "live");
    let started = Instant::now();
    desk.model.connect(server.remote.clone(), Instant::now());
    desk.until("the server's list", |model| {
        let machine = model.machine(&computer)?;
        (machine.is_connected() && machine.scanned).then_some(())
    });
    println!("connected after {:?}", started.elapsed());
    let started = Instant::now();
    desk.model.create(&computer, "live").unwrap();
    let vvmux = |arguments: &str| server.shell(&format!("{root}/vvmux {arguments}"), b"");
    desk.until("the new session", |model| {
        model.sessions.get(&live)?.layout.as_ref().map(|_| ())
    });
    println!("created after {:?}", started.elapsed());
    desk.model.cancel();

    // An agent whose conversation is long, and not only in English.
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../vvmux/tests/fixtures/agent-providers");
    let packed = Command::new("tar")
        .args([
            "--no-xattrs",
            "-cf",
            "-",
            "-C",
            fixture.to_str().unwrap(),
            "claude",
        ])
        .env("COPYFILE_DISABLE", "1")
        .output()
        .unwrap();
    server.shell(&format!("tar -xf - -C {root}"), &packed.stdout);
    vvmux(&format!("plugin install {root}/claude --yes"));
    let padding = "é".repeat(500_000);
    let log = (0..5)
        .map(|number| {
            format!(
                "{{\"type\":\"assistant\",\"uuid\":\"m{number}\",\"message\":{{\"content\":[{{\"type\":\
                 \"text\",\"text\":\"message {number} {}\"}}]}}}}\n",
                if number == 0 { &padding } else { "" }
            )
        })
        .collect::<Vec<_>>()
        .concat();
    server.shell(&format!("cat > {root}/home/live-log.jsonl"), log.as_bytes());
    server.shell(
        &format!("cat > {root}/home/claude && chmod 700 {root}/home/claude"),
        AGENT.as_bytes(),
    );
    vvmux(&format!(
        "msg -t live submit --pane-id 1 \"VVMUX_TEST_BIN={root}/vvmux exec {root}/home/claude \
         {root}/home/live-log.jsonl live 1\""
    ));
    wait_for("the agent to start", || {
        vvmux("msg -t live get-text --pane-id 1")
            .contains("ready")
            .then_some(())
    });
    vvmux(&format!(
        "msg -t live report-agent --pane-id 1 --agent claude --state idle --source fake \
         --sequence 1 --agent-session-id live-log --agent-session-path {root}/home/live-log.jsonl"
    ));
    desk.until("the agent in the list", |model| {
        let layout = model.sessions[&live].layout.as_ref()?;
        layout.tabs[0].panes[0].agent.as_ref().map(|_| ())
    });
    let started = Instant::now();
    desk.model.open_chat(&live, 1, 1);
    desk.until_chat_says("message 4 ", Readiness::Ready);
    println!("conversation shown after {:?}", started.elapsed());
    let started = Instant::now();
    desk.model.send("it's for you, not $HOME");
    desk.until_chat_says("it's for you, not $HOME", Readiness::Working);
    println!("answer shown after {:?}", started.elapsed());
    assert_eq!(desk.cleared.len(), 1);
    assert!(
        !server.helpers().is_empty(),
        "the search has to find something"
    );

    // Take the shared connection away, as a dropped network would.
    let uid = String::from_utf8(Command::new("id").arg("-u").output().unwrap().stdout).unwrap();
    let sockets = format!("/tmp/gvmux-{}", uid.trim());
    let mut broken = 0;
    for socket in fs::read_dir(sockets).unwrap().flatten() {
        let ended = Command::new("ssh")
            .args(["-O", "exit", "-S", socket.path().to_str().unwrap()])
            .args(&server.login)
            .output()
            .unwrap();
        broken += usize::from(ended.status.success());
    }
    assert!(broken > 0, "nothing to break");
    vvmux("msg -t live rename-tab --name afterwards");
    let started = Instant::now();
    desk.until("a change after the break", |model| {
        let layout = model.sessions[&live].layout.as_ref()?;
        (layout.tabs[0].name.as_deref() == Some("afterwards")).then_some(())
    });
    println!("up to date again after {:?}", started.elapsed());
    desk.model.send("lost?");
    assert_eq!(desk.cleared.len(), 1, "the agent is still working");

    desk.model.disconnect(&computer);
    desk.until("the server to be gone", |model| {
        (model.machines.len() == 1).then_some(())
    });
    wait_for("everything there to end", || {
        server.helpers().is_empty().then_some(())
    });
}

#[test]
fn each_chat_reads_and_prompts_its_own_agent() {
    let world = World::new();
    install_provider(&world);
    let api = start_agent(&world, "api");
    let docs = start_agent(&world, "docs");
    for agent in [&api, &docs] {
        receive(&agent.updates, "the conversation", |update| {
            let other = if agent.session == "api" {
                "docs"
            } else {
                "api"
            };
            assert!(
                !says(update, &format!("I am {other}")),
                "conversations were swapped"
            );
            (says(update, &format!("I am {}", agent.session))
                && update.agent == Some(("claude".into(), AgentStatus::Idle)))
            .then_some(())
        });
    }

    let prompt = |agent: &FakeAgent, status, text: &str| {
        client::prompt(
            &world.program,
            &Prompt {
                session: agent.session.into(),
                instance: agent.instance.clone(),
                pane: 1,
                kind: "claude".into(),
                status,
                text: text.into(),
            },
        )
    };
    prompt(&api, AgentStatus::Idle, "hello from gvmux").unwrap();
    receive(&api.updates, "the prompt in the conversation", |update| {
        says(update, "hello from gvmux").then_some(())
    });
    api.follower.identify();
    receive(&api.updates, "the agent to be working", |update| {
        (update.agent == Some(("claude".into(), AgentStatus::Working))).then_some(())
    });
    assert!(
        !fs::read_to_string(&docs.log)
            .unwrap()
            .contains("hello from gvmux")
    );

    // The user still sees an idle agent, but it has asked a question in the meantime.
    report(&world, "docs", "blocked", 2);
    let before = fs::read_to_string(&docs.log).unwrap();
    assert_eq!(
        prompt(&docs, AgentStatus::Idle, "yes"),
        Err(Error::Declined(Failure::AgentChanged))
    );
    assert_eq!(
        prompt(&docs, AgentStatus::Blocked, "yes"),
        Err(Error::Declined(Failure::AgentChanged))
    );
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        fs::read_to_string(&docs.log).unwrap(),
        before,
        "a waiting agent received text that could answer its question"
    );

    // The same name with a new server is not the agent the user was talking to.
    assert!(
        world
            .vvmux(&["kill-session", "-t", "docs"])
            .status
            .success()
    );
    wait_for("the old server to exit", || {
        client::create(&world.program, "docs").ok()
    });
    assert_eq!(
        prompt(&docs, AgentStatus::Idle, "yes"),
        Err(Error::Declined(Failure::Replaced))
    );
    docs.follower.identify();
    receive(&docs.updates, "the chat to notice", |update| {
        (update.view == View::Absent(Absent::SessionGone)).then_some(())
    });
}

#[test]
fn a_foreign_program_is_not_mistaken_for_vvmux() {
    let chosen = Path::new("/bin/ls");
    assert_eq!(
        exe::locate(&Computer::This, Some(chosen), &Cancel::default()),
        Err(exe::Missing::Unusable(chosen.into()))
    );
    assert!(
        Command::new(vvmux())
            .arg("--version")
            .status()
            .unwrap()
            .success()
    );
}

#[test]
fn mobile_input_is_bound_to_the_displayed_pane() {
    use client::PaneOperation::{Grid, Key, Paste, Typing};
    let world = World::new();
    for name in ["mobile", "neighbor"] {
        client::create(&world.program, name).unwrap();
    }
    let a = world.layout("mobile");
    let b = world.layout("neighbor");
    let pane = a.tabs[0].panes[0].id;
    assert_eq!(pane, b.tabs[0].panes[0].id);
    let run = |name, op| client::operate(&world.program, name, &a.instance, a.revision, pane, op);
    assert_eq!(
        run(
            "neighbor",
            Typing {
                text: "wrong".into()
            }
        )
        .unwrap_err(),
        Error::Declined(Failure::Replaced)
    );
    run(
        "mobile",
        Typing {
            text: "echo ".into(),
        },
    )
    .unwrap();
    run(
        "mobile",
        Paste {
            text: "mobile-test".into(),
        },
    )
    .unwrap();
    run(
        "mobile",
        Key {
            key: "Enter".into(),
            modifiers: vec![],
        },
    )
    .unwrap();
    let grid = run(
        "mobile",
        Grid {
            since: None,
            history: None,
        },
    )
    .unwrap();
    assert_eq!(grid["pane_id"], pane);
    let since = Some(grid["screen_sequence"].as_u64().unwrap());
    run(
        "mobile",
        Grid {
            since,
            history: None,
        },
    )
    .unwrap();
    assert_eq!(world.layout("neighbor").instance, b.instance);
}

#[test]
fn mobile_chat_refuses_a_stale_conversation() {
    let world = World::new();
    install_provider(&world);
    let agent = start_agent(&world, "mobile");
    receive(&agent.updates, "ready", |update| {
        says(update, "I am mobile").then_some(())
    });
    let seen = client::conversation(
        &world.program,
        "mobile",
        &agent.instance,
        1,
        &Cancel::default(),
    )
    .unwrap()
    .unwrap();
    let mut stale = seen.clone();
    stale.id = Some("previous".into());
    let send = |c, text| client::reply(&world.program, "mobile", &agent.instance, 1, c, text);
    send(&stale, "wrong chat").unwrap_err();
    send(&seen, "right chat").unwrap();
    receive(&agent.updates, "reply", |update| {
        says(update, "right chat").then_some(())
    });
    assert!(
        !fs::read_to_string(agent.log)
            .unwrap()
            .contains("wrong chat")
    );
}
