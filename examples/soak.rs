//! Switches the real app between real sessions many times and looks for leftovers.
//!
//! Everything runs in a private world under `/tmp`: its own runtime, state, configuration and
//! home directories, and servers that are killed at the end. No session of the user is touched.
//!
//! ```sh
//! cargo run --release --example soak -- 100
//! ```
//!
//! With a server, every other switch goes to a session there that has the same name and numbers.
//! Its `vvmux` has to be one that keeps to a private world as well, such as a script that sets
//! the directories and then runs the real one. The world has to be empty, because vvmux restores a
//! session with the tabs it had.
//!
//! ```sh
//! cargo run --release --example soak -- 20 "vvssh -p 2222 me@server /tmp/world/vvmux"
//! ```

// Rust guideline compliant 2026-10-07

#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
fn main() -> anyhow::Result<()> {
    macos::main()
}

#[cfg(target_os = "macos")]
mod macos {
    use std::cell::RefCell;
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::rc::Rc;
    use std::time::{Duration, Instant};

    use anyhow::{Context, bail, ensure};
    use gvmux::app;
    use gvmux::client::exe::{self, Program};
    use gvmux::client::plan::Place;
    use gvmux::client::process::Cancel;
    use gvmux::client::ssh::{Computer, Remote};
    use gvmux::model::{Address, Model, Session, Terminal};
    use gvmux::ui::Action;
    use serde_json::Value;

    /// The sessions, each with two tabs, one of which is split. Tabs and panes have the same
    /// numbers in both.
    const SESSIONS: [&str; 2] = ["soak-a", "soak-b"];
    /// Sessions that only have to be watched meanwhile.
    const IDLE_SESSIONS: usize = 8;
    /// The session the app creates itself. This is the name it suggests first.
    const CREATED: &str = "main";
    /// Tabs renamed from outside to see how soon the window knows.
    const RENAMES: usize = 20;
    /// Longest the app may take to end, with a terminal still open.
    const MAX_QUIT: Duration = Duration::from_millis(1_500);
    /// Longest a change may take from the command that made it to the model of the window.
    const MAX_NOTICE: Duration = Duration::from_millis(200);
    /// Longest one switch may take.
    const SWITCH_TIMEOUT: Duration = Duration::from_secs(15);
    /// Switches before counting descriptors, so that caches and pools have been filled.
    const WARM_UP: usize = 10;
    /// Longest time the window may stand still. Closing a terminal once took more than twice as
    /// long, because its process and the main thread were waiting for each other.
    const MAX_PAUSE: Duration = Duration::from_millis(300);

    struct World {
        root: PathBuf,
        vvmux: PathBuf,
        /// The program on the server, if there is one.
        server: Option<Program>,
        /// The sessions to switch between.
        goals: [Address; 2],
    }

    fn here(session: &str) -> Address {
        Address::new(Computer::This, session)
    }

    impl World {
        fn new(server: Option<Remote>) -> anyhow::Result<Self> {
            let vvmux = std::env::var_os("GVMUX_TEST_VVMUX").map_or_else(
                || Path::new(env!("CARGO_MANIFEST_DIR")).join("../vvmux/target/debug/vvmux"),
                PathBuf::from,
            );
            let vvmux = vvmux
                .canonicalize()
                .context("build vvmux first, or set GVMUX_TEST_VVMUX")?;
            let servers = server.iter().map(Remote::to_string).collect();
            let goals = match &server {
                Some(remote) => [
                    here(SESSIONS[0]),
                    Address::new(remote.clone().into(), SESSIONS[0]),
                ],
                None => SESSIONS.map(here),
            };
            let server = server
                .map(|remote| exe::locate(&remote.into(), None, &Cancel::default()))
                .transpose()
                .map_err(|missing| anyhow::anyhow!("the server cannot be used: {missing:?}"))?;
            // Socket paths have to stay short.
            let root = PathBuf::from(format!("/tmp/gvsoak-{}", std::process::id()));
            for name in ["run", "state", "config", "home"] {
                let directory = root.join(name);
                std::fs::create_dir_all(&directory)?;
                private(&directory)?;
            }
            // Another version may be installed, and it would be found first.
            let state = gvmux::state::State {
                vvmux: Some(vvmux.clone()),
                servers,
                ..gvmux::state::State::default()
            };
            gvmux::state::save(&root.join("state/gvmux/state.toml"), &state)?;
            Ok(Self {
                root,
                vvmux,
                server,
                goals,
            })
        }

