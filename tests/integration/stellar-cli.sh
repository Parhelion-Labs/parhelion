#!/usr/bin/env bash
# The stellar CLI as released, against a running Parhelion fork of mainnet. Nothing is passed to
# it but the RPC URL, the network passphrase and the source account:
#   - reads of the USDC contract give what the same reads give on mainnet RPC;
#   - a native XLM transfer between two dev accounts succeeds and the balance shows it.
#
# STELLAR: the stellar binary (default stellar).
# PARHELION_URL: the node (default http://localhost:8000).
# MAINNET_RPC_URL: where the expected values come from (default https://mainnet.sorobanrpc.com).
# PARHELION_RESULTS: if set, a file the fork's results are appended to, for comparing runs.
set -euo pipefail

stellar=${STELLAR:-stellar}
fork=${PARHELION_URL:-http://localhost:8000}
mainnet=${MAINNET_RPC_URL:-https://mainnet.sorobanrpc.com}
mainnet_passphrase="Public Global Stellar Network ; September 2015"

usdc=CCW67TSZV3SSS2HXMBQ5JFGCKJNXKZM7UQUWUZPUTHXSTZLEO7SJMI75
usdc_issuer=GA5ZSEJYB37JRC5AVCIA5MOP4RHTM335X2KGX3IHOJAPP5RE34K4KZVN
xlm=CAS3J7GYLGXMF6TDJBBYYSE3HQ6BBSMLNUQ34T6TZMYMW2EVH34XOWMA
# Dev accounts 0 and 1 of `parhelion start`. Public keys, funded on the fork only.
dev0=GCW2XD3DMRVHEHZKMFRW7QF3XUNPIDMR6EAD4N5IU5Q4QBC6KDJ7ZQ6I
dev0_secret=SATMJZDRBEXU64QLC5XLU56MF3E7UBTORAE5VGKN6HJIAEMIJIPUTZ2O
dev1=GBNZ7RWUX7XLKQHCF2ZVTXS3MT6EYSATWUKQBDQDAVLYIH4A5V6UQK6R

# As any client learns it.
passphrase=$(curl -sf -X POST "$fork" -H 'content-type: application/json' \
  -d '{"jsonrpc":"2.0","id":1,"method":"getNetwork"}' | jq -er .result.passphrase)

# invoke <rpc url> <passphrase> <source account> <invoke arguments...>
invoke() {
  local rpc=$1 network=$2 source=$3
  shift 3
  "$stellar" contract invoke --rpc-url "$rpc" --network-passphrase "$network" \
    --source-account "$source" "$@"
}

record() {
  if [[ -n ${PARHELION_RESULTS:-} ]]; then echo "cli $*" >>"$PARHELION_RESULTS"; fi
}

fail() {
  echo "FAIL $*" >&2
  exit 1
}

# read <function and arguments...>: the same USDC read on the fork and on mainnet.
read_usdc() {
  local expected actual
  expected=$(invoke "$mainnet" "$mainnet_passphrase" "$usdc_issuer" --id "$usdc" -- "$@")
  actual=$(invoke "$fork" "$passphrase" "$dev0" --id "$usdc" -- "$@")
  [[ $actual == "$expected" ]] || fail "USDC $*: fork $actual, mainnet $expected"
  echo "ok   USDC $*: $actual, as on mainnet"
  record "USDC $*: $actual"
}

xlm_balance() {
  invoke "$fork" "$passphrase" "$dev0" --id "$xlm" -- balance --id "$1" | tr -d '"'
}

read_usdc decimals
read_usdc name
read_usdc balance --id "$usdc_issuer"

amount=50000000 # 5 XLM
sender_before=$(xlm_balance "$dev0")
receiver_before=$(xlm_balance "$dev1")
# Exits 0 only once getTransaction reports SUCCESS.
invoke "$fork" "$passphrase" "$dev0_secret" --id "$xlm" -- \
  transfer --from "$dev0" --to "$dev1" --amount "$amount"
sender_after=$(xlm_balance "$dev0")
receiver_after=$(xlm_balance "$dev1")

[[ $receiver_after == $((receiver_before + amount)) ]] ||
  fail "receiver: $receiver_before + $amount should be $((receiver_before + amount)), got $receiver_after"
# The sender also paid the fee.
((sender_after < sender_before - amount)) ||
  fail "sender: $sender_before - $amount and a fee, got $sender_after"
echo "ok   XLM transfer of $amount stroops: receiver $receiver_before -> $receiver_after," \
  "sender $sender_before -> $sender_after"
record "XLM receiver $receiver_before -> $receiver_after"
record "XLM sender $sender_before -> $sender_after"
