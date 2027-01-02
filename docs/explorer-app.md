# The explorer web app (M8)

Status: **M8a parts 1 to 3 built** (2026-12-05): the shell, hash routes, the worker with
its read queue, the data-node choice, the light client, the newest blocks on the home page
and the block page, on blocks1. The transaction page reads a transaction from a link that
names its block (tx1 is not wired to a release yet). The address page (part 5, ahead of
part 4 at the owner's request, 2026-12-05) lists an address's appearances from addr1 and
checks each against its verified block, once a build has `addr1.mjs`. The design is
[explorer-app-plan.md](explorer-app-plan.md); the wasm module it runs is
[wasm-verifier.md](wasm-verifier.md).

## Parts

Five part PRs into `feature/explorer-week`:

1. **Shell and reads** (PR 80): `explorer/index.html` with the trust config, hash routes,
   the page layout, the worker and its read queue, the HTTP and Freedom Browser
   transports, and the choice of data node.
2. **Trust anchor** (PR 89): syncs the light client from the anchor
   (`crates/wasm/js/lc1.mjs`), keeps its state in IndexedDB on an origin of its own,
   polls one finality record per epoch and shows the newest finalized block.
3. **Block list and block page** (PR 95) on M7b's blocks1 reader: the newest blocks of the dataset
   on the home page, each opening its block (the owner's priority, 2026-12-05), with a
   setting for a bee-factory node to try it on.
4. **Transaction page and settings** on tx1: the saved node and the paste-a-checkpoint
   dialog (Freedom's connection prompt came ahead of the parts, below).
5. **Address page** on addr1, its rows verified in the background: `#/address/<a>` lists
   addr1's claims at once (25 a page, `before=` pages back, `roles=all` adds logs, words,
   traces and block appearances), each marked `above` (newer than the trusted block),
   `outside` (before blocks1's first block: the indexes start 61 blocks earlier on the
   bee-factory window) or checked: `Chain.verifyEntry` reads the block, with its receipts
   when the claimed roles need them (shared with the block page's cache), and addr1's `verify` compares the claimed roles,
   at most 4 blocks at a time, in page order, each row once it scrolls into view (the
   owner's request, 2026-12-07: a row never looked at reads no block). A claimed role the block does not show is
   shown as the index's wrong claim; `TRACE` stays the importer's claim.
   The newest page says which block the list reaches (2026-12-25): the index covers whole
   units of 64 finalized blocks, so a transaction appears usually 15 to 40 minutes after it was
   sent, while the balances can be read a few blocks behind the head. More than 256
   blocks behind the light client's finalized block, it says that the index is late.
   **Blocks not final yet** (the owner's request, 2026-12-25): where the config says
   `"addrTip": true`, the newest page lists above that list the address's appearances in the
   blocks past it, up to the newest signed one the node returns (`Chain.addressHead`, addr1's
   tip index, [address-index.md](address-index.md)). They are read on their own, so the list
   never waits for them, 25 rows at a time, each marked
   "not final" if its block was newer than the light client's finalized one when the list was read.
   Each is checked like the others, against its block reached by parent hash from the head they were read at, in at most
   3 of the 4 checks at a time. Appearances only "Every appearance" lists (withdrawals, fees) are
   counted in the line above. A node
   that does not return the tip index leaves the finalized list and a line that says so.

**Token balances** (2026-12-14): the address page reads the ERC-20 balances of the
chain's fixed list (USDC, USDT, DAI, WETH, WBTC, stETH, wstETH, LINK, UNI, MKR, BZZ,
SAFE, GNO, COW, OWL on mainnet, each address checked on chain; SAFE and GNO added
2026-12-20, COW and OWL 2026-12-23, at the owner's request) on its own when it is drawn,
and shows the tokens the address holds (the owner's request, 2026-12-18; until then on
request, with a button),
with a box for any token's address, whose balance is shown even when zero (the owner's
decisions, 2026-12-14). Each token's own `balanceOf` and
`decimals` (and a pasted token's `symbol`; a listed one's is the list's) run in the browser's EVM ([wasm-evm.md](wasm-evm.md)) over state proved from
state1 at the newest block with a stored version, a few blocks behind the head, when the
follower publishes storage ([state1-storage.md](state1-storage.md)), and at the base's
block otherwise (since 2026-12-25; until then always the base's), labelled "as of block N". A token whose state that version
does not give (not on the node, or not verified) is read at the base's block and says so
in its row; when the first token's is not given, the whole list is. The page says why, and in the
`warn` colour when a record did not verify. The list at a new block reads far more than at
the base, whose records stay cached (measured 2026-12-25 on mainnet, 13 tokens: about 3,200 chunks and 9 MB cold and 300
chunks a block later, against 163 at the base), so in Freedom
Browser it is read at the base, with a button for the newest block. No RPC, and no per-token code: a proxy runs its implementation. A release whose
state1 names no whole base says it cannot run them (a call reads more accounts than the
token's); one that lists a whole base reads them from it where the node has it
(`Chain.wholeBase()`), and says so on a node that has only a part. The balance is proved; the token list is not a claim of what the address holds.

**ENS names** (2026-12-17, issue 108): the search box takes a name (`#/name/<name>`). The
name page shows its records on top: its address, its content hash (as a `bzz://`,
`ipfs://` or `ipns://` URL where the codec is known) and the text records of
`ENS_TEXT_KEYS` that are set (`url`, `description`, `avatar`, `email`, `com.twitter`,
`com.github`, `org.telegram`, `com.discord`); below them the name's address as the address
page shows it (the owner's request, 2026-12-18). The address page looks up its primary name
on its own when it is drawn (the same request; until then on request). Both are Myotis's resolver walk (`myotis_evm::ens`, the
owner's request to reuse Myotis's code: the registry, an ancestor's ENSIP-10 wildcard
resolver, the resolver's `addr`; for a primary name the reverse record and its forward
check) run in the browser's EVM over state proved from state1 at the base's block, in the same
EVM as the token balances ([wasm-evm.md](wasm-evm.md), *ENS names*), labelled "as of block N".
ENSv2's names resolve through the wildcard resolver ENSv2 put on `eth`, as for any client
that walks the registry. A name whose resolver answers through a CCIP-Read gateway
(EIP-3668) is shown as off-chain, with the gateway's host, and nothing is fetched: the page
talks to Swarm only. A primary name is shown only if it is its own normalized form
(ENSIP-15), as ENS's apps do. The page normalizes only names of ASCII letters, digits,
hyphens and leading underscores (`ens.mjs`): ENSIP-15 maps A–Z to a–z there and keeps the
rest, and any other character is refused rather than hashed in a form that may be another
name's. Which chains have names is Myotis's table (`myotis_evm::ens::Namespace::for_chain`,
copied in `ens.mjs`'s `ensOn`): ENS on mainnet, Sepolia and Holesky; Genome's `.gno` names
on Gnosis Chain, with no primary names (the address page shows no ENS section there);
none elsewhere. Full ENSIP-15 (issue 108's open decision 5: `ens-normalize` in the page or a port
in the module) and verifying off-chain names are not built yet.

**Amounts in the address list** (2026-12-18, the owner's request): each row of the
address page's list, once checked, says what its transaction moved for the address, from
its verified block and receipt (`Chain.movement`, `movementOf`): its ETH value and its
ERC-20 transfers (a `Transfer` log with three topics and a 32-byte amount, from or to the
address), each `in`, `out` or `to itself`, a listed token's amount in its units with its
symbol and another's raw with its contract; a failed transaction moved nothing. It reads
the block's receipts for every transaction row it shows, after the row's own check, which
still reads them only when its roles need them. The default list (`roles=tx`) shows a
log topic's rows too (`LIST_ROLES`), so a token received through another's transaction is
listed.

Uploading the site and the ENS contenthash (M8c) came with M9 on 2026-12-06: ENS names a
feed manifest, and each release updates the feed ([mainnet-run.md](mainnet-run.md)).

Ahead of the parts, for the owner's demo (2026-12-05 and 06, at his request):

- **Datasets as segments** ([explorer-live.md](explorer-live.md), *Datasets as segments*):
  `owners.blocks1`, `tx1` and `addr1` may be lists `[{owner, first, last}, …]`, oldest
  first, the newest open. The head and the home page read the newest; a block of an older,
  ended segment is read through that segment's end record (found once per reader); a hash
  is looked up in the newest tx1 first, a candidate below the live blocks1 verified through
  the older one; an address's history runs from the newest addr1 into the older ones. What
  the pages do while an older segment is still being uploaded: *Older segments*, below.
- **Head blocks** (*Head blocks* there): with `owners.head`, the home page shows the newest
  optimistic update the light client verifies and the blocks from it down by parent hash,
  every slot while visible, marked not finalized with the signers; a head block has a
  block page (body and receipts checked against its tip header) and its transactions open
  from it. Without a head within 8 slots the finalized pages are unchanged.
- **Trust anchor in the settings:** the checkpoint in use and its source; another
  `<period>:<root>` for the session or kept in this browser (not under `/bzz/`), a way
  back to the shipped one; the periods whose bootstrap lc1 holds are listed, and another
  period is refused with the reason before the light client tries.
- **Balance** from state1 (`owners.state1`, an address or `{owner, nibble}` for a part,
  or a list of those): the account at the base's block, proved against that block's
  verified header; an address outside the part, or a state not readable yet, is said so.
  A list names bases tried in order for each address: the first that holds the address's
  key and whose origin record the node has (2026-12-14, the owner's request; since 2026-12-22 mainnet's
  config names one whole base and no list).
  Whether the node has a base that is not the last is asked of the node itself, past the
  cache (which keeps what any node served), as the app starts and off the page's path. A
  base not there is left out for 10 minutes, one whose probe failed otherwise for a minute,
  then the node is asked again in the background; the last base is read without asking. A
  base before the last whose read fails hands it on to the next; the failure is shown only
  for an address the next bases do not hold. With more than one base, the balance names
  the key whose base proved it. `Chain.wholeBase()` gives the first whole base the node has,
  for reads that need every account.
- **Versions of another follower** (`state1Versions`, a list of owners, optional): read
  where the base's own follower has no ready record within 8 slots of the head, as nodes
  may hold different followers' versions. If none is that near, the one least far behind is
  read, up to a day; without a head on the node, from the newest finalized block. The
  answer names the owner, and its block and time are to be shown.
- **Batch funding in the settings** (2026-12-08, at the owner's request, the first step of
  [explorer-funding.md](explorer-funding.md); verified from Swarm's postage records when
  the release names them, 2026-12-09, [lc1-postage.md](lc1-postage.md)): for each postage
  batch the config's `funding.batches` lists (`[{dataset, batch}]`; `contract` and `rpc`
  optional, `rpc` https URLs or http on this machine, without credentials), the settings read `lastPrice()`, `currentTotalOutPayment()` and `batches(id)`, all at one block two behind the head, from Swarm's PostageStamp
  contract on Gnosis Chain (`0x45a1…6293`) through a public Gnosis RPC
  (`rpc.gnosischain.com`, then `gnosis-rpc.publicnode.com`) or the visitor's own (Myotis on
  localhost, any https RPC) once the visitor chose one, then at most once in 10 minutes in
  that session; no RPC is contacted unasked (the owner, 2026-12-08, decision 8 of the plan). Per batch: days left at today's price, the worst case if the price
  rises as fast as the oracle allows (+0.080 % a 152-block round), the cost of a day and the
  top-up to 30 days; under 7 days a row is marked for a top-up, under 2 urgent, and an
  expired batch is named apart (a top-up cannot bring it back). The page names the public RPCs
  next to their button (they see the visitor's IP address), and says that the light client
  cannot check these numbers. **Top up from a wallet** (the owner's request the same day):
  a browser wallet found through EIP-6963 or `window.ethereum` (MetaMask, Rabby, Freedom
  Browser) is switched to Gnosis Chain; per batch the reader picks the days to add, and the
  app first checks what the contract would refuse (too little xBZZ, a paused contract, an
  expired batch, a balance under the one-day floor), then sets the allowance to exactly the
  top-up where it falls short, tries `topUp` as an `eth_call` and only then sends it; the
  wallet shows and signs every transaction. No wallet is offered under `/bzz/`, `/v1/bzz/` included (*Shared
  origins* of the plan): a wallet connects an origin, and that one is every Swarm site's of
  the node. Not yet: WalletConnect (a project ID and a
  relay), the banner, the funding record on a feed (the list is in the release's config
  until then), donations spread over several batches.
- **Freedom's connection** (2026-12-06, PR 110, after the read budget stalled the app on
  mainnet): the app reads whether the origin is connected (`swarm_getCapabilities`) and
  paces to that budget; when the budget is spent, and in the settings, a button asks
  Freedom to connect the site (`swarm_requestAccess`). The footer says which budget is in
  force. Still to come: the plan's offer to read a page through the gateway while the
  budget is spent.
- **Fewer reads** (2026-12-07, at the owner's request, ahead of asking Freedom for a larger
  allowance): everything read and verified is kept (`cache.mjs`, below) and reads of one
  address made together share one request, so a page seen before, and the block and
  transaction pages of one block, read nothing again; an address row reads its block's
  receipts only when its claimed roles need them (`EMITTER`, or `TO` of a contract
  creation: `needsReceipts`), so a sender's or recipient's history reads bodies alone. The
  queue counts what Freedom counts (a chunk's payload, nothing for a chunk not found) and
  gives back the rest of what it reserved; the footer says a wait is Freedom's limit per
  site and that the page waits for it, shows what this minute used of it, and, while the
  site is not connected and half a minute's share is used, offers Freedom's Connect for
  the larger budget (the owner's request, same day). Measured on mainnet, read the way Freedom counts:
  in the PR.
- **Phones** (2026-12-09, at the owner's request): below 40rem every table shows each row
  as a card of labelled values, two to a line, the labels copied from its header
  (`labelCells` in `dom.mjs`); the search box takes a line of its own, inputs fit the
  screen at 16 px at least (iOS zooms into a smaller field), field lists stack. Whole
  hashes and addresses, and the funding's batch IDs, get a Copy button where the browser
  has a clipboard. Checked in headless Chromium at 360 to 430 px (no page wider than the
  screen) and the top-up form with a fake wallet; not on an iPhone or with a screen reader.
  With no wallet found, a link opens the explorer in the MetaMask app's browser
  (`link.metamask.io`, on a tap; [explorer-funding.md](explorer-funding.md), *Built*).
- **What ran where** (2026-12-07): the IndexedDB cache is tested over a small IndexedDB fake
  in Node (`explorer/test/cache.test.mjs`), and the read counts were measured in Node with
  the worker's code over a Bee node. A bee-factory build ran in headless Chromium
  (Playwright): a new tab over the kept IndexedDB read nothing for a block or an address
  page seen before. Not run in Freedom yet.

- **Block times** (owner's request, 2026-12-22): a block number has its block's time beside
  it, an age within a day ("5 min ago"), else the date and time in the browser's language and
  time zone, mostly with the exact UTC time in a tooltip. The block page's time and the
  funding proof's give the date and the age together. The time comes from the block's
  verified header, or for the light client's block from its slot (consensus sets a block's
  timestamp to its slot's time; a Gloas header names no number, and the page then says the
  time is the slot's). Ages are kept current while a page is open, but for those of the upload
  progress and the loading steps, which are as of when they were drawn. Two times are not
  verified: the publisher's upload progress, which the page marks, and in the settings the
  time of the newest starting record's slot, which is read from that record; the page does
  not mark it, but sends the reader to a source they trust for the block's root. No read is
  made for a time alone: an address row gets its time with its check, and a number whose
  header the page does not read (the first blocks of the index and of the blocks, an index
  claim not checked) has none.

## Files

| File | What |
|---|---|
| `explorer/index.html`, `style.css` | The page, the release (`<script id="e2s-release">`, which `build.sh` fills in) and the trust config (`<script id="e2s-config">`). The style follows ethswarm.org's design tokens (ethersphere/ethswarm-website, `styles/tokens.css`), with no Swarm logo; the page's colophon says it is an independent project, not made or endorsed by the Swarm Foundation. |
| `explorer/fonts/` | The three fonts `style.css` loads (Vend Sans, Geist, JetBrains Mono: fontsource's variable latin subsets), each with its SIL Open Font License text, which must ship with it. `build.sh` copies both to `v/<version>/fonts/`. `SOURCES.md` names each file's package, version and SHA-256. |
| `explorer/src/main.mjs` | Main thread: routing, rendering, settings, the data-node choice, Freedom's `window.swarm` bridge. |
| `explorer/src/worker.mjs` | The worker: the wasm module, the read queue, every read. The page gets verified values only, but for the upload progress of a page that waits, which it marks as a guess. It also sends the page `activity` events (counts of the chunks read, from the node or this browser, for the loading steps) and `sync` events (where a light client sync starts, and that it ended). |
| `explorer/src/loading.mjs` | The loading steps a reading page shows in place of a bare line: the data node and the verifier on the first load, then the light client and the page's own reads, each with its time, its reads and the newest chunk address. A page that fails keeps the steps it showed, ending at the one that stopped. |
| `explorer/src/routes.mjs` | Parses and builds hash routes (`#/name/<name>` too), classifies the search box. |
| `explorer/src/node.mjs` | Which data node to try, in the plan's order; URL and mixed-content checks. |
| `explorer/src/queue.mjs` | The read queue: 16 in flight, answers capped while they stream, 64 MiB reserved at most, Freedom's per-minute budget (a read reserves its cap and gives back what Freedom did not count). |
| `explorer/src/transport.mjs` | Sources over a Bee API (`/chunks`, `/bytes`) and over Freedom's read methods, both shaped as `lc1.mjs` reads. |
| `explorer/src/freedom.mjs` | Passes the worker's Freedom reads to the main thread, which alone has `window.swarm`; tells whether the origin is connected (`swarm_getCapabilities`) and asks Freedom to connect it (`swarm_requestAccess`), for the larger read budget. |
| `explorer/src/trust.mjs` | The light client: `lc1.mjs`'s `sync` from the stored state or the anchor, at most once per clock epoch, its state stored per chain and lc1 owner and used only if it descends from the anchor in use: the one this release ships, or a checkpoint the user kept in this browser in the settings (an unreadable store means starting from the anchor). While a kept checkpoint's bootstrap is not returned, the shipped anchor runs for that visit as a session one, whose state is not stored. A sync that failed is tried again after a minute (a `Stale` anchor: the next epoch) or on another data node; meanwhile the block verified in an earlier epoch is shown with the reason it is not newer. A superseded sync stops at its next read. A checkpoint accepted from a link (`anchor=`) or set in the settings for this session starts over from it and is never stored. |
| `explorer/src/store.mjs` | IndexedDB on an origin of its own, memory under `/bzz/` (*Shared origins*) or where IndexedDB is refused. |
| `explorer/src/cache.mjs` | What the worker read, kept between the readers and the source: a SOC one of the release's owners signed, a file-tree chunk or a file that checks against its address, never a miss. 100 MB in IndexedDB (a database of its own, least recently used out first) with 24 MB in memory in front; memory alone under `/bzz/`. The readers check every answer again, so a kept one costs no trust (the plan's *Caching in IndexedDB*: one LRU in place of its earlier `headers`, `summaries`, `files`, `index` and `heads` stores, owner's decision, 2026-12-07, PR 113). Reads of one address made together share one request. |
| `explorer/wasm` | A link to `crates/wasm/js`, so the modules import `../wasm/…` in the repository as on the site. |
| `explorer/src/config.mjs` | Checks the trust config's shape. |
| `explorer/src/catalog.mjs` | The catalog's owners in the config (*The catalog*): segments that do not overlap, state1's bases newest first, and when the feed is read again. |
| `explorer/src/funding.mjs` | The settings' batch funding: the config's `funding` list, the worker's verified read of the release's postage records (`provenFunding`, docs/lc1-postage.md) or `eth_call`s of PostageStamp on Gnosis Chain through the RPC the visitor chose, their own or the release's public ones in turn (unverified, and said so), and the days left, worst case, cost a day and top-up per batch. Never signs or sends a transaction. |
| `explorer/src/wallet.mjs` | Topping up a batch from the reader's browser wallet: EIP-6963 or `window.ethereum`, the switch to Gnosis Chain, an exact approval, a dry run, then `topUp`, after checking first what the contract would refuse; the wallet signs every transaction. The provider comes in as an argument, tested with a fake. `metamaskLink` and `isMobile`: the MetaMask app's link, offered on a phone with no wallet. |
| `explorer/src/chain.mjs` | What the block and transaction pages read, over M7b's readers (`crates/wasm/js/blocks1.mjs`, `tx1.mjs` when present): blocks1's trusted block once per epoch (summaries checked again on `StaleSummaries`), the newest headers, a block's header, body and receipts (16 kept, a read in flight shared), across dataset segments; the head blocks above the newest finalized one (tip headers kept by hash); the address page's claims and their checks; an account's balance from state1; ERC-20 balances at the newest version with storage or the base block, and ENS lookups at the base block, run in the browser's EVM (docs/wasm-evm.md), its module loaded on the first one. |
| `explorer/src/rpc.mjs` | A small JSON-RPC subset over the worker's reads, for an app that embeds the worker (*The RPC subset*). The explorer's own pages do not use it. |
| `explorer/src/ens.mjs` | ENS names (*ENS names*): the normalized form of a name typed or linked (ENSIP-15, for ASCII names only), whether a primary name is its own normalized form, and which chains have names (`ensOn`, `ensRefusal`). |
| `explorer/src/tokens.mjs` | The address page's ERC-20 balances (*Token balances*): the fixed token list per chain, the ABI of `balanceOf`, `decimals` and `symbol` (a `string` or a `bytes32`), and the state read an EVM world asks for, through `State1.code()` and `.storage()`, or `.codeAt()` and `.storageAt()` at a version. |
| `explorer/src/format.mjs` | EIP-55 addresses, ETH and gwei amounts, counts, ages; a block's time beside its number (`when`: an age within a day, else its date); role names and the address page's verdicts; which failures are a user checkpoint's own; text from outside shown as data (`shownAsData`, `plain`, `cut`). |
| `explorer/src/keep.mjs` | "Use and keep" in the settings: starts from a checkpoint and keeps it in this browser only once the light client started from it; a refused one is not used, another failure leaves it for the session. At start, `checkKept` removes a kept checkpoint that is broken (past the bound, or a bootstrap that does not match); one whose bootstrap this node did not return stays kept, and the visit goes on from the shipped anchor as a session one (`fallback`, no state stored). Its outside world comes in as arguments, tested with fakes. |
| `explorer/configs/` | Trust configs of test builds (`E2S_CONFIG`). |
| `explorer/src/dom.mjs` | A DOM builder that only ever adds text as text; `labelCells`, a table's header as its cells' labels for the phone layout. |
| `explorer/src/release.mjs` | Tells a release gone from the site (404 or 410 for its own file) from a node that is slow or refuses a request; a timeout signal where `AbortSignal.timeout` is missing. |
| `explorer/src/version.mjs` | The release a page is (its version and commit, from `e2s-release`), shown in the colophon, in the settings and on the error page so that a report names it; a page without one is a development build. |
| `explorer/src/feedback.mjs` | The colophon's "Report a problem on GitHub" link: a new issue on this repository, its title and body (Expected behaviour, Observed behaviour, then a code block with the release, page, data node, anchor, light client, browser and the page's warnings) filled in through the URL when the link is used. The page sends nothing itself; the visitor reads and submits the issue on GitHub. A host is named only where it names no one (the project's ENS name, ethswarm.org, a content address, this machine): a node chosen in the settings or given by `node=`, or a site and its own node on another host, is not, and where any host is not named, neither is any text that may name one (the warnings, error messages). The settings page's text, which shows a connected wallet, is left out too. |
| `explorer/build.sh` | Writes the release into `index.html` (`E2S_VERSION`, and the commit of a clean tree; a version needs a commit). Assembles the site, with `crates/wasm/js` and the module, into one directory: `index.html` at the top, every other file under `v/<version>/`, the version a hash of those files (and, at the old entry `src/main.mjs`, a shim that reloads a page cached from before versioned URLs, whose removal is the owner's call, not before 2027-01-06), so a release's modules never share a URL with another release's (a feed or ENS name serves them without cache headers). An `index.html` kept from an earlier release fails to load its entry and loads itself once more under `?e2s-reload=…`, which `main.mjs` takes off the address again. |

No bundler and no npm packages: the site is the modules as written, loaded with relative
URLs, so every entry point of the plan (*Entry points*) loads them. That is a dozen files or so where
the plan expected one bundle: the page loads them in a few rounds before its first read,
and the manifest must serve `.mjs` as JavaScript. *Proposed in this part; a bundle (one
file, one round) is the alternative, and the owner decides.* bee-js is not used: its
downloads return whole buffers, so the worker reads with `fetch` and caps answers as they
arrive (app plan, *Code layout in the browser*).

A Bee node answers `GET /chunks` for a chunk it does not have with `500` and `read chunk
failed` (Bee 2.8.3), the gateway with `404`; the HTTP source takes both as "not there", as
`Bee::get_chunk_if_any` does.

### What the Freedom source relies on

From Freedom Browser's `docs/swarm-provider-api.md`, read on 2026-12-05 on its default
branch. The reads have run in Freedom Browser, on mainnet, on 2026-12-06 (where the
smaller read budget stalled the app). Only a fake provider tests so far the
`swarm_getCapabilities` check, the `swarm_requestAccess` prompt and the move to the
larger budget. `explorer/test/app.test.mjs` covers how answers to both are read; the
flow in the page (button, prompt, move to the larger budget) was checked once by hand
with a fake `window.swarm` for PR 110, whose description says what it showed.

- `window.swarm.request({method, params})`; `window.swarm.isFreedomBrowser === true`.
- `swarm_readSingleOwnerChunk {address}` (the SOC address, 64 hex digits) →
  `{data, encoding: 'base64', span, reference, owner, identifier, signature}`, the
  signature checked by Freedom (and again here).
- `swarm_readChunk {reference}` → `{data, encoding: 'base64', span}`; `span` a number, or a
  BigInt above 2^53.
- `swarm_readData {reference}` → `{data, encoding: 'base64'}`, the whole file. Not in
  Freedom on iOS, which answers `4200` "Method not supported" (`SwarmRouter.handle`,
  freedom-browser-ios at `155e3c6`, read on 2026-12-11; refused before the budget counts
  the read): the source then joins every file of more than one chunk from `swarm_readChunk`
  reads, at most 16 of one join out at once, the tree's shape checked against the root's
  span; a file over the window's whole byte budget is joined the same way on any Freedom.
  On iOS the *request* budget then binds before the bytes: 120 requests of up to 4 KiB is
  480 KiB a minute unconnected, and a first sync (13 updates and a bootstrap of 8 chunks
  each, and their records) is about 126 requests, more than one unconnected window, where
  it is 28 with `swarm_readData`. iOS's budget has the desktop's figures and counting
  (`SwarmReadBudget.swift`, same commit). This path has run on no device yet: only a fake
  provider (`explorer/test/app.test.mjs`) and the blocks1 fixture's chunk trees
  (`explorer/test/join.test.mjs`) test it.
- Errors carry `code` and `data.reason`: `chunk_not_found`, `chunk_type_mismatch` (asked
  for a SOC, got a content-addressed chunk, or the other way), `rate_limited`,
  `data_too_large`; `4900` when the node is not available or Identity & Wallet is off;
  `4200` for a method this Freedom does not offer;
  `4100` ("Origin not permitted") on Android for a page neither `https` nor `http` on loopback.
- The budget: 120 requests and 512 KiB per fixed 60 s window from the origin's first read,
  600 and 5 MiB once connected (`READ_BUDGETS` in `src/main/swarm/swarm-provider-ipc.js`,
  read on 2026-12-06). Each read counts one request; `swarm_readChunk` and
  `swarm_readSingleOwnerChunk` count the payload's bytes once read (none for a chunk not
  found), `swarm_readData` the file's size, its root chunk first (`consumePermissionFreeReadBudget`,
  `handleReadChunk`, `handleReadData`, same file, read on 2026-12-07): the queue gives back
  what it reserved beyond that.
- `swarm_getCapabilities {}` → `{canPublish, reason, …}`, no prompt: an unconnected origin
  gets `reason: 'not-connected'`, named before any node state; a connected one `null` or a
  node state, `node-stopped`, `node-not-ready`, `ultra-light-mode` or `no-usable-stamps`
  (`handleGetCapabilities` and `checkSwarmPreFlight`, same file, read on 2026-12-06 and in
  its June 2026 version). The app takes only those as connected; any other answer, or none
  within 3 s, is unknown: the smaller budget, the button kept, and asked again on a wait.
- `swarm_requestAccess {}` → `{connected: true, origin, capabilities}` once the user
  approves Freedom's prompt (once per origin); rejected with `4001` on a decline
  (`handleRequestAccess` in `src/renderer/lib/swarm-provider.js`, read on 2026-12-06).

A rate-limited read waits in the queue for the next window, up to three times; a read ends
after 300 s (the shim's own limit for `swarm_readData`). A chunk read tries the SOC method
first; a reader that wants a content-addressed chunk can say so (`chunk(address, 'cac')`)
and spend one request instead of two. When Freedom's node refuses reads (`4900`, or
`4100` for this page's origin), the app moves to the next node once and says why in the
footer. A Freedom without a chunk read method (`4200` on `swarm_readChunk` or
`swarm_readSingleOwnerChunk`) is treated the same; the start's *Data node* step names the
node moved to as well. A node chosen in the settings or accepted from a link is used only once it answers
`GET /health`, asked from the main thread, where Chrome shows its Local Network Access
prompt.

## The catalog

A config with `catalog`, the owner of a catalog feed ([catalog-feed.md](catalog-feed.md)),
takes the datasets' owners from that feed; those under `owners` are then the shipped copy. No
shipped config names one yet, and without it nothing is read.

The worker starts with the catalog this browser kept, or the shipped owners, and reads the
feed beside the pages, which never wait for it: at start when the last read is a day old,
then daily, and when a page's records are missing, at most once an hour. If it names other
owners, the readers start over on them (the light client only if lc1's owner changed, from
the anchor in use) and the page is drawn again. A dataset the catalog has no readable
entry for, or a `live` one that needs a newer release and no `retiring` one to stand in,
keeps its shipped owner. A `retiring` entry past its `paidUntil` is not used. lc1's entry
is the one that reaches back to the release's anchor, whichever checkpoint is in use: the
settings look for checkpoints under one lc1 owner. A new lc1 that starts later therefore
needs a release with a later anchor. Of blocks1, only `ended` entries make older segments:
they are read from the end record, which the others lack. The settings say which update is
in use, why the last read failed, and which datasets need a newer release.

**The anchor is never taken from it**: whoever holds the feed's key could then forge the
chain (catalog-feed.md, *Trust*).

## Older segments

How `Chain` reads the segments below the newest one, for the explorer's pages and for the
RPC subset alike, while their upload is not finished or the node has only a part of them:

- **An older blocks1 segment without an end record** is read under the newest segment's
  trusted block: a closed period verifies through its period record and the summaries, as
  always. That block is taken again when the light client enters a new period, or, if the
  newest segment's trusted block was behind the light client, in the next epoch.
- **An older addr1 segment that the node did not return** ends the history there:
  `addressEntries` names its blocks in `unread`, and the address page says so. It may be on
  another node, or come with another try.
- **An older index that covers a part of its segment** is used as far as it goes.
  `addressEntries` names in `gaps` the blocks among the segments that no index covers, and
  the address page names them too. Whether it covers more by now is asked once per
  light-client epoch, beside the reads and not in front of them: an address page may show
  the older state once, while `logs` waits for the answer when its range has blocks the
  index did not cover, and a lookup by hash when it did not find the transaction
  without it.
- **`historyReach()`** asks the node how far each segment goes, as a hint for the page: an
  older index's `last` is the newest block it covers. The reads after it go at least that far.

## The RPC subset

An app that speaks Ethereum's JSON-RPC (a wallet) can run this worker in an RPC's place:
the worker's op `rpc({method, params})` answers `{result}` or `{error: {code, message,
data}}` (`explorer/src/rpc.mjs`), and its op `baseBlock()` names the block it answers at.
Nothing in it asks an RPC node.

- **One block.** Every state read answers at state1's base block, which is `latest`,
  `finalized` and `safe` here and what `eth_blockNumber` gives: a nonce, an owner list and a
  balance read together are of one state. It is the base's age old, so an app must show the
  block and must not sign or send on it unawares. Another block's state, `pending` and
  `earliest` are errors. It needs a whole base (`Chain.wholeBase`); blocks and logs whose
  blocks are named by number, and transactions, need none.
- **Or one newer block.** `stateBlock({probes})` settles that block before the first read: the
  newest version with contract storage that the address index covers and that is final
  (`Chain.newestState`), or the base, and why. A state read of it that fails is an error,
  never the base's value. Settled again, it moves to a newer block or stays where it was
  (`kept` says why); without `probes` it goes to the base. A version costs a reader many more records than the base (about 100
  for an account on 2026-12-25), so `baseCall` still runs a call at the base.
- **Methods.** `eth_chainId`, `eth_blockNumber`, `eth_call`, `eth_getBalance`,
  `eth_getTransactionCount`, `eth_getCode`, `eth_getStorageAt`, `eth_getBlockByNumber` (hashes
  only), `eth_getTransactionByHash` (without the
  signatures; an authorization names its `authority`), `eth_getTransactionReceipt`
  (without the bloom) and `eth_getLogs` (one contract). Any other is `-32601`.
- **Errors, never guesses.** State or a record not on the node, a node without a whole base,
  a transaction not found (tx1 covers a window, so `null` would claim too much) and logs from
  before the history starts or from blocks no address index covers (`data.firstBlock`: the
  first block after them) are `-32001`; a request past its read limit
  `-32005`; a call field the module cannot honour (a value, a gas limit below its 30,000,000,
  an override) `-32602`. A revert is code 3 with its output.
- **State that is still current.** The op `newestAccount({address})` gives the account at the
  newest block the node has a version for, and `unchanged`: its storage root and code hash
  are those at block `since`, the state's block (the base's, or the one `stateBlock` settled
  on, where `baseCall` is not covered). Then every slot of that one contract read there is
  proved for the newer block too. Other contracts it uses (tokens, a proxy's implementation) are not covered.
- **Logs after the state's block.** `latest` is the state's block for logs too, but a filter
  may name later blocks, up to the one the op `newestLogBlock()` gives: the newest that is
  verified and that addr1 covers. An app that shows them must say that they are newer than
  the state beside them.
- **An address's history, page by page.** The op `addressEntries` names the places,
  and `txAt({number, index})` gives the transaction at one of them (`index` is the entry's `slot` less
  one) with its receipt. Its block's files are read at once and checked whole, but only that
  transaction's sender is recovered, which is most of the cost of a body.
- **Older segments while they are uploaded** (*Older segments*, above). A page of a history
  must say what `gaps` and `unread` of `addressEntries` name.
- **Logs** are found through addr1 (`EMITTER`) and taken from verified receipts. A log cannot
  be forged, but one would be missing if addr1 left its block out: that no block is left out
  is its publisher's word, not proved.

## Building and running

```bash
cargo build --locked -p ethswarm-wasm --target wasm32-unknown-unknown --profile wasm
cargo build --locked -p ethswarm-evm --target wasm32-unknown-unknown --profile wasm
explorer/build.sh                       # into target/explorer
python3 -m http.server -d target/explorer 8080
node --test explorer/test/*.test.mjs    # trust, join and tokens.test.mjs need the modules (E2S_WASM, E2S_EVM_WASM name others)
```

Open `http://localhost:8080/`. Until lc1 is published the config names no lc1 owner and
the home page says so; `explorer/test/trust.test.mjs`'s fixture (mainnet's lc1 objects
signed by a test key) is what the light client is tested on. `file:` does not work: browsers refuse module workers
there. CI's *Wasm module* job runs the tests and the build script.

### A test build on bee-factory

`explorer/configs/bee-factory.json` is the trust config of the five days loaded into the
local bee-factory (blocks 26,526,205 to 26,562,204, loaded by `scripts/bee-factory-week.sh` from the bee-factory load work, not on this branch yet): one test
key owns every dataset, the anchor is period 1929's (the publisher writes no bootstrap for the window's first periods; blocks1 is reached through its end record), and `node` names the bee-factory queen,
which the app reads from before the gateway. Change `node` to where the queen answers.
The anchor ages out: from period 1943 (about 2026-12-21) the light client refuses period
1929's as `Stale`. To refresh it, put the period and root of a newer `bootstrap:<period>`
the load published into `anchor`.

```bash
E2S_CONFIG=explorer/configs/bee-factory.json explorer/build.sh target/explorer-bf
python3 -m http.server -d target/explorer-bf 8080
```

The home page lists the newest blocks of the window (it has ended, so the newest is its
last block); a block number opens the block with its transactions.

### While blocks1 is not there yet

When blocks1 holds nothing the light client reaches (an upload or a follower still
catching up, or an ended window whose end record is not written yet), the home page says
how far the publisher has got, from what the node already holds, with no change to the
publisher (the owner's request, 2026-12-05): `Blocks1.published` bisects for the newest
header record between the window's first block and the light client's block, about 16
reads, assuming records are put in block order (the follower and an export's upload both
do). The page checks again every minute, from the last answer up; between two checks the
rate gives an estimate of when blocks1 reaches the light client's block ("At the 252
blocks a minute seen since this page started watching, it gets there in about 60 min").
When the number stands still the page says since when, and that an ended window waits for
its end record. While blocks1 lags, its head is searched once per epoch and the minute's
checks in between read only header records (checks less than 20 s apart share one); once
the check shows it at the light client's block, or after a miss it does not explain, the
head is searched again within a minute. When the end record is there but the light client
has not finalized past its period, the page says when it will: about two epochs into the
next period (the clock and the period the end record names). While blocks1 lags this way (no end
record, and the check shows it below the light client's block), the page says "blocks1 holds
no block the light client can verify yet: none of the light client's current sync committee
period, and no end record": the head search reads finality records of the light client's
current period only, so a blocks1 that stopped in an earlier period verifies again once it
gets into this one (or once its end record is there). The head section is shown above that
all the same, walked down by parent hash from the signed head with no finalized block to
link to, and its block and transaction pages work for blocks above what blocks1 has
published (for any block the head reaches when the last upload check failed; where the head
does not reach or cannot be read, the lag is the reason); its 12 s refresh makes no upload check of its own (2026-12-12, after the nuc's
Erigon fell a period behind). Each record read is the
owner's SOC for the block asked for, but its header is not checked against the chain, so
the page labels it as a guess.