        /// Run a command on the computer of a session.
        fn run_at(&self, session: &Address, arguments: &[&str]) -> anyhow::Result<Vec<u8>> {
            let Some(server) =
                (self.server.as_ref()).filter(|program| program.computer == session.computer)
            else {
                return self.run(arguments);
            };
            let output = server.command(arguments).stdin(Stdio::null()).output()?;
            ensure!(
                output.status.success(),
                "vvmux {arguments:?} there: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            Ok(output.stdout)
        }

        /// Make this process and all of its children live in the world.
        ///
        /// # Safety
        ///
        /// Call before any thread exists.
        unsafe fn enter(&self) {
            // SAFETY: the caller guarantees that no other thread uses the environment.
            unsafe {
                for (name, directory) in [
                    ("XDG_RUNTIME_DIR", "run"),
                    ("XDG_STATE_HOME", "state"),
                    ("XDG_CONFIG_HOME", "config"),
                    ("HOME", "home"),
                ] {
                    std::env::set_var(name, self.root.join(directory));
                }
                std::env::set_var("SHELL", "/bin/sh");
            }
        }

        fn run(&self, arguments: &[&str]) -> anyhow::Result<Vec<u8>> {
            let output = Command::new(&self.vvmux)
                .args(arguments)
                .stdin(Stdio::null())
                .output()?;
            ensure!(
                output.status.success(),
                "vvmux {arguments:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            Ok(output.stdout)
        }

        fn clients(&self, session: &Address) -> anyhow::Result<usize> {
            let target = format!("--target={}", session.session);
            let reply = self.run_at(session, &["msg", &target, "list-clients"])?;
            let reply: Value = serde_json::from_slice(&reply)?;
            let clients = reply
                .pointer("/clients")
                .or_else(|| reply.pointer("/result/clients"))
                .and_then(Value::as_array)
                .context("unexpected client list")?;
            Ok(clients.len())
        }
    }

    impl Drop for World {
        fn drop(&mut self) {
            if self.server.is_some() {
                let target = format!("--target={}", self.goals[1].session);
                if let Err(error) = self.run_at(&self.goals[1], &["kill-session", &target]) {
                    eprintln!("a session may still be running on the server: {error:#}");
                }
            }
            for session in sessions().chain([CREATED.to_owned()]) {
                if let Err(error) = self.run(&["kill-session", &format!("--target={session}")]) {
                    eprintln!("the server of {session} may still be running: {error:#}");
                }
            }
            // The servers write a last snapshot after answering.
            let sockets = self.root.join("run/vvmux");
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline
                && std::fs::read_dir(&sockets).is_ok_and(|mut entries| entries.next().is_some())
            {
                std::thread::sleep(Duration::from_millis(50));
            }
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn sessions() -> impl Iterator<Item = String> {
        let idle = (1..=IDLE_SESSIONS).map(|number| format!("idle-{number}"));
        SESSIONS.into_iter().map(str::to_owned).chain(idle)
    }

    /// Another terminal attached to the first session, which has to stay undisturbed.
    struct Peer(Child);

    impl Peer {
        fn new(world: &World) -> anyhow::Result<Self> {
            let attach = format!(
                "stty rows 40 cols 120; exec '{}' attach --target={}",
                world.vvmux.display(),
                SESSIONS[0]
            );
            let child = Command::new("/usr/bin/script")
                .args(["-q", "/dev/null", "/bin/sh", "-c", &attach])
                .env("TERM", "xterm-256color")
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()?;
            let peer = Self(child);
            let deadline = Instant::now() + SWITCH_TIMEOUT;
            while world.clients(&here(SESSIONS[0]))? != 1 {
                ensure!(
                    Instant::now() < deadline,
                    "the other terminal did not attach"
                );
                std::thread::sleep(Duration::from_millis(20));
            }
            Ok(peer)
        }
    }

    impl Drop for Peer {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn private(directory: &Path) -> anyhow::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700))?;
        Ok(())
    }

    /// Processes started by this one, apart from the servers.
    fn children() -> anyhow::Result<Vec<String>> {
        let output = Command::new("/bin/ps")
            .args(["-A", "-o", "ppid=,pid=,command="])
            .output()?;
        let own = std::process::id().to_string();
        Ok(String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter(|line| line.split_whitespace().next() == Some(own.as_str()))
            .filter(|line| !line.contains("/bin/ps"))
            .map(str::to_owned)
            .collect())
    }

    fn descriptors() -> usize {
        std::fs::read_dir("/dev/fd").map_or(0, Iterator::count)
    }

    #[derive(Default)]
    struct Report {
        times: Vec<Duration>,
        /// Those of the switches back to a terminal that was kept.
        returns: Vec<Duration>,
        /// Total time spent in each phase of a switch.
        phases: BTreeMap<&'static str, Duration>,
        descriptors: Vec<usize>,
        /// Longest time between two turns of the event loop, once it is warm.
        pause: Duration,
        /// How long the window took to notice each change made by somebody else.
        notices: Vec<Duration>,
        /// The last thing the window told its user.
        remark: Option<String>,
        /// When the pilot let go of the window.
        ended: Option<Instant>,
        problem: Option<String>,
    }

    pub fn main() -> anyhow::Result<()> {
        let switches = std::env::args()
            .nth(1)
            .map_or(Ok(100), |count| count.parse::<usize>())?;
        let server = std::env::args()
            .nth(2)
            .map(|text| text.parse::<Remote>())
            .transpose()?;
        // SAFETY: nothing has started a thread yet.
        unsafe { exe::prepare_environment() };
        let world = World::new(server)?;
        // SAFETY: the threads that looked for the server's program have ended with it.
        unsafe { world.enter() };
        for session in sessions().skip(SESSIONS.len()) {
            world.run(&["new", "-d", &format!("--session={session}")])?;
        }
        let mut prepared = SESSIONS.map(here).to_vec();
        prepared.extend(
            world
                .goals
                .iter()
                .filter(|goal| !SESSIONS.map(here).contains(goal))
                .cloned(),
        );
        for session in &prepared {
            let name = &session.session;
            world.run_at(session, &["new", "-d", &format!("--session={name}")])?;
            let target = format!("--target={name}");
            world.run_at(session, &["msg", &target, "new-tab"])?;
            world.run_at(session, &["msg", &target, "split", "vertical"])?;
        }

        let world = Rc::new(world);
        let peer = Peer::new(&world)?;

        let report = Rc::new(RefCell::new(Report::default()));
        app::run_piloted(pilot(switches, Rc::clone(&world), Rc::clone(&report)))?;
        let quitting = report.borrow().ended.map(|ended| ended.elapsed());

        let report = report.borrow();
        if let Some(problem) = &report.problem {
            bail!("{problem}");
        }
        let times = &report.times;
        println!("{} switches: {}", times.len(), summary(times));
        println!(
            "  {} back to a kept terminal: {}",
            report.returns.len(),
            summary(&report.returns)
        );
        for (phase, total) in &report.phases {
            println!("  {phase}: {:?} each", *total / times.len() as u32);
        }
        let (first, last) = (
            report.descriptors[WARM_UP.min(report.descriptors.len() - 1)],
            report.descriptors[report.descriptors.len() - 1],
        );
        println!(
            "{} changes noticed: {}",
            report.notices.len(),
            summary(&report.notices)
        );
        println!("longest pause of the window: {:?}", report.pause);
        if let Some(quitting) = quitting {
            println!("time to quit: {quitting:?}");
            ensure!(quitting <= MAX_QUIT, "quitting takes too long");
        }
        println!("open descriptors: {first} after warming up, {last} at the end");
        // A client that just left may be counted until the server has noticed.
        std::thread::sleep(Duration::from_millis(500));
        let own = format!(" {} ", peer.0.id());
        let left = children()?
            .into_iter()
            .filter(|line| !line.contains(&own))
            .collect::<Vec<_>>();
        ensure!(left.is_empty(), "processes left behind: {left:#?}");
        for (session, expected) in world.goals.iter().zip([1, 0]) {
            let clients = world.clients(session)?;
            ensure!(
                clients == expected,
                "{clients} instead of {expected} clients are attached to {session}"
            );
        }
        ensure!(last <= first + 4, "descriptors are leaking");
        // Drawing alone takes too long without optimization for these to mean anything.
        if !cfg!(debug_assertions) {
            ensure!(
                report.pause <= MAX_PAUSE,
                "the window stood still for too long"
            );
            let slack = if world.server.is_some() { 2 } else { 1 };
            ensure!(
                percentile(&report.notices, 95) <= MAX_NOTICE * slack,
                "changes are noticed too late"
            );
        }
        println!("nothing was left behind, and the other terminal is still attached");
        Ok(())
    }

    /// What happens before the switches: a session is created from the window and left again.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Start {
        Listing,
        Creating,
        Detaching,
        Done,
    }

