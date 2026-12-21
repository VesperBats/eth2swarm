# Explorer: postage batch funding and top-ups

Status: **first steps built** (2026-12-08, PR 118): the funding display in the settings
and a top-up from the visitor's wallet; verified from Swarm (2026-12-09, PR 121) when a
release names postage proofs. The rest is a design, not decided. Written from the
design doc *Explorer: postage funding display and BZZ donations* (2026-12-08, owner's
project thread), which holds the full research; this file keeps what the code relies on,
the decisions and the steps still to come.

## The contract

PostageStamp on Gnosis Chain (chain 100), `0x45a1502382541Cd610CC9068e88727426b696293`,
the address Bee 2.x uses (go-storage-incentives-abi v0.9.4). Its token is xBZZ,
`0xdBF3Ea6F5beE45c02255B2c26a16F300502F68da` (16 decimals), which the app reads from the
contract's `bzzToken()`. Checked on the live contract on 2026-12-08:

- `topUp(batchId, perChunk)` has no owner check: anyone can top up any batch, paying
  `perChunk × 2^depth` from their own account by `transferFrom`, so the caller approves
  first. Growing a batch (`increaseDepth`) is owner-only.
- An expired batch cannot be topped up. After a top-up a batch must hold at least
  `minimumValidityBlocks` (17,280, one day) at `lastPrice()` per chunk.
- `remainingBalance(id)` = `normalisedBalance` − `currentTotalOutPayment()`, 0 once that
  is not above it (the app reads `batches(id)` and the total at one block, two behind the
  head; both figures agreed live). On a node of the visitor's own, an RPC error on that
  round (a light client that refuses the block, say) has it asked again at `latest`, where
  the figures may come from blocks a few apart and no block is named. An expired batch
  the contract removed has owner 0.
- Time left = remaining / `lastPrice()` blocks of 5 s. The price oracle moves the price
  once per 152-block round by at most +0.080 % (about +9.5 % a day): the app's worst case.

The numbers come, verified, from the hourly postage records of a Gnosis light client on
Swarm ([lc1-postage.md](lc1-postage.md)) when the release names one (`funding.proof`): read
as soon as the settings open, like any other page, and checked in the worker. Otherwise, or
when the visitor asks for newer figures, from the visitor's own Gnosis RPC or a public one
(`rpc.gnosischain.com`, then `gnosis-rpc.publicnode.com`, both allow CORS), marked not
verified.

## Built

- **Display** (`explorer/src/funding.mjs`, the settings): per batch the config's
  `funding.batches` lists, days left, worst case, cost a day and the top-up to 30 days;
  amber under 7 days, red under 2, expired named apart. With `funding.proof` in the
  release, read from Swarm's postage records as soon as the settings open, and verified
  (docs/lc1-postage.md). Otherwise, or for newer figures, read only once the visitor chose
  an RPC: their own (Myotis on localhost, any https RPC) or the release's public ones.
- **The current batches** (2026-12-12, the owner's request): with `funding.proof`, the
  table shows the publisher's batch-list record (docs/lc1-postage.md, *Batch lists*), which
  the Gnosis writer renews every hour from a list file it re-reads, so a new or replaced
  batch shows without a release; the release's `funding.batches` is the fallback, and the
  page says which list it shows. The list is signed, not proven; the balances stay proven.
  A rolling batch (marked in the list) is shown with "rolling, renewed by the publisher" and
  offers no top-up. The list picks the top-up targets, so its key, `funding.proof.owner`, is
  assumed to be one of the release's own `owners` (it was on mainnet, until the mainnet release
  dropped its `funding` section on 2026-12-21); when it is not, the
  page names that key.
