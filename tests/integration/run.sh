#!/usr/bin/env bash
# Starts `parhelion start` with the given options, waits until it answers, runs one compatibility
# test against it, then lists the RPC methods the test called.
#
#   tests/integration/run.sh <test script> [parhelion start options...]
#
# PARHELION: the parhelion binary (default target/debug/parhelion).
# PARHELION_PORT: the port it listens on (default 8000).
set -euo pipefail

test_script=$1
shift
parhelion=${PARHELION:-target/debug/parhelion}
port=${PARHELION_PORT:-8000}
# localhost, as a developer would type it, not the address the node prints.
export PARHELION_URL="http://localhost:$port"

log=$(mktemp)
"$parhelion" start --port "$port" "$@" >"$log" 2>&1 &
node=$!
stop() {
  local status=$?
  kill "$node" 2>/dev/null || true
  wait "$node" 2>/dev/null || true
  rm -f "$log"
  exit "$status"
}
trap stop EXIT

healthy() {
  local answer
  answer=$(curl -sf -X POST "$PARHELION_URL" -H 'content-type: application/json' \
    -d '{"jsonrpc":"2.0","id":1,"method":"getHealth"}') || return 1
  [[ $answer == *'"healthy"'* ]]
}
for _ in $(seq 120); do
  healthy && break
  if ! kill -0 "$node" 2>/dev/null; then
    cat "$log"
    echo "parhelion exited before answering" >&2
    exit 1
  fi
  sleep 0.5
done
healthy || { cat "$log"; echo "parhelion never answered getHealth" >&2; exit 1; }

# Only what the test calls: the node logs one line per call, named by its method.
before=$(wc -l <"$log")
echo "Parhelion at $PARHELION_URL"
if ! "$test_script"; then
  echo "--- parhelion output" >&2
  cat "$log" >&2
  exit 1
fi
calls=$(tail -n +"$((before + 1))" "$log" | grep -E '^[A-Za-z]+ ' || true)

echo
echo "RPC methods called:"
awk '{print $1}' <<<"$calls" | sort | uniq -c
if grep -q 'error -32601' <<<"$calls"; then
  echo "the test called a method Parhelion does not implement:" >&2
  grep 'error -32601' <<<"$calls" >&2
  exit 1
fi
