# The apps for phones

The SwiftUI app in `ios-native` and the Jetpack Compose app in `android-native` control vvmux
sessions on your computers, over a private network. They share the host with desktop and
command-line clients. Conversations need the vvmux plugin of the agent. Ordinary shell panes need
none.

The host is [vvmux_server](https://github.com/vivido-dev/vvmux_server). Its
[README](https://github.com/vivido-dev/vvmux_server#readme) says how to install it, and its
[mobile contract](https://github.com/vivido-dev/vvmux_server/blob/HEAD/docs/mobile-architecture.md)
what it and the apps agree on. **A paired phone has shell access to every session of the user.**

## Connect a Mac with gvmux

`scripts/bundle.sh` puts the host into the app. Open **Mobile devices…** from the sidebar, select
**Start the server** and enter this computer's address in your network with a port. Leave the
Terminal window running. Open **Mobile devices…** again and select **Pair a device**.

Scan the code, or paste the text below it. Compare the device id on both screens before you type
`yes`. Keep the code, the text and the terminal's history private.

## Use several computers

Run the host on every computer and pair each one with **Settings → Pair computer**. The app follows
all of them at once. **Agents** lists the agents of every computer by what they need, **Sessions** is
grouped by computer, and a new session asks where to start. With more than one computer, every pane
shows which one it is on.

Pairing takes the name of the computer, which can be changed in **Settings**. Computers with equal
names also show their address. Pairing a computer again renews its access and keeps the name.

Each computer has its own connection and key. While one cannot be reached, its panes are hidden and
it says “Reconnecting…”, and the others work as before. Forgetting one ends only its connection. Use
`vvmux_server revoke` on the computer as well, because forgetting only removes the key from the phone.

## Use a pane

In **Sessions**, select a pane to inspect it without moving desktop focus. **Focus on host** changes
shared focus after confirmation. New tabs become active on the computer. **Type** sends the composed
text. **Enter** is a separate key. **Paste** uses vvmux paste handling. **History** loads up to 100
previous rows. **Agents** opens the conversation of an agent. Use the terminal for approvals. After
an uncertain delivery, inspect the pane before trying again.

## Build

Check out vvmux_server beside gvmux. The tests of both apps read its examples.

- On macOS with Xcode and XcodeGen, run `cd ios-native && xcodegen generate` and open
  `Gvmux.xcodeproj`. Choose a signing team for physical devices. The app targets iOS 17+.
  On a simulator use paste because live camera scanning requires compatible hardware.
- With Android SDK 37 and a Gradle-compatible JDK, set ANDROID_HOME and run
  `cd android-native && ./gradlew assembleDebug testDebugUnitTest`. The APK appears under
  `app/build/outputs/apk/debug/`. Android 9 or newer is required. Allow local network access when
  requested. Scanning uses the Google Play services code scanner, which needs no camera permission.
  On a device without Play services, paste the pairing data.

## Test

Run the tests of the Gvmux scheme with an iPhone simulator, and `testDebugUnitTest` for Android. Then
let each app's networking code talk to a disposable host with real sessions:

```sh
scripts/mobile-smoke.sh swift
scripts/mobile-smoke.sh android    # needs ANDROID_HOME
```

Both use `vvmux` from the sibling checkout, or `GVMUX_TEST_VVMUX`. `scripts/smoke.py` in vvmux_server
tests the host itself.

Before a release, test camera pairing, keyboard and input methods, reconnects, revocation, battery
use, tablet layouts and long sessions on physical hardware. These are development builds. They have
no push messages, no access over the internet, no full terminal and no Vivid media. Input is composed
on the phone before it is sent.
