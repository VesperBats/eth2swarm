# Explorer web app: links, reads and verification without a server (plan)

Status: **plan, nothing built** (2026-12-03). Part of the
[explorer plan](explorer-follower-plan.md), milestones M7 (wasm verifier) and M8 (web
app). Figures are estimates unless marked *measured*.

The explorer is a static site on Swarm. Nothing answers its requests but Bee nodes: the
page computes every Swarm address it reads from the URL, the clock and records it has
already verified, fetches chunks with bee-js, and checks every byte in a wasm module built
from Myotis's light-client core and this repository's readers. This document says how a
URL becomes Swarm reads, how each read is tied back to the `lc1` trust anchor, and what the
datasets do not cover yet.

Pages: **home** (the newest 10 blocks) → **block** → **transaction** → **address**
(its transactions), each linking to the others.

## Summary

- **Hash routing** (`#/block/123`): the same build works under `eth2swarm.eth.limo`, under
  `/bzz/<ref>/` on any Bee node or gateway and from a local file, because nothing but the
  fragment changes and the fragment never reaches a server.
- **Every link names data the reader can find without a search.** A block link is its
  number; a transaction link is its hash plus the block and position the page that made
  the link already verified; an address link is the address. A bare transaction hash is
  resolved through tx1.
- **"Latest" comes from the light client,** not from a feed: the newest `lc1` finality
  record gives the finalized execution block number `F` and its hash, and blocks1's header
  record `F` follows by name. tx1's and addr1's head indexes follow from `F` by arithmetic.
- **Every hop ends at the anchor:** HTML anchor or IndexedDB state → `lc1` bootstrap and
  period updates → finality record → execution block hash → blocks1 header (parent walk, or
  a period proof once its period is closed) → body and receipts against the header's roots
  → tx1 and addr1 entries checked against the body and receipts.
- **Public gateways work** for reading (the Swarm Foundation gateway answers `/chunks`,
  `/bytes` and `/soc` with `Access-Control-Allow-Origin: *`, *measured*), at the cost of
  privacy; a local Bee or `antd` is opt-in.
- **Gaps** (*Gaps and proposed dataset changes*): no way to tell the end of the fixed week
  from a slow follower, a verified row of an address list costs a whole block body, no
  lookup by block hash, and addr1 and tx1 cannot prove a miss. Each is a proposal for the
  owner; none changes a dataset branch here.
- **Push is optional:** Swarm pubsub (BPS) can announce new lc1 records the moment they are
  written, verified like the Swarm copy, but it needs a WSS broker the public gateway does
  not offer and stores nothing. Proposed with head following (M10); BALs are a future
  blocks1 file once Glamsterdam ships.

## Where the app runs

### Entry points

| Entry | URL | Notes |
|---|---|---|
| ENS through eth.limo | `https://eth2swarm.eth.limo/` | eth.limo resolves the name's Swarm contenthash and serves the manifest (its documentation lists Swarm among the protocols it serves). Observed on another `.eth.limo` site: `Cache-Control: max-age=300`, `Access-Control-Allow-Origin: *`, a CSP of `frame-ancestors 'self'` only, so wasm and cross-origin fetches are not restricted. Whether Swarm sites get the same headers is checked in M8. |
| A Bee node's or gateway's `/bzz` | `https://api.gateway.ethswarm.org/bzz/<ref>/`, `http://localhost:1633/bzz/<ref>/` | The manifest's index document is `index.html`. The page sits below a path, not at the root. |
| ENS-aware browsers | `eth2swarm.eth` | Native `.eth` resolution in browsers is mostly for IPFS; Swarm support is not assumed. `ens://` is not a scheme any browser handles. |
| A file | `file:///…/index.html` | For development; IndexedDB and workers work, wasm from `file:` needs a flag in some browsers. |

The manifest holds `index.html`, the JavaScript bundle, the wasm module and a favicon, all
referenced with **relative** URLs so that every entry above loads them.

### Which Bee API the app reads from

The site's origin is not necessarily a Bee API (eth.limo serves the site but is not assumed
to proxy `/chunks`). The app chooses its data node in this order:

1. A `node=` URL parameter or the setting saved in IndexedDB.
2. The page's own origin, if it was loaded from `…/bzz/<ref>/` (a Bee node or a gateway
   that serves `/bzz` usually serves `/chunks` and `/bytes` too): one `GET /health` (or a
   known chunk) decides.
