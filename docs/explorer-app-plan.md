# Explorer web app: links, reads and verification without a server (plan)

Status: **plan, nothing built** (2026-12-03); the owner took its six decisions on
2026-12-04, a seventh on 2026-12-06 and an eighth on 2026-12-08 (*Owner decisions*). Part of the
[explorer plan](explorer-follower-plan.md), milestones M7 (wasm verifier) and M8 (web
app). Figures are estimates unless marked *measured*.

The explorer is a static site on Swarm. Nothing answers its requests but Bee nodes: the
page computes every Swarm address it reads from the URL, the clock and records it has
already verified, fetches chunks with bee-js, and checks every byte in a wasm module built
from Myotis's light-client core and this repository's readers. The settings' batch
funding is verified the same way from the release's postage records on Swarm (a Gnosis
light client, [lc1-postage.md](lc1-postage.md)) when the release names them; one exception,
only when the visitor asks: it reads Swarm's postage contract on Gnosis Chain through an RPC
the visitor chooses (their own, or the release's public ones) and shows that marked not
verified. A top-up of a batch goes through the visitor's own wallet
([explorer-funding.md](explorer-funding.md); decision 8).
This document says how a
URL becomes Swarm reads, how each read is tied back to the `lc1` trust anchor, and what the
datasets do not cover yet.

Pages: **home** (the newest 10 blocks) → **block** → **transaction** → **address**
(its transactions), each linking to the others.

## Summary

- **Hash routing** (`#/block/123`): the same build works under `eth2swarm.eth.limo` and
  under `/bzz/<ref>/` on a Bee node, because nothing but the fragment changes and the
  fragment never reaches a server. Under `/bzz/<ref>/` the page shares its origin with every
  other Swarm site of that node, so it keeps nothing in the browser there.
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
- **The public gateway works for data, not for the site:** it serves existing chunks,
  SOCs (through `/chunks`) and files with `Access-Control-Allow-Origin: *`, at 0.3 to 17 s
  a read (*measured*), and redirects the explorer's own `/bzz/<ref>/` to a "forbidden"
  page until the site is reviewed. A local Bee or `antd` is opt-in.
- **Gaps** (*Gaps and proposed dataset changes*): the week becomes unreadable once the
  follower and its lc1 records stop, a verified row of an address list costs a whole block body, no
  lookup by block hash, and addr1 and tx1 cannot prove a miss. The owner took G1 (a) and
  (b) for the first week run (decision 4); the rest are proposals. None changes a dataset
  branch here: that is M2, M3, M4 and M6.
- **Push is optional:** Swarm pubsub (BPS) can announce new lc1 records the moment they are
  written, verified like the Swarm copy, but it needs a WSS broker the public gateway does
  not offer and stores nothing. Not built (decision 6): polling only; BALs are a future
  blocks1 file once Glamsterdam ships.

## Where the app runs

### Entry points

| Entry | URL | Notes |
|---|---|---|
| ENS through eth.limo | `https://eth2swarm.eth.limo/` | An origin of its own. eth.limo resolves the name's Swarm contenthash and serves the manifest: `justdeploy.eth.limo`, a Swarm site, came back `200`, `text/html`, with a CSP of `frame-ancestors 'self'` only, so wasm and cross-origin fetches are not restricted, and with `swarm-feed-index`, so eth.limo resolves a feed manifest too (*measured* 2026-12-04). |
| A Bee node's `/bzz` | `http://localhost:1633/bzz/<ref>/` | The manifest's index document is `index.html`. The page sits below a path, not at the root, and **on the node's origin, shared with every other Swarm site** opened through it (*Shared origins*). |
| The public gateway's `/bzz` | `https://api.gateway.ethswarm.org/bzz/<ref>/` | Not usable until the site is reviewed: for an unreviewed site the gateway answers `302` to `https://bzz.link/forbidden?hash=<ref>` (*measured* with `justdeploy.eth`'s manifest, 2026-12-04). Shared origin as above once allowed. |
| Freedom Browser | `bzz://eth2swarm.eth/`, or `ens://eth2swarm.eth` typed or linked | Freedom accepts the legacy `ens://` form, resolves the name and shows it as `bzz://eth2swarm.eth` (its `docs/features.md`, *Transport-Aware Address Bar*). Loaded through Freedom's own Swarm node (Ant, since Freedom 0.8.0). The origin stays `bzz://eth2swarm.eth`, the app's own across releases, so IndexedDB is kept (*Freedom Browser*). |
| Other ENS-aware browsers | `eth2swarm.eth` | Native `.eth` resolution in browsers is mostly for IPFS; Swarm support is not assumed. Outside Freedom, no browser is known to handle `ens://`. |
| A dev server | `http://localhost:<port>/` | For development. `file:` does not work: Chrome refuses module scripts and `new Worker()` from `file:` without a flag. |

The manifest holds `index.html`, the JavaScript bundle, the wasm module and a favicon, all
referenced with **relative** URLs so that every entry above loads them.

**The code is as trusted as whoever serves it.** No browser checks a `/bzz/<ref>/` response
against `<ref>`, so the page's own code, the anchor in it included, is what eth.limo or the
node serves. The data node needs no trust (every read is verified); the site's server does.
This is the follower plan's "exactly as trusted as the code", with the server named.

### Shared origins

