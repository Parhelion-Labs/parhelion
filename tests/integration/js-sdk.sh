#!/usr/bin/env bash
# The @stellar/stellar-sdk scripts in js/ against a running Parhelion fork of mainnet. Install
# their pinned dependencies first with `npm ci --prefix tests/integration/js`.
set -euo pipefail

dir=$(dirname "$0")/js
node "$dir/lifecycle.mjs"
node "$dir/protocol.mjs"