3. The public gateway, `https://api.gateway.ethswarm.org` (bee-js's `SWARM_GATEWAY_URL`).

A local node (`http://localhost:1633`, Bee or `antd`) is **opt-in** from the settings
panel, not probed on load: Chrome's Local Network Access asks the user before a public
HTTPS page may fetch from loopback (Chrome 141–142 onwards), and a probe on every first
visit would show that prompt to everyone. The opt-in click triggers the prompt from the main
thread, where Chrome shows it. The local node needs `--cors-allowed-origins` set to the
site's origin. A page loaded from that node itself (`http://localhost:1633/bzz/<ref>/`) is
same-origin and needs neither.

| | Public gateway | Local Bee or `antd` |
|---|---|---|
| Reads (`/chunks`, `/bytes`, `/soc`) | yes, CORS `*` (*measured* 2026-12-03) | yes, with CORS configured |
| A missing chunk | `404` in about 0.4–0.5 s (*measured*, two requests) | a retrieval timeout, seconds; why the reader avoids probing |
| Privacy | the operator sees every address read, so which block, transaction bucket and address bucket a user opens | the node's neighbourhoods see single chunks only |
| Rate limits | unknown; the app keeps at most 16 requests in flight | none |
| Trust | none needed: every chunk is verified | none needed |

The fragment-only routing means eth.limo does not see which page a user is on; the data
node still does, because it serves the reads.

## Routes

Hash routing: everything after `#` is the route, so no server needs to know the app's
paths. Path routing on Swarm would need a manifest entry per path or an error document that
serves `index.html`, and it breaks under `/bzz/<ref>/`, where the app's base is a path
prefix that differs per entry point.

| Route | Page | Parameters |
|---|---|---|
| `#/` | home: the newest 10 blocks | |
| `#/block/<n>` | block `n`: header, transactions | |
| `#/tx/<hash>` | transaction | `b=<n>&i=<i>`: block and position, a hint the page checks |
| `#/address/<addr>` | address: its appearances, newest first | `before=<n>.<slot>` (paging, exclusive), `roles=tx\|all` |
| `#/settings` | data node, anchor in use, cache | |

Global parameters, on any route: `node=<url>` (the data node) and `anchor=<period>:<root>`
(the escape hatch of the follower plan: a checkpoint the user trusts). An `anchor=` in a
link is never applied silently: the app shows it next to the anchor it holds and asks,
because a link is anyone's.

Input in the search box: a decimal number is a block; `0x` and 64 hex digits a transaction
hash (a block hash is not supported, *Gaps*); `0x` and 40 hex digits an address, shown in
its EIP-55 form. ENS names are not resolved: that needs an RPC, which the app does not
have.

### Links the pages make

| From | Link | Why it is enough |
|---|---|---|
| home, block row | `#/block/<n>` | blocks1 names headers by number |
| block, transaction row | `#/tx/<hash>?b=<n>&i=<i>` | the block page verified the body, so it knows each hash's position; the transaction page needs no tx1 read, also during the up to 13 minutes before tx1 has the block |
| block, prev/next | `#/block/<n±1>` | next only up to the newest block |
| transaction, block | `#/block/<n>` | |
| transaction, sender, recipient, created contract, log addresses | `#/address/<addr>` | |
| address, row | `#/tx/<hash>?b=<n>&i=<slot−1>` once its block is read; before that `#/block/<n>` with the position highlighted | an addr1 entry names (block, slot), not a hash |
| address, block-level row (slot 0) | `#/block/<n>` | fee recipient, withdrawal: no transaction |

A link copied from the app keeps the hint. A hand-typed `#/tx/<hash>` without one goes
through tx1.

## How each page reads Swarm

All dataset objects are SOCs at `keccak256(identifier ‖ owner)` with the identifiers of
their specs, and Swarm files (`/bytes`) those records reference. The owners (one key per
dataset, as the follower's sinks hold them) and the chain ID come from the app's config
(*Trust configuration*).

### Getting `F`: the newest finalized block

The light client runs first on every page (*Verification*). Its newest verified finality
update carries the finalized beacon header and, since Capella, that block's execution
header: block number `F`, its hash and timestamp.

1. From the clock: epoch `E`. Read `lc1` `finality:<E − 1>`, stepping back to `E − 2`, …
   at most 8 epochs (lc1, *What a reader does with it*). One chunk, usually no miss.
   lc1's spec (PR #56, `docs/lc1.md`, *Changes from the plan's table*) names finality
   records by the clock epoch they were taken in and summaries records by period, where
   the follower plan's table named both by finalized slot: a finalized slot cannot be
   computed from the clock, so a reader would have to probe. This plan follows lc1's spec.
2. `F` and its hash are now verified. Nothing else is needed to name the reads below.

### Home: the newest 10 blocks

1. `F` as above.
2. Read blocks1 `hdr:<F>` … `hdr:<F − 9>` in parallel (10 SOCs, one chunk each).
3. Check `hdr:<F>`'s hash against `F`'s, then each `parent_hash` down the list.

If `hdr:<F>` is missing, the follower has not published it yet (it publishes after
finality, so usually by seconds to minutes): the page shows the newest 10 below the
previous finality record's `F'` (`finality:<E − 2>`, about 32 blocks earlier), which it
verifies the same way, and retries `F` in the background. The home page shows number,
hash, age, gas used, base fee and fee recipient, all from the header; a transaction count
would need the body and is left out (*Gaps*).

Cost: about 11 chunks in two round trips on a warm light client.

### Block `n`

1. Read `hdr:<n>` and verify it (*Verifying a header*).
2. Read the body file (`body_ref`, about 164 KB, 42 chunks at the tip) and check it against
   `transactionsRoot`, `ommersHash` and `withdrawalsRoot`.
3. Read the lean receipts (`receipts_ref`, about 113 KB, 29 chunks) for each transaction's
   status, gas used and log count; rebuild the blooms and check `receiptsRoot` and
   `logsBloom`.
4. Recover each sender (secp256k1, in wasm), and list hash, from, to, value, status.

Both files are read with one `GET /bytes/<ref>` each, and the wasm module recomputes the
Swarm reference over the bytes: a reference with redundancy level 0 is a BMT hash tree over
the content, so a match verifies every chunk at once without fetching them one by one
(this repository computes it already, `src/swarm/file.rs`). `/bytes` is unverified until
then and is never shown before the check.

Cost: the header and its proof, then about 72 chunks in two requests.

### Transaction

**With the hint** (`b`, `i`): read and verify block `b` as above (from the cache when the
user came from the block page), take transaction `i`, and accept only if keccak256 of its
EIP-2718 encoding is the hash in the route. A wrong hint is an error, not a fallback to
something else; the page then tries tx1.

**Without it:** tx1 (tx-index.md, *Client lookup*):

1. Head: `n = ⌊(F + 1) / 64⌋ − N0` with `N0` from tx1's origin record (read once, cached
   forever), as an aim: tx1 lags blocks1 by up to one unit, and by more after the
   follower was down, while it catches up. From the aim the reader searches back as
   `addr-lookup` does (`newest_update` in `src/addr/lookup.rs`: `n − 1`, `n − 2`, `n − 4`,
   …, then bisecting the last gap), with retries for a retrieval that fails. A record that
   arrives but fails its SOC or format check is an error, not a miss.
2. The cover of the head's `[S, N)` and its pending slices (`resolve`); every slice
   descriptor in parallel (cached forever), then the bucket of each.
3. The candidates `(block, position)` whose fingerprint matches, newest first; each is
   verified as with the hint. The first that verifies is the answer.

A hash tx1 does not hold is shown as "not in this explorer's window" with the window's
start and end: a miss is not proven (tx-index.md, *Verification*).

The page shows the receipt (status, gas, effective gas price, logs with decoded
ERC-20/721 transfers), the created contract's address (from sender and nonce), and links
every address in it.

Cost: about 72 chunks for the block's files; through tx1 two more round trips of about 10
descriptors (cached forever) and 10 buckets.

### Address

addr1 (address-index.md, *Client lookup*), with tx1's head arithmetic for its head
(`⌊(F + 1) / 64⌋ − N0`, addr1's own `N0`, and the same backward search):

1. Read the head, compute the cover from its `S` and pending merges, read the descriptors
   (cached forever) and the address's bucket in each slice, newest first, spill files for
   busy addresses.
2. Each entry is `(block, slot, roles)`. The page lists them at once, marked as index
   claims, and filters by role: `roles=tx` (the default) shows `FROM`, `TO` and `AUTH`;
   `roles=all` adds logs, words, traces and block-level appearances.
3. Rows on screen are verified in the background, newest first, at most 4 blocks at a time:
   each needs its block's header and body (and receipts for log roles), which then also
   gives the transaction hash for the row's link. `TRACE` entries cannot be verified from
   the block and stay marked as the importer's claim.
4. `before=<n>.<slot>` pages back from entry `(n, slot)`, exclusive: entries are ordered
   by `(block, slot)`, so a page boundary inside a busy block neither skips nor repeats a
   row. Descriptors and buckets are already cached.

The balance needs state1 (M5); until then the page shows history only.

Cost: a cold lookup of about 10–13 descriptors and buckets (40–65 KB) in two round trips,
plus a body (about 42 chunks) per block shown, which is the expensive part (*Gaps*, G2).

## Verification: every hop back to the anchor

```text
anchor (HTML config, or IndexedDB state)
  └─ lc1 bootstrap:<a>            committee of period a; header root = anchor root
     └─ lc1 update:<a> … update:<P−1>   each signed by the committee it names the successor of
        └─ lc1 finality:<E−k>     signed by committee P → finalized beacon header
           └─ execution header (F, hash)            in the light-client header
              ├─ blocks1 hdr:<F>                    keccak(header RLP) = hash
              │  └─ parent walk / group files       hdr:<n> for an open period
              └─ lc1 summaries:<P>                  branch to the finalized state_root
                 └─ historical_summaries[p − 758]
                    └─ blocks1 period:<p> entry     roots branch + execution branch → hdr:<n> hash
                                                    (closed periods)
header n
  ├─ body file     → transactionsRoot, ommersHash, withdrawalsRoot
  ├─ receipts file → receiptsRoot, logsBloom
  ├─ tx1 candidate → tx at position has the route's hash, block inside the slice
  └─ addr1 entry   → role evidence in the transaction, receipt or header
```

Below every arrow sits a Swarm check the wasm module does first: the chunk's content
address, or the SOC's address and its signature by the dataset owner from the config.

### The light client

As the follower plan's *Trust anchor in the browser*, with lc1's record names:

- **First visit:** the anchor `(a, r)` from the HTML config. Read `bootstrap:<a>`, check
  its header root is `r`, then apply `update:<a>` … `update:<P − 1>` (period `P` from the
  clock) and the newest finality record. At most 13 periods (the weak-subjectivity bound):
  13 updates of about 9 chunks each, fetched in parallel, verified in order, about 0.1 s of
  BLS each in the worker (M7 spike). An anchor older than the chain's bound is refused
  with the paste-a-checkpoint dialog.
- **Returning visit:** first check the stored state's age against the chain's
  weak-subjectivity bound (from the wasm module's chain table: 13 periods on mainnet, much
  shorter on Gnosis). State older than that is not used: the app starts over from the
  shipped anchor, if that is within the bound, or asks for a checkpoint. Otherwise it
  starts from the stored committee and finalized header, applies the updates since, then the
  finality record. Same period: one chunk.
- **Every page:** the finality record of the newest epoch, at most once per epoch (6.4
  minutes); between those `F` is cached.

### Push as an option: Swarm pubsub (BPS)

[pubsub-js](https://github.com/ethersphere/pubsub-js) (package `swarm-pubsub`) lets a
browser subscribe to a channel `(owner, topic)` on a **broker**, a Bee node that relays
signed messages of up to 4,096 bytes. It could tell the app the moment a new lc1 record is
written, instead of the app asking once per epoch. Read on 2026-12-03: the repository was
created that day, its code is on two open PRs (v1.0.0 and v2.0.0), and it needs
Bee 2.8.4, which is at its second release candidate (BPS merged as bee#5626).

What it needs:

- **A broker:** Bee 2.8.4 or newer started with `bps-broker: true`, reachable from
  browsers over `wss://` (Bee's AutoTLS, or a WebSocket bridge behind TLS). It is a
  libp2p connection, not the Bee HTTP API: the public gateway does not offer it (its
  `/bps/feeds/subscribe/…` answered `404` on 2026-12-03), and the example broker in the
  README is a third party's. Ours would be the DAppNode Bee, upgraded for M9 anyway, with
  its WSS port open. A local Bee 2.8.4 also serves a WebSocket at
  `/bps/feeds/subscribe/{principal}/{topic}` on its HTTP API.
- **A publisher:** the follower is Rust and pubsub-js is TypeScript, so a small Node
  sidecar fed by the follower, or a Rust BPS-lite client (SWIP-74).
- **Limits** of a default broker: 100 light clients, 1,024 subscribers a channel. Every
  browser over that falls back to polling.

What it would carry, under the lc1 owner's channel `eth:<chain>:lc1:push`:

| Message | Size | The app then |
|---|---|---|
| a finality record's payload | 2,126 bytes (the 2,104-byte update and lc1's 22-byte header) | verifies it like the Swarm copy: BLS against the committee it holds |
| "`update:<p>` / `summaries:<p>` written" | the identifier | reads the record from Swarm (both are files, over 4,096 bytes) |
| "blocks1 `hdr:<n>` written", "tx1 / addr1 head `n`" | the number | reads it from Swarm, no miss |