IndexedDB is per origin. `eth2swarm.eth.limo` is the
app's alone; `http://localhost:1633`, or a gateway's host, serves every Swarm site under
`/bzz/…`, and any of them could read the lookup history from the stores below, plant a
"verified" header and body, rewrite the trust state, or point the saved data node at itself.

So the app persists only on an origin of its own. When its path has a `bzz/` segment
(`/bzz/…`, or below a prefix such as Bee's `/v1/bzz/…`, PR 118), it keeps everything in
memory: every visit is a first
visit from the HTML anchor, nothing is written to IndexedDB or `localStorage`, and nothing
is read from them.
That costs the first-visit sync (up to 13 period updates) on every load, and the cache of
verified data lasts one page session.

### Which Bee API the app reads from

The site's origin is not necessarily a Bee API (eth.limo serves the site but is not assumed
to proxy `/chunks`). The app chooses its data node in this order:

1. The setting saved in IndexedDB (on an origin of its own), or a `node=` URL parameter
   the user has accepted for this session (*Routes*). An explicit choice wins in Freedom
   Browser too; there it can name a remote node or the gateway, not a local one (*Local
   nodes*).
2. In Freedom Browser (`window.swarm?.isFreedomBrowser === true`), the browser's own
   node through `window.swarm` (*Freedom Browser*, below), falling back to the steps
   below while it refuses.
3. The page's own origin, if it was loaded from `/bzz/<ref>/` or Bee's `/v1/bzz/<ref>/` as
   written. A load below a proxy's prefix or percent-escaped counts as a shared origin but
   is not probed (PR 118). A Bee node or a gateway that serves `/bzz` usually serves
   `/chunks` and `/bytes` too: one `GET /health` (or a known chunk) decides. A `bzz://`
   page in Freedom serves neither, so this step does not apply there.
4. The public gateway, `https://api.gateway.ethswarm.org` (bee-js's `SWARM_GATEWAY_URL`).

A test build's trust config may name its data node (`node`, *Trust configuration in the
HTML*), such as `explorer/configs/bee-factory.json`: it comes right after an explicit
choice, before Freedom's node, which holds none of a test build's data. A path (`/swarm`)
names a node on the page's own origin, for a demo behind a proxy that serves both. Such a
proxy forwards `/chunks` and `/bytes` only (both answered as octet streams, so no page
runs from the origin); one that forwards `/bzz` makes the origin a shared one (*Shared
origins*), whatever the page's own path, which the app cannot tell. A release names none. *(Owner's decision,
2026-12-06, PR 106.)*

Every page shows which node served it.

### Freedom Browser

