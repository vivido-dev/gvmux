#!/bin/sh
# Build target/gvmux.app for this Mac, signed for local use only.
set -eu

cd "$(dirname "$0")/.."
cargo build --release --bins
host=../vvmux_server
cargo build --release --locked --manifest-path "$host/Cargo.toml" --target-dir "$host/target"

app=target/gvmux.app
version=$(cargo metadata --no-deps --format-version 1 |
    plutil -extract packages.0.version raw -o - -)

rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp macos/Mobile.command "$app/Contents/Resources/"
cp "$host/target/release/vvmux_server" "$app/Contents/MacOS/"
codesign --force --sign - "$app/Contents/MacOS/vvmux_server"
cp macos/Info.plist "$app/Contents/Info.plist"
plutil -replace CFBundleShortVersionString -string "$version" "$app/Contents/Info.plist"
cp target/release/gvmux "$app/Contents/MacOS/gvmux"
codesign --force --sign - "$app"
codesign --verify --strict "$app"
echo "$app $version"
