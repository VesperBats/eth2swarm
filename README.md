# eth2swarm

Importer of Ethereum blocks into Ethereum Swarm.

- `ethswarm` — Rust CLI (binary). Talks to an execution-layer JSON-RPC endpoint to read
  block data, set with `--rpc` or `$ETH2SWARM_RPC` (e.g. `http://localhost:8546` for the
  patched bee-factory Anvil); which node to use is under
  [Ethereum mainnet nodes](#ethereum-mainnet-nodes).

- Blocks are stored as Single Owner Chunks with a header accumulator, so a client can
  verify any block from a single trust anchor — see
  [docs/soc-block-store.md](docs/soc-block-store.md) (`import`, `get`, `verify-epoch`,
  `header-stats`).
- Checkpoint table for Myotis: `checkpoint-table`, the hash of every 1024th block from genesis
  up to a finalized block, every header hashed and linked here, the top pinned by
  `--top-hash` or by another node (`--cross-check`); `--extend <table>` continues an existing
  table from its last entry, which it must reproduce, up to a new top.
- Address → transaction index (#8, on `main` since 2026-11-21): a mobile-friendly index on
  Swarm from an address to the transactions it appears in — design, implementation status
  and deployments in
  [docs/address-index.md](docs/address-index.md), every command in order in
  [docs/runbook.md](docs/runbook.md); `appearances`, `addr-stats`, `addr-import`,
  `addr-upload`, `addr-verify`, `addr-lookup`, `stamps` and `stamps plan` for postage batches
  (and `devnet-activity` for test traffic).
- State on Swarm (state1, on `main` since 2026-12-17, Berlin), designed to put accounts,
  storage and code on Swarm, read by a light client and checked against the state root, with
  no trust in the publisher. Built: the account trie's base ([docs/state1.md](docs/state1.md);
  `state1-build`, `state1-upload`, `state-get`); contract storage and code, written and read
  at the base (`state1-storage-stage`, `state1-code-stage`, `state1-upload-storage`); the
  storage slices, built in `crates/format`, and the slot and code reads at a version, in
  `crates/verify` and the browser module ([docs/state1-storage.md](docs/state1-storage.md)); and the versions
  follower `ethswarm state1-follow`, account changes by default
  ([docs/state1-versions.md](docs/state1-versions.md)), storage and code with
  `--storage-slices` after `state1-storage-backfill` (run on mainnet blocks to disk only). As
  of 2026-12-22: on mainnet Swarm the whole base of block 26,651,700 (accounts, storage,
  code) and the follower's account versions since are published, storage
  and code after that block not yet
  ([docs/mainnet-run.md](docs/mainnet-run.md)). The overall design:
  [docs/state-on-swarm.md](docs/state-on-swarm.md) (its status lines lag).
- One-week explorer dataset with a block follower (on `main` since 2026-12-17, Berlin): one
  `ethswarm follow` that publishes blocks, a tx-hash index, the address index and the light
  client's records (lc1) block by block, in the full-scale formats with only the window
  smaller (state block by block is `state1-follow`, above), and the explorer web app that
  verifies them in the browser — see
  [docs/explorer-follower-plan.md](docs/explorer-follower-plan.md) and
  [docs/explorer-app.md](docs/explorer-app.md) (both dated; their status lines lag). As of
  2026-12-17 it runs on Swarm mainnet, since 2026-12-06
  ([docs/mainnet-run.md](docs/mainnet-run.md)).
- Completeness proofs for the address index (design sketch, not implemented): a public
  commitment for one view, fraud proofs, and zk proofs that a slice is complete — see
  [docs/completeness-proofs.md](docs/completeness-proofs.md).
- Tip index for the address index (its publisher, `ethswarm head --addr-tip`, and the
  browser's reader are built): the blocks not final yet, in pieces named by block hash so that a reorg
  replaces nothing, without `TRACE`, `EMITTER` and `WORD` — see *Tip index* in [docs/address-index.md](docs/address-index.md).
- Control index (`control1`; built, not published anywhere yet): from an address to the
  contracts it can act on (a Safe's owner, a proxy's admin, what `owner()` answers), each
  entry provable with state1 — see [docs/control-index.md](docs/control-index.md); `ethswarm control` with
  `seed`, `follow`, `lookup`, `verify` and `stats`.
- Catalog feed (specification, nothing built): the Swarm feed through which other apps find the
  datasets, their owners and ranges — see [docs/catalog-feed.md](docs/catalog-feed.md).
- `ethswarm serve` — local web UI to inspect SOCs, blocks, epochs, references and the address
  index on the Swarm nodes, and a node's wallet, chequebook and postage batches (read only);
  see [docs/inspector.md](docs/inspector.md).
- `ethswarm wasp` — a fake Bee node for tests at a scale bee-factory cannot hold (hundreds of
  millions of chunks): Bee's upload and download API over a plain on-disk store, free
  simulated postage batches, optional random delays and failures, and websites under `/bzz`
  (feeds included), written with `ethswarm site-publish` (`bzz-copy` can copy one from a Bee
  node, which the project's Wasp no longer takes); see
  [docs/wasp.md](docs/wasp.md).
- `ethswarm bad-blocks` — writes blocks that fail verification, one per check the explorer
  makes, to a test node, for testing its error pages by hand; see
  [docs/bad-blocks.md](docs/bad-blocks.md).
- `ethswarm catalog` — builds, checks and publishes the catalog feed, a JSON file that tells
  any app where the datasets are ([docs/catalog-feed.md](docs/catalog-feed.md)).
- `ethswarm site-publish` — uploads a website chunk by chunk with a manifest built on the
  client, to Wasp or Bee under the same reference, and points a feed at it (the webapp's staging
  releases on Wasp); see [docs/wasp.md](docs/wasp.md), *Publishing a site*.

## Ethereum mainnet nodes

- **The nuc's Erigon is the main mainnet node:** the v3.8.1 archive node at
  `http://127.0.0.1:8645` on the nuc, listening on loopback only. On the nuc, pass it
  explicitly (`--rpc http://127.0.0.1:8645`, or `ETH2SWARM_RPC`). It is the source for
  imports, traces (`trace_block` and the frame index, neither of which zbox's geth has),
  measurements and the checkpoint table. Its load rules are in [docs/runbook.md](docs/runbook.md), step 0.
- **zbox's geth is the fallback and the second opinion:** `http://zbox.tail2ab6c8.ts.net:8561`,
  over Tailscale, full history without archive state and without traces. It is the
  independent cross-check (`checkpoint-table --cross-check`), the source of receipts
  before Byzantium (`--receipts-rpc`: Erigon 3 drops their state root), and the node to
  use where the nuc's is not reachable or is behind. It is also `ethswarm`'s built-in
  `--rpc` default, being the one node every machine reaches.

## Development environment

The local Swarm dev stack (5 Bee nodes + Anvil + Swarm contracts) is managed by
**bee-factory**. Full setup instructions — identical on the nuc and the MacBook — are in
[docs/bee-factory-setup.md](docs/bee-factory-setup.md).

```sh
bee-factory start                              # bring up the stack
ETH2SWARM_RPC=http://localhost:8546 cargo run -- tip   # verify block access
bee-factory stop                               # tear down
```

## CI

| Workflow | When | What |
|---|---|---|
| `CI` (`.github/workflows/ci.yml`), job `Build and Test` | every PR, the merge queue, pushes to `main` | `cargo fmt --check`, `cargo clippy --locked --workspace --all-targets -- -D warnings`, `cargo test --locked --workspace` (fails if no test ran) |
| `CI`, job `Wasm module` | the same | builds the verifier and the EVM modules for `wasm32-unknown-unknown` (no imports allowed), runs the Node tests of `crates/wasm/js` and `explorer/` (fails if no Node test ran), and builds the explorer site |
| `integration` (`.github/workflows/integration.yml`) | PRs and pushes touching the code, toolchain, e2e script or workflow (a PR outside them gets a passing `integration result` and no run); every merge-queue entry; weekly | starts bee-factory on the runner and runs `scripts/e2e-bee-factory.sh` against its Anvil chain: import, verified reads through another node, rejected bad inputs, and an inspector check |
| `claude-review` | PR opened / reopened / ready | automated review (needs the `CLAUDE_CODE_OAUTH_TOKEN` secret) |

The rustc version is pinned in `rust-toolchain.toml`, every action by commit, and
bee-factory by `ci/bee-factory/package-lock.json`; `.github/dependabot.yml` proposes
updates to them as PRs (7-day cooldown).

## License

eth2swarm is licensed under the [Apache License, Version 2.0](LICENSE), except the fonts in
`explorer/fonts/` (Vend Sans, Geist, JetBrains Mono), which are under the SIL Open Font
License 1.1, each with its `*-OFL.txt` beside it (sources in `explorer/fonts/SOURCES.md`).

Copyright 2026 Dirk Jäckel.
