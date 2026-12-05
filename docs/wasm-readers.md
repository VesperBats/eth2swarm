# The browser's dataset readers (M7b): API for the web app

Status: **API proposed, nothing built** (2026-12-05). Part of milestone M7 of
[explorer-follower-plan.md](explorer-follower-plan.md), step 2 (M7b) of
[explorer-app-plan.md](explorer-app-plan.md). It builds on M7a's module and light client
([wasm-verifier.md](wasm-verifier.md)). This document fixes the JavaScript API the web app
(M8) builds against, before the code exists, so that both can be written at the same time.
A change to it after this PR is a change to this file first.

## Parts

Each part is a PR into `feature/explorer-week`.

| Part | What | Depends on |
|---|---|---|
| 1 | This document | |
| 2 | blocks1 in `ethswarm-verify`: the record codecs, the beacon branch check, the body and receipts checks, header decoding and sender recovery; wasm exports and `js/blocks1.mjs`; the lc1 summaries check returns the roots blocks1 needs | 1 |
| 3 | tx1: its layout and lookup math move into `ethswarm-verify`; exports, `js/tx1.mjs`; `testdata/tx1-reader-vectors.txt` run in Node | 2 (it verifies a candidate with blocks1) |
| 4 | addr1: its layout, slice math and role detection move into `ethswarm-verify`; exports, `js/addr1.mjs`; `testdata/addr1-reader-vectors.txt` run in Node | 2 |
| 5 | state1 (M5, option C): the account base reader, once M5's format is merged; its trie proof check is shared with M5's own reader, in `ethswarm-verify` | M5 |

The moves keep the tool's module paths (re-exports, as M7a did for `swarm::*` and
`lc1::*`), so the publishers and the tool's readers use the code the browser runs.

`alloy-consensus` without `std`, with `k256`, builds for `wasm32-unknown-unknown` with no
imports (checked 2026-12-05: header and body decoding, the transaction and receipt roots
and sender recovery in a test module of 299 KB, no imports). It gives the block types the
tool already uses, so `ethswarm-verify` gains no codec of its own for them.

## Shape

As in M7a: the module verifies and decodes, JavaScript decides what to read next and does
no check of its own. Three files beside `e2s.mjs` and `lc1.mjs`, one per dataset, each a
class around the module, the I/O and one dataset's owner:

```js
import { load } from './e2s.mjs';
import { sync, checkSummaries } from './lc1.mjs';
import { Blocks1 } from './blocks1.mjs';
import { Tx1 } from './tx1.mjs';
import { Addr1 } from './addr1.mjs';

const e2s = await load(new URL('ethswarm_wasm.wasm', import.meta.url));
const lc = await sync(e2s, src, { chainId: 1, owner: owners.lc1, anchor, saved, now });
const blocks = new Blocks1(e2s, src, { chainId: 1, owner: owners.blocks1 });
const trusted = await blocks.trust(lc.state);          // F, from the light client
const top = await blocks.header(lc.state.blockNumber, trusted);
```

### The I/O: `src`

The same object `lc1.mjs` takes, which the worker's request queue implements
([explorer-app-plan.md](explorer-app-plan.md), *Code layout in the browser*):

| Method | Request | Returns |
|---|---|---|
| `src.chunk(address)` | `GET /chunks/<address>`: a SOC, or a content-addressed chunk of a file's tree | the bytes, or `null` when the node says it does not have it |
| `src.bytes(reference, maxLength)` | `GET /bytes/<reference>`, the answer cut off past `maxLength` | the bytes, or `null` |

`address` and `reference` are 32 bytes (`Uint8Array`). Nothing `src` returns is trusted:
every chunk is checked against the address and owner it was asked for, every file against
its reference, before anything in it is used. So `src` may serve from any cache, IndexedDB
included, without weakening a check: the cache the app plan lists for files and index
records can sit inside `src`. A rejected answer throws `VerifyError` (the node, or the
cache, served something else), never `Missing`.

A read that times out or fails is `src`'s to retry or to throw; the readers do not retry.

### Errors

