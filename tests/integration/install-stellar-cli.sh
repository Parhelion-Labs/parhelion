#!/usr/bin/env bash
# Installs the Linux x86_64 release STELLAR_CLI_VERSION of the stellar CLI into <dir>, after
# checking the archive against STELLAR_CLI_SHA256.
#
#   tests/integration/install-stellar-cli.sh <dir>
set -euo pipefail

dir=$1
# sha256sum may only warn about a malformed line, so a missing hash must fail here.
[[ $STELLAR_CLI_SHA256 =~ ^[0-9a-f]{64}$ ]] || { echo "STELLAR_CLI_SHA256 is not a SHA-256" >&2; exit 1; }
archive="stellar-cli-$STELLAR_CLI_VERSION-x86_64-unknown-linux-gnu.tar.gz"
download=$(mktemp -d)
trap 'rm -rf "$download"' EXIT

curl -fsSL -o "$download/$archive" \
  "https://github.com/stellar/stellar-cli/releases/download/v$STELLAR_CLI_VERSION/$archive"
echo "$STELLAR_CLI_SHA256  $download/$archive" | sha256sum -c -
mkdir -p "$dir"
tar -xzf "$download/$archive" -C "$dir" stellar
