# gvmux

A desktop browser for vvmux sessions with an embedded Vivido terminal and an agent chat. The plan is
`docs/vvmux-gui-plan2.md` in the outer repository; this file describes what exists.

## Layers

| Module | Does | Must not |
| --- | --- | --- |
| `client` | Runs the `vvmux` program: discovery, plans, event streams | Speak the socket protocol, or link vvmux |
| `chat` | Reads the conversation files of Claude and Codex | Guess which file belongs to an agent |
| `model` | Decides everything, as messages in and effects out | Do I/O, or read a clock |
| `worker` | Carries out effects off the main thread | Decide anything |
| `ui` | Paints and takes input in logical pixels | Know the window or the platform |
| `host`, `platform`, `app` | One Vivido child window and the event loop | Run on anything but macOS yet |

## Rules

- **A click acts on what the user saw.** Every action that changes a session carries the
  `session_instance` from its layout, and the revision where order matters. `list --json` reports a
  different value, `instance_nonce`, which identifies a server but is no guard.
- **An uncertain action is never repeated.** After a timeout, say that the outcome is unknown.
- **Nothing is typed into a session before it is confirmed.** Input reaches the terminal only while
  `Model::typing_terminal` names it.
- **Nothing is sent to a blocked agent.** Text plus Return could answer its question.
- **One terminal at a time.** The next one starts after the previous one's process is reaped.
- **Never wait on the main thread.** Vivido's `WindowContext` waits for its process when dropped, so
  the host hangs up first and lets the exit close the window.
- **Conversations stay in memory.** No prompt, message, path or conversation id in logs, state, or
  `Debug` output.
- `VIVID_ROOT_SECRET` and the other inherited credentials are removed at startup, before any thread
  exists. Never print an environment.
- `platform/macos.rs` ports placement and focus from `vivida/src/platform/macos.rs`. Keep fixes to
  either in step with the other and with vvbox.
- Effects have contracts: `CloseTerminal` is always answered by `TerminalClosed`, and a failed
  `Attach` as well. The model waits for them without a timeout.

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
beside a second terminal, and fails on leftover processes, clients or descriptors, on pauses of the
window, and on changes that show up late. It takes about half a minute.

After changing how something looks, write pictures of the main states and look at them:

```sh
cargo test --lib gallery -- --ignored    # target/gallery/*.png
```

Clicks, input methods, menus, focus after switching apps, displays with different densities, video
and audio need a person at the Mac.
