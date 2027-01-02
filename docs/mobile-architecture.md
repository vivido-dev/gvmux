# gvmux mobile

The SwiftUI and Jetpack Compose apps control vvmux sessions on a computer. They work over a
private network and can share the host with desktop and command-line clients. An agent plugin is
only required for the conversation view. The phone can operate ordinary shell panes without one.

## Connect a host

Install vvmux 0.5.7 or newer. The service discovers it on PATH or in the same standard locations
as desktop gvmux. Run the service as the user who owns the sessions. **A paired device has shell
access to every session belonging to this user.** Keep the listener on a trusted LAN or VPN.

On a Mac, build with `./scripts/bundle.sh`. Open **Mobile devices…** from the sidebar, select
**Start the server** and enter this computer’s reachable IPv4 address and port. Leave the Terminal
window running. Open **Mobile devices…** again and select **Pair a device**.

For the standalone service, run these commands from the gvmux checkout. Replace the example address
with the address of the computer. The service requires an explicit interface and a nonzero port.

```sh
cargo build --release -p gvmux-server
target/release/gvmux-server serve 192.168.1.8:8844
```

In a second terminal on the host, run `target/release/gvmux-server pair`. Scan the QR code
or paste its entire JSON payload in the phone app. Compare the device ID shown on both screens
before typing `yes` on the computer. The invitation expires after two minutes. Treat the QR code,
the text below it and the terminal scrollback as private. Clear the scrollback after enrollment.

Use `gvmux-server devices` to list IDs. Use `gvmux-server revoke DEVICE_ID` to revoke one ID.
Forgetting a host on a phone only removes the local credential. Revoke it on the host too.
Control-C stops the listener. Neither disconnecting nor stopping the listener ends a session.
Re-pair if the host address changes.

## Use several computers

Run the service on every computer and pair each one with **Settings → Pair computer**. The app
follows all of them at once. **Agents** lists the agents of every computer by what they need,
**Sessions** is grouped by computer, and a new session asks where to start. With more than one
computer, every pane shows which one it is on.

Pairing takes the name of the computer, which can be changed in **Settings**. Computers with equal
names also show their address. Pairing a computer again renews its access and keeps the name.

Each computer has its own connection and credential. While one cannot be reached, its panes are
hidden and it says “Reconnecting…”, and the others work as before. Forgetting one ends only its
connection. A phone identifies a pane by computer, session instance, tab and pane, because
everything but the computer can be equal on two of them.

## Build the apps

- On macOS with Xcode and XcodeGen, run `cd ios-native && xcodegen generate` and open
  `Gvmux.xcodeproj`. Choose a signing team for physical devices. The app targets iOS 17+.
  On a simulator use paste because live camera scanning requires compatible hardware.
- With Android SDK 37 and a Gradle-compatible JDK, set ANDROID_HOME and run
  `cd android-native && ./gradlew assembleDebug testDebugUnitTest`. The APK appears under
  `app/build/outputs/apk/debug/`. Android 9 or newer is required. Allow local network access
  when requested. Scanning uses the Google Play services code scanner, which needs no camera
  permission. On a device without Play services, paste the pairing data.

In **Sessions**, select a pane to inspect it without moving desktop focus. **Focus on host**
changes shared focus after confirmation. New tabs become active on the computer. **Type** sends
the composed text. **Enter** is a separate key. **Paste** uses vvmux paste handling. **History**
loads up to 100 previous rows. **Agents** opens chat for plugin-reported conversations.
Use the terminal for approvals. After an uncertain delivery, inspect the pane before trying again.

## Host and protocol

The macOS application re-exports the headless client and chat readers from gvmux-core. The Rust
service invokes the local vvmux CLI and never opens private VVMX sockets. Each authenticated
connection belongs to one OS user. No hosted account, internet relay or external service is involved.

Host identity and credential hashes live in the private directory `~/.gvmux-mobile`. Pairing pins
the SHA-256 fingerprint of the TLS leaf certificate before sending the enrollment code. Local
approval travels over a Unix socket in that directory. Each client stores its independent
credential in the iOS Keychain or Android Keystore-encrypted preferences. Credentials travel in
Authorization headers over TLS. Never include them in URLs, diagnostics or command arguments.

| Endpoint | Use |
| --- | --- |
| GET /v1/health | Public protocol identifier |
| POST /v1/pair | One-time enrollment using code and device ID, returns a token and the computer name |
| GET /v1/capabilities | Authenticated feature list |
| GET /v1/sessions | Session names and current layouts |
| GET /v1/sessions/{name}/layout | Current layout for one name |
| GET /v1/agents | Agent rows with opaque IDs scoped to session instances |
| GET /v1/agents/{id}/conversation | Latest messages with an optional limit of 1–500 |
| POST /v1/actions | One [typed command](../shared/protocol/mobile-v1.schema.json) |
| WSS /v1/events | Send a sessions or chat command to subscribe |
| WSS /v1/terminal | Send a grid command to follow one pane |

Live connections send an initial complete view. The host refreshes the session directory every
two seconds. Chat follows the reported file and rechecks identity on agent changes. A chat update
replaces the visible window. The host limits its message content to 1 MiB. Terminal updates
poll the active pane at most five times per second and retain the previous screen sequence.
A full frame clears prior rows. Otherwise replace only the given row indices. Each frame carries
its own styles. Reconnect with a fresh subscription after network loss or backgrounding.
See [example frames](../shared/fixtures).

A session instance guard runs on the same vvmux connection as every pane operation. Revision
guards reject stale layout-dependent actions. Chat sends also verify agent identity, conversation
and readiness. Clients do not replay mutations. Connection count, parallel commands and frame
sizes are bounded. A bad request, stale state, overload or broken connection requires a refresh.

## Verification and remaining release work

Build vvmux first in the sibling checkout, then run the following from gvmux.

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --all-targets
cargo build -p gvmux-server
uv run scripts/mobile-smoke.py
# On macOS, also exercise the native Swift network client
uv run scripts/mobile-smoke.py --swift
# With Android SDK and JDK configured, exercise the Kotlin client on the JVM
uv run scripts/mobile-smoke.py --android
cargo run --release --example soak -- 100
```

Run the Gvmux scheme tests with an available iPhone simulator. The two native suites read the
same directory and terminal fixtures. Before distribution, test camera pairing, keyboard and IME
behavior, reconnects, revocation, battery use, tablet layouts and long sessions on physical hardware.
The current apps are development builds. They do not implement push delivery, hosted relay access,
full-session VT attachment or Vivid media. Terminal input is composed locally before explicit send.
