#!/bin/sh
log="$1"
echo ready
while IFS= read -r line; do
    n=$((n + 1))
    printf '{"type":"user","uuid":"u%s","message":{"role":"user","content":"%s"}}\n' "$n" "$line" >> "$log"
    "$VVMUX_TEST_BIN" msg -t "$2" report-agent --pane-id "$3" --agent claude --state working \
        --source fake --sequence $((n + 100)) > /dev/null
done
