#!/bin/sh
# Run in Terminal so invitations and approvals stay on the host.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
server="$here/../MacOS/vvmux_server"
if [ ! -x "$server" ]; then
    server="$here/../../vvmux_server/target/debug/vvmux_server"
    if [ ! -x "$server" ]; then
        echo "Run cargo build in vvmux_server, beside gvmux, first"
        exit 1
    fi
fi
echo "gvmux · Mobile devices"
echo "A paired device can type into any of your sessions."
echo "1  Start the server"
echo "2  Pair a device"
echo "3  List or revoke devices"
printf 'Choose 1, 2 or 3 > '
read -r choice
case "$choice" in
    1)
        echo "Use the computer’s LAN or VPN address, for example 192.168.1.8:8844."
        printf 'Listen address and port > '
        read -r address
        echo "Leave this window open. Choose Mobile devices again to pair. Press Control-C to stop."
        exec "$server" up --listen "$address"
        ;;
    2) exec "$server" pair ;;
    3)
        "$server" devices
        printf 'Device ID to revoke (Return to finish) > '
        read -r id
        if [ -n "$id" ]; then "$server" revoke "$id"; fi
        ;;
esac
