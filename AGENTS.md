# gvmux

A desktop browser for vvmux sessions with an embedded Vivido terminal and an agent chat. The plan is
`docs/vvmux-gui-plan2.md` in the outer repository; this file describes what exists.

## Layers

| Module | Does | Must not |
| --- | --- | --- |
| `client` | Runs the `vvmux` program, here or over SSH: discovery, plans, event streams | Speak the socket protocol, or link vvmux |
| `chat` | Reads the conversation files of Claude and Codex | Guess which file belongs to an agent |
| `model` | Decides everything, as messages in and effects out | Do I/O, or read a clock |
| `worker` | Carries out effects off the main thread | Decide anything |
| `ui` | Paints and takes input in logical pixels | Know the window or the platform |
| `host`, `platform`, `app` | The Vivido child windows and the event loop | Run on anything but macOS yet |

The first two are the crate `gvmux-core` in the [vvmux_server](https://github.com/vivido-dev/vvmux_server)
checkout beside this one, which the host service for phones shares. Change it there.

`ios-native` and `android-native` are the apps for phones. `docs/mobile-apps.md` describes them, and
`docs/mobile-architecture.md` in vvmux_server is their contract with the host.

## Servers

A session is an `Address`: a `Computer` and a name. Names, instances and pane numbers may all be
equal on two computers, so nothing may be looked up by less. A `Program` knows its computer and
builds every command for it, which keeps the rest of the code from asking where something runs.

- Commands share one SSH connection per server (`ControlMaster`), because each new one costs a
  login. A terminal has its own, so that its output delays nothing else. A server allows about ten
  commands at once on a connection, which is why few sessions there have an event stream.
- Exit status 255 comes from `ssh` itself. `Remote::failure` sorts it: `needs_user` is never tried
  again without a click, and after `uncertain` nobody knows whether the command ran.
- `sshd` leaves commands running when a connection breaks. Anything that lasts goes through
  `lasting_command`, which ends it with its input.
- Scripts for servers are one line without single quotes, so that every login shell passes them on.
  Conversation ids and paths go through the input, because arguments are visible to other users.

## Rules

- **A click acts on what the user saw.** Every action that changes a session carries the
  `session_instance` from its layout, and the revision where order matters. `list --json` reports a
  different value, `instance_nonce`, which identifies a server but is no guard.
- **An uncertain action is never repeated.** After a timeout, say that the outcome is unknown.
- **Nothing is typed into a session before it is confirmed.** Input reaches the terminal only while
  `Model::typing_terminal` names it.
- **Nothing is sent to a blocked agent.** Text plus Return could answer its question.
- **One terminal on screen, a few kept behind it.** Attaching to a server costs several logins, so
  the terminal of a session the user leaves stays attached out of sight (`MAX_KEPT`, `KEEP`) and is
  back at once. It is not focused, so its agents do not count as seen, and it keeps its size. One
  with sound or video is closed instead, because Vivido plays on out of sight.
- **A session never has two terminals.** The next one starts after the previous one's process is
  reaped, which until then holds the session's media.
- **Never wait on the main thread.** Vivido's `WindowContext` waits for its process when dropped, so
  the host hangs up first and lets the exit close the window. Quitting is the one exception: it
  waits up to a second, because `vvssh` cannot end once nobody reads what it still writes.
- **Conversations stay in memory.** No prompt, message, path or conversation id in logs, state, or
  `Debug` output.
- **A server is never talked into anything.** No password prompts, no accepted host keys, no
  installed programs, no forwarded agents or ports. Only options that cannot run a local command
  are accepted in an address.
- **Losing a server touches nothing else.** Its rows stay, marked as old, and it alone waits.
- `VIVID_ROOT_SECRET` and the other inherited credentials are removed at startup, before any thread
  exists. Never print an environment.
- `platform/macos.rs` ports placement and focus from `vivida/src/platform/macos.rs`. Keep fixes to
  either in step with the other and with vvbox.
- Effects have contracts: every `Attach` ends with one `TerminalClosed`, also when it failed, unless
  `CloseTerminal` came before the terminal was started.
- Vivido stops watching a program once writing to it fails. Report nothing, such as a change of
  focus, to a terminal that is being closed.

## Checks

Build `vvmux` first (`cargo build` in `../vvmux`), or set `GVMUX_TEST_VVMUX` to a program.

```sh
cargo fmt --all --check
cargo test --all-targets
cargo clippy --all-targets -- -D warnings
cargo run --release --example soak -- 100
```

`tests/sessions.rs` uses real servers in private directories and two sessions whose tabs and panes
have the same numbers. The soak opens the real window, creates a session, switches 100 times
beside a second terminal, half of them back to a kept one, and fails on leftover processes, clients
or descriptors, on pauses of the window, and on changes that show up late. It takes about half a
minute.

Servers are tested with a stand-in for `ssh` that runs commands in a second private world and can
be cut off. A real one is needed after changing `client/ssh.rs` or how terminals start or end. Both
of these keep to a private directory there; `examples/soak.rs` says how to prepare its `vvmux`:

```sh
GVMUX_TEST_SERVER="vvssh me@server /opt/vvmux" cargo test --test sessions -- --ignored --nocapture
cargo run --release --example soak -- 20 "vvssh me@server /tmp/world/vvmux"
```

After changing how something looks, write pictures of the main states and look at them:

```sh
cargo test --lib gallery -- --ignored    # target/gallery/*.png
```

Clicks, input methods, menus, focus after switching apps, displays with different densities, video
and audio need a person at the Mac.
