# The browser's dataset readers (M7b): API for the web app

Status: **API fixed for M8; parts 2 (blocks1), 3 (tx1), 4a (addr1's `entries`) and 5 (state1) built** (2026-12-05), part 4b to come. Part of milestone M7 of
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
| 2 | blocks1 in `ethswarm-verify`: the record codecs, the beacon branch check, the body and receipts checks, header decoding and sender recovery, and the reader's decisions (which record to read next, the parent walk, the end record) as a state machine the tool's reader drives too; wasm exports and `js/blocks1.mjs`; the lc1 summaries check returns the roots blocks1 needs, a finality record's check its execution block. Node test `js/test/blocks1.test.mjs` on a store the Rust tests write and keep current (`tests/blocks1-store.bin`): the period path, the walk, the end record, `StaleSummaries`, `OutOfWindow`, and forged records (another owner, a changed header, group, period entry or end record); a mainnet block's body and receipts | 1 |
| 3 | tx1: its layout and lookup math (and addr1's layout and slice cover, which tx1 shares) move into `ethswarm-verify`; exports, `js/tx1.mjs`; `testdata/tx1-reader-vectors.txt` run in Node, and lookups on a made-up chain the Rust tests publish to blocks1 and tx1 (`tests/tx1-store.bin`): the head search, paged buckets read leaf by leaf, candidates verified, dropped, `unverified` and `outside`, forged records | 2 (it verifies a candidate with blocks1) |
| 4a | addr1's `entries`: its record checks and decoders (`addr::read`) in `ethswarm-verify`, which the tool's reader (`IndexReader`, `newest_spill_pages`, `SpillPageCheck`) calls too; exports, `js/addr1.mjs`, and `js/sliced.mjs` with what tx1 and addr1 share (origin, head search, slice descriptors, the paged-bucket search); `testdata/addr1-reader-vectors.txt` run in Node, and lookups on a made-up index the Rust tests publish (`tests/addr1-store.bin`): the head search, entries paged with `before` through spill files of several pages, a spill page found by a binary search, paged buckets, forged records and forged indexes (spill pages swapped, a wrong entry count, slices with different roles) | 3 |
| 4b | addr1's `verify`: role detection (`src/addr/detect.rs`) moves into `ethswarm-verify`; `addr1_detect` | 4a, 2 |
| 5 | state1 (M5, option C): the account base reader on M5's step API (`state1::step`, which `state-get` runs too), behind handles; exports, `js/state1.mjs`; a part of a base (one nibble) answered `outside` without a read. Node test `js/test/state1.test.mjs` on a store the Rust tests write (`tests/state1-store.bin`): a synthetic mainnet-cut base (`state1::testkit`, behind the `testkit` feature) and a flat one over a made-up blocks1 chain, each account proved against its block's header, and four forged bases (a crown, a node record, a head, a block hash); split buckets, absence, the crown and bucket fetched ahead, a part, a wrong header, a missing or forged record, a root that does not rebuild | M5, 2 (the header) |

Since 2026-12-25 the record codecs, their hashing and checks, and the slice cover that the
table puts in `ethswarm-verify` are in `crates/format`; `ethswarm-verify` re-exports them.

The moves keep the tool's module paths (re-exports, as M7a did for `swarm::*` and
`lc1::*`), so the publishers and the tool's readers use the code the browser runs.

`alloy-consensus` without `std`, with `k256`, builds for `wasm32-unknown-unknown` with no
imports (checked 2026-12-05: header and body decoding, the transaction and receipt roots
and sender recovery in a test module of 299 KB, no imports). It gives the block types the
tool already uses, so `ethswarm-verify` gains no codec of its own for them.

## Shape

As in M7a: the module verifies and decodes, JavaScript does no check of its own; where
the module returns two answers to choose between (`trust()`'s two retry answers), the
choice compares values the module verified. For
blocks1 the module also decides what to read next (a period record, a group file, a
header record, or done), from the state it keeps behind a `Trusted`; JavaScript reads what
it asks for. The `F_k` search's order is JavaScript's (`newest_update`'s steps), each
probe verified by the module. Four files beside `e2s.mjs` and `lc1.mjs`, one per dataset, each a
class around the module, the I/O and one dataset's owner:

```js
import { load } from './e2s.mjs';
import { sync, checkSummaries } from './lc1.mjs';
import { Blocks1 } from './blocks1.mjs';
import { Tx1 } from './tx1.mjs';
import { Addr1 } from './addr1.mjs';
import { State1 } from './state1.mjs';

const e2s = await load(new URL('ethswarm_wasm.wasm', import.meta.url));
const lc = await sync(e2s, src, { chainId: 1, owner: owners.lc1, anchor, saved, now });
const blocks = new Blocks1(e2s, src, { chainId: 1, owner: owners.blocks1 });
const { trusted } = await blocks.trust(lc, { lc1Owner: owners.lc1, now });
// Only once a header throws StaleSummaries (a closed period):
//   const sums = await checkSummaries(e2s, src, lc, { chainId: 1, owner: owners.lc1 });
//   trusted.summaries(sums.blockSummaryRoots);
// When trust() itself throws it (an ended dataset), call trust() again with
// { summaries: sums.blockSummaryRoots }.
const top = await blocks.header(trusted.number, trusted);
```

### The I/O: `src`

The same object `lc1.mjs` takes, which the worker's request queue implements
([explorer-app-plan.md](explorer-app-plan.md), *Code layout in the browser*):

| Method | Request | Returns |
|---|---|---|
| `src.chunk(address, kind)` | `GET /chunks/<address>`: a SOC, or a content-addressed chunk of a file's tree; `kind` is `'cac'` when the reader knows it wants a file's chunk (a hint: Freedom's transport then spends one request, not two; HTTP ignores it) | the bytes, or `null` when the node says it does not have it |
| `src.bytes(reference, length)` | `GET /bytes/<reference>`: a file whose size the reader knows, `length` (from the record that names it, or from the file's root chunk, read first and checked); `src` may refuse an answer longer than that, or reserve that many bytes in its budget | the bytes, or `null` |

`address` and `reference` are 32 bytes (`Uint8Array`). Nothing `src` returns is trusted:
every chunk is checked against the address and owner it was asked for, every file against
its reference, before anything in it is used. So `src` may serve from any cache, IndexedDB
included, without weakening a check: the cache the app plan lists for files and index
records can sit inside `src`. A rejected answer throws `VerifyError` (the node, or the
cache, served something else), never `Missing`. `lc1.mjs`'s `readObject` throws a plain
`Error` for a file that is not the one its record names before part 2; since part 2 it
throws `VerifyError` too (`swarm.mjs`, shared by every reader).

A read that times out or fails is `src`'s to retry or to throw; the readers do not retry,
and pass what `src` throws on unchanged.

### Errors

| Error | Meaning | The page |
|---|---|---|
| `Missing` (`swarm.mjs`'s, re-exported by `lc1.mjs`, `blocks1.mjs`, `tx1.mjs`, `addr1.mjs` and `state1.mjs`) | from `trust()`: nothing within reach is published yet; `end: {lastBlock, lastPeriod}` when the end record is there but its period is not finalized past yet, `noEnd: true` when the end record itself is not there (the search's last read), neither when a record or file of a dataset that is there was not returned. From any other read: a record or file known to exist (a record already read names it) that `src` did not return; a gateway's 404 says little about absence | from `trust()`: "not published yet", `sync()` again later. Otherwise: "not available from this node", retry, or another node |
| `VerifyError` (`e2s.mjs`'s) | something did not verify: a forged or corrupt record, or a record that contradicts the chain | an error naming the object; never shows the data |
| `OutOfWindow` (new, `blocks1.mjs`) | a block before the dataset's first block, or after the trusted one | the range, without reading |
| `StaleSummaries` (new, `blocks1.mjs`), with its `period` | the block's period record is out (or the dataset ended in that period), the light client's finalized period is past it, but the `summaries` given do not list it, or none were given | `checkSummaries` on the same `synced` (its list then reaches the period), hand the roots over with `trusted.summaries(roots)` (or to `trust`), and retry; the reader does not walk across a period whose record is out, `recent()` included |
| `FileTooLarge` (`swarm.mjs`) | a file larger than an object of its kind can be, its size proven by its root chunk before anything else of it is read: a dataset bug, not a forged answer (but see *`Addr1Tip`*, where senders can cause it). (An error `src` throws for an answer longer than it asked for is the node's, under "anything else") | an error naming the object; another node gives the same |
| `NoParts` (new, `state1.mjs`, a `TypeError`) | the page's configuration names a `nibble` for a flat-cut state1 base, which has no parts | drop the `nibble`; neither retry nor reload |
| `NoStorage` | `storageAt()` at a version that publishes no storage | no other source helps: say so, or read with `storage()` at `S` |
| anything else | what `src` threw (a timeout, say), a bug, or the module trapped (`E2S` refuses further calls) | `src`'s errors as the app's queue defines them; otherwise reload |

### Values

Everything a reader returns is verified (against the header it was given, for the methods that take one back, below). A value from the chain that can pass 2^53 is `bigint`:
wei, gas prices, `difficulty`, account nonces (a transaction's, an authorization's), an
EIP-7702 authorization's `chainId` (a uint256); the `chainId` the classes and `sync` take
stays a `number`; block numbers, positions, timestamps and gas are `number`. Hashes,
addresses and byte strings are `0x` lowercase hex strings, the header's 8-byte `nonce`
among them; addresses as the chain gives them, so the page applies EIP-55 itself. Every
object keeps the raw verified bytes it was decoded from for the page's cache: a header's
and a transaction's as `rlp` and `raw` (hex), a `Body`'s and a `Receipts`' as `file`, the
verified file as a `Uint8Array` (bytes, not hex: a file can be megabytes), which
`receipts()` and `Addr1.verify` take back. `file` is a copy of its own (its `buffer` is
exactly the file), never a view into the module's memory, so it survives structured
cloning (`postMessage`, IndexedDB) at its own size. What a method takes back is checked
again, all but the `header`, which is taken as given: the page passes only a header this
session's `Blocks1` returned (`header()`, `recent()`, or `Tx1.find()` through it), and reads
a cached one again with `header()` first (a cached header is a shown value, as below). The
module checks `body.file`
against that header's roots again, as it checks the receipts file, so a `Body` taken from
the cache, with a header read this session, is as good as one just read, or throws
`VerifyError`.

## blocks1: `Blocks1`

`new Blocks1(e2s, src, { chainId, owner })`

| Method | Returns | Notes |
|---|---|---|
| `origin()` | `{ firstBlock }` | read once, cached in the object |
| `trust(synced, { lc1Owner, summaries, now })` | `{ trusted, behind, ended }` | what every check below ends at (`docs/blocks1.md`, *No head record*). `synced` is `sync()`'s answer. In order: (1) the newest finalized block the light client verified, `F`, if blocks1 holds it. (2) Else the newest `F_k` blocks1 holds (`behind` true), searched back over older lc1 finality records with `newest_update`'s steps from the aim one below the record `sync()` applied (`synced.finality.epoch − 1`, then − 2, − 3, − 5, …, then bisecting; below the records `sync()` already found wanting, `E − FINALITY_LOOKBACK − 1` from the clock's epoch `E` at `now`, when it applied none), down to the start of the reach (below): a record there verifies, one below it would be refused, so the search never steps past it and "held by blocks1" falls off monotonically within it (a record lc1 skipped can still hide a newer held one, as `newest_update` accepts everywhere). The floor, for every visit: the first epoch of the period of `walked`'s finalized header (`lc_state`'s `period`), a conservative bound: `walked` verifies every record signed from there up to the aim (its current committee, and the next one, which it knows on a first visit, where the clock is a period ahead of it), and a few records just below it may verify too but are not searched: a held `F_k` there is missed, and `trust()` can answer `Missing` although it exists, until the next visit's search. Each record is verified by a light client restored afresh from `synced.walked` (as `checkSummaries` does; `synced.client` and the other probes are not touched, since applying a newer record rotates a store), and names its own execution block (`lc_apply_finality`'s `blockNumber`, `blockHash`), also when it is older than the store's (`Stale`). A miss is a record that is not there or that the light client refuses; a record that is not the owner's SOC, or a file that is not the one it names, throws `VerifyError`. (3) Else the finalized block `synced.walked` itself holds, if blocks1 holds it (`behind` true; verified already, no record to read). (4) Else the end record's last block, verified through its period record by the module (`ended` true, app plan G1); which of the two retry answers applies JavaScript decides from verified values: `Missing` while the light client's finalized period `q` is not past the end's period (`sync()` again later; the summaries of this `synced` cannot list it), `StaleSummaries` once `q` is past it but `summaries` do not list it; if there is no end record either, `Missing`. **Reach:** what `synced.walked` verifies. On a first visit, or one in a new period, `sync()` applied up to `update:<P − 1>`, and the reach is periods `P − 1` and `P` (one period lower in `P`'s first epoch, while `update:<P − 1>` may still be missing; the floor follows `walked`) (27 to 54 hours of records); on a returning visit in the same period `walked` is the saved state, which a finality record already rotated, and the reach is the current period so far. Step (3) covers that case's outage: the saved state's own block. Gloas, whose light-client header names no execution block for a slot without a payload, is not covered: the search for it is specified with the Gloas light-client header (see `head(n)` below). `summaries`: the `blockSummaryRoots` from `checkSummaries` (part 2 adds them to its answer) |
| `header(n, trusted)` | a `Header` | by its period record if its period is closed for the light client **and** its record is known to exist (a later period's header was read, or the end record covers it); else by walking parent hashes down from the nearest header already verified against this `Trusted` (group files for whole groups). A period whose record is known to exist but that `summaries` do not list throws `StaleSummaries`. Below the origin's `firstBlock` or above `trusted.number`: `OutOfWindow`, without reading |
| `recent(count, trusted)` | `Header[]`, newest first | the home page: the trusted block and up to `count − 1` below it, never below `firstBlock` (fewer headers near the window's start), each as `header()` reads it: a block in a period whose record is known to exist takes the period path, so for a `trusted` among its period's first blocks it throws `StaleSummaries` when no summaries (or older ones) were handed over, which the home page handles as above. An ended dataset's `Trusted` already holds summaries that list its last period, and so every earlier one from Capella on (blocks1's windows start at or after Capella: the readers take kind 3 anchors only) |
| `published(to, from?)` | `{ number, timestamp }` or null | a guess for a page that waits on blocks1, not a verified value: the newest block in `[from, to]` whose header record is there, by bisection, on the assumption that header records are put in block order. Each record read is the owner's SOC and names the block asked for; its header is not checked against the chain. `from` defaults to `firstBlock`, and a `from` whose record is not there falls back to it; null when the origin or every record in the range is missing |
| `body(header)` | a `Body` | the body file, checked against `transactionsRoot`, `ommersHash` and `withdrawalsRoot`; senders recovered |
| `tip(hash)` | a `Header` with `by: 'tip'` | the tip record of the block of `hash` (`blocks1.md`, *`TipRecord`*), refused unless its header hashes to `hash`. Verified only as far as `hash` is: take it from `lc1.head()` or a verified child's `parentHash` |
| `tips(top, count, stopAt)` | `{ headers, reaches }` | up to `count` blocks from `top` (`{ blockNumber, blockHash }` of `lc1.head()`) down by parent hash, newest first, stopping above `stopAt` (`{ number, hash }` of `F`); a block with no tip record is taken from its `hdr:<n>` when that is the block of the hash. `reaches`: the walk met `stopAt`'s hash, the only thing that shows the blocks are the head's chain. The reads are a chain (each hash comes from the record above): about 80 to 95 one after the other from the head to `F` |
| `receipts(header, body)` | `Receipts` | `body.file` checked against the header again, then the receipts file, its blooms rebuilt, checked against `receiptsRoot` and `logsBloom`; `gasUsed`, `effectiveGasPrice` and `contractAddress` derived with the body |
| `transactionAt(header, index)` | `{ transaction, receipt }` | one transaction of the block by its position, a `Tx` and a `Receipt` as `body()` and `receipts()` give them: both files are read at once and checked whole, but only this transaction's sender is recovered |

`Trusted`: `{ number, hash }` and the headers its walks verified, which a later walk against
the same `Trusted` starts from; `trusted.summaries(roots)` hands it newer
`blockSummaryRoots` (after a `StaleSummaries`) and keeps its walks. Headers verified against
another `Trusted` are not used, as `docs/blocks1.md` (step 4) says: a newer `F_k` walks
again, from its own block. A `Trusted` lives in memory only: after a reload the app makes a
new one, and its walks start over. Its headers are held in the module: `trusted.drop()`
frees them once the app has moved on to a newer one (each `trust()` makes a new `Trusted`).
A `Trusted` serves only the `Blocks1` that made it (`TypeError` otherwise). `header()` takes
a third argument, the header record's payload when the caller has read it already;
`recent()` uses it, and an app leaves it out. The app's read cache (the plan's *Caching in IndexedDB*) holds header records,
not a start for a walk.

Anchors: kind 3 (`historical_summaries`, Capella onwards) only. blocks1 publishes no records
of kinds 1 and 2 yet; when it does, `trust` takes their roots too.

`Header`: `{ number, hash, parentHash, ommersHash, timestamp, beneficiary, stateRoot,
transactionsRoot, receiptsRoot, withdrawalsRoot, logsBloom, difficulty, mixHash, nonce,
gasLimit, gasUsed,
baseFeePerGas, blobGasUsed, excessBlobGas, parentBeaconBlockRoot, requestsHash,
slotNumber, extraData, by, bodyRef, bodyCodec, bodyLength, receiptsRef, receiptsCodec, receiptsLength,
slot, period, rlp }`, `slotNumber` the header's own EIP-7843 field (`null` before
Amsterdam), `slot` and `period` the beacon slot and sync-committee period of its timestamp, with `by` `'period'` or `'walk'` and fields a
block does not have `null`. `bodyCodec` and `receiptsCodec` say how each file is stored
(`docs/blocks1.md`, *Compression*): 0 as it is (`…Length` `null`), 1 zstd, which `body()` and
`receipts()` unpack in the module (`blocks1_unpack`) to exactly `…Length` bytes, at most
64 MiB, before they check it. `Body.file` and `Receipts.file` are the unpacked bytes.

`Body`: `{ transactions: Tx[], withdrawals: [{ index, validatorIndex, address, amount }],
ommers: number, file }`, `amount` in gwei as `bigint`.

`Tx`: `{ hash, index, type, from, to, nonce, value, gasLimit, gasPrice, maxFeePerGas,
maxPriorityFeePerGas, maxFeePerBlobGas, input, accessList, blobVersionedHashes,
authorizations, chainId, raw }`, `chainId` (`bigint`) for the types that carry one. `to` is `null` for a contract creation; fields of other types
`null`. `authorizations`: `[{ chainId, address, nonce, authority }]`, `authority`
recovered (`null` for an invalid signature, which the chain skips). `raw` is the EIP-2718
encoding, whose keccak256 is `hash`.

`Receipts`: `{ receipts: Receipt[], file }`.

`Receipt`: `{ index, status, cumulativeGasUsed, gasUsed, effectiveGasPrice, blobGasUsed,
contractAddress, root, logs: [{ index, address, topics, data }] }`, `status` `null` and
`root` the post-state root before Byzantium (else `root` `null`), `index` of a log within the
block. blocks1's lean receipts (`docs/blocks1.md`) carry no bloom: it is rebuilt.

## tx1: `Tx1`

`new Tx1(e2s, src, { chainId, owner })`

| Method | Returns | Notes |
|---|---|---|
| `origin()` | `{ firstUnit, firstBlock, n0 }` | read once |
| `head(n)` | a `Head` | `n`: `trusted.number` when `trust()` answered `ended` (exact: nothing above the window's last complete unit is ever written, so no probe past it, app plan G1 (b)); otherwise the light client's finalized block `F` (`synced.state.blockNumber`), not `trusted.number`, so that a head above an older `F_k` is found while blocks1 is ahead of `trusted` (its candidates above `trusted.number` are the ones `find()` lists in `unverified`). After Gloas the light client's state names no block number (`lc_state`), and `n` is `trusted.number` there too, a known limit until the Gloas light-client header is specified. The newest head update at or below the aim `⌊(n + 1) / 64⌋ − N0`, searched back as `newest_update` (`src/addr/lookup.rs`) does: the aim, then 1, 2, 4, … below, then bisecting. Reuses the object's last head as the lower bound |
| `candidates(hash, head)` | `[{ block, position }]`, newest first | the cover's slices (descriptors cached in the object), one bucket each, a paged bucket's pages by binary search; index claims, not verified. A paged bucket's pages file: its root chunk first (its size against the bucket's page count, `VerifyError` when they differ), then each probed page as a leaf read down the file's tree from the root, so the root chunk is asked for once per probe as well (`src`'s cache keeps that to one request) |
| `find(hash, head, blocks1, trusted)` | `{ header, body, tx, position }`, or `{ unverified, outside, unreadable }` (arrays of candidates, at least one not empty), or `null` (no candidate left); `TypeError` without a `trusted` | each candidate verified with blocks1, newest first, until one verifies: its transaction at its position hashes to `hash` (its block lies in its slice by the record's decoding). A transaction hash is in one block only, so any candidate that verifies is the answer. A candidate whose block cannot be checked (`header()` or `body()` throws `Missing`, `StaleSummaries`, `VerifyError` or `FileTooLarge`) is passed over and listed in `unreadable` with its `error`, which the page handles as the *Errors* table says (summaries and retry, retry, or an error naming the object) if nothing else verifies; any other error (`src`'s, a trap) ends `find()`. A candidate above `trusted.number` (tx1 is aimed from `F`, and `trusted` may be an older `F_k`) is skipped and listed in `unverified` if nothing else verifies: a newer `Trusted` can verify it. One below blocks1's `firstBlock` (a window whose `--from` lies inside a unit, `docs/tx-index.md`) is skipped and listed in `outside`: this blocks1 never verifies it. `null` is "not in this window", not a proof of absence |

`Head`: `{ n, firstUnit, units, firstBlock, lastBlock, lastBlockHash, lastBlockTimestamp,
pending, slices, sliceFirstBlocks, settled }`; `lastBlock` is the newest block the index covers, `pending` the
deferred merges and `slices` the slices a lookup reads, newest first (both `[level, index]`
pairs, `slices` worked out by the module from the verified head), `sliceFirstBlocks` the
block each of those slices starts at in this index (the module's), `settled` the reason the
search stopped below its aim (`null` when the aim was there). For an `n` below the origin's last block there is no head at or below the aim: `head(n)` returns the origin (`n` 0), which reaches past block `n` (`lastBlock > n`), with `settled` saying so; the page tells the two cases apart by `lastBlock`, not by the string. `candidates()` takes the head
as given, as `body()` takes a header: the page passes a head this session's `Tx1` returned.
A miss of a head update while searching is `src` returning nothing for it; a head that is
there but does not verify throws `VerifyError`.

## addr1: `Addr1`

`new Addr1(e2s, src, { chainId, owner })`

| Method | Returns | Notes |
|---|---|---|
| `origin()`, `head(n)` | as tx1's | addr1's own `N0` |
| `entries(address, head, { before, limit })` | `{ entries, firstBlock, roles, more }` | the address's appearances, newest first, as index claims: `entries` `[{ block, slot, roles }]` with `roles` the role bits; `before` `{ block, slot }` (exclusive, an entry this method returned; anything else, or a block below the index's first, is a `TypeError`) pages back; `limit` default 25 (exceeded only by entries that share the last one's block and slot, on a fingerprint collision, so that the next page's `before` skips none: at most one more per further record of the address's fingerprint in the slice); `more` says the page is full and older entries or slices remain (an older slice may hold none, so a next page can come back empty); `firstBlock` where the index starts; `roles` the bits the index detects, the same in every slice of the head (slices that differ are a `VerifyError` on every page, as the tool refuses that index; so a page needs every descriptor of the head, read once per head); `limit` at least 1. Spill files are read page by page from the newest, or, in the slice `before` falls into, from the page a binary search finds for it; each page read down the file's tree from its root, so the root chunk is asked for once per page (`src`'s cache keeps that to one request). The pages read are checked against each other and the record's count by the module, as the tool checks a whole file and its own partial read does; a page not read is not checked |
| `verify(address, entry, { header, body, receipts })` (a block above `trusted.number` is shown as a claim until a newer `Trusted` covers it) | `{ roles, verifiedRoles, undecided, txHash, trace }` | detects the address's appearances in the verified block and compares: `roles` the claimed bits (the entry's), `verifiedRoles` the claimed bits the block shows, `undecided` the claimed bits it could not check because `receipts` was not given (`EMITTER`, `TOPIC`, and `WORD` when the header, input and authorizations do not show it: `WORD` is one bit for a word in input, in an authorization and in log data), `trace` that the claim includes `TRACE`, which a block cannot show. `receipts` (`receipts()`'s answer) is optional: the page passes it when the claim has `EMITTER` or `TOPIC`, and calls again with it when `undecided` is not 0. `txHash` for slot ≥ 1 |

Role bits, as `src/addr/detect.rs`: `FROM` 0x01, `TO` 0x02, `EMITTER` 0x04, `TOPIC` 0x08,
`WORD` 0x10, `TRACE` 0x20, `BLOCK` 0x40, `AUTH` 0x80; `ROLES` exports them with their
names. Slot 0 is the block itself, slot `i + 1` transaction `i`.

### addr1's tip index: `Addr1Tip`

`js/addr1-tip.mjs` reads an address's appearances in the blocks the finalized index does not
hold yet ([address-index.md](address-index.md), *Tip index*). `owner` is the head publisher's.

`entries(address, hash, head)`: `{entries, block, roles, pieces}`, the entries as
`Addr1.entries` gives them, newest first and all at once, from the block after `head.lastBlock`
up to the block `hash`. `hash` must be verified by the caller: `lc1.head()`'s `blockHash`, or a
parent of it. `head` is what `Addr1.head()` returned. `block` is the number the anchor states for `hash`: compare it
with the number you verified, where you know it. `pieces` (`[{last, hash}]`) are the blocks
where the pieces read end, hints for reading headers in parallel; the walk by parent hash
still decides. One anchor is read (up to three more
below it, one after the other, where the first does not reach `head`'s last block), then one
bucket per piece, all at once; a piece read is
kept, so a block later two chunks are
read, and more where a lower anchor, a pages file or a spill file is needed.

- **`Missing`:** a record is not there. With `noAnchor` true it is the anchor of `hash`: try the
  parent's, or show the finalized index alone. Else a bucket or a file (try again, or
  another node), or an anchor further down, which the publisher may never have written: then the
  finalized index alone.
- **`TooFarBehind`:** every record is there, but the finalized index ends more than about 2,000
  blocks below the head, further than the four anchors read reach: the finalized index alone.
- **`FileTooLarge`:** not a dataset bug here. Which addresses share a bucket is up to the senders
  (log topics), so its pages file can be filled past the 4 MiB the reader takes: the finalized
  index alone, until it holds those blocks.
- **`VerifyError`:** a record that does not verify, or an anchor whose chain does not hold
  `head`'s last block. A `head` that reaches past `hash` leaves no entries and nothing to compare.

An entry is the publisher's claim, checked against its block as one of `Addr1`'s.

## state1

Part 5 (built 2026-12-05). `new State1(e2s, src, { chainId, owner, nibble })`: one state1
base ([state1.md](state1.md)), the account trie at one block `S`. `nibble` (0 to 15, or
left out) names the part of the base a node holds, when it holds one: the keys (keccak256
of the address) whose first nibble is `nibble` (state1.md, *A part of the base*; the
demo's configuration names it). A record outside the part is not there, which no reader
can tell from a record not stored yet, so the reader does not ask.

| Method | Returns | Notes |
|---|---|---|
| `origin()` | `{ block, blockHash }` | as soon as the origin record is read, before the head and the crown: the page asks blocks1 for that header (`blocks.header(block, trusted)`) while the rest of the base is read. Not proved, as `base()`, and of the open under way: after a failed `base()` or `account()`, call it again for the next open's |
| `base()` | `{ block, blockHash, cut }` | the origin, the head and, in the mainnet cut, the three crown records (fetched together); `cut` `'mainnet'` or `'flat'`. Kept until `close()`, or until `account` finds it wrong against the header. An open that a refused record ends (a head that is not the origin's, a crown part refused: the origin is not proved yet, so it may be the wrong one) is a `VerifyError` with `over` true; it and any other failed open is tried again on the next call (one origin read each: backing off is the page's), but a `nibble` on a flat-cut base, which has no parts, is `NoParts` (a `TypeError`, exported: a page that retries a `TypeError` of the network tests for it first), once an open has read the base, and then from `base()` and `account()` without a read until `close()`. Not proved until `account` checks it against the header of `block`: the page gets that header with `blocks.header(block, trusted)`, so `S` must be in blocks1's window |
| `account(address, header)` | `{ block, blockHash, account }` or `{ block, blockHash, outside: true }` | `header` the verified `Header` of `block`, taken whole: the module hashes its `rlp`, compares the hash with the base's and takes the state root from the same bytes (a header whose `number` is another block's, or without `rlp`, is a `TypeError`; one whose RLP is not a header of `block` a `VerifyError`, the base kept; one whose RLP hashes to another hash than `blockHash` a `VerifyError` that forgets the base, as a root that does not rebuild does, below; a `nibble` on a flat-cut base, which has no parts, `NoParts` here and from `base()`). `account` `{ nonce, balance, storageRoot, codeHash }` (`nonce` and `balance` `bigint`), or `null`: the state proves the address absent at `S`. `outside` for an address `covers` says the part does not hold, read from nothing but the base: the header is checked first when it is given, and may be left out (`null` or `undefined`) for such an address (the answer's `blockHash` is then the base's, not proved). On an open base, one round trip in the mainnet cut, of two records (the path record, with its bucket fetched beside it: every bucket record exists, an empty one included, state1.md, *Empty slots*), one more per split level; one of one record in the flat cut. A record that does not verify is a `VerifyError`, and the base is kept (a signed node record below a split that is not the node its parent names, say); with `over` true the records did not rebuild the header's state root (any record from the bucket up, the crown included, may be the wrong one), and the base is forgotten: the next call opens it again. A record not there is `Missing` |
| `storage(address, slots, header)` | `{ block, blockHash, account, slots }` | storage slots of the contract at `address` at `S` ([state1-storage.md](state1-storage.md), *Reading*): `account()`'s answer (its errors too), with `slots`, a `Map` from each position asked for (`0x` hex, 32 bytes, the key as given) to its value (`bigint`, `0n` when the slot holds none), each proved against the account's storage root. No `slots` for an absent account or one `outside` the part. The slots are read after the account, each position once, a step each and at most eight at a time, fetching a record they share once (the first failure ends the rest): one round trip of one record (the companion) for a small contract, more for a large one. A record that does not verify is a `VerifyError`; `over` true when a large contract's records do not fit together: read the slots again from another source. Unlike `account()`'s `over`, it does not forget the base, which is not in question. A record not there is `Missing` |
| `code(address, header)` | `{ block, blockHash, account, code }` | the code of the account at `address` at `S`, `account()`'s answer with `code` (`Uint8Array`, empty for an account without code): the code record, inline code checked against the code hash, or the data chunks it names, fetched at once and checked together (`s1c_chunks`). No `code` for an absent account or one `outside`. A record or chunk that does not verify is a `VerifyError`; `over` true when the chunks do not fit the code record, which does not say whether a chunk or the record is wrong: read the code again from another source. As for `storage()`, the base is kept. One not there is `Missing` |
| `covers(address)` | `boolean` | whether the base holds the address's key: always, unless `nibble` was given |
| `key(address)` | `Uint8Array` | keccak256 of the address's 20 bytes |
| `ready(slot, back = 8)` | `{ slot, block, blockHash, stateRoot }` or `null` | the newest ready record at or below beacon slot `slot`, stepping back at most `back` slots ([state1-versions.md](state1-versions.md), *Which versions exist*): the newest block whose version is stored, every version from the base up to it included. Signed by `owner`, not proved: a version is read only from a header the page verified. `null` when none of those slots has one |
| `accountAt(address, header)` | `{ block, blockHash, account }` | the account at the block of `header`, a header the page verified (taken whole: the state root comes from its RLP), from that block's version ([state1-versions.md](state1-versions.md), *Reading an account at a version*). Ask only for a block from `S + 1` up to a ready record's: a version above it may not be stored, and `S` itself has none (`account()` reads it). The version record, then one wave fetched at once (the base's path record and bucket, the version's three crown records, a chunk of each section of each slice of the cover), then one record per level below a split bucket, and for a chunk in parts the one further part its index names. Every address, whatever `nibble` says: versions stand on the whole base. A record that does not verify is a `VerifyError` (`over` when the records rebuilt another state root), one not there `Missing`, a header without `number` or `rlp` a `TypeError` |
| `storageAt(address, slots, header)` | `{ block, blockHash, account, slots }` | `accountAt()`'s answer, with `slots` as `storage()` gives them, each proved against the account's storage root at that block ([state1-storage.md](state1-storage.md), *Reading*): the account's wave holds the storage's first records too (the base's companion and one section-7 chunk of each slice of the cover), which is all a small contract needs; for a large one a second wave (its base bucket and path, and its own chunks in the slices that changed it), then a record per level below a split and the further part of a chunk in parts, one after another. The storage's first records are asked for before the account is known, so an address without storage costs them too. A version that publishes no storage (kind 35) is `NoStorage` (exported), unless the account has none: no other source helps, and `storage()` still reads at `S`. A record that does not verify is a `VerifyError`, most often with `over`: read again from another source. One not there is `Missing` |
| `codeAt(address, header)` | `{ block, blockHash, account, code }` | `accountAt()`'s answer, with `code` as `code()` gives it. At a version of kind 49 the small codes of the slices that have them are searched first ([state1-storage.md](state1-storage.md), *Small codes*): the account's wave holds the root of each such slice's tree, whether or not the account has code, and a tree with an index costs one round trip more for each height; a code that is not there is read from its code record, fetched beside the first records below the roots. A tree whose records do not fit together is a `VerifyError` with `over`. A code that a block after `S` brought is there only if that block was published with storage: `Missing` otherwise |
| `close()` | | drops the open base from the module |

The module keeps the records a read was fed until it ends; the reader drops it then.
With `account()` a balance is at `S` only; with `accountAt()` at any block a follower has
published a version of. `storage()` and `code()` read at `S`; `storageAt()` at any version
that publishes storage (none on a chain yet, state1-storage.md, *Slices*); `codeAt()` at any
version, where the code's record is stored; a code of at most 255 bytes that a block after `S`
brought has none if the format with packed codes was in use, and is read at the versions of
kind 49. The page says which block it is from (`block`).

## control1

Built 2026-12-26. `new Control1(e2s, src, { chainId, owner })`: which contracts an address
controls ([control-index.md](control-index.md)): the Safes it is an owner of, the proxies it is
the admin of, the contracts whose `owner()` it is. `src` as above; `src.bytes` is not used.

```js
import { Control1, KINDS } from './control1.mjs';

const control = new Control1(e2s, src, { chainId: 1, owner: owners.control1 });
const head = await control.head(trusted.number);
const { entries, kinds, block } = await control.candidates(address, head);
for (const e of entries) {
  // state: a State1, header: verified, evm: a loaded Evm (wasm-evm.md)
  const c = await control.check(address, e, state, header, { evm });
  if (c.result === 'controls') show(e.contract, e.kind === KINDS.SAFE_OWNER ? [c.threshold, c.owners] : null);
}
```

| Method | Returns | Notes |
|---|---|---|
| `origin()` | `{ firstUnit, firstBlock, n0 }` | the first base's units, the first block after it, and `N0` |
| `head(n)` | a head | as `Tx1`'s, `settled` included. `firstUnit` is the units of the head's **base**, which changes with every new one; `slices` the parts a lookup reads as `[level, index]`, newest first, the base `[255, 0]` last; `kinds` what the index covers, `[{ kind, rule, name, known }]` |
| `candidates(address, head, { from = 0, limit = 1000 })` | `{ block, blockHash, kinds, unresolved, entries, next }` | what the index claims as of `block`: `entries` `[{ contract, kind }]`, each once, without those of a kind this version does not know (`known` false in `kinds`). **Not proved, and not known to be complete**: a page says "as of block …, the kinds …", never "this address controls nothing". `unresolved`: how many contracts the base says it leaves out. At most `limit` stored entries are read; `next` is the `from` of the next call with the same head, or `null` (an entry can come again in a later call). Reads per part a descriptor (kept) and a bucket, for a paged one its pages by binary search, and only the spill pages needed. A record that is missing is `Missing`, a wrong one a `VerifyError`, never fewer entries |
| `check(address, entry, state1, header, { evm })` | one of three results | proves one entry with a `State1` at the block of `header`, a header the page verified: with `storage()`, `account()` and `code()` at the base's block, else with their `…At()`, so only at a block with storage versions. `{ result: 'controls', block, blockHash, codeHash }`, for a Safe with `threshold`, `owners` (their number, both `bigint`), `singleton`, `version`, `l2`; `{ result: 'refuted', reason, block, blockHash }`, proved, for an owner within the limits of control-index.md (*Client lookup*), `reason` `'noAccount'`, for a Safe `'notOnList'` or `'notListed'` (no Safe on a listed singleton), for a proxy `'noAdmin'` or `'otherAdmin'` (with `admin`), for an owner `'otherOwner'` (with `owner`), `'noOwner'` (given up) or `'noAnswer'` (it reverts, halts by its own fault (`error.halted` in wasm-evm.md), or returns no address, without another contract's code having a part in it); `{ result: 'unproven', error }` when a record is missing or wrong (`Missing`, `VerifyError`, `NoStorage`), or `owner()` could not be run (`EvmError`: out of gas, an opcode the module does not know, or no address after calls to other contracts, whose failure may be the module's own, or with a coinbase of the contract's own code; reading the same block again does not change these) or asked for more than `READ_BUDGET` (32) accounts, slots and codes (`OverBudget`): **this is not "refuted"**, and a page shows it as unknown. An owner is proved by running the contract's `owner()` in `evm`; without it that is a `TypeError`, as is a kind it cannot check. Other errors (`src`'s, a header without `rlp`) are thrown |

The storage proves who a Safe's owners or a proxy's admin are, not that the contract runs the
code that obeys them: `codeHash` is there for a page that wants to compare it. A page should
also say that anyone can create a Safe, or a contract with an `owner()`, that names a stranger
(control-index.md, *What a reader has to trust*).

## The catalog

`catalog.mjs` (built 2026-12-25): where the datasets are, from the catalog feed
([catalog-feed.md](catalog-feed.md)), so that an app ships one owner's address instead of
one for each dataset. What it says is the publisher's claim; the readers above verify.

```js
import { currentCatalog, newestStateEntry } from './catalog.mjs';

const c = await currentCatalog(e2s, src, store, { owner: CATALOG_OWNER, now });
const state = c.catalog && newestStateEntry(c.catalog, 1); // else the app's shipped owner
```

| Function | Returns | Notes |
|---|---|---|
| `currentCatalog(e2s, src, store, { owner, now })` | `{ owner, index, catalog, at, error }` | *Reading it*, steps 1 to 4: the newest update from the kept index on, every chunk checked; the copy in `store` (`{ get(key), put(key, value) }`, asynchronous) when it cannot be read, with `error`; `catalog` null when there is neither, and the app's own copy stands in. `movedTo` followed one step (`owner` is then the new feed's). Does not throw for what a node serves. Step 5, when to call it, is the app's |
| `keptCatalog(e2s, store, { owner })` | the same, or `null` | without a read: for an app's start |
| `readCatalog(e2s, src, { owner, topic, from })` | `{ index, file, catalog }` or `null` | the newest update alone; `null` when update `from` is not there. Throws `VerifyError`, `Missing`, `FileTooLarge` |
| `entriesOf(catalog, chain, dataset)` | entries | those this version reads, in the order of preference |
| `blockEntry(catalog, chain, n)`, `stateEntry(catalog, chain, n)`, `newestStateEntry(catalog, chain)`, `lc1Entry(catalog, chain, period)`, `headEntry(catalog, chain)` | an entry or `null` | catalog-feed.md, *An entry* |
| `needsNewer(catalog, chain)` | dataset names | with an entry whose `kinds` this version does not know |

`catalog` is the file with `updated` in Unix seconds, `skipped` (entries of an unknown
dataset or status) and, in each entry, `unknownKinds`.

## What the module adds

Low-level exports behind these classes, for the record; the app uses the classes. All take
and return bytes as M7a's do (`e2s.mjs` wraps them):

- blocks1: `blocks1_identifier` (kind and key → identifier), `blocks1_origin`,
  `blocks1_header` (a header record's verified SOC payload → `Header` fields, its file
  references, slot and period), `blocks1_group` (a group record → its first block, count
  and file reference; `b1_feed_group` checks the file), `blocks1_period`, `blocks1_end`,
  `blocks1_entry_leaf` (slot → the index of the proofs-file leaf that holds its entry),
  `blocks1_check_end` (end record, its last header, its period record, the leaf, the
  summaries → the window's last block, or stale), `blocks1_body` (header RLP, body file →
  `Body`, the class adding `file`, a copy), `blocks1_receipts` (header RLP, body file,
  receipts file → `Receipt[]`, both files checked against the header; the class adds
  `file`, a copy), `blocks1_tx` (header RLP, body file, receipts file, position → that
  transaction and its receipt, both files checked as above). The reader's state behind a `Trusted`, as a handle: `b1_trust`,
  `b1_summaries`, `b1_route` (period path, the next block's header record for a Gloas block, walk, stale or
  out of window), `b1_route_child` and `b1_check_period_child` (a Gloas block, through the
  entry of the next block's slot),
  `b1_check_period`, `b1_walk` (the next group or header record to read, or done),
  `b1_feed_group`, `b1_feed_header`, `b1_drop`. The head's tip records:
  `blocks1_tip_identifier` (hash → identifier), `blocks1_tip` (hash, verified SOC payload →
  `Header` fields and the file references, refused unless the header hashes to the hash).
- control1: `control1_identifier` (origin, head update, part descriptor, bucket),
  `control1_origin`, `control1_head`, `control1_slice` (a part's descriptor checked to be
  that part's on that base, with the address's bucket), `control1_records` (a bucket → the
  address's records, or its pages file), `control1_page`, `control1_spill_page`; and
  `control1_safe_slots` (address → the four slots to prove), `control1_safe_check` (their
  values → controls, or why not), `control1_admin_slot`, `control1_admin_check` (its value),
  `control1_owner_call` (the call data), `control1_owner_check` (the call's output).
- the catalog: `feed_identifier` (topic and index → identifier), `feed_update` (a verified
  update's payload → timestamp and reference), `manifest_step` (a manifest node and the rest
  of a path → the file there, the next node, or nothing), `catalog_parse`.
- files: `file_descend` (one chunk of a file's tree → the child for an offset), so a leaf
  of the proofs file is read without the whole file.
- tx1: `tx1_identifier` (origin, head update, slice descriptor, bucket), `tx1_origin`,
  `tx1_head` (a head checked against the origin: `N0 + n` units, the same start; with the
  slices a lookup reads), `tx1_slice` (a descriptor checked to be the slice's from the
  index's start, with a hash's bucket), `tx1_candidates` (a bucket checked to be that
  hash's bucket of that slice → candidates, or the pages file of a paged one), `tx1_page`
  (a page of that file, read as a checked leaf → candidates, and how its first fingerprint
  compares with the hash's, which the binary search over the pages steps by).
- addr1 (part 4a): `addr1_identifier`, `addr1_origin`, `addr1_head` (as tx1's),
  `addr1_slice` (a descriptor checked as tx1's, with an address's bucket),
  `addr1_records` (a bucket checked to be that address's bucket of that slice → its
  records, inline entries or a spill file's reference and count, or the pages file of a
  paged bucket), `addr1_page` (a page of that file → records, and how its first fingerprint
  compares with the address's), `addr1_spill_page` (a page of a spill file → its entries),
  `addr1_spill_pages` (two pages of one spill file read apart → their order, and for
  adjacent pages the writer's greedy fill), `addr1_spill_count` (a spill record's count
  against the file's pages and the entries of the pages read), `addr1_roles` (the roles of a
  head's slices' descriptors → their common value, or the error the tool's lookup gives).
  Part 4b: `addr1_detect` (header RLP, body file, receipts file or none → the address's
  appearances and the undecided bits; the files, not decoded lists, so each is checked
  against the header again).
- state1 (part 5): `state1_identifier` (origin, crown part, path record, bucket record of
  the base at a block: the ones the reader fetches ahead), and the step API
  (`ethswarm_verify::state1::step`) as handles: `s1_open` (an open of the chain's base),
  `s1_read` (a read of a key, from an open that is done, against a header's RLP: its number and hash checked against the origin's, its state root taken; another hash is answered apart from a refusal, so that the caller drops the base), `s1_next`
  (the record to fetch next, or the base or the account), `s1_feed` (a verified SOC's
  payload, the record asked for), `s1_over` (whether a refusal ended the step), `s1_origin`
  (an open's origin once fed, for the crown's identifiers), `s1_drop`. Versions: `s1v_read`
  (a read of a key at the version of a header's state root, the header's RLP taken as
  verified), `s1v_wave` (the records it asks for whatever they hold, once its version
  record is fed), `s1v_ready_id` and `s1v_ready` (a ready record's identifier by slot, and
  its payload decoded); `s1_next`, `s1_feed`, `s1_over` and `s1_drop` serve them too.
  Storage and code (docs/state1-storage.md), at the base or at a version, wherever the read
  they start from proved the account: `s1v_storage` (whether a version publishes storage), `s1v_storage_wave` (the records a slot read there starts with, from the version record on), `s1v_code_wave` (the same for a code read), `s1s_read` (slot reads, one per
  32-byte position given, from a read that is done and proved the account present; at a
  version `s1v_wave` names the records each asks for whatever they hold, and, asked again
  once those are fed, the ones a large contract's name) and `s1c_read` (a code read, the
  same; at a version `s1v_wave` names the records its search of the small codes asks for next and, below the roots, the code record, which need not exist and may never be asked for: do not wait for a record `s1_next` has not named), driven by `s1_next` (a slot's value as `0x` hex; code `{kind: "empty"}`,
  `{kind: "inline", code}` or `{kind: "chunks", length, chunks}`), `s1_feed`, `s1_over`
  and `s1_drop`; `s1c_skip` (gives up the slices' small codes that need a record `s1_next`
  asked for and the caller cannot get: the code may be elsewhere; it answers 0 for the code
  record itself); `s1c_chunks` (a code read done in chunks, and the chunks' data joined:
  checked against their addresses and the code hash, the code returned).
- lc1: `lc_check_optimistic`, behind `lc1.mjs`'s `head(e2s, src, client, { chainId,
  owner, now })`: the newest optimistic record that verifies within 8 slots of the clock,
  or `null` (`lc1.md`, reader step 5). `lc_check_summaries` also returns `blockSummaryRoots`; `lc_apply_finality` (and
  `Finality`) also return the execution block of the record's own finalized header,
  `blockNumber` (null in the Gloas shape) and `blockHash`, whether or not the record moved
  the store.
- lc1 postage (docs/lc1-postage.md): `lc_check_postage`, behind `lc1.mjs`'s `postage(e2s,
  src, synced, { chainId, owner, now, batches, interval })`: the newest `postage:<e>` record
  that verifies on a client restored from `synced.walked`, within two intervals before the
  clock's, or `null`; its `batches` and the PostageStamp figures, the batches it does not
  prove in `unproven` (thrown by `postage()`). The explorer's Gnosis `Trust` keeps the
  walked state (`walked: true`), so a record signed before a period boundary still verifies
  on a later visit in the period. `e2s_chain` also gives `postageInterval`.
- lc1 fill records (docs/lc1-postage.md, *Fill records*): `lc1.mjs`'s `fill(e2s,
  src, { chainId, owner, now, interval })` and `decodeFill(bytes)`, in JavaScript with no
  wasm call: the newest `fill:<h>` record of the publisher `owner` within two intervals
  before the clock's, or `null`; `{ interval, at, batches }`, each batch with its fullest
  bucket's `utilization` and `capacity`. Reported by the publisher, not proven.

Sizes, measured with part 2 (2026-12-05, the `wasm` profile): 799 KB raw, 270 KB gzip -9,
against M7a's 420 KB and 151 KB: alloy-consensus, the transaction types and the receipt and
body codecs add about 370 KB raw. Part 3 (tx1) adds 29 KB raw, 10 KB gzip (828 KB and 280
KB); part 4a (addr1's `entries`) 26 KB raw, 7 KB gzip (854 KB and 287 KB); with part 5 (state1: its trie, RLP and step reader) 950 KB raw, 320 KB gzip. Trimming (`opt-level = "s"`, `wasm-opt`) is open, as in
[wasm-verifier.md](wasm-verifier.md), *Size and speed*.
