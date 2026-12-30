# Parhelion

A local Stellar node that lazily forks mainnet.

Soroban and the Stellar Asset Contract only: classic operations (payments, trustlines, offers and
the like) are not run.

[![CI](https://github.com/Parhelion-Labs/parhelion/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/Parhelion-Labs/parhelion/actions/workflows/ci.yml)

## Quickstart

Download the binary for your platform from the
[latest release](https://github.com/Parhelion-Labs/parhelion/releases/latest) and start a fork of
mainnet. On a Mac with Apple silicon:

```sh
curl -sL https://github.com/Parhelion-Labs/parhelion/releases/latest/download/parhelion-aarch64-apple-darwin.tar.gz | tar xz
./parhelion-aarch64-apple-darwin/parhelion start --fork mainnet
```

The other archives are `parhelion-x86_64-apple-darwin` (Intel Mac),
`parhelion-x86_64-unknown-linux-gnu` and `parhelion-aarch64-unknown-linux-gnu`. A binary
downloaded with a browser on macOS is quarantined: clear it with
`xattr -dr com.apple.quarantine <extracted folder>`. With Rust installed, build it instead:
`cargo install --locked --git https://github.com/Parhelion-Labs/parhelion --tag v0.2.0 parhelion-cli`.

Then change one URL in the client, and take the passphrase from `getNetwork` (the node prints it,
with the dev accounts to sign with):

```sh
stellar contract invoke --rpc-url http://localhost:8000 \
  --network-passphrase "Parhelion Fork Network ; mainnet" --source-account <dev account secret> \
  --id CCW67TSZV3SSS2HXMBQ5JFGCKJNXKZM7UQUWUZPUTHXSTZLEO7SJMI75 -- decimals
```

```js
const server = new rpc.Server("http://localhost:8000", { allowHttp: true });
const { passphrase } = await server.getNetwork();
```

## `parhelion start`

Starts a local Stellar RPC server that forks mainnet. Point the stellar CLI, the JavaScript SDK or
a dapp at it, and sign with one of the funded dev accounts it prints.

```sh
cargo run -q -p parhelion-cli -- start --fork mainnet --port 8000
```

```
Parhelion 0.2.0: a local fork of mainnet

RPC URL             http://127.0.0.1:8000
Network passphrase  Parhelion Fork Network ; mainnet
Forked ledger       66229743 (protocol 30) via https://mainnet.sorobanrpc.com
Ledger clock        a ledger closes with each applied transaction

Dev accounts, 10000 XLM each
  (0) GCW2XD3DMRVHEHZKMFRW7QF3XUNPIDMR6EAD4N5IU5Q4QBC6KDJ7ZQ6I  SATMJZDRBEXU64QLC5XLU56MF3E7UBTORAE5VGKN6HJIAEMIJIPUTZ2O
  (1) GBNZ7RWUX7XLKQHCF2ZVTXS3MT6EYSATWUKQBDQDAVLYIH4A5V6UQK6R  SCTVQNNQPBJWSAT73MSVTWPOBWYBUZMLT6FSXQ5K7X2ZX4K7GV2GAEIL
  ...
These keys are public and the same for everyone. Never send real funds to them.

Add the fork to the stellar CLI:
  stellar network add parhelion --rpc-url http://127.0.0.1:8000 --network-passphrase "Parhelion Fork Network ; mainnet"

Listening. Ctrl-C stops the node; its state is not kept.
getNetwork                        64.3µs
getLedgerEntries                  493.2µs
simulateTransaction               308.9ms
sendTransaction        PENDING    3.7ms
getTransaction         SUCCESS    482.3µs
```

It prints one line per call: the method, the status its result reports, and the time it took.
Its state lives in memory only.

| Method | On the fork |
|---|---|
| `getHealth`, `getNetwork`, `getVersionInfo`, `getLatestLedger` | The fork's own ledger, passphrase and version |
| `getLedgerEntries` | Local writes first, then entries fetched from the forked network |
| `simulateTransaction` | Contract invocations, `ExtendFootprintTtl` and `RestoreFootprint`, with `restorePreamble` (below) |
| `sendTransaction`, `getTransaction` | Applied to local state; a ledger closes with each transaction |

`getEvents`, `getLedgers`, `getTransactions` and `getFeeStats` are not served: they answer
"method not found" (code `-32601`).

**Archived entries.** As on mainnet since protocol 23, simulating an invocation that reads an
archived entry returns no `restorePreamble`: the entry is listed in `transactionData` and restored
by the transaction itself. `restorePreamble` comes with an `ExtendFootprintTtl` simulation whose
keys include an archived one, to restore before extending.

- `--host`, `--port`: where it listens. The default host, `127.0.0.1`, accepts connections from
  this machine only.
- `--pin-ledger N`: reproducible runs (below). A second start with the same `N` makes no remote
  call for the entries already on disk.
- `--block-time 5s`: also close a ledger at that interval. By default a ledger closes only when a
  transaction is applied, so tests see the same ledgers on every run.
- `--rpc-url`: the RPC provider of the forked network. Without it, `PARHELION_MAINNET_RPC_URL`
  (`PARHELION_TESTNET_RPC_URL` for `--fork testnet`) is used if set, else the public provider.
- `--verbose`: also print every ledger key fetched from the forked network.

**Dev accounts.** Ten accounts holding 10,000 XLM each exist on the fork from the start, because
a fresh keypair has no account on mainnet and could not sign anything. The secret key of account
`i` is the SHA-256 of `parhelion dev account <i>`, so the keys never change and can be hard-coded
in tests. Anyone can derive them: never send real funds to them.

**Network passphrase.** The fork has a passphrase of its own, so nothing signed for it is valid on
mainnet. Contract addresses do not change: they are fetched from mainnet as they are. Derive a
Stellar Asset Contract address with mainnet's passphrase, not the fork's (in the JavaScript SDK,
`Asset.native().contractId(Networks.PUBLIC)`). A contract that derives an address itself sees the
fork's passphrase, though: the Soroswap router computes a pair's address from its factory, gets
one that does not exist on the fork, and fails. `--passphrase mainnet` makes the fork use
mainnet's passphrase for teams that need it; it prints a warning, because every transaction
signed for the fork is then valid on mainnet too.

**When the RPC provider fails.** If the provider limits requests (HTTP 429), times out, cannot be
reached or answers with an HTTP error, the node says so in one line that names the provider and
how to switch to another. At startup it is printed; while serving, the call that needed the
provider gets it as a JSON-RPC error with code `-32000` and the same message, for example:

```text
the RPC provider https://mainnet.sorobanrpc.com is limiting requests (HTTP 429). Wait and retry, or use another provider: pass --rpc-url <URL> or set PARHELION_MAINNET_RPC_URL
```

**Cold start.** With nothing cached, the host asks for ledger entries one at a time as a call
reads them, so a first simulation costs one round trip to the provider per key (a contract
instance and its code count as two). A transaction that already carries its footprint, as at
`sendTransaction`, has every key fetched in one call first. To measure both on a few mainnet
contracts:

```sh
cargo run --release -p parhelion-engine --example cold_start
```

## `parhelion simulate`

Runs one contract call against a fork of mainnet. Only the ledger entries the call touches are
fetched, and the call is simulated locally with the same host and fee logic as mainnet RPC.

```sh
cargo run -q -p parhelion-cli -- simulate \
  --contract CCW67TSZV3SSS2HXMBQ5JFGCKJNXKZM7UQUWUZPUTHXSTZLEO7SJMI75 \
  --fn balance --arg address:GA5ZSEJYB37JRC5AVCIA5MOP4RHTM335X2KGX3IHOJAPP5RE34K4KZVN --verbose
```

```
ledger 66111104 (protocol 30) via https://mainnet.sorobanrpc.com
fetched 1 ledger keys from https://mainnet.sorobanrpc.com:
  contract_data CCW67TSZV3SSS2HXMBQ5JFGCKJNXKZM7UQUWUZPUTHXSTZLEO7SJMI75 LedgerKeyContractInstance (persistent)
result: 9223372036854775807
result xdr: AAAACgAAAAAAAAAAf/////////8=
min resource fee: 6269 stroops
resources: 150263 instructions, 0 bytes read, 0 bytes written
footprint: 1 read-only, 0 read-write
```

Recorded runs against the Soroswap XLM/USDC pair and a Blend v2.1 pool on mainnet
([asciicast](docs/demo/simulate.cast)):

![parhelion simulate --verbose on two mainnet contracts](docs/demo/simulate.gif)

Arguments are written `<type>:<value>`: `bool`, `u32`, `i32`, `u64`, `i64`, `u128`, `i128`,
`symbol`, `string`, `bytes` (hex), `address` (`G...` or `C...`), or the bare word `void`.
`--fork testnet` or `--rpc-url` pick another network; `--source` sets the transaction's source
account; `--pin-ledger N` makes the run reproducible (below). A failed call prints the host error
and its diagnostic events, and exits with status 1. Soroban and the Stellar Asset Contract only:
classic operations are not simulated.

## Differential suite

Proof that the fork simulates like mainnet: the same invocation runs through Parhelion and
through mainnet RPC's own `simulateTransaction`, and every field below must agree. The suite
runs in CI on every push (job `Differential`) and locally with
`cargo test -p parhelion-differential -- --ignored --nocapture`.

| Contract | Address | Calls |
|---|---|---|
| USDC Stellar Asset Contract | `CCW67TSZV3SSS2HXMBQ5JFGCKJNXKZM7UQUWUZPUTHXSTZLEO7SJMI75` | `decimals`, `name`, `balance(issuer)` |
| Blend v2.1 lending pool | `CBAKAZUEJBAFA2DCGBRS2WKJT3FNIMJBHTFL76AY7XMAVEINQNNIQWAO` | `get_config`, `get_reserve_list` |
| Soroswap XLM/USDC pair | `CAM7DY53G63XA4AJRS24Z6VFYAFSSF76C3RZ45BE5YU3FQS5255OOABP` | `token_0`, `get_reserves`, `total_supply` |

Fields compared: return value, footprint read-only set, footprint read-write set, resources
(instructions, disk read bytes, write bytes), min resource fee. On a mismatch the harness prints
each differing field with both values.

### Results

From [CI run 40497464139](https://github.com/Parhelion-Labs/parhelion/actions/runs/40497464139/job/122166423657)
on commit `848834b`, the merge of `v0.1.0` back into `develop`. Each side reads the latest ledger
when it runs, so the two can be one ledger apart.

| Contract | Call | Parhelion ledger | Mainnet RPC ledger | Result |
|---|---|---|---|---|
| Blend v2.1 lending pool | `get_config` | 65163050 | 65163051 | all fields agree |
| Blend v2.1 lending pool | `get_reserve_list` | 65163050 | 65163051 | all fields agree |
| Soroswap XLM/USDC pair | `token_0` | 65163051 | 65163051 | all fields agree |
| Soroswap XLM/USDC pair | `get_reserves` | 65163051 | 65163051 | all fields agree |
| Soroswap XLM/USDC pair | `total_supply` | 65163051 | 65163051 | all fields agree |
| USDC Stellar Asset Contract | `decimals` | 65163051 | 65163052 | all fields agree |
| USDC Stellar Asset Contract | `name` | 65163051 | 65163052 | all fields agree |
| USDC Stellar Asset Contract | `balance(issuer)` | 65163051 | 65163052 | all fields agree |

RPC provider: `https://mainnet.sorobanrpc.com`, public and keyless; it publishes no rate limit.
A run makes about 25 requests and has hit occasional connection timeouts, which the client
retries once. Override with `PARHELION_MAINNET_RPC_URL`.

## Compatibility tests

Released Stellar clients, unmodified, against `parhelion start` on a live fork of mainnet. They run
in CI (workflow `Compatibility`) on every pull request.

- **stellar CLI** ([`tests/integration/stellar-cli.sh`](tests/integration/stellar-cli.sh), release
  30.1.0). `stellar contract invoke` reads `decimals`, `name` and `balance` of the USDC contract,
  and each must equal the same read made on mainnet RPC during the test. Then dev account 0
  transfers 5 XLM to dev account 1 on the native XLM contract, and both balances must show it.
  The CLI gets nothing but the RPC URL, the passphrase `getNetwork` returns, and the source account.
- **JavaScript SDK** ([`tests/integration/js/`](tests/integration/js), `@stellar/stellar-sdk`
  17.5.0). A script written as for any Soroban RPC builds the same transfer, then runs
  `simulateTransaction`, `assembleTransaction`, signs, `sendTransaction` and polls
  `getTransaction` until `SUCCESS`. The receiver must gain exactly the amount and the sender lose
  the amount plus the fee charged. A second script reads the Blend pool and the Soroswap XLM/USDC
  pair through the SDK and compares each return value with mainnet RPC.

```sh
cargo build -p parhelion-cli
tests/integration/run.sh tests/integration/stellar-cli.sh --fork mainnet

npm ci --prefix tests/integration/js
tests/integration/run.sh tests/integration/js-sdk.sh --fork mainnet
```

`run.sh` starts the node with the options after the test, waits for `getHealth`, runs the test,
then lists the RPC methods it called, and fails if one of them is not implemented. It needs
`curl`. The CLI test also needs `jq` and `stellar` (or `STELLAR=<path to the binary>`), the SDK
test Node.js 22.12 or later.

`pinned-repeat.sh` checks that a pinned ledger makes runs reproducible. It pins the live mainnet
ledger, runs both tests, restarts the node with the same ledger and cache directory, and runs them
again. Each test records its return values, the transfer's `transactionData` and
`minResourceFee`, and the final balances; the two runs must record the same. A proxy between the
node and mainnet RPC counts the provider calls of each run, and the second must make fewer.

```sh
tests/integration/pinned-repeat.sh
```

## Development

```sh
cargo build
cargo test   # first run also installs the git hooks (.cargo-husky/hooks)
cargo run -p parhelion-cli

# Tests against a live mainnet RPC (default https://mainnet.sorobanrpc.com)
PARHELION_MAINNET_RPC_URL=<url> cargo test --workspace -- --ignored

# Regenerate docs/rpc-transcript.md
cargo run -p parhelion-rpc --example rpc_transcript

# Re-record the mainnet ledger the RPC conformance tests run on, offline
PARHELION_RECORD_FIXTURE=1 cargo test -p parhelion-rpc --test conformance -- --ignored
```

[`docs/rpc-transcript.md`](docs/rpc-transcript.md) shows one call of each RPC method, Parhelion's
answer next to mainnet RPC's, and why each differing field differs.

Git hooks: `pre-commit` runs `cargo fmt --check` and `cargo clippy -D warnings`;
`pre-push` runs `cargo test`.

## Pinned ledgers

Mainnet RPC only serves current state: `getLedgerEntries` has no ledger parameter, so a run cannot
read mainnet "as of ledger N". `--pin-ledger N` makes runs reproducible another way:

- Every entry fetched under it, absent keys included, is written to `<cache-dir>/N/`, one JSON
  file per key. The ledger header the host simulates with (close time, protocol version,
  network passphrase) is written there too, as `ledger.json`.
- Later runs with the same `N` read those files and never call the remote for them. Keys seen for
  the first time still go remote and are added, so after one complete run the state no longer
  moves.
- `N` is also the ledger the host simulates at.
- Without `--pin-ledger` nothing is written to disk; a cache of unpinned reads would only go stale.

The first pinned run captures whatever mainnet holds at that moment, which is current state, not
the state at ledger `N`. Pick `N` close to the live ledger.

## License

[Apache-2.0](LICENSE)
