# The browser's verifier (wasm)

Status: **M7a built** (2026-12-04): the light client and the Swarm checks, with a sync
driver tested in Node. Still open from M7a: the Web Worker and a run against bee-factory
(they need lc1 from the follower). M7b adds blocks1, tx1, addr1 and state1: its API for the web app
is [wasm-readers.md](wasm-readers.md); blocks1, tx1, addr1's entries and state1 are built (parts 2, 3, 4a and 5, 2026-12-05). Milestone M7 of [explorer-follower-plan.md](explorer-follower-plan.md);
the app around it is [explorer-app-plan.md](explorer-app-plan.md).

The explorer's page verifies every byte it shows. It fetches chunks and files from a Bee
node itself and hands them to a wasm module, which says whether they are what was asked
for. The module is built from the same Rust the `ethswarm` tool publishes and checks with,
so the browser runs the code the tests run.

## Crates

| Crate | Path | What |
|---|---|---|
| `ethswarm-format` | `crates/format` | The datasets' format without I/O, for publishers and readers: BMT and chunk addresses, Swarm file references and chunk-tree checks, SOC addresses and signatures, the record header, the chain table; the records of lc1 with its postage proofs, blocks1, tx1, addr1 (its tip index too) and state1, with the slice cover tx1, addr1 and control1 share; state1's tries (RLP, accounts, nodes and proofs) and the builders of its buckets and slices; the catalog (`catalog`), with the feed updates (`feed`) and manifests (`manifest`) it is read through ([catalog-feed.md](catalog-feed.md)); blocks1's beacon branch check and body and receipts checks (`alloy-consensus` without `std`, with `k256`). `HeadRecord`'s serde derive is behind the `serde` feature, which the tool turns on. It depends on crates.io packages only, nothing from git or by path, and so never on Myotis (`tests/no_myotis.rs`). |
| `ethswarm-verify` | `crates/verify` | What a reader decides, without I/O, over that format, whose modules it re-exports under its own paths: lc1's light client (Myotis's `myotis-consensus`, BLS through `blst`); the reader's decisions for blocks1 (`blocks1::read`), tx1 (`tx1::{lookup, read}`) and addr1 (`addr::{read, tip}`); state1's readers, of accounts, slots and code, at the base and at a version (`state1::{read, sread, vread, svread, codes, step}`); control1 (`control1::{read, safe, admin, ownable}`), whose record codec (`control1::layout`) is still here, not in `ethswarm-format`. |
| `ethswarm-wasm` | `crates/wasm` | That crate behind plain `extern "C"` exports, built for `wasm32-unknown-unknown`; `js/` wraps it. |
| `ethswarm` | `.` | The tool. Its `swarm::{bmt, soc, file}`, `lc1::{record, verify, source::ChainSpec}` and `blocks1::{beacon, layout, receipts}`, `tx::{layout, lookup}`, `addr::{layout, tip}` and the cover in `addr::slice` re-export the core, so their paths are unchanged; its blocks1 reader drives the core's `blocks1::read::Trusted`. |

The owner decided on 2026-12-04 that this code lives here for now, and on 2026-12-24 that it
moves to Myotis, except `ethswarm-format`, which stays here (app plan, *Owner decisions*, 3).

## The module

- **No imports, no I/O.** It needs nothing from JavaScript, so a static page loads it with
  `WebAssembly.instantiateStreaming(fetch(url), {})`. No wasm-bindgen.
- **Calling convention** (`crates/wasm/src/lib.rs`): inputs are bytes the caller writes
  into memory from `e2s_alloc` and frees with `e2s_free`; every call returns `0` or `1`
  and leaves its result, or its error message, in one output buffer (`e2s_out_ptr`,
  `e2s_out_len`). A light client is a `u32` handle; a call that fails leaves it unchanged.
- **Exports:** `e2s_chain` (the chain table: slot clock, Capella's period, the
  weak-subjectivity bound of 13 periods on mainnet and 3 on Gnosis Chain), `e2s_keccak256`,
  `soc_address`, `verify_soc`, `file_reference_of`, `checked_file_chunk`,
  `lc1_identifier`, `lc1_record`, `lc_bootstrap`, `lc_restore`, `lc_save`, `lc_drop`,
  `lc_state`, `lc_apply_update`, `lc_apply_finality` (with the record's own execution
  block), `lc_check_summaries` (with `blockSummaryRoots`), `lc_check_optimistic` (an
  optimistic record checked without changing the store: `signatureSlot`, `attestedSlot`,
  `attestedRoot`, `blockNumber`, `blockHash`, `participants`; `lc1.md`, reader step 5),
  `file_descend`; blocks1's, listed
  in [wasm-readers.md](wasm-readers.md), *What the module adds*.
- **Chain parameters** come from the table compiled into the module
  (`ChainSpec::known`: mainnet and Gnosis Chain), checked in the tests against the specs
  two beacon nodes served (`testdata/lc1/spec-*.json`). A fork scheduled later is a new
  release of the module.

## JavaScript

- `crates/wasm/js/e2s.mjs`: `load()` and an `E2S` object with one method per export,
  taking bytes or `0x` hex and throwing `VerifyError` on a refusal; `LightClient` for a
  handle.
