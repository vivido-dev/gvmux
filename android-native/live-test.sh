#!/bin/sh
# Run LiveConnectionTest against the host described on standard input.
set -eu

cd "$(dirname "$0")"
GVMUX_SMOKE_INPUT=$(mktemp)
trap 'rm -f "$GVMUX_SMOKE_INPUT"' EXIT
export GVMUX_SMOKE_INPUT
cat > "$GVMUX_SMOKE_INPUT"
./gradlew :app:testDebugUnitTest --tests dev.vivido.gvmux.LiveConnectionTest --rerun
