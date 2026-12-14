# The browser's EVM

Status: **built** (2026-12-14): the module and `evm.mjs`. The explorer uses it from
ERC-20 balances on (roadmap P6). Step P5 of the roadmap: `eth_call` in the browser, over
state the page proved from state1, without any RPC.

## Shape

- **The EVM is Myotis's.** `crates/evm` (`ethswarm-evm`) depends on `myotis-evm`
  (revm behind a `SnapStateOracle`) from `VesperBats/myotis`, pinned by commit as
  `ethswarm-verify` pins its light client. It builds for `wasm32-unknown-unknown`
  unchanged. Its one gap there, `getrandom` 0.2 (through k256's `rand_core`), takes the
  `custom` feature with a source that always refuses: a view call needs no entropy, and
  the module still imports nothing.
- **A module of its own.** Rust has no dynamic linking in wasm, and revm about doubles a
  module. So the EVM is a second module, `ethswarm_evm.wasm`, which a page loads only
  when it runs a call: 1.64 MB raw, 541 KB with `gzip -9` (2026-12-14), beside the
  verifier's 1.19 MB. Both have the same calling convention and the same allocation
  exports, so `e2s.mjs`'s wrapper drives both.
- **A loop the page drives.** The browser cannot block on a fetch, and the oracle is
  synchronous. The module runs a call over the state it holds; when the call reads state
  it does not hold, the call ends with what is missing: accounts, storage slots, code.
  The page reads them, hands them in, and runs the call again. `myotis-evm`'s
  convergence loop finds a call's reads in passes that hand out placeholders, and calls
  the oracle's prefetch wave with what each pass found; here the wave only notes it. The
  world is the executor's caches too, so those passes run on all state handed in so far.
  The page hands a contract's code in with its account (`State1.code()` reads both), and
  the first round asks for the caller, the target and the coinbase. So one round of the
  page brings a whole hop of the call's data dependencies: a token's `balanceOf` takes two
  reads (the token with its code, then its slot), a call through an EIP-1967 proxy four.

## What the module trusts

It verifies nothing on its own. Every account and slot handed in is taken as proved at the
world's state root; code is taken only for a code hash an account handed in has, so code
that is not what its account names is refused. The page hands in only what the verifier module proved
(`State1.account()`, `.storage()`, `.code()`), from the verified header whose state root
and fields make the call's context. The trust boundary is the page's JavaScript, which
already decides what the page shows.

## `evm.mjs`

`load(source)` gives an `Evm`; `evm.world(header, chainId)` a `World` at the block of a
verified header (blocks1.mjs's `Header`: state root, number, parent hash, timestamp, base
fee, beneficiary, mixHash, gas limit).

| Method | Returns | Notes |
|---|---|---|
| `world.call(to, data, read, { from, rounds })` | `{ status, output }` | `status` `'done'` or `'reverted'` (a revert is an answer), `output` `0x` hex. `read(needs)` is asked for what the call needs, `{ accounts, slots: [{ address, slot }], code: [{ hash, from }] }` (code through any account in `from`), and resolves to `{ accounts: [{ address, account }], slots: [{ address, slot, value }], code }`, `account` `null` for a proved absence. The first round asks for the caller and the target; at most `rounds` (16) rounds. `EvmError` for a call the module cannot run (an unsupported fork, out of gas), or one that needs more rounds |
| `world.put(state)` | | hands in state as `read` returns it |
| `world.close()` | | drops the world and its state |

## Exports

`evm_new` (a world from the context's JSON), `evm_put` (state as JSON), `evm_call`
(`from ‖ to ‖ calldata`: `{status: "done" | "reverted", output}` or `{status: "needs",
accounts, slots, code}`), `evm_drop`; `e2s_alloc`, `e2s_free`, `e2s_out_ptr`,
`e2s_out_len` as in the verifier.

## Tests

`crates/evm/src/tests.rs` writes a token (`balanceOf` over a mapping at slot 0,
`decimals()`) and an EIP-1967 proxy in front of it in bytecode, and runs calls to both the
way the page does, from a made-up chain: a proxy reaches its implementation's address,
then its code, then the slots in its own storage. It writes the same world and the answers
to `crates/evm/tests/world.json`; `crates/wasm/js/test/evm.test.mjs` runs the calls in the
module through `evm.mjs` and expects the same answers.
