#!/usr/bin/env bash
# Every compatibility test, one after the other, against the same running node.
set -euo pipefail

dir=$(dirname "$0")
"$dir/stellar-cli.sh"
"$dir/js-sdk.sh"
