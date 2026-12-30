#!/usr/bin/env bash
# Runs every compatibility test twice at the same pinned ledger, restarting Parhelion with the
# same ledger and cache directory, then checks that both runs recorded the same results and that
# the second made fewer calls to the mainnet provider.
#
# The ledger is the live one when the script starts (or PIN_LEDGER): a pin keeps the state the
# first run fetched, so an old ledger number would only label current state.
#
# MAINNET_RPC_URL: the provider (default https://mainnet.sorobanrpc.com).
# COUNTER_PORT: the port of the proxy that counts calls to it (default 8099).
set -euo pipefail

dir=$(dirname "$0")
mainnet=${MAINNET_RPC_URL:-https://mainnet.sorobanrpc.com}
counter_port=${COUNTER_PORT:-8099}
counter_url="http://127.0.0.1:$counter_port"

work=$(mktemp -d)
node "$dir/remote-counter.mjs" "$counter_port" "$mainnet" >"$work/remote.log" &
counter=$!
stop() {
  local status=$?
  kill "$counter" 2>/dev/null || true
  wait "$counter" 2>/dev/null || true
  rm -rf "$work"
  exit "$status"
}
trap stop EXIT
for _ in $(seq 50); do
  curl -s -o /dev/null "$counter_url" && break
  sleep 0.1
done

ledger=${PIN_LEDGER:-$(curl -sf -X POST "$mainnet" -H 'content-type: application/json' \
  -d '{"jsonrpc":"2.0","id":1,"method":"getLatestLedger"}' | jq -er .result.sequence)}
echo "Pinned ledger $ledger"

calls=()
for run in 1 2; do
  echo
  echo "=== Run $run"
  before=$(wc -l <"$work/remote.log")
  PARHELION_RESULTS="$work/results-$run" "$dir/run.sh" "$dir/all.sh" --fork mainnet \
    --rpc-url "$counter_url" --pin-ledger "$ledger" --cache-dir "$work/cache"
  tail -n +"$((before + 1))" "$work/remote.log" >"$work/remote-$run"
  calls+=("$(wc -l <"$work/remote-$run" | tr -d ' ')")
done

echo
for run in 1 2; do
  echo "Run $run: ${calls[run - 1]} calls to $mainnet"
  tr ' ' '\n' <"$work/remote-$run" | sed '/^$/d' | sort | uniq -c
done

echo
[[ -s $work/results-1 ]] || { echo "FAIL the tests recorded no results" >&2; exit 1; }
if ! diff -u "$work/results-1" "$work/results-2"; then
  echo "FAIL the two runs at ledger $ledger recorded different results" >&2
  exit 1
fi
echo "ok   both runs recorded the same $(wc -l <"$work/results-1" | tr -d ' ') results:"
sed 's/^/       /' "$work/results-1"
((calls[1] < calls[0])) ||
  { echo "FAIL the second run made ${calls[1]} provider calls, the first ${calls[0]}" >&2; exit 1; }
echo "ok   the second run made ${calls[1]} provider calls, the first ${calls[0]}"