**It adds no trust and replaces nothing.** Every pushed object is checked exactly as if it
came from Swarm, so the broker and the publisher key can drop messages but not mislead.
Nothing is stored: a first visit, a returning visit and a dropped connection still read
the records from Swarm, and polling stays the fallback. What it buys is latency, a new
finalized block in under a second rather than up to an epoch, and no read that misses.
For the finalized first explorer that is a nicety; it matters at head following (M10),
where optimistic updates come every slot and polling Swarm every 12 s for every visitor
is the wrong shape. Proposed: not in M8; built with M10, once Bee 2.8.4 and pubsub-js
are released.

### Verifying a header

For block `n` with slot `s` (from its timestamp) and period `p = s / 8192`
(blocks1, *Reading a header*):

- **Closed period** (`p − 758 < len(historical_summaries)`): read `summaries:<P>` once per
  period (21 chunks, cached), and verify it through the finality update it carries (signed
  by a committee the light client holds) and the branch to that update's finalized
  `state_root`, then `period:<p>` and the one 4 KB leaf of its proofs file with
  the path above it (three chunks, read with `/chunks` and verified link by link, because the
  file is 8 MiB and only one entry is needed). Two branches end at
  `historical_summaries[p − 758].block_summary_root`.
- **Open period:** walk back from `F`: group files (64 headers, one `/bytes` read each) for
  every complete group, header records for the rest. At most about 128 group files for a
  block at the start of the period, usually a few. Every header passed is cached as verified,
  so a walk is paid once.

