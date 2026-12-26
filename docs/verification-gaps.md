# What the explorer verifies, and what it cannot

Status: describes the explorer as of 2026-12-10. The app's
page `#/verification` is a shorter, readable version of this note; this note is the
source, and a change to what the app verifies changes both.

Every value the explorer shows as a fact (a header, a transaction, a receipt, a log, an
account or a balance proven from state) is checked in the browser against a hash chain
that ends at a sync-committee signature the light client accepted. That says the value
is **right**. It does not say that the explorer was shown **everything**, or the
**newest** thing, or that the code doing the checking is the code you meant to run. This
note lists those gaps, dataset by dataset, and the ways they could be closed.

## Starting trust and availability

- **The release.** The page's code, the wasm verifier, the anchor checkpoint and the
  datasets' owner keys come with the release, which ENS names by its contenthash
  ([explorer-app.md](explorer-app.md)). Read through a public gateway (eth.limo), the
  gateway could serve other code; a local Bee node or Freedom Browser checks the content
  address of what it serves. Everything below assumes the release is the one you meant.
- **The clock.** The device's clock picks the current slot and sync-committee period
  (`clock` in `crates/wasm/js/lc1.mjs`), and the same clock measures the anchor's age and
  that of a light-client state kept in the browser against the weak-subjectivity bound
  (`sync()` in that file); for Gnosis it also picks the postage proofs' interval. A clock
  that is ahead only makes the light client wait or refuse. One that is behind by some
  time shows an older finalized block and older funding figures as the newest, with ages
  shown shorter than they are, and widens the bound by that time, on Ethereum's light
  client as on Gnosis's: an anchor or kept state that old passes as fresh, trusting old
  sync committees as *Old committees* below does for Gnosis by design.
- **Availability.** Swarm keeps data only while its postage batches are paid. A publisher
  can stop, or withhold its newest records. The explorer then shows less, never something
  wrong, and says so: "the publisher is behind, or finality has stalled".
- **The upload progress.** While blocks1 has not reached the light client's block, the
  home page shows how far it is published, the rate and when it gets there. That is read
  from the publisher's signed records, not checked against the chain, and marked as a
  guess (`#progress` in `explorer/src/chain.mjs`).

## Light client (lc1)

Verified: every sync-committee record is a BLS signature, chained from the anchor
([lc1.md](lc1.md)).

Not provable: whether a newer record exists and was withheld, or whether finality has
really stalled. Both look the same: no new record.

## Head blocks

Verified: a head block is signed by the sync committee; the page shows how many of the
512 members signed.

Not final: a reorg can still replace it, and the page says so.

## Blocks (blocks1)

Verified: headers, bodies and receipts, in full ([blocks1.md](blocks1.md)). Within a
verified block nothing can be left out or changed: the transactions and receipts rebuild
the header's roots.

Not covered:
- Blocks before Capella cannot be verified yet. The anchor kinds for the Merge to Capella
  and for blocks before the Merge are specified, not built (*Older eras* in blocks1.md).
  The explorer shows blocks only from where its blocks1 data starts.
- Internal calls (traces) are not in the data at all.

## Transaction search (tx1)

Verified: a hit. The index names a block and a position; the block and the receipt are
then checked like any other ([tx-index.md](tx-index.md)).

Not provable: **"not found"**. The index's publisher could leave a hash out, and the page
says that the index cannot prove a transaction absent. The index also reaches only the
light client's finalized block, so a transaction in a head block is found only from a link
that names its block and position.

Possible fixes: check a slice's transaction count against the verified blocks it covers;
compare a second, independent importer; a public commitment to each slice; zero-knowledge
validity proofs ([completeness-proofs.md](completeness-proofs.md)).

## Address history (addr1)