- `crates/wasm/js/lc1.mjs`: `sync()` follows [lc1.md](lc1.md)'s reader, steps 1 to 3:
  start from the saved state if it is within the weak-subjectivity bound, else from the
  anchor's bootstrap; apply `update:<p>` up to the clock's period − 1 (the last may be
  missing for its first epoch); then the newest `finality:<e>` that verifies, stepping
  back at most 8 epochs. `checkSummaries()` is step 4, on the state the period walk left
  (`walked`), as `lc1-check` does: the finality record may rotate the store to a committee
  that no longer verifies the period before. A record naming a file longer than an object
  of its kind can be is refused before the file is fetched (`object_max`). I/O is the caller's `src.chunk`
  (`GET /chunks/<address>`) and `src.bytes` (`GET /bytes/<reference>`), whose answers are
  checked against the owner, the address and the reference they were asked for.
- `crates/wasm/js/swarm.mjs`: the reads every reader shares (`readSoc`, `readFile`,
  `readLeaf`, `newestUpdate`) and `Missing`.
- `crates/wasm/js/blocks1.mjs`: `Blocks1` ([wasm-readers.md](wasm-readers.md), *blocks1*).
- `crates/wasm/js/sliced.mjs`: what tx1, addr1 and control1 share (`SlicedIndex`: origin, head
  search, slice descriptors; `searchSorted`, the binary search over a paged bucket).
- `crates/wasm/js/tx1.mjs`: `Tx1` ([wasm-readers.md](wasm-readers.md), *tx1*).
- `crates/wasm/js/addr1.mjs`: `Addr1` and `ROLES` ([wasm-readers.md](wasm-readers.md), *addr1*).
- `crates/wasm/js/addr1-tip.mjs`: `Addr1Tip` ([wasm-readers.md](wasm-readers.md), *addr1's tip
  index*).
- `crates/wasm/js/state1.mjs`: `State1` ([wasm-readers.md](wasm-readers.md), *state1*).
- `crates/wasm/js/control1.mjs`: `Control1` and `KINDS` ([wasm-readers.md](wasm-readers.md), *control1*).
- `crates/wasm/js/catalog.mjs`: the newest catalog of a feed, checked, or the kept copy, and
  which entry to read for what ([wasm-readers.md](wasm-readers.md), *The catalog*).

## Building and testing

```bash
rustup target add wasm32-unknown-unknown
cargo build --locked -p ethswarm-wasm --target wasm32-unknown-unknown --profile wasm
node --test crates/wasm/js/test/*.test.mjs
```

`blst` compiles its C for wasm32 through clang, which needs the WebAssembly backend:
Ubuntu's clang has it; Apple's Xcode clang does not (use Homebrew LLVM with
`CC_wasm32_unknown_unknown`). `alloy-primitives` is used without `std`, which would bring
`getrandom`, and with it JavaScript imports.

The Node test walks mainnet's lc1 objects (`testdata/lc1`, periods 1,925 to 1,927)
published as SOCs by a test key (`crates/wasm/tests/lc1-socs.bin`). The Rust test
`the_node_fixture_is_current` checks that file against what the code signs;
`E2S_REGENERATE=1 cargo test -p ethswarm-wasm` rewrites it. blocks1's Node test reads a
made-up chain the tool's reader tests publish (`crates/wasm/tests/blocks1-store.bin`, kept
current by `the_node_fixture_is_current` in `src/blocks1/read.rs`) and mainnet block
26,547,105's body and receipts (`crates/wasm/tests/blocks1-mainnet.bin`, by
`the_node_mainnet_fixture_is_current` in `crates/format/src/blocks1/receipts.rs`). tx1's
Node test runs `testdata/tx1-reader-vectors.txt` and reads a made-up chain published to
blocks1 and tx1 (`crates/wasm/tests/tx1-store.bin`, kept current by
`the_node_fixture_is_current` in `src/tx/node_fixture.rs`). addr1's runs
`testdata/addr1-reader-vectors.txt` and reads a made-up index (`crates/wasm/tests/addr1-store.bin`,
kept current by `the_node_fixture_is_current` in `src/addr/node_fixture.rs`). state1's reads
two bases over a made-up chain published to blocks1 (`crates/wasm/tests/state1-store.bin`,
kept current by `the_node_fixture_is_current` in `src/state1/node_fixture.rs`; the mainnet-cut
base is synthetic, from `ethswarm_verify::state1::testkit`), and four forged bases, each under an owner of its own. control1's
runs `testdata/control1-reader-vectors.txt` and reads a made-up index and a flat state1 base
with the Safes and proxies it lists (`crates/wasm/tests/control1-store.bin`, kept current by
`the_node_fixture_is_current` in `src/control1/node_fixture.rs`). CI's
*Wasm module* job builds the module, refuses one with imports, and runs the Node tests.

## Size and speed

With the `wasm` profile (opt-level 3, LTO, stripped), measured 2026-12-04: about 420 KB
raw, 151 KB gzip -9; with blocks1 (2026-12-05) 799 KB raw, 270 KB gzip -9; with tx1 828 KB and 280 KB; with addr1's entries 854 KB and 287 KB; with state1 950 KB and 320 KB; with blocks1's zstd decoder (ruzstd, 2026-12-07) 1,011 KB and 343 KB, from 956 KB and 323 KB without it. `opt-level = "s"` gives 131 KB and would slow BLS down; `wasm-opt`
was not run. The spike's 33 KB was BLS and SSZ alone: secp256k1 (k256), keccak,
`serde_json` and the error messages make up the rest, and are the first places to trim.
The Node test's three walks, each with two or three aggregate signature checks, take
about 0.3 s each on zbox.
