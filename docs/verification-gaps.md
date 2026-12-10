# What the explorer verifies, and what it cannot

Status: describes the explorer on `feature/explorer-week` as of 2026-12-10. The app's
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
  (`clock` in `crates/wasm/js/lc1.mjs`). A clock that is far off makes the light client wait for, or
  reject, records it should take; it cannot make a wrong value verify.
- **Availability.** Swarm keeps data only while its postage batches are paid. A publisher
  can stop, or withhold its newest records. The explorer then shows less, never something
  wrong, and says so: "the publisher is behind, or finality has stalled".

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

Verified: each listed entry, against its transaction, receipt or header
([address-index.md](address-index.md)), except `TRACE` entries (internal calls), which
rest on the importer's word and are marked so. An entry newer than the verified block, or
older than the explorer's blocks, stays marked as the index's claim. Like tx1, the index
reaches only the finalized block.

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
(*Measured* in log-index.md), so a proven absence over a long range is costly.

## State (state1)

Verified: an account, and an account's absence, against the block's state root
([state1.md](state1.md)). Unlike the indexes, an absence is proven here too: a proof
that the key is not in the trie.

Not provable: whether a newer version of the state was withheld. An older one is then
shown, labelled with its block.

Not covered yet: the explorer reads one sixteenth of the accounts at the base block (one
first nibble of the key); an address outside it is said to be outside, not absent. Storage
slots and contract code are not published yet ([state-on-swarm.md](state-on-swarm.md)).

## Postage funding (settings)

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
- Funding read from an RPC you configure is not verified, and is marked so.
