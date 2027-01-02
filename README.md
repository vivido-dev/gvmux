# gvmux

A desktop window for [vvmux](https://github.com/vivido-dev/vvmux) sessions. It lists every session
on this computer and on the servers you add, with its tabs, panes and agents, shows one of them in
a real terminal, and lets you read and answer coding agents as a conversation.

gvmux only looks and attaches. Sessions belong to `vvmux`: they keep running when you detach, when
you quit gvmux, and when it crashes. Everything you see here is also available from any terminal
with `vvmux attach`.

The desktop window runs on macOS. The [native iOS and Android companions](docs/mobile-apps.md)
connect to [vvmux_server](https://github.com/vivido-dev/vvmux_server), an opt-in service on macOS or
Linux, over a LAN or private VPN. They can browse sessions,
read and answer agents, and operate one text pane at a time.

In the Mac app, click **Mobile devices…** to open the server and pairing controls in Terminal.
A paired device has shell access to your sessions. Keep pairing codes private.

## Run it

You need `vvmux` 0.5.7 or later. gvmux ties every action to the session you were looking at, and
earlier versions cannot do that.

To build it, check out the `dev` branches of [vivido](https://github.com/vivido-dev/vivido),
[vivid_sdk](https://github.com/vivido-dev/vivid_sdk),
[vivid_protocol](https://github.com/vivido-dev/vivid_protocol),
[vvte](https://github.com/vivido-dev/vvte) and
[vvmux_server](https://github.com/vivido-dev/vvmux_server) beside this directory.

```sh
cargo run --release           # from a terminal
./scripts/bundle.sh           # makes target/gvmux.app, signed for this Mac only
```

gvmux looks for `vvmux` in `PATH`, `~/.cargo/bin`, `~/.local/bin`, `/opt/homebrew/bin` and
`/usr/local/bin`, and takes the first one that is new enough. If it finds none, or not the one you
want, choose it at the bottom of the sidebar.

## Connect to a server

Click **Connect to a server…** (⇧⌘K) and enter what you would type into a terminal:

```text
vvssh -p 2222 me@192.0.2.7
```

- **What can be in it.** `vvssh`, `ssh` or neither, then the options `-p`, `-l`, `-i`, `-J`, `-4`,
  `-6` and `-C`, then an address or a name from your SSH configuration. Everything else belongs
  into that configuration.
- **Logging in.** It has to work without questions, with a key or an agent. gvmux never asks for a
  password and never accepts a new host key. Connect once from a terminal to check and accept it.
- **`vvmux` on the server.** It has to be 0.5.7 or later there as well. gvmux looks in the same
  places as on this computer. To use another one, add its full path at the end:
  `vvssh -p 2222 me@192.0.2.7 /opt/vvmux/bin/vvmux`. gvmux installs nothing.
- **`vvssh` or `ssh`.** Terminals use `vvssh`, which comes with
  [Vivido](https://github.com/vivido-dev/vivido), if this computer has it. It brings pictures,
  video and sound along. With `ssh` in front of the address, or without `vvssh`, terminals show
  text only and open a little faster.

Sessions there work like the ones here: open them, add sessions and tabs, talk to agents. Point at
a server's name for buttons that add a session or remove the server from the list. Removing it
leaves its sessions running.

When a connection breaks, the sessions stay in the list as they were last seen, and gvmux tries
again by itself. After a refused login or a changed host key it does not, because some servers lock
out whoever keeps trying. Click the server's name to try again.

The first time, macOS asks whether gvmux may find devices on your local network. Without that
permission no server in your network can be reached. You can change it in System Settings under
Privacy & Security, Local Network.

## Use it

| Key | What it does |
| --- | --- |
| ⌘N | New session, on the computer whose session is on screen |
| ⇧⌘K | Connect to a server |
| ⌘T | New tab in the session on screen |
| ⌘1 … ⌘9 | Go to a tab of the session on screen |
| ⌘J | Switch between an agent's terminal and its conversation |
| ⇧⌘O, or ⌘F outside the terminal | Filter the list |
| ⇧⌘B | Show or hide the sidebar |
| ↑ ↓ ← → Return | Move through the list, fold, unfold and open |
| Return, ⇧Return | In a conversation: send, or start a new line |

All other keys go to the terminal. Going to a tab or pane moves everybody who is attached to that
session, exactly as it does inside vvmux.

**Going back and forth.** The terminals of the last three sessions you left stay attached for ten
minutes, so that going back to one is immediate. Until then vvmux counts gvmux among the clients of
those sessions. One that plays sound or video is detached right away.

**Conversations.** They are read from the files Claude Code and Codex keep, and only for agents
that told vvmux which conversation they are having (install the agent's vvmux plugin for that).
Start Codex with `codex --no-daemon`: the background server its windows otherwise share cannot tell
vvmux which pane a conversation is in.
Nothing you read or write is stored or logged by gvmux. A message is sent only while the agent
waits for one. When it is asking a question, answer in the terminal, because typed text could
otherwise confirm something you have not read.

**Light and dark.** The button beside the refresh button at the bottom of the sidebar goes from the
system's colors (a display) to light (a sun) and dark (a moon). It does not change the terminal.

**Terminal settings.** The terminal is [Vivido](https://github.com/vivido-dev/vivido) and uses your
Vivido configuration, including fonts, colors and key bindings.

## Files

| Where | What |
| --- | --- |
| `$XDG_STATE_HOME/gvmux/state.toml`, or `~/.local/state/gvmux/state.toml` | The window's place, the sidebar, light or dark, the last session's name, the `vvmux` you chose and the servers you added |
| `/tmp/gvmux-<user id>/` | The shared connections to servers, which end half a minute after their last use |

## Develop

See [AGENTS.md](AGENTS.md) for how the code is organized and what to run.