[Freedom Browser](https://github.com/solardev-xyz/freedom-browser) runs its own Swarm node
(Ant, a Rust light node, bundled since 0.8.0) and serves `bzz://<name or ref>/` through it.
Read from its `docs/swarm-provider-api.md` and `docs/protocols/swarm.md` at `177df66`
(2026-12-03):

- **The page cannot reach the node's HTTP API.** Requests from web content to
  `localhost:1633` and to Ant's own port (11633) are blocked, and `bzz://` serves only
  `GET`/`HEAD` of a manifest's paths, not `/chunks` or `/bytes`. So the app does not use Ant
  by itself: it has to ask for it.
- **`window.swarm` is the way in.** Its read methods need no grant and show no prompt:
  `swarm_readChunk` (a content-addressed chunk, checked against its address),
  `swarm_readSingleOwnerChunk` (returns payload, span, owner, identifier and signature, the
  signature checked), and `swarm_readData` (a whole file, as `/bytes`). The wasm module
  checks what they return again, as it does for any node, so trust is unchanged.
- **Only the page's main thread has it.** `window.swarm` is injected into the main world
  of the top frame only, not into iframes or workers (nor into private windows). The
  worker's queue (*Code layout in the browser*) therefore hands Freedom reads to a small
  transport on the main thread through `postMessage`; it calls `window.swarm`, decodes the
  base64 answer and transfers the buffer back. There is no stream to cut off: Freedom
  charges each read to the origin's budget before it downloads, and refuses a blob larger
  than the whole byte budget with `data_too_large`, so the largest answer is 512 KiB
  unconnected and 5 MiB connected; the worker still checks the returned length against
  its object's cap. A file above the budget (a large body) is read chunk by chunk with
  `swarm_readChunk` over several windows, its tree checked by the wasm module. The queue
  runs against the budget there, not with 16 in flight: it counts the requests and bytes
  of the current 60 s window, holds reads that would cross it, and serves the page in
  front first.
- **It must be switched on:** with *Settings → Advanced → Enable Identity & Wallet* off,
  every call fails with `4900`. The app then reads from the gateway and says that
  enabling it would read through the user's own node.
- **Only for some origins:** Freedom on Android answers `4100` ("Origin not permitted") to
  every call of a page that is neither `https` nor `http` on loopback
  (`providerOriginKey`, freedom-browser-android, checked 2026-12-05), such as a test build
  served over plain `http` on a LAN or tailnet. The app treats it as `4900`: the next node.
  A Swarm page passes: Android loads `bzz://<ref>/` and an ENS name from a virtual `https`
  origin of its root, `https://<label>.bzz.freedom.baby` or, for `bzz://eth2swarm.eth/`,
  `https://eth2swarm-eth.ens.freedom.baby` (`VirtualOrigin.kt`), which the page's
  `location` shows. That origin is the root's own, not shared, and `pageNode()` finds no
  `/bzz/` path in it (the explorer has no path of its own under `/bzz/`), so the order
  above holds there as written.
- **Not every Freedom has every read method:** Freedom on iOS offers `swarm_readChunk` and
  `swarm_readSingleOwnerChunk` but no `swarm_readData`, and answers it with `4200`
  "Method not supported" (`SwarmRouter.handle`, freedom-browser-ios at `155e3c6`,
  2026-12-10; it refuses the method before it counts the read). The app then joins a file
  from its chunks with `swarm_readChunk` (transport.mjs, `freedomSource`), checking the
  tree's shape against the root's span, and the wasm module checks the joined file as
  ever; it costs a request per chunk instead of one per file, so on iOS the request budget
  binds before the bytes (explorer-app.md, *What the Freedom source relies on*). A file larger than the
  window's whole byte budget is joined the same way on every Freedom, over several
  windows. A `4200` on a chunk read
  method is treated as `4900`: the next node, named in the footer and in the start's
  *Data node* step.
- **Read budget per origin and fixed 60 s window:** 120 requests and 512 KiB without a
  connection, 600 requests and 5 MiB once the origin is connected (`swarm_requestAccess`,
  one prompt per origin). These figures are tight, and the best case is a warm light
  client and a block near `F`:
  - A block page reads about 280 KB of body and receipts: about one a minute unconnected.
  - A first visit syncs up to 13 period updates of about 26.8 KB and a bootstrap
    (`lc1.md`'s sizes), about 375 KB before any page, 450 KB with the summaries record a
    closed-period header needs; with the first block page that already passes 512 KiB.
  - A block deep in an open period walks up to about 128 group files, more than 120
    requests by itself.
  - An address page that verifies 25 rows from 25 blocks reads about 4.1 MB of bodies,
    6.9 MB where receipts are needed: far over the unconnected budget, and about the
    connected one.

  The app therefore asks for the connection once, from the settings panel or on the first
  `rate_limited`. When a window is spent it does not move the reads to the gateway on its
  own, since the gateway's operator sees every read (*the table below*): the page says the
  budget is spent, shows the seconds left in the window, and offers to wait for it or to
  read this page through the gateway. The address page verifies its rows across windows
  in the background, as it does on any node (G2).

So: in Freedom the app reads through Ant by default, with no Local Network Access prompt,
as long as Identity & Wallet is on. Past about a block page a minute it needs the one
connection prompt, and a first visit, a deep block or an address page still spans several
windows, or uses the gateway if the user chooses it.

### Local nodes

A local node (`http://localhost:1633`, Bee or `antd`) is **opt-in** from the settings
panel, not probed on load: Chrome's Local Network Access asks the user before a public
HTTPS page may fetch from loopback (Chrome 141–142 onwards), and a probe on every first
visit would show that prompt to everyone. The opt-in click triggers the prompt from the main
thread, where Chrome shows it. The local node needs `--cors-allowed-origins` set to the
site's origin. A page loaded from that node itself (`http://localhost:1633/bzz/<ref>/`) is
same-origin and needs neither.

In Freedom Browser the opt-in is hidden: its pages cannot reach `localhost:1633` or Ant's
port, and the browser's own node already is the local one, through `window.swarm`.

| | Public gateway | Local Bee or `antd` |
|---|---|---|
| Reads | `/chunks` (content-addressed chunks and SOCs) and `/bytes`: `200`, CORS `*`; `/soc/<owner>/<id>` answered `404` for a SOC that `/chunks` served, so the app reads SOCs through `/chunks` (*measured* 2026-12-04) | yes, with CORS configured |
| Time for a read that exists | 0.3 to 17 s, the same chunk 10.8 s and then 2.3 s on repeats: no reliable cache (*measured*, seven reads) | about a retrieval |
| A missing chunk | `404` in 0.4 to 1.5 s (*measured*, four reads), faster than any hit, so the gateway may give up before a full retrieval: a miss there says less about absence than on a node | a retrieval timeout, seconds; why the reader avoids probing |
| Privacy | the operator sees every address read, so which block, transaction bucket and address bucket a user opens | the node's neighbourhoods see single chunks only |
| Rate limits | unknown; the app keeps at most 16 requests in flight | none |
| Trust for data | none needed: every chunk is verified | none needed |

The fragment-only routing means eth.limo does not see which page a user is on; the data
node still does, because it serves the reads.

The gateway's latency is what shapes the reads below: every page batches its reads into as
few sequential round trips as it can, reads whole files with one `/bytes` request, and shows
what it has verified while the rest arrives.

A node other than loopback over plain `http:` (the nuc's Bee on the LAN) is mixed
content on an `https:` page: browsers block it, and Chrome lets some local targets through
only after the Local Network Access permission. Such a node works for a page it serves
itself; the settings panel says so.

## Routes

Hash routing (the owner's decision, 2026-12-04): everything after `#` is the route, so no server needs to know the app's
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
| `#/verification` | what the explorer does not verify ([verification-gaps.md](verification-gaps.md)) | |

Global parameters, on any route: `node=<url>` (the data node) and `anchor=<period>:<root>`
(the escape hatch of the follower plan: a checkpoint the user trusts). Neither is applied
silently, because a link is anyone's: the app shows the value next to the one it holds and
asks. A `node=` from a link would otherwise send every read of the session to a node the
link's author chose, who then sees each lookup and can withhold records the app cannot tell
from absence; once accepted it holds for that session only and is never saved.

**Which checkpoint.** lc1 publishes one bootstrap per period, for the finalized header in
`summaries:<p>` (lc1, *Identifiers*), so only that block's root resolves. The dialog reads
`bootstrap:<p>` for the newest period, shows its slot, and asks the user for the root at
that slot from a source they trust; the slot is unverified at that point, the root is what
they compare. The settings list the periods within the bound that have a bootstrap (read
from each record's signed chunk alone), name the newest one's slot, and refuse a period
without one, or older than the bound, saying why. A checkpoint set there holds for the
session, or, on an origin of its own, is kept in this browser (*Caching in IndexedDB*);
it is kept only once the light client has started from it. *(Owner's decision,
2026-12-06, PR 106.)*

**Range check before any read.** A block number above the newest published block or below
the window's start (`b` of a hint, or a typed `#/block/<n>`) names a header that does not
exist, and its read is a timeout on a real node: the page says so without reading.

Input in the search box: a decimal number is a block; `0x` and 64 hex digits a transaction
hash (a block hash is not supported, *Gaps*); `0x` and 40 hex digits an address, shown in
its EIP-55 form; text with a dot an ENS name, looked up at state1's base block in the
browser's EVM (`#/name/<name>`; explorer-app.md, *ENS names*).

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
finality, so usually by seconds to minutes, longer while it catches up after being down).
The page then searches back over the finality records it can read, with `newest_update`'s
steps (`E − 2`, `E − 3`, `E − 5`, … then bisecting), for the newest `F_k` whose
`hdr:<F_k>` exists, shows the 10 blocks below it, and retries `F` in the background. Each
miss is a timeout on a real node, so a follower `d` epochs behind costs about
`2·log2(d)` reads. blocks1 may hold blocks above `F_k`, but none has a verified header above
it to walk from: while the follower is behind, home shows up to an epoch less than is
published. If no finality record within reach names a published block, see G1. The home page shows number,
hash, time (an age within a day, else the date), gas used, base fee and fee recipient, all from the header; a transaction count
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
EIP-2718 encoding is the hash in the route. The page never shows the transaction at
(`b`, `i`) under another hash: it notes that the hint was wrong and resolves the hash
through tx1, as if there had been no hint.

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
   claims, and filters by role: `roles=tx` (the default) shows `FROM`, `TO` and `AUTH`, and
since 2026-12-18 `TOPIC` (token transfers, explorer-app.md, *Amounts in the address list*);
   `roles=all` adds logs, words, traces and block-level appearances.
3. Rows on screen are verified in the background, newest first, at most 4 blocks at a time:
   each needs its block's header and body (and receipts for log roles), which then also
   gives the transaction hash for the row's link. `TRACE` entries cannot be verified from
   the block and stay marked as the importer's claim.
4. `before=<n>.<slot>` pages back from entry `(n, slot)`, exclusive: entries are ordered
   by `(block, slot)`, so a page boundary inside a busy block neither skips nor repeats a
   row. Descriptors and buckets are already cached.

The balance needs state1 (M5); until then the page shows history only.

Cost: a cold lookup of about 10–13 descriptors and buckets (about 30–40 KB) in two round trips,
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
              └─ lc1 summaries:<q>                  branch to the finalized state_root
                 └─ historical_summaries[p − 758]
                    └─ blocks1 period:<p> entry     roots branch + execution branch → hdr:<n> hash
                                                    (closed periods; the summaries record
                                                    of the finalized header's period)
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
- **Returning visit** (an origin of its own only, *Shared origins*): first check the stored state's age against the chain's
  weak-subjectivity bound (from the wasm module's chain table: 13 periods on mainnet, much
  shorter on Gnosis). State older than that is not used: the app starts over from the
  shipped anchor, if that is within the bound, or asks for a checkpoint. Otherwise it
  starts from the stored committee and finalized header, applies the updates since, then the
  finality record. Same period: one chunk.
- **A kept checkpoint** (the settings, *Routes*) takes the shipped anchor's place on a
  returning visit. One gone past the bound, or whose bootstrap no longer matches, is
  removed, and the page says so; the app then goes on as above from the shipped anchor, if
  that is within the bound, or asks for a checkpoint. *(Owner's decision, 2026-12-06,
  PR 106.)*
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
  README is a third party's. Ours would be the nuc's standalone Bee (`bee-mainnet`,
  already at 2.8 or newer, upgraded to 2.8.4 for this), with its WSS port open. A local Bee 2.8.4 also serves a WebSocket at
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
is the wrong shape. The owner decided against it (decision 6): no pubsub, polling only,
reconsidered only if M10 needs it.

### Verifying a header

For block `n` with slot `s` (from its timestamp) and period `p = s / 8192`
(blocks1, *Reading a header*, `docs/blocks1.md`):

- **Closed period** (`p − 758 < len(historical_summaries)`): read `summaries:<q>` once per
  period, where `q` is the period of the finalized header the light client holds (that
  record exists by construction, since the finality update that finalized the header is what
  makes lc1 write it, while `summaries:<P>` for the clock's period is missing for the first
  13 minutes of every period and through a stall) (21 chunks, cached), and verify it through the finality update it carries (signed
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

An optional `node` (an `http(s)` URL, or a path on the page's origin) names a test build's
data node, tried right after an explicit choice (*Which Bee API the app reads from*); a
release leaves it out.

An optional `funding` lists the release's postage batches whose funding the settings show:
`{"batches": [{"dataset": "blocks1", "batch": "<batch ID>"}, …]}`, with `rpc` (https Gnosis
RPCs, http only on this machine) and `contract` (PostageStamp) optional
([explorer-funding.md](explorer-funding.md); decision 8). With `proof`, `{"owner":
"<lc1 publisher of chain 100>", "anchor": {"period": <p>, "root": "<block root>"},
"interval": <epochs, optional>}` (PostageStamp only), the figures are read from that
publisher's postage records and verified ([lc1-postage.md](lc1-postage.md)): the anchor is
the block of its `bootstrap:<p>` record, compared with a Gnosis beacon node the release
trusts.

Chain parameters (genesis time, slot length, fork epochs, Capella's period) come from the
wasm module's chain table, not from the config. A release with a fresh anchor is a new
manifest and a new ENS contenthash, so a transaction by the name's owner at least every 13
periods (follower plan, decision 8). An ENS contenthash that names a Swarm feed manifest
would let a release go out without an ENS transaction, at the cost of trusting the feed's
key for the code; eth.limo resolves feed manifests (`justdeploy.eth.limo` answers with
`swarm-feed-index`, 2026-12-04). The owner chose one ENS
update per release for now (decision 5).

## Caching in IndexedDB

IndexedDB on an origin of its own only (*Shared origins*); under `/bzz/` the read cache
lives in memory for the visit. Everything stored is verified first; nothing unverified is
cached, and no miss is cached beyond the page view.

| Store | Key | Holds | Kept |
|---|---|---|---|
| `trust` | chain | committee, its period, the newest finalized header, the anchor it started from | always; this is the light client's state |
| `cache` (a database of its own, `eth2swarm-explorer-cache`) | the chunk's or file's Swarm address | every answer the readers read that checks against its address: a SOC signed by one of the release's owners (blocks1 header, group, period, end and tip records; lc1 records, the summaries included; head updates; tx1 and addr1 origins, descriptors and buckets; state1 records), a file-tree chunk, a file (bodies, receipts, group files, the files records name). Never a miss. Checked again on every hit | one LRU, 100 MB, with 24 MB in memory in front; memory alone on a shared origin |
| `settings` | key | data node chosen in the settings panel (never one from a link), role filter | always |

Every record is written once under its identifier and a content address names one content,
so a kept answer is never stale. Nothing is kept forever: headers, descriptors and origins
leave the LRU when unused and are read again when needed. There is no `heads` store: the head
update to look for follows from `F` by arithmetic, and is read again on each visit (a miss
is never kept; an update found is a cache hit the next time). *(Owner's decision, 2026-12-07, PR 113: one cache in place of
the `headers`, `summaries`, `files`, `index` and `heads` stores.)*

A checkpoint the user keeps (the settings, *Routes*) is in `localStorage`, under
`e2s-anchor:<chain>:<lc1 owner>`, `{period, root, set}`: the stored trust state then
descends from it. *(Owner's decision, 2026-12-06, PR 106.)*

The main thread asks for persistent storage (`navigator.storage.persist()`, a window API), so the browser keeps
the trust state; if it is evicted the next visit is a first visit again. Block and
transaction pages of the same block share the cached body and receipts.

## Code layout in the browser

- **Main thread:** routing, rendering, the settings panel, the Local Network Access
  prompt, `navigator.storage.persist()`, and in Freedom Browser the `window.swarm`
  transport the worker's queue calls (*Freedom Browser*). In the settings, on the
  visitor's request, the batch funding's reads of Gnosis Chain (`funding.mjs`, answers
  capped at 4 KB) and a top-up through the visitor's wallet (`wallet.mjs`). The verified
  funding read is the worker's (`postage`: a second light client, of Gnosis Chain).
- **One Web Worker:** the reads (`/chunks`, `/bytes`, or Freedom's `window.swarm`
  through the main thread), a request queue with at most 16 in flight (in Freedom, as many
  as its read budget allows) and a byte budget: each response is read as a stream and dropped once
  it passes its object's cap (4,201 bytes for a SOC read through `/chunks`,
  `identifier ‖ signature ‖ span ‖ payload` as `Bee::get_chunk` caps it; 4,104 where the
  reader asks for a content-addressed chunk, such as the proofs file's tree; for a file the size the reader
  expects of its kind, e.g. 16 MiB for a body or receipts file, as `get_bytes`'s
  `max_len` in `src/swarm/bee.rs`), and at most 64 MiB is in flight over all requests,
  so an oversized answer cannot exhaust the worker before its reference is checked. The
  worker also holds IndexedDB and the wasm module. The page sends "show block `n`" and
  gets back verified values only.
- **The wasm module** exposes verify calls and pure computations: `lc_bootstrap`,
  `lc_apply_update`, `lc_apply_finality`, `soc_address`, `verify_soc`, `file_reference`,
  and the dataset readers' exports (blocks1 header, group, period and end records, the
  parent walk and the period entry behind a `Trusted` handle, body and receipts checks with
  sender recovery; tx1 and addr1 records, covers and buckets; addr1's role detection),
  named in [wasm-readers.md](wasm-readers.md), *What the module adds*, with the JavaScript
  classes the app uses. It does no I/O.
  bee-js's own SOC check is not relied on. If bee-js's chunk and data downloads return
  whole buffers rather than a stream (checked in M7a), the worker uses `fetch` and a stream
  reader directly: three `GET` endpoints whose answers the wasm module verifies itself need
  little from a client library. *Checked in M8a (2026-12-05): bee-js 13.2.0's chunk download
  (`dist/cjs/api/chunk.js`, `download`) asks for `responseType: 'arraybuffer'` and returns
  the whole buffer, so nothing can cap an answer while it arrives. The worker uses `fetch`
  (`explorer/src/transport.mjs`), and the app ships no bee-js.*

The record codecs and cover math live in this repository's binary crate today, with
alloy, tokio and reqwest. M7 needs them in a crate that builds for `wasm32-unknown-unknown`
without I/O, next to `myotis-consensus` and Myotis's `myotis-addr1`. Decision 3 (owner,
2026-12-04): in this repository for now, `crates/verify`, with the module in `crates/wasm`
([wasm-verifier.md](wasm-verifier.md)); decided 2026-12-24: it moves to Myotis, except the
format (*Owner decisions*, 3).

## Gaps and proposed dataset changes

G1 (a) and (b) are decided for the first week run (decision 4); the other rows are
proposals. The dataset branches belong to M2, M3, M4 and M6.

| # | Gap | Effect on the app | Proposal |
|---|---|---|---|
| G1 | **The week is not readable after the follower stops.** lc1 is a dataset of the same follower process: it runs on its own clock (`lc1.md`, *Publication*), but only while the follower runs, so its finality records stop with it. | About 51 minutes (8 epochs) after the stop, *Getting `F`* fails on every page. If lc1 kept running instead, `F` would lie beyond the dataset with no headers to walk from, and the week's last, still open period (up to 27 hours) would have no path to the anchor until its `period:<p>` record, which a stopped follower never writes. And a frozen lc1 fails first visits 13 periods after its last record. | Three parts. (a) **lc1 keeps publishing** after the window's last block, on its own clock (finality, period updates, summaries, bootstraps: about 260 chunks a day) for as long as the explorer should open, and blocks1 writes the last `period:<p>` once that period is final. (b) The window **ends at a finalized block**, and a blocks1 **end record** (kind 15, the last of blocks1's range), `eth:<chain>:blocks1:end`, names it: the last block, its hash, and its period. blocks1 ends on a **period boundary** (refined in the review of VesperBats/eth2swarm#62): on a stop for good it publishes on to the last block of the current period, writes that period's record, then the end record, so the app, which reads it when no finality record within reach names a published block, proves the last block through the period record and lc1's `historical_summaries`. The hash comes from the anchor, not the owner's word, and no period is left open. (An end record checked against `finality:<e>` would stop being verifiable once a reader's light client leaves the committee period of `e`.) A period boundary is not a unit boundary: the blocks after the last complete unit are in blocks1 but in no tx1 or addr1 unit, and tx1's and addr1's heads follow from that unit (`docs/blocks1.md`, *`EndRecord`*). (c) Without (a), an "ended dataset" mode that says how long first visits keep working. M11's retention field can absorb (b). |
| G2 | **One transaction costs the whole block** (blocks1's open point on a single transaction without the whole body). | A tx page reads about 72 chunks; an address page about 42 per row it verifies, 1,000 chunks for 25 rows from 25 blocks. | Raise blocks1 open point 2 for the explorer: transaction offsets and trie nodes in a second header record version, 11–23 KB per transaction and as much for its receipt (address-index.md, *Verification data*). Until then the address page verifies on screen only, in the background. |
| G3 | **No lookup by block hash.** | A pasted block hash is refused. | A `blockhash` tx1-style index (hash → number), or a SOC per block `eth:<chain>:blocks1:hash:<h>` naming the number (one chunk per block, 1.4 % on top of blocks1). Low priority. |
| G4 | **Misses and completeness are not provable** (tx1, addr1), **`TRACE` is not verifiable**. | Shown as such (*What is not proven*). | None for the explorer; completeness-proofs.md is the long road. |
| G5 | **tx1 and addr1 lag blocks1 by up to one unit** (about 13 minutes). | A brand-new transaction is not found by hash alone. | None: links carry `b`/`i`, and the miss message says the index lags. |
| G6 | **Transaction count is not in the header.** | Home shows no count without 10 body reads. | None proposed; a count in a later header record version, if the owner wants it on home. |
| G7 | **lc1 finality records can stop while finality stalls** (`lc1.md` open point 4: during a stall a record needs an update signed anew, which depends on the beacon source). | `F` stops; a visitor who already has an `F` keeps seeing the last finalized blocks, with their age; after 8 epochs a new visitor has none (as in G1). | Settle `lc1.md` open point 4 (a source that keeps signing updates during a stall), if it matters before M10. |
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
  its hash against the header like the body. About 92 KiB compressed (state-on-swarm.md,
  *Numbers*, *Measured*), some 23 chunks a block (*Options*), a third on top of blocks1.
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
   the follower. *Built in PR 66 ([wasm-verifier.md](wasm-verifier.md)): the crates, the
   exports and `js/lc1.mjs`, which syncs from an anchor, tested in Node on mainnet's lc1
   objects. Still open: the Web Worker around it and its run against bee-factory, which
   need lc1 published by the follower (M6 part 3 on M1). Whether bee-js's downloads
   stream was settled in M8a: they do not (*Code layout in the browser*).*
2. **M7b:** blocks1 header verification (parent walk, period entry), body and receipts
   checks; tx1 and addr1 lookups with their conformance vectors
   (`testdata/tx1-reader-vectors.txt`, `testdata/addr1-reader-vectors.txt`) run in wasm.
   The API M8 builds against, and the parts: [wasm-readers.md](wasm-readers.md).
3. **M8a:** routes, home, block and transaction pages; IndexedDB; the data-node choice,
   with the `window.swarm` transport and the budget-aware queue for Freedom Browser.
   *Under way in parts ([explorer-app.md](explorer-app.md)); parts 1 (the shell, routes,
   read queue, transports and data-node choice) and 2 (the light client) are built.*
4. **M8b:** address page with background verification; settings with the anchor dialog and
   the local-node opt-in.
5. **M8c:** the manifest upload and its ENS contenthash, on Swarm mainnet with M9; checked
   through eth.limo, a local node, Freedom Browser (`bzz://eth2swarm.eth`: the worker,
   the wasm module and IndexedDB on that origin, the `window.swarm` reads, the budget and
   connection prompts, and the gateway fallback from a `bzz://` page), and the public
   gateway once the site is reviewed. The
   manifest needs a batch of its own (`.claude/agent/postage.md`): proposed to the owner,
   never bought here, immutable, with a lifetime that covers the time the ENS name points
   at the release, and stamped again by every release with a fresh anchor (a few chunks:
   the HTML, the bundle, the wasm module: about 420 KB raw and 151 KB gzipped as M7a
   measured it, so over 100 chunks, unless M7b's trimming brings it down). The follower plan's batch
   table has no row for it yet.

### Testing the end of a window on bee-factory

The after-the-week behaviour (G1) can be tested on bee-factory with a window of mainnet
blocks rather than Anvil's: lc1 needs a beacon chain, which Anvil does not have, and the
reader runs on the wall clock, so the window has to be real, recent blocks.

The postage exemption belongs to a node, not to a kind of test (`.claude/agent/postage.md`).
This run mixes a mainnet `--rpc` and beacon source with a bee-factory `--bee`, on the nuc,
where the default ports belong to the standalone mainnet Bee (`bee-mainnet`). So before the
run the follower's `--bee` must answer `chainID` 1337 on `GET /wallet`, as
`scripts/e2e-bee-factory.sh` checks; any other answer, or none, stops it. Its batches are
immutable, as everywhere.

**By hand, on the nuc.** These steps need mainnet blocks, a beacon source and a wait of
more than 51 minutes, which the `integration` check cannot give: its block source is
Anvil (the mainnet nodes are reachable only over Tailscale), its job is capped at 45
minutes, and the merge queue runs it for every entry. They become a by-hand section of
`scripts/e2e-bee-factory.sh`, skipped in CI and reported there as "not run", never as
passed.

1. Wait for a fresh `finality:<e>` and take its finalized block `F_e`. Run the follower
   with blocks1, tx1, addr1 and lc1 on a window from a unit boundary about two units below
   `F_e` up to `F_e` itself (G1 (b)): a few minutes of catching up. It stops there and
   writes the end record naming `F_e` and `e`. The blocks after the last complete unit are
   in blocks1 but in no tx1 or addr1 unit.
2. lc1 keeps running on its own clock. It does not backfill finality records, so the wait
   cannot be shortened with older blocks: more than 8 epochs (51 minutes) after the stop,
   check with the reader (`lc1-check` and the blocks1 reader until the wasm app exists,
   the app itself after M8) that it finds no finality record naming a published block,
   reads the end record, reads `finality:<e>` by name, verifies `F_e`'s hash through it,
   and walks the open period back from there; and that tx1's and addr1's heads follow from
   the last complete unit, with no probing past it, and the blocks after it show without
   tx1 or addr1 coverage.
3. Once the window's last period is final (up to 27 hours; a window ending just before a
   period boundary shortens the wait), check that blocks1 has written its `period:<p>`
   record and that the reader now verifies every block of the window through it.
4. Stop lc1 as well and check the other branch: after 8 epochs a new visitor gets the
   "ended dataset" message instead of a failure, and a returning one keeps its last state
   until the weak-subjectivity bound.

Steps 1 and 2 take about an hour; 3 and 4 longer. bee-factory has to be up for any of it.

**In CI, with the clock passed in.** The reader's after-the-end path does not need a live
wait: `lc1::read::check` already takes the clock slot as a parameter (only the
`lc1-check` command reads the system clock), and `testdata/lc1/` holds recorded mainnet
records. A test that serves records built from those recordings, with an end record once it
exists, and a clock slot more than 8 epochs past the newest finality record drives step
2's logic without mainnet access; it belongs in `CI` with the end record (M2).

## Owner decisions

1. **Routing:** hash routes. *Decided 2026-12-04 (owner).*
2. **Default data node:** the public gateway, with a local node opt-in; in Freedom
   Browser its own node through `window.swarm` (*Freedom Browser*). *Decided 2026-12-04
   (owner).*
3. **Where the wasm readers live:** a new no-I/O crate in this repository. *Decided
   2026-12-04 (owner): here for now; it may move to Myotis once it has matured.*
   *Decided 2026-12-24 (owner): it moves. The format (`crates/format`: record codecs and
   Swarm hashing) stays here and never depends on Myotis; the readers, the wasm modules
   with their JavaScript and the browser worker go to Myotis, which depends on the format
   only; the `ethswarm` tool and the web app depend on Myotis, the app like any third-party
   app.*
   *Decided 2026-12-25 (owner): `ethswarm-format` depends on crates.io packages only,
   nothing from git or by path; `crates/format/tests/no_myotis.rs` checks it.*
   *Decided 2026-12-27 (owner): the format crate goes to `main` first, with parts 1 and 2
   of the plan (PR 270). The readers and wasm modules here stay in use until the rest
   follows, on a feature branch of its own after the Myotis release that reads the
   datasets: the `ethswarm` tool on Myotis's reader, and the web app built from a pinned
   Myotis commit.*
4. **Dataset proposals G1–G3:** G1 (a) lc1 keeps publishing after the week, for as long
   as the explorer should open, and (b) the window ends at a finalized block, named by the
   blocks1 end record, both for the first week run. *Decided 2026-12-04 (owner): yes to
   both.* Refined in the review of VesperBats/eth2swarm#62: the window ends on a period
   boundary, and the end record is proven through its last period's record (G1). How long the explorer stays open is not set yet: it is the lifetime of every
   batch of the week, since the data must stay retrievable as long as lc1 leads to it, and
   the owner sets it with M9's batch proposal (`.claude/agent/postage.md` wants the
   lifetime and its reason in each proposal). Recorded in the follower plan too (*A fixed
   week first*, M2, M6, M9). G2 after the run, G3 not now (proposed, open).
5. **Releases:** one ENS contenthash update per release. *Decided 2026-12-04 (owner), for
   now;* a feed manifest, which eth.limo resolves (`justdeploy.eth` is one), stays the
   alternative, at the cost of trusting the feed's key for the code.
6. **Push over Swarm pubsub:** not built. *Decided 2026-12-04 (owner): keep it simple;*
   the app polls one finality record per epoch, through the gateway or Freedom's
   `window.swarm`, and users are not expected to install Bee. Reconsidered only if head
   following (M10) needs it.
7. **A test build's data node, a path `node`, a kept checkpoint:** a test build's `node`
   comes before Freedom's node and may be a path on the page's origin, whose proxy
   forwards `/chunks` and `/bytes` only (*Which Bee API the app reads from*); a checkpoint
   set in the settings may be kept in the browser (*Routes*, *The light client*,
   *Caching in IndexedDB*). *Decided 2026-12-06 (owner), PR 106.*
8. **Batch funding in the settings** ([explorer-funding.md](explorer-funding.md)): the
   settings show how long each of the release's postage batches is paid for, and a visitor
   can top one up from their own wallet. *Asked for by the owner 2026-12-08 in the project
   thread (the display "first in the settings", then the top-up from MetaMask or Freedom
   Browser).* *Decided 2026-12-08 (owner), PR 118:* (a) the batch list stays in the
   release's config for now, with no funding feed, so a new or replaced batch needs a
   release ("if it trips us up, we fix it").
   (b) No RPC is contacted unasked, and the visitor can name their own Gnosis RPC
   (Myotis on localhost, for example): the funding is read only once the visitor chose an
   RPC, theirs or the release's public ones, then at most once in 10 minutes in that
   session. *Extended 2026-12-09 (owner's request in the project thread: every visitor
   can see and top up every batch, verified, with no RPC), PR 121:* a release with
   `funding.proof` reads the figures from its postage records on Swarm as soon as the
   settings open, like any other page, and verifies them; (b) still holds for every RPC
   read, which stays the visitor's choice for newer figures.

## Sources

- Public gateway, `https://api.gateway.ethswarm.org`, cold reads from the zbox:
  - 2026-12-03, missing objects: `/chunks`, `/bytes`, `/soc`, `/feeds`, `/bzz` all `404`
    with `Access-Control-Allow-Origin: *`, 0.37 s and 0.53 s for the two timed.
  - 2026-12-04, existing objects from `justdeploy.eth` (contenthash
    `587879f3…90bfdf` from eth.limo's DNS-over-HTTPS, a feed manifest): `/chunks/<manifest
    root>` `200`, 392 bytes, in 2.4 s and 5.4 s; `/bytes/<manifest>` `200`, 384 bytes, in
    0.35 s and 6.1 s; the feed's update 2 as a SOC through `/chunks/<SOC address>` `200`,
    145 bytes, in 17.1 s, 10.8 s, 4.8 s and 2.3 s; the same SOC through
    `/soc/<owner>/<id>` `404` in 11.4 s and 1.5 s; `/bzz/<manifest>/` `302` to
    `https://bzz.link/forbidden?hash=…` in 5.1 s; a missing chunk `404` in 0.83 s.
- eth.limo: [What is eth.limo?](https://eth-limo.gitbook.io/documentation/introduction/what-is-eth.limo)
  lists Swarm; `justdeploy.eth.limo` served `200 text/html` with `swarm-feed-index` and
  `content-security-policy: frame-ancestors 'self'`, 2026-12-04.
- pubsub-js: `ethersphere/pubsub-js` branches `feat/v1.0.0`, `feat/v2.0.0` (PRs 1 and 2,
  open), README and `package.json` (`swarm-pubsub` 2.0.0), read 2026-12-03; Bee's BPS in
  ethersphere/bee#5626, first in `v2.8.4-rc1`.
- Glamsterdam: [ethereum.org roadmap](https://ethereum.org/roadmap/glamsterdam/)
  (mainnet expected 2026 Q4, date not set).
- Chrome's Local Network Access prompt:
  [developer.chrome.com/blog/local-network-access](https://developer.chrome.com/blog/local-network-access).
