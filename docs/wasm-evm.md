# The browser's EVM

Status: **built** (2026-12-14): the module and `evm.mjs`, for the explorer's ERC-20
balances and, since 2026-12-17, its ENS names (`eth_call` in the browser over state the page proved from state1, without any
RPC). Where the EVM lives (Myotis's `myotis-evm`, as a module of its own): the owner's
decision of 2026-12-14 (*Owner decisions*).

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
world's state root, and each hand-in names the root it was proved at: state of another
block is refused. Code is taken only for a code hash an account handed in has, so code that
is not what its account names is refused. And no answer comes from a run in which a
read was refused: such a run asks for what it noted, whatever it ended with. The page hands in only what the verifier module proved
(`State1.account()`, `.storage()`, `.code()`), from the verified header whose state root
and fields make the call's context. The trust boundary is the page's JavaScript, which
already decides what the page shows.

## `evm.mjs`

`load(source)` gives an `Evm`; `evm.world(header, chainId)` a `World` at the block of a
verified header (blocks1.mjs's `Header`: state root, number, parent hash, timestamp, base
fee, beneficiary, mixHash, gas limit, and from Amsterdam on its slot number, EIP-7843, sent
only when the header has one).

| Method | Returns | Notes |
|---|---|---|
| `world.call(to, data, read, { from, rounds })` | `{ status, output }` | `status` `'done'` or `'reverted'` (a revert is an answer), `output` `0x` hex; `to` and `from` (default the zero address) as bytes or hex. `read(needs)` is asked for what the call needs, `{ accounts, slots: [{ address, slot }], code: [{ hash, from }] }` (code through any account in `from`), and resolves to `{ stateRoot, accounts: [{ address, account }], slots: [{ address, slot, value }], code }`: `stateRoot` the root it proved them at, `account` `null` for a proved absence. The first round asks for the caller, the target and the coinbase. At most `rounds` (16) runs, and no read for a run that will not be made. `EvmError` for a call the module cannot run (an unsupported fork, out of gas) or whose code halts (`error.halted` is the reason when it is the code's own end: opcode `0xfe`, a jump to nowhere, a stack error, a read past the returned data; not set for an opcode the module does not know, which may be a later fork's; a contract further in that fails so reaches its caller as a failed call, and the run may then end as `'reverted'` or halted), state it refuses (another root, code of no account), a round that asks for what the round before asked or for an account or slot already handed in (the read did not answer it), or more runs; `TypeError` for a read without an account or a state root, or `rounds` not a whole number from 1 |
| `world.ensAddress(name, read, { rounds })` | `{ status, … }` | the address record of an ENS name, normalized (ENSIP-15; the page's to do), by Myotis's resolver walk (*ENS names*): `{status: 'done', address}` (`0x` hex or `null`: no record), `{status: 'offchain', lookup, claim}` (the resolver reverted with EIP-3668's `OffchainLookup`: `lookup` `{sender, urls, callData, callback, extraData}` or `null` if the revert does not parse; nothing is fetched), or `{status: 'invalid', reason}` (a name Myotis's walk cannot DNS-encode: an empty label, a label over 63 bytes). `read` as `call()`; a round is a run of the whole walk, at most `rounds` (64). `EvmError` for a chain with no name tree, and as `call()` |
| `world.ensName(address, read, { rounds })` | `{ status, … }` | the primary name of `address`: its reverse record, kept only when the name's own address record is `address` again: `{status: 'done', name}` (`null`: none, or a failed forward check), or `{status: 'offchain', lookup, claim}` (`claim` the name whose forward check went off-chain, `null` when the reverse record itself did). As `ensAddress()` otherwise |
| `world.ensRecord(name, { kind, key }, read, { rounds })` | `{ status, … }` | another record of an ENS name by the same walk: `{kind: 'text', key}` (ENSIP-5) gives `{status: 'done', text}` (null: none), `{kind: 'contenthash'}` (ENSIP-7) `{status: 'done', contenthash}` (`0x` hex of its multicodec bytes, or null); else as `ensAddress()` |
| `world.put(state)` | | hands in state as `read` returns it, all of it or none; a refusal is an `EvmError` |
| `world.close()` | | drops the world and its state |

## Exports

`evm_new` (a world from the context's JSON), `evm_put` (state as JSON, with the
`stateRoot` it was proved at), `evm_call`
(`from ‖ to ‖ calldata`: `{status: "done" | "reverted", output}`, `{status: "halted",
reason}` or `{status: "needs",
accounts, slots, code}`), `evm_ens_address` (a name, UTF-8) and `evm_ens_name` (an address,
20 bytes), `evm_ens_record` (`{kind: "text", name, key}` or `{kind: "contenthash", name}`) (`{status: "done" | "offchain" | "invalid", …}` or the needs of `evm_call`),
`evm_drop`; `e2s_alloc`, `e2s_free`, `e2s_out_ptr`,
`e2s_out_len` as in the verifier.

## ENS names

`crates/evm/src/ens.rs` runs Myotis's ENS resolver (`myotis_evm::ens`: `resolve_address`,
`reverse_resolve`) over a world (the owner's request, 2026-12-17 in the project chat, to
reuse as much of Myotis's code as makes sense). The owner then chose ENS's Universal
Resolver for both projects, to come through Myotis, and kept this walk here until a Myotis
release brings it (2026-12-17, project chat: "pr 202 can keep the walk … we will reconcile
that later"), through an `EthCaller` whose calls are the world's. The
walk is Myotis's, unchanged: the registry's `resolver` for the name and then each ancestor,
`supportsInterface` for ENSIP-10, the resolver's `addr` (or `resolve(dns, addr(node))` for a
wildcard one); for a primary name the reverse record of `<addr>.addr.reverse` (or the
wildcard resolver of `addr.reverse`) and the forward check of the name it gives. ENSv2's
names resolve through the wildcard resolver ENSv2 put on `eth` in the v1 registry.

The walk makes one call after another and cannot wait for a fetch. So a lookup runs the
walk until a call needs state the world does not hold and stops it there: that call's needs
are the lookup's, and the page hands them in and runs the lookup again from the start. The
calls already answered run again over held state, which costs microseconds. No answer comes
from a stopped walk: Myotis's walk takes only a revert as "no record" and passes every other
failure on, and a lookup whose walk was stopped reports needs before its result is looked at.
At mainnet block 26,649,182 the address and primary-name lookups of `ens_tests.rs` took 1
to 17 runs and read 18 accounts, 56 slots and the code of 15 contracts together; the
fixture recorded again at 26,659,365, with four record lookups more, reads 62 slots. The explorer allows a lookup 256
items (`ENS_READ_BUDGET` in `chain.mjs`).

A resolver that reverts with `OffchainLookup` (EIP-3668, CCIP-Read) is reported as
off-chain with what the revert names; the module fetches nothing, and the explorer does not
contact the gateway. Verifying such names (the resolver's callback run over state1, with
the gateway's answer: Myotis's `ccip_callback`) is not built.

## Tests

`crates/evm/src/tests.rs` writes a token (`balanceOf` over a mapping at slot 0,
`decimals()`) and an EIP-1967 proxy in front of it in bytecode, and runs calls to both the
way the page does, from a made-up chain: a proxy reaches its implementation's address,
then its code, then the slots in its own storage. It writes the same world and the answers
to `crates/evm/tests/world.json`; `crates/wasm/js/test/evm.test.mjs` runs the calls in the
module through `evm.mjs` and expects the same answers.

`crates/evm/src/ens_tests.rs` replays ENS lookups over mainnet state recorded from a node
(`crates/evm/tests/ens-mainnet.json`: every account, slot and code they read at one block,
and what each came to; `record_ens_fixture`, ignored, records it again from `E2S_ENS_RPC`),
and checks the answers known off chain (`vitalik.eth`, its primary name, a name with no
record, an address with no primary name, a Basename as off-chain). `evm.test.mjs` runs the
same lookups in the module.

## Building and checking

Each module is built by a cargo invocation of its own: one build of both would unify the
features of their shared dependencies (k256, `rand_core`), and the verifier would no longer
be built as it ships.

```
cargo build --locked -p ethswarm-wasm --target wasm32-unknown-unknown --profile wasm
cargo build --locked -p ethswarm-evm --target wasm32-unknown-unknown --profile wasm
```

`crates/evm` is no default member (the tool does not use it, and a root build would compile
revm): its tests and clippy run with `--workspace`, as CI runs them.

## Owner decisions

**Answered 2026-12-14** by the owner, in writing in the project chat ("ok on all three",
on PR 165): the EVM is Myotis's `myotis-evm`, pinned by commit, not revm used directly in
this repository; it is a wasm module of its own, loaded on the first call; revm and its
tree are a dependency of this workspace (not of the tool). The same answer read the PR's
`ci.yml` diff and approved `--workspace` in the local checks of
`.claude/agent/pull-requests.md` and `security-fixes.md`.
