# gvmux

A desktop window for [vvmux](https://github.com/vivido-dev/vvmux) sessions. It lists every session
on this computer with its tabs, panes and agents, shows one of them in a real terminal, and lets
you read and answer coding agents as a conversation.

gvmux only looks and attaches. Sessions belong to `vvmux`: they keep running when you detach, when
you quit gvmux, and when it crashes. Everything you see here is also available from any terminal
with `vvmux attach`.

The desktop window runs on macOS. The [native iOS and Android companions](docs/mobile-architecture.md)
connect to an opt-in service on macOS or Linux over a LAN or private VPN. They can browse sessions,
read and answer agents, and operate one text pane at a time.

In the Mac app, click **Mobile devices…** to open the server and pairing controls in Terminal.
A paired device has shell access to your sessions. Keep pairing codes private.

## Run it

You need `vvmux` 0.5.7 or later. gvmux ties every action to the session you were looking at, and
earlier versions cannot do that.

To build it, check out the `dev` branches of [vivido](https://github.com/vivido-dev/vivido),
[vivid_sdk](https://github.com/vivido-dev/vivid_sdk),
[vivid_protocol](https://github.com/vivido-dev/vivid_protocol) and
[vvte](https://github.com/vivido-dev/vvte) beside this directory.

```sh
cargo run --release           # from a terminal
./scripts/bundle.sh           # makes target/gvmux.app, signed for this Mac only
```

gvmux looks for `vvmux` in `PATH`, `~/.cargo/bin`, `~/.local/bin`, `/opt/homebrew/bin` and
`/usr/local/bin`, and takes the first one that is new enough. If it finds none, or not the one you
want, choose it at the bottom of the sidebar.

## Use it

| Key | What it does |
| --- | --- |
| ⌘N | New session |
| ⌘T | New tab in the session on screen |
| ⌘1 … ⌘9 | Go to a tab of the session on screen |
| ⌘J | Switch between an agent's terminal and its conversation |
| ⇧⌘O, or ⌘F outside the terminal | Filter the list |
| ⇧⌘B | Show or hide the sidebar |
| ↑ ↓ ← → Return | Move through the list, fold, unfold and open |
| Return, ⇧Return | In a conversation: send, or start a new line |

All other keys go to the terminal. Going to a tab or pane moves everybody who is attached to that
session, exactly as it does inside vvmux.

**Conversations.** They are read from the files Claude Code and Codex keep, and only for agents
that told vvmux which conversation they are having (install the agent's vvmux plugin for that).
Start Codex with `codex --no-daemon`: the background server its windows otherwise share cannot tell
vvmux which pane a conversation is in.
Nothing you read or write is stored or logged by gvmux. A message is sent only while the agent
waits for one. When it is asking a question, answer in the terminal, because typed text could
otherwise confirm something you have not read.

**Terminal settings.** The terminal is [Vivido](https://github.com/vivido-dev/vivido) and uses your
Vivido configuration, including fonts, colors and key bindings.

## Files

| Where | What |
| --- | --- |
| `$XDG_STATE_HOME/gvmux/state.toml`, or `~/.local/state/gvmux/state.toml` | The window's place, the sidebar, the last session's name and the `vvmux` you chose |

## Develop

Use `cargo test --workspace --all-targets` to include the shared core and mobile service.
See [AGENTS.md](AGENTS.md) for how the code is organized and what to run.