    impl Start {
        fn advance(self, model: &Model, world: &World) -> (Self, Vec<Action>) {
            let listed = |name: &Address| {
                model
                    .sessions
                    .get(name)
                    .is_some_and(|session: &Session| session.layout.is_some())
            };
            match self {
                Self::Listing
                    if sessions().all(|name| model.sessions.contains_key(&here(&name))) =>
                {
                    (
                        Self::Creating,
                        vec![Action::NameSession, Action::CreateSession],
                    )
                }
                Self::Creating
                    if model.open_session() == Some(&here(CREATED))
                        && model.typing_terminal().is_some() =>
                {
                    (Self::Detaching, vec![Action::Detach])
                }
                // The session has to outlive its only terminal.
                Self::Detaching
                    if matches!(model.terminal, Terminal::None(_))
                        && world
                            .clients(&here(CREATED))
                            .is_ok_and(|clients| clients == 0)
                        && world.goals.iter().chain([&here(CREATED)]).all(listed) =>
                {
                    (Self::Done, Vec::new())
                }
                waiting => (waiting, Vec::new()),
            }
        }
    }

    fn percentile(times: &[Duration], percent: usize) -> Duration {
        let mut times = times.to_vec();
        times.sort();
        let index = (times.len() * percent / 100).min(times.len().saturating_sub(1));
        times.get(index).copied().unwrap_or_default()
    }