- **Fill** (2026-12-10, the owner's request): per batch its fullest bucket, "49 of 64",
  flagged nearly full from 70 % of that bucket (where the operator's scripts warn) and full
  where this project's streaming publishers (`follow`, `head`) stop stamping at the default
  `--max-fill` (they keep a tenth, at least 16 chunks, of a bucket free: `FillCheck`,
  src/sink.rs; `state1-upload` and `addr import` have no such check), with a line saying that
  an immutable batch then takes no more uploads, that the owner can grow it (`increaseDepth`,
  which PostageStamp allows on an immutable batch too) or name a new one, and that a top-up
  does not help.
  Never a percentage: uploads stop when any one bucket is full. From the publisher's fill
  record on Swarm, one a postage interval (an hour by default) (docs/lc1-postage.md, *Fill records*), read with the funding and
  shown as reported, not proven: no contract holds it. Only with `funding.proof`.
- **Top-up** (`explorer/src/wallet.mjs`): a browser wallet through EIP-6963 or
  `window.ethereum` (MetaMask, Rabby, Freedom Browser), switched to Gnosis Chain. Before
  anything is signed the app checks the account's xBZZ, a paused contract, an expired batch
  and the one-day floor; then it sets the allowance to exactly the top-up where it falls
  short, tries `topUp` as an `eth_call` and sends it. The wallet shows and signs each
  transaction; the app holds no key and no funds. Not offered on a shared origin (under
  `/bzz/` on a node or gateway): a wallet connects an origin, and there it would be
  connected to every Swarm site of that node. On the app's own origin a connected wallet
  raises what "the code is as trusted as whoever serves it" (the plan, *Entry points*) can
  cost: the wallet stays connected after the visit, so whatever that origin serves next
  (the gateway, or whoever can update the webapp feed) can read the account without a
  prompt and put any transaction before the reader as a site the wallet already lists. The
  wallet's confirmation screen is then the only check, as for every dapp front end; the
  page suggests disconnecting after a top-up. Not tested with a real wallet on chain yet,
  nor in Freedom Browser: the first real top-up is the owner's to make
  (`.claude/agent/postage.md`, rule 3), never a session's.
- **The node wallet of the rolling batches** (`funding.wallet`, docs/rolling-batches.md,
  *Funding the wallet*): its xBZZ and xDAI, the days it lasts, and a plain xBZZ transfer to
  it from the visitor's wallet, with the same wallet code and the same limits as the
  top-up. The page says what happens to it: it goes to the publisher's node wallet, a hot
  key on the publisher's machine that pays whatever that node buys, the rolling batches
  among it; nothing sets it aside for them.
- **Phones** (2026-12-09, the owner's report): a phone's Chrome, Firefox or Safari has no
  wallet extension; a mobile wallet answers only inside its own app's browser. With no
  wallet found the page says so and links `https://link.metamask.io/dapp/<host><path>`,
  MetaMask's deeplink into its in-app browser (`metamaskLink`; only over https, without
  the route, followed only on a tap). On a phone or tablet (`isMobile`: client hints, the
  user agent, an iPad's touch points) that advice comes first; elsewhere, a tablet asking
  for the desktop site included, after the desktop one. In Freedom Browser with no wallet
  provider the page names Freedom's own setting instead (its origin is no address for
  another app). Tried in an
  emulated Pixel 7 only, not on a real phone. WalletConnect, for Punicus and other wallet
  apps, waits for the owner's decisions (relay, project ID, where reads go).

## Decisions

Taken by the owner: the display, "first in the settings", and the top-up from a wallet
(2026-12-08, project thread).

Also by the owner, 2026-12-08: no RPC is contacted unasked, and the visitor can use their
own Gnosis RPC (Myotis on localhost, for example).

Also by the owner, 2026-12-09 (project thread): "Allow funding of the wallet that funds
the rolling updates as well": the transfer to the node wallet above, a donation to an
address the owner keeps on the publisher's node, not the Safe of open item 2, which stays
open.

Also by the owner, 2026-12-08 (plan, decision 8): the batch list stays in the release's
config for now, with no funding feed; a new or replaced batch needs a release (today an
update of the webapp's feed, `docs/mainnet-run.md`). To be revisited if that causes
trouble. Revisited on 2026-12-12, when it did (the page offered a top-up of a replaced
batch): the owner asked for the list to follow batch changes, rolling batches included;
built as a signed batch-list record beside the hourly postage proofs (*Built*, *The
current batches*).

Open from the design doc:

1. WalletConnect: needs a project ID (Reown) and a library loaded from outside the app,
   which has no dependency today.
2. A donation address (a Safe) for those without xBZZ on Gnosis, and who signs for it.
3. An escrow contract that collects for a future dataset and buys its batch when the goal
   is reached; it would buy a batch without the owner, which `postage.md` does not cover.
4. Approving such a batch's predicted ID ahead of time, so its upload starts by itself.
5. Growing datasets by `increaseDepth`, so that donations to a batch carry along.

## Steps still to come

- A banner above the search box ("Data funded until …"), once the read is decided for it.
- Donations spread over several batches (the one that runs out first, first).
- The BZZ price in USD from Uniswap v3 on Ethereum (never CoinGecko), later proven against
  the light client's header.
- WalletConnect, the donation address and its QR code, if decided.
