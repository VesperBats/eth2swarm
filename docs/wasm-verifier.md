# The browser's verifier (wasm)

Status: **M7a built** (2026-12-04): the light client and the Swarm checks, with a sync
driver tested in Node. Still open from M7a: the Web Worker and a run against bee-factory
(they need lc1 from the follower). M7b adds blocks1, tx1 and addr1: its API for the web app
is [wasm-readers.md](wasm-readers.md). Milestone M7 of [explorer-follower-plan.md](explorer-follower-plan.md);
the app around it is [explorer-app-plan.md](explorer-app-plan.md).

The explorer's page verifies every byte it shows. It fetches chunks and files from a Bee
node itself and hands them to a wasm module, which says whether they are what was asked
for. The module is built from the same Rust the `ethswarm` tool publishes and checks with,
so the browser runs the code the tests run.

## Crates

| Crate | Path | What |
|---|---|---|
| `ethswarm-verify` | `crates/verify` | Verification without I/O: BMT and chunk addresses, Swarm file references and chunk-tree checks, SOC addresses and signatures, the record header, the chain table, lc1's records and its light client (Myotis's `myotis-consensus`, BLS through `blst`), state1's trie core (RLP, accounts, trie nodes and proofs). |
| `ethswarm-wasm` | `crates/wasm` | That crate behind plain `extern "C"` exports, built for `wasm32-unknown-unknown`; `js/` wraps it. |
| `ethswarm` | `.` | The tool. Its `swarm::{bmt, soc, file}` and `lc1::{record, verify, source::ChainSpec}` re-export the core, so their paths are unchanged. |

The owner decided on 2026-12-04 that this code lives here for now, and may move to Myotis
once it has matured (app plan, decision 3).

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
  `lc_state`, `lc_apply_update`, `lc_apply_finality`, `lc_check_summaries`.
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
`E2S_REGENERATE=1 cargo test -p ethswarm-wasm` rewrites it. CI's *Wasm module* job builds
the module, refuses one with imports, and runs the Node test.

## Size and speed

With the `wasm` profile (opt-level 3, LTO, stripped), measured 2026-12-04: about 420 KB
raw, 151 KB gzip -9. `opt-level = "s"` gives 131 KB and would slow BLS down; `wasm-opt`
was not run. The spike's 33 KB was BLS and SSZ alone: secp256k1 (k256), keccak,
`serde_json` and the error messages make up the rest, and are the first places to trim.
The Node test's three walks, each with two or three aggregate signature checks, take
about 0.3 s each on zbox.
