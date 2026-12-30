# Changelog

Parhelion runs Soroban and the Stellar Asset Contract only. Classic operations (payments,
trustlines, offers and the like) are not run.

## [0.2.0] - 2026-12-30

A local Stellar RPC server on a lazy fork of mainnet, which released Stellar clients use
unmodified.

### Added

- `parhelion start`: a JSON-RPC 2.0 server on `http://127.0.0.1:8000` that forks mainnet or
  testnet. It answers `getHealth`, `getNetwork`, `getVersionInfo`, `getLatestLedger`,
  `getLedgerEntries`, `simulateTransaction`, `sendTransaction` and `getTransaction`, and prints
  one line per call.
- `simulateTransaction` for contract invocations, `ExtendFootprintTtl` and `RestoreFootprint`.
  As on mainnet, an invocation lists the archived entries it reads in `transactionData`, which
  restores them, and an `ExtendFootprintTtl` of an archived key comes with `restorePreamble`.
- `sendTransaction` checks a transaction's signatures, sequence number, fee and resources, then
  applies it to local state and records it. `getTransaction` returns `SUCCESS` or `FAILED` with
  the result and meta XDR.
- A ledger clock: a ledger closes with each applied transaction, or every `--block-time`.
- Ten dev accounts holding 10,000 XLM each, with fixed keys printed at startup.
- The fork has its own network passphrase, so nothing signed for it is valid on mainnet.
  `--passphrase mainnet` keeps mainnet's, with a warning.
- `--rpc-url` falls back to `PARHELION_MAINNET_RPC_URL` or `PARHELION_TESTNET_RPC_URL`.
- A failing RPC provider (HTTP 429, a timeout, no connection, an HTTP error) is reported in one
  line naming the provider and how to switch: at startup, and over RPC as error code `-32000`.
- Conformance tests of every method against the Stellar RPC API reference, and
  [`docs/rpc-transcript.md`](docs/rpc-transcript.md): each read method's answer next to mainnet
  RPC's, with the reason for each field that differs.
- Compatibility tests in CI: the released stellar CLI 30.1.0 and `@stellar/stellar-sdk` 17.5.0,
  unmodified, read mainnet contracts and send a transfer through `parhelion start` at
  `http://localhost:8000`.
- `tests/integration/pinned-repeat.sh` runs both compatibility tests twice at one pinned ledger.
- `cargo run --release -p parhelion-engine --example cold_start` measures first simulations.
- Prebuilt binaries for Linux (x86_64, arm64) and macOS (Apple silicon, Intel) on each release.

### Changed

- The Soroban host is pinned to protocol 30.
- Connecting a fork fetches the latest ledger and the network passphrase at the same time.

### Measured

Pinned ledger, both compatibility tests run twice in CI: the first run made 11 calls to the RPC
provider and the second 0, and both recorded the same 17 results.

First simulation of a call on a fresh fork of mainnet, median of 5 runs:

| Call | Cold | Remote calls | Footprint prefetched | Remote calls |
|---|---:|---:|---:|---:|
| USDC `balance` | 254 ms | 1 | 241 ms | 1 |
| Blend pool `get_reserve` | 1293 ms | 4 | 471 ms | 1 |
| Soroswap pair `get_reserves` | 697 ms | 2 | 477 ms | 1 |
| Soroswap router `router_get_amounts_out` | 1503 ms | 4 | 502 ms | 1 |

Connecting a fork went from 2336 ms to about 2000 ms. Times depend on the round trip to the
provider, here `https://mainnet.sorobanrpc.com`.

### Known limitations

- A contract that derives an address from the network passphrase, such as the Soroswap router,
  gets an address that does not exist on the fork. Use `--passphrase mainnet` for those.
- Entries are fetched as mainnet holds them now, so one updated after the fork point can be
  newer than the fork's clock. A call that reads such an entry, such as a Blend pool's
  `get_reserve`, can occasionally fail; starting a fresh fork closes the gap.
- Not served: `getEvents`, `getLedgers`, `getTransactions`, `getFeeStats`, WebSocket
  subscriptions. State lives in memory and is lost when the node stops.

## [0.1.0] - 2026-10-27

### Added

- `parhelion simulate`: one contract call simulated against a lazy fork of mainnet or testnet,
  fetching only the ledger entries it touches.
- A three-layer state store (local writes, cache, remote) with footprint prefetch.
- `--pin-ledger N`: entries fetched under a pinned ledger are kept on disk and reused.
- A differential suite comparing Parhelion with mainnet RPC's `simulateTransaction` on the USDC
  contract, a Blend pool and a Soroswap pair.

[0.2.0]: https://github.com/Parhelion-Labs/parhelion/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/Parhelion-Labs/parhelion/releases/tag/v0.1.0