Verified: each listed entry's `FROM`, `TO`, `EMITTER`, `AUTH` and `BLOCK` roles, against
its transaction, receipt or header ([address-index.md](address-index.md)). Not checked
yet: the `TOPIC` (log topic) and `WORD` (word in data) roles, which addr1's `verify`
(part 4b, not built) is to check; the row says "not checked" (`detectRoles` in
`explorer/src/chain.mjs`). Never checkable: `TRACE` entries (internal calls), which rest
on the importer's word and are marked so. An entry whose only roles are unchecked ones
rests on the importer as a trace entry does. An entry of the finalized index
newer than the verified block, or older than the explorer's blocks, stays marked as the index's claim. Like tx1, the index
reaches only the finalized block. Where the release's config says `addrTip`, the blocks past it
come from addr1's tip index, which is under the head publisher's key (on mainnet the importer's too), without
`TRACE`, `EMITTER` and `WORD`; its entries are checked the same way, against blocks reached by
parent hash from the head the sync committee signed, up to 256 blocks below it.

Not provable:
- **Completeness**: an appearance the importer left out.
- **A dropped role bit**: a check confirms the roles an entry claims, not that it claims
  all of them. An entry that lost its `FROM`, `TO` or `AUTH` bit shows fewer roles, and
  one left with none of them is hidden from "Only transactions", the default view
  (`TX_ROLES` in `explorer/src/format.mjs`), though it still shows under "Every
  appearance".
- **One view**: different readers could be served different lists.

Possible fixes, from [completeness-proofs.md](completeness-proofs.md): a Merkle path per
bucket plus a daily on-chain commitment (one view for everyone); fraud proofs (an omission
costs the importer); zero-knowledge validity proofs (complete for every role except
`TRACE`); a second importer. Nothing before the index's first block is claimed.

## Log index (logs1)

Not in the app yet ([log-index.md](log-index.md) is a design). When it is: every hit is
verified against the block's `receiptsRoot`. The index alone cannot prove a log absent;
the headers' blooms can, but only by reading in full every block whose bloom lets the key
through, and at today's tip a missing key passes the bloom in about 40 % of blocks
(*Completeness and absence* in log-index.md), so a proven absence over a long range is costly.

## State (state1)

Verified: an account, and an account's absence, against the block's state root
([state1.md](state1.md)). Unlike the indexes, an absence is proven here too: a proof
that the key is not in the trie.

Not always current: an ETH balance is read at the newest block whose version the follower
has stored ([state1-versions.md](state1-versions.md)), a few blocks behind the head while it
keeps up; with no version within 8 slots of the head it is read at the base block, which does
not follow the chain. The page names the block. Whether a newer version was withheld is not
provable: an older one is shown, labelled with its block.

Token balances are read the same way where the follower publishes storage with its versions
([state1-storage.md](state1-storage.md)), and at the base block otherwise, one token of a
list included; the page says which. ENS records are read at the base block only, and the page names it.

Token balances (mainnet's release reads a whole base with storage since 2026-12-22): every account, slot and
code a token's call reads is proved against the state root of the block shown for it, and the balance
is what the EVM shipped with the release computes from them ([wasm-evm.md](wasm-evm.md)).
Not proved: that the token list is complete for an address (the release ships the list),
and the symbol and decimals, which are what the contract says of itself. A pasted
token's symbol is shown as the contract's word.

## Postage funding (settings)

This part applies to a release whose config has a `funding` section; the app shows it only
then. The mainnet config has none since 2026-12-21.

Verified: the batches' balances and the storage price, proven from Gnosis Chain by its
light client and storage proofs, hourly ([lc1-postage.md](lc1-postage.md)).

Not provable:
- **Fill** (how full a batch is): the publisher's Bee node's report, signed but not
  provable, since it is not on chain at all. The settings mark it "reported, not proven".
- **Which batches are listed**: the release's and publisher's choice.
- **Old committees**: the Gnosis light client accepts anchors up to about 64 days old
  instead of the weak-subjectivity bound of about 34 hours, trusting that old
  sync committees do not collude with the publisher (*Anchor age* in
  lc1-postage.md).
- Funding read through an RPC you choose (your own, or the release's public RPCs) is
  not verified, and is marked so.
- The publisher's node wallet: its balance, shown beside a verified table, is read
  through the wallet you connected, as is your own balance in the wallet line. Neither is
  verified, and neither is marked.