    fn summary(times: &[Duration]) -> String {
        format!(
            "median {:?}, 95th percentile {:?}, longest {:?}",
            percentile(times, 50),
            percentile(times, 95),
            percentile(times, 100)
        )
    }

    /// Alternate between the sessions, asking for another place each time. Then rename tabs from
    /// outside.
    ///
    /// Every other round leaves by detaching, so that terminals are started and ended as well as
    /// kept.
    fn pilot(switches: usize, world: Rc<World>, report: Rc<RefCell<Report>>) -> app::Pilot {
        let mut goal: Option<(Address, Place, Instant)> = None;
        let mut detached = BTreeSet::new();
        let mut start = Start::Listing;
        let mut rename: Option<(String, Instant)> = None;
        let started = Instant::now();
        let mut last = Instant::now();
        Box::new(move |model| {
            let mut report = report.borrow_mut();
            let phase = match &model.terminal {
                Terminal::Preparing(_) => Some("1 checking the target"),
                Terminal::Attaching { .. } => Some("2 attaching"),
                Terminal::Settling(_) => Some("3 going to the place"),
                Terminal::None(_) | Terminal::Live(_) => None,
            };
            if let Some(phase) = phase {
                *report.phases.entry(phase).or_default() += last.elapsed();
            }
            if report.times.len() >= WARM_UP {
                report.pause = report.pause.max(last.elapsed());
            }
            last = Instant::now();
            if let Some(remark) = model.remark() {
                report.remark = Some(remark.to_owned());
            }
            let fail = |report: &mut Report, problem: String| {
                report.problem = Some(problem);
                None
            };
            if start != Start::Done {
                if started.elapsed() > SWITCH_TIMEOUT {
                    return fail(&mut report, format!("stuck at {start:?}: {model:?}"));
                }
                let (next, actions) = start.advance(model, &world);
                start = next;
                return Some(actions);
            }
            if let Some((name, since)) = &rename {
                if !shows_name(model, name) {
                    if since.elapsed() > SWITCH_TIMEOUT {
                        return fail(&mut report, "a renamed tab was never noticed".into());
                    }
                    return Some(Vec::new());
                }
                report.notices.push(since.elapsed());
            }
            if report.times.len() == switches {
                if report.notices.len() == RENAMES {
                    report.ended = Some(Instant::now());
                    return None;
                }
                let name = format!("name-{}", report.notices.len());
                let session = &world.goals[report.notices.len() % 2];
                let target = format!("--target={}", session.session);
                rename = Some((name.clone(), Instant::now()));
                let renaming = ["msg", &target, "rename-tab", "--name", &name];
                if let Err(error) = world.run_at(session, &renaming) {
                    return fail(&mut report, error.to_string());
                }
                return Some(Vec::new());
            }
            if let Some((session, place, since)) = &goal {
                if !has_arrived(model, session, *place) {
                    if since.elapsed() > SWITCH_TIMEOUT {
                        let problem = format!(
                            "switch {} is stuck going to {place:?} of {session}, at {:?}: {:?}; {:?}",
                            report.times.len() + 1,
                            model.focused().map(|(_, tab, pane)| (tab, pane.id)),
                            model.terminal,
                            report.remark
                        );
                        return fail(&mut report, problem);
                    }
                    return Some(Vec::new());
                }
                let time = since.elapsed();
                let turn = report.times.len();
                report.times.push(time);
                // Both sessions have been visited after two switches.
                if !detached.remove(session) && turn >= 2 {
                    report.returns.push(time);
                }
                report.descriptors.push(descriptors());
                if report.times.len() == switches {
                    return Some(Vec::new());
                }
            }
            let turn = report.times.len();
            let session = world.goals[turn % 2].clone();
            let layout = model.sessions[&session].layout.as_ref()?;
            let panes = layout
                .tabs
                .iter()
                .flat_map(|tab| tab.panes.iter().map(|pane| (tab.id, pane.id)))
                .collect::<Vec<_>>();
            if layout.tabs.len() != 2 || panes.len() != 3 {
                return fail(&mut report, format!("unexpected layout: {layout:?}"));
            }
            let place = match (turn / 2) % 3 {
                0 => Place::Current,
                1 => Place::Tab(layout.tabs[(turn / 6) % 2].id),
                _ => {
                    let (tab, pane) = panes[(turn / 6) % panes.len()];
                    Place::Pane { tab, pane }
                }
            };
            let mut actions = Vec::new();
            if (turn / 2) % 2 == 1 {
                detached.insert(world.goals[(turn + 1) % 2].clone());
                actions.push(Action::Detach);
            }
            goal = Some((session.clone(), place, Instant::now()));
            actions.push(Action::Open { session, place });
            Some(actions)
        })
    }

    fn shows_name(model: &Model, name: &str) -> bool {
        model
            .sessions
            .values()
            .filter_map(|session| session.layout.as_ref())
            .flat_map(|layout| &layout.tabs)
            .any(|tab| tab.name.as_deref() == Some(name))
    }

    fn has_arrived(model: &Model, session: &Address, place: Place) -> bool {
        if model.typing_terminal().is_none() || model.open_session() != Some(session) {
            return false;
        }
        let Some((_, tab, pane)) = model.focused() else {
            return false;
        };
        match place {
            Place::Current => true,
            Place::Tab(wanted) => tab == wanted,
            Place::Pane { pane: wanted, .. } => pane.id == wanted,
        }
    }
}