Verified headers are final (blocks1 holds finalized blocks only) and cached for good.

### What is not proven

The page says so where it matters:

- a transaction hash tx1 does not return (a miss is not proven);
- an address list's completeness (addr1, *Verification*), and its `TRACE` entries;
- anything before the window's start (`S` of each head; the blocks1 origin's `first_block`).

## Trust configuration in the HTML

One block in `index.html`, the same trust as the code that reads it:

```html
<script type="application/json" id="e2s-config">
{
  "chain": 1,
  "anchor": { "period": 1927, "root": "0x…" },
  "owners": { "blocks1": "0x…", "tx1": "0x…", "addr1": "0x…", "lc1": "0x…", "state1": "0x…" },
  "release": "2026-12-…"
}
</script>
```

Chain parameters (genesis time, slot length, fork epochs, Capella's period) come from the
wasm module's chain table, not from the config. A release with a fresh anchor is a new
manifest and a new ENS contenthash, so a transaction by the name's owner at least every 13
periods (follower plan, decision 8). An ENS contenthash that names a Swarm feed manifest
would let a release go out without an ENS transaction, at the cost of trusting the feed's
key for the code; whether eth.limo resolves a feed manifest is untested. Proposed: one ENS
update per release, as the simpler trust story.

## Caching in IndexedDB

Everything stored is verified first; nothing unverified is cached, and no miss is cached
beyond the page view.

| Store | Key | Holds | Kept |
|---|---|---|---|
| `trust` | chain | committee, its period, the newest finalized header, the anchor it started from | always; this is the light client's state |
| `headers` | (chain, number) | header RLP and hash | forever (finalized) |
| `summaries` | (chain, period) | verified `historical_summaries` | the newest |
| `files` | Swarm reference | bodies, receipts, group files, verified by their reference | LRU, 100 MB |
| `index` | SOC address | tx1 and addr1 descriptors, origins, buckets, verified by SOC signature | descriptors and origins forever, buckets LRU (they are immutable, so a cached bucket is never wrong) |
| `heads` | (chain, dataset, owner) | the newest head read | replaced as it moves; a release with another owner or chain never sees another index's head |
| `settings` | key | data node, role filter | always |

The app asks for persistent storage (`navigator.storage.persist()`), so the browser keeps
the trust state; if it is evicted the next visit is a first visit again. Block and
transaction pages of the same block share the cached body and receipts.

## Code layout in the browser

- **Main thread:** routing, rendering, the settings panel and the Local Network Access
  prompt.
- **One Web Worker:** bee-js for the reads (`/chunks`, `/bytes`), a request queue with at
  most 16 in flight and a byte budget: each response is read as a stream and dropped once
  it passes its object's cap (4,104 bytes for a chunk; for a file the size the reader
  expects of its kind, e.g. 16 MiB for a body or receipts file, as `get_bytes`'s
  `max_len` in `src/swarm/bee.rs`), and at most 64 MiB is in flight over all requests,
  so an oversized answer cannot exhaust the worker before its reference is checked. The
  worker also holds IndexedDB and the wasm module. The page sends "show block `n`" and
  gets back verified values only.