| Error | Meaning | The page |
|---|---|---|
| `Missing` (`lc1.mjs`'s) | a record the reader had to read is not there (yet) | "not published yet", retry later |
| `VerifyError` (`e2s.mjs`'s) | something did not verify: a forged or corrupt record, or a record that contradicts the chain | an error naming the object; never shows the data |
| `OutOfWindow` (new, `blocks1.mjs`) | a block before the dataset's first block, or after the trusted one | the range, without reading |
| anything else | a bug, or the module trapped (`E2S` refuses further calls) | reload |

### Values

Everything a reader returns is verified. Numbers that can pass 2^53 (wei, gas prices, the
total difficulty) are `bigint`; block numbers, positions, timestamps and gas are `number`.
Hashes, addresses and byte strings are `0x` lowercase hex strings; addresses as the chain
gives them, so the page applies EIP-55 itself. Every object keeps the raw verified bytes it
was decoded from (`rlp`, `raw`) for the page's cache.

## blocks1: `Blocks1`

`new Blocks1(e2s, src, { chainId, owner })`

| Method | Returns | Notes |
|---|---|---|
| `origin()` | `{ firstBlock }` | read once, cached in the object |
| `trust({ blockNumber, blockHash }, { summaries, ended, known })` | a `Trusted` | what every check below ends at: a block the light client verified (`lc.state` has these two fields), or the last block of an ended dataset. `summaries`: the `blockSummaryRoots` from `checkSummaries` (part 2 adds them to its answer); without them, headers of closed periods are verified by the walk too. `known`: headers verified earlier (`trusted.known()` of a `Trusted` for an ancestor, or the app's `headers` store), a walk then stops at the nearest one above its block |
| `ended({ summaries })` | `{ blockNumber, blockHash }` | the end record's last block, verified through its period record. Read only once no finality record within reach names a block blocks1 holds (app plan, G1) |
| `header(n, trusted)` | a `Header` | by its period record if its period is closed and `summaries` cover it, else by walking parent hashes down from the nearest verified header (group files for whole groups) |
| `recent(count, trusted)` | `Header[]`, newest first | the home page: the trusted block and the `count − 1` below it, read in parallel, checked by parent hash |
| `body(header)` | a `Body` | the body file, checked against `transactionsRoot`, `ommersHash` and `withdrawalsRoot`; senders recovered |
| `receipts(header, body)` | `Receipt[]` | the receipts file, its blooms rebuilt, checked against `receiptsRoot` and `logsBloom`; `gasUsed`, `effectiveGasPrice` and `contractAddress` derived with the body |
| `trusted.known()` | `[{ number, hash, parentHash }]` | the headers the walks verified, for the app's cache |

`Header`: `{ number, hash, parentHash, timestamp, beneficiary, stateRoot,
transactionsRoot, receiptsRoot, withdrawalsRoot, logsBloom, gasLimit, gasUsed,
baseFeePerGas, blobGasUsed, excessBlobGas, parentBeaconBlockRoot, requestsHash,
extraData, by, bodyRef, receiptsRef, rlp }`, with `by` `'period'` or `'walk'` and fields a
block does not have `null`.

`Body`: `{ transactions: Tx[], withdrawals: [{ index, validatorIndex, address, amount }],
ommers: number }`, `amount` in gwei as `bigint`.

`Tx`: `{ hash, index, type, from, to, nonce, value, gasLimit, gasPrice, maxFeePerGas,
maxPriorityFeePerGas, maxFeePerBlobGas, input, accessList, blobVersionedHashes,
authorizations, raw }`. `to` is `null` for a contract creation; fields of other types
`null`. `authorizations`: `[{ chainId, address, nonce, authority }]`, `authority`
recovered (`null` for an invalid signature, which the chain skips). `raw` is the EIP-2718
encoding, whose keccak256 is `hash`.

`Receipt`: `{ index, status, cumulativeGasUsed, gasUsed, effectiveGasPrice, blobGasUsed,
contractAddress, logs: [{ index, address, topics, data }] }`, `index` of a log within the
block. blocks1's lean receipts (`docs/blocks1.md`) carry no bloom: it is rebuilt.

## tx1: `Tx1`

`new Tx1(e2s, src, { chainId, owner })`

| Method | Returns | Notes |
|---|---|---|
| `origin()` | `{ firstUnit, firstBlock, n0 }` | read once |
| `head(F)` | a `Head` | the newest head update at or below the aim `⌊(F + 1) / 64⌋ − N0`, searched back as `newest_update` (`src/addr/lookup.rs`) does: the aim, then 1, 2, 4, … below, then bisecting. Reuses the object's last head as the lower bound |
| `candidates(hash, head)` | `[{ block, position }]`, newest first | the cover's slices (descriptors cached in the object), one bucket each, a paged bucket's pages by binary search; index claims, not verified |
| `find(hash, head, blocks1, trusted)` | `{ header, body, tx, position }` or `null` | each candidate verified with blocks1, newest first: the first whose transaction hashes to `hash` and whose block lies in its slice. `null` is "not in this window", not a proof of absence |

`Head`: `{ n, firstUnit, units, firstBlock, lastBlock, lastBlockHash, pending, settled }`;
`lastBlock` is the newest block the index covers, `settled` the reason the search stopped
below its aim (`null` when the aim was there).

## addr1: `Addr1`

`new Addr1(e2s, src, { chainId, owner })`

| Method | Returns | Notes |
|---|---|---|
| `origin()`, `head(F)` | as tx1's | addr1's own `N0` |
| `entries(address, head, { before, limit })` | `{ entries, firstBlock, roles, more }` | the address's appearances, newest first, as index claims: `entries` `[{ block, slot, roles }]` with `roles` the role bits; `before` `{ block, slot }` (exclusive) pages back; `limit` default 25; `more` says older entries exist; `firstBlock` where the index starts; `roles` the bits the index detects. Spill files are read page by page from the newest |
| `verify(address, entry, { header, body, receipts })` | `{ roles, verifiedRoles, txHash, trace }` | detects the address's appearances in the verified block and compares: `verifiedRoles` the claimed bits the block shows, `trace` that the claim includes `TRACE`, which a block cannot show. `receipts` only when the claim has a log role (`EMITTER`, `TOPIC`, a `WORD` in log data). `txHash` for slot ≥ 1 |

Role bits, as `src/addr/detect.rs`: `FROM` 0x01, `TO` 0x02, `EMITTER` 0x04, `TOPIC` 0x08,
`WORD` 0x10, `TRACE` 0x20, `BLOCK` 0x40, `AUTH` 0x80; `ROLES` exports them with their
names. Slot 0 is the block itself, slot `i + 1` transaction `i`.

## state1

Part 5, after M5's format lands. Proposed: `new State1(e2s, src, { chainId, owner })`,
`account(address, trusted)` → `{ nonce, balance, codeHash, storageRoot, block }` at the
window's last block, verified against that block's `stateRoot`, or `null` with its proof of
absence. M5's thread owns the format and the trie code; this reader calls it.

## What the module adds

Low-level exports behind these classes, for the record; the app uses the classes. All take
and return bytes as M7a's do (`e2s.mjs` wraps them):

- blocks1: `blocks1_identifier` (kind and key → identifier), `blocks1_record` (a verified
  SOC payload → decoded origin, header, group, period or end record, checked against its
  name and the era's anchor), `blocks1_group` (a group file → its headers, checked in
  order), `blocks1_period_entry` (a proofs-file leaf, the header hash, slot and
  `block_summary_root` → ok), `blocks1_body` (header RLP, body file → `Body`),
  `blocks1_receipts` (header RLP, body file, receipts file → `Receipt[]`),
  `decode_header` (RLP → `Header` fields).
- tx1: `tx1_identifier`, `tx1_record` (origin, head, slice, bucket), `tx1_slices` (head →
  the slices to read), `tx1_candidates` (a bucket or a page → candidates).
- addr1: `addr1_identifier`, `addr1_record`, `addr1_slices`, `addr1_records` (a bucket or
  pages → the address's records), `addr1_spill_page`, `addr1_detect` (header, body,
  receipts → the address's appearances).
- lc1: `lc_check_summaries` also returns `blockSummaryRoots`.

Sizes, measured once part 2 builds: M7a's module is 420 KB raw; alloy-consensus and the
codecs are expected to add 150 to 300 KB.
