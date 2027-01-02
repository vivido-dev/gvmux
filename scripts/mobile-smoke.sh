#!/bin/sh
# Test how one app talks to a host, with a disposable one and real vvmux sessions.
# usage: scripts/mobile-smoke.sh swift|android
set -eu

cd "$(dirname "$0")/.."
host=../vvmux_server
export VVMUX_BIN="${GVMUX_TEST_VVMUX:-$PWD/../vvmux/target/debug/vvmux}"

case "${1-}" in
swift)
    mkdir -p target
    xcrun swiftc -swift-version 6 -parse-as-library \
        ios-native/Gvmux/Connection.swift scripts/NativeSmoke.swift -o target/native-smoke
    client=$PWD/target/native-smoke
    ;;
android)
    client=$PWD/android-native/live-test.sh
    ;;
*)
    echo "usage: $0 swift|android" >&2
    exit 2
    ;;
esac
cargo build --locked --manifest-path "$host/Cargo.toml" --target-dir "$host/target"
exec uv run "$host/scripts/smoke.py" --client "$client"