- **The wasm module** exposes verify calls and pure computations: `lc_bootstrap`,
  `lc_apply_update`, `lc_apply_finality`, `soc_address`, `verify_soc`, `file_reference`,
  `verify_header` (period entry or parent link), `check_body`, `check_receipts`,
  `tx_hash`, `recover_sender`, `tx1_cover` / `addr1_cover` (the cover and `resolve` math),
  `tx1_bucket` / `addr1_bucket` (decode a bucket and select by fingerprint). It does no I/O.
  bee-js's own SOC check is not relied on.

The record codecs and cover math live in this repository's binary crate today, with
alloy, tokio and reqwest. M7 needs them in a crate that builds for `wasm32-unknown-unknown`
without I/O, next to `myotis-consensus` and Myotis's `myotis-addr1`; where that crate lives
is decision 3.

## Gaps and proposed dataset changes

Proposals only: the dataset branches belong to M2, M3, M4 and M6.

| # | Gap | Effect on the app | Proposal |
|---|---|---|---|
| G1 | **The end of the fixed week is not recorded.** blocks1 has no head; tx1's and addr1's heads stop moving when the follower stops. | After the week, `F` lies beyond the dataset: home finds no `hdr:<F>` and cannot tell "behind" from "ended", and the head arithmetic overshoots into misses (seconds each on a real node). | blocks1 **end record** (kind 15, the last of blocks1's range): `eth:<chain>:blocks1:end` with the last block and its hash, written once when the window ends. The app reads it only after a miss at `F`. The heads of tx1 and addr1 follow from its block number. M11's retention field can absorb it. |
| G2 | **One transaction costs the whole block** (blocks1 open point 2). | A tx page reads about 72 chunks; an address page about 42 per row it verifies, 1,000 chunks for 25 rows from 25 blocks. | Raise blocks1 open point 2 for the explorer: transaction offsets and trie nodes in a second header record version, 11–23 KB per transaction and as much for its receipt (address-index.md, *Verification data*). Until then the address page verifies on screen only, in the background. |
| G3 | **No lookup by block hash.** | A pasted block hash is refused. | A `blockhash` tx1-style index (hash → number), or a SOC per block `eth:<chain>:blocks1:hash:<h>` naming the number (one chunk per block, 1.4 % on top of blocks1). Low priority. |
| G4 | **Misses and completeness are not provable** (tx1, addr1), **`TRACE` is not verifiable**. | Shown as such (*What is not proven*). | None for the explorer; completeness-proofs.md is the long road. |
| G5 | **tx1 and addr1 lag blocks1 by up to one unit** (about 13 minutes). | A brand-new transaction is not found by hash alone. | None: links carry `b`/`i`, and the miss message says the index lags. |
| G6 | **Transaction count is not in the header.** | Home shows no count without 10 body reads. | None proposed; a count in a later header record version, if the owner wants it on home. |
| G7 | **lc1 finality records stop while finality stalls** (lc1 open point 3). | `F` stops; the app keeps showing the last finalized blocks, and says how old they are. | lc1's own clock, as lc1 proposes, if it matters before M10. |
| G8 | **Balances need state1** (M5). | The address page shows history only. | As planned: balances after the block and transaction explorer. |
| G9 | **The readers are not wasm-ready.** | M7 has nothing to build from for blocks1 and tx1. | Decision 3. |
| G10 | **No block-level access lists (BALs, EIP-7928) yet.** Glamsterdam brings them; on Sepolia since 2026-10-06, mainnet expected in 2026 Q4, not scheduled. | Nothing now. | Future, *BALs*, below. |

addr1 does cover the per-account transaction list: every entry is a (block, slot, roles)
appearance, slot `i + 1` for transaction `i`, so `FROM` and `TO` give the classic "normal
transactions" list and the other roles add token transfers and calls an explorer usually
shows on other tabs. What it does not give is the transaction hash or value without the
block body (G2).

### BALs (future)

From Glamsterdam a header carries `block_access_list_hash`, the keccak256 of the block's
access list: every account and storage slot the block touched, with the new balances,
nonces, code and slot values. [state-on-swarm.md](state-on-swarm.md) already builds state1
on them (a slice per block from its BAL, reads carried to the head by applying BALs). For
the explorer they would be:

- **A blocks1 file per block,** referenced from a later header record version, verified by
  its hash against the header like the body. About 92 KiB compressed, some 23 chunks a block
  (state-on-swarm.md, *Measurements*), a third on top of blocks1.
- **Balances at the head:** state1 read at a block a few behind, then the BALs up to the
  newest block applied in wasm, each checked against its header.
- **A live address page:** a watched address that appears in a new block's BAL gets its new
  balance and nonce at once, ahead of addr1's unit (up to 13 minutes). A BAL lists state
  touched, not every appearance (no log topics or words), so it complements addr1, not
  replaces it.
- **Over pubsub:** a BAL is larger than a message, so the push carries "block `n`'s BAL is
  written" and the app reads it from Swarm.

A format proposal for blocks1 once Glamsterdam's mainnet date is set; nothing for the
first explorer.

## Steps

Within M7 and M8 of the follower plan:

1. **M7a:** the wasm crate with the light client and `file_reference`, `verify_soc`;
   a worker that syncs `lc1` from an anchor and prints `F`. Against bee-factory with lc1 from
   the follower.
2. **M7b:** blocks1 header verification (parent walk, period entry), body and receipts
   checks; tx1 and addr1 lookups with their conformance vectors
   (`testdata/tx1-reader-vectors.txt`, `testdata/addr1-reader-vectors.txt`) run in wasm.
3. **M8a:** routes, home, block and transaction pages; IndexedDB; the data-node choice.
4. **M8b:** address page with background verification; settings with the anchor dialog and
   the local-node opt-in.
5. **M8c:** the manifest upload and its ENS contenthash, on Swarm mainnet with M9; checked
   through eth.limo, the public gateway and a local node.

## Owner decisions

1. **Routing:** hash routes as above (proposed), or path routes with an error document.
2. **Default data node:** the public gateway, with a local node opt-in (proposed), or a
   local node first, with the gateway as fallback.
3. **Where the wasm readers live:** a new no-I/O crate in this repository (proposed: the
   formats are specified and tested here), or in Myotis next to `myotis-addr1`, under
   Myotis's review rules.
4. **Dataset proposals G1–G3:** G1 for the first week run (proposed: without it, the app
   cannot tell an ended week), G2 after it, G3 not now.
5. **Releases:** one ENS contenthash update per release (proposed), or a feed manifest.
6. **Push over Swarm pubsub:** with M10 (proposed), or already in M8 with a broker on the
   DAppNode Bee once Bee 2.8.4 is released.

## Sources

- Public gateway: `GET` on `/chunks`, `/bytes`, `/soc`, `/feeds`, `/bzz` against
  `https://api.gateway.ethswarm.org`, 2026-12-03: every one `404` for a missing object with
  `Access-Control-Allow-Origin: *`, in 0.37 s and 0.53 s for the two that were timed.
- eth.limo: [What is eth.limo?](https://eth-limo.gitbook.io/documentation/introduction/what-is-eth.limo)
  lists Swarm; headers taken from a `GET` of `vitalik.eth.limo`.
- pubsub-js: `ethersphere/pubsub-js` branches `feat/v1.0.0`, `feat/v2.0.0` (PRs 1 and 2,
  open), README and `package.json` (`swarm-pubsub` 2.0.0), read 2026-12-03; Bee's BPS in
  ethersphere/bee#5626, first in `v2.8.4-rc1`.
- Glamsterdam: [ethereum.org roadmap](https://ethereum.org/roadmap/glamsterdam/)
  (mainnet expected 2026 Q4, date not set).
- Chrome's Local Network Access prompt:
  [developer.chrome.com/blog/local-network-access](https://developer.chrome.com/blog/local-network-access).
