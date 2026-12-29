# Bad blocks: a catalogue that fails verification

Real data almost never fails verification, so the explorer's error pages are hard to see by
hand. `ethswarm bad-blocks` writes a small blocks1 catalogue to a test node in which nearly
every block is spoiled in one way, one per check the explorer makes on a block page, with a good
block to compare. It replaces nothing: the [tamper demo](tamper-demo.md) stays the
example for the light client and the address index.

**Test nodes only.** The command refuses a node that does not report chain 1337 in
`GET /wallet` (Wasp, bee-factory). Its records are signed by keys derived from the one given, so
they cannot replace a real dataset's.

## Making it

The node must hold an honest blocks1 (`--source`, its owner) with the period record of
`--period` and of the two periods before it, and the files of the last blocks of each. Take a
period whose blocks lie below the ones to be browsed as usual: the explorer shows real blocks
only above the catalogue.

```bash
export ETH2SWARM_KEY=0x…   # a test key, used for nothing else
ethswarm --bee <wasp> bad-blocks --source <honest blocks1 owner> --period <p> \
  --config explorer/configs/mainnet.json --out bad/
E2S_CONFIG=bad/config.json explorer/build.sh bad/site
cp bad/cases.html bad/site/
ethswarm --bee <wasp> site-publish bad/site --batch <batch>
```

Then open `<wasp>/bzz/<reference>/cases.html`: a table that links every case and says what the
explorer should show. `cases.json` is the same for a script. The rest of the
config is the one given: the light client, the head and the indexes stay the real ones, so the
node must hold those too, and the build ages with its anchor like any other (docs/lc1.md).
Blocks between the catalogue and the config's own first block are in no dataset: the good
block's "next" link says "Outside this explorer's window" unless that block follows it directly.

There is no catalog feed: the config names the segments itself, and one with a feed would put
the real owners back. A new period needs a new build.

**A second run** with the same key, source and period writes the same bytes again, so a stopped run is
completed by running it again. The keys depend on all three and on `SET` in
`src/bad_blocks/mod.rs`, which goes up whenever a case's bytes change, so another period gets a catalogue of its own and no record is ever written
twice with different content. A run that finds one of its records with other content stops. Only Wasp
makes that certain: bee-factory's Bee answers for a record it cannot reach as for one that does not exist.

After the upload the command reads every case back with the tool's own reader and fails unless
each one ends as it should. That reader shares its checks with the browser's module, but takes the
source's own proofs at their word: only the explorer's light client shows that the source is the
real chain. With another one the good block fails there too.

## The cases

Three datasets, each under a key of its own. Two hold the last two blocks of a period, for a
fault of the dataset itself; the third holds one case per block at the end of `--period`, the good
block last. A block a case cannot use (an empty one, say) is copied as it is.

| Case | What is wrong | What refuses it |
|---|---|---|
| `origin-hash` | the origin record's hash of the first block | **nothing**, see below |
| `end-hash` | the end record's hash of the last block | the end record's check |
| `outside-period` | the period record starts one block later | the period record's range |
| `wrong-block` | the header says another block number | the record's number |
| `record-cut` | the header record is cut short | the record's decoder |
| `anchor-kind` | the record names a kind of proof not supported | the record's decoder |
| `timestamp` | one second late | the slot boundary |
| `header-field` | another fee recipient | the execution branch |
| `proof-empty`, `proof-wrong`, `proof-padding` | the block's entry in the period proofs | the entry's checks |
| `tx-value`, `ommer`, `withdrawal` | the body | the header's roots |
| `body-tail`, `body-count` | the body file | the body's decoder |
| `zstd-cut`, `zstd-longer`, `zstd-shorter` | the compressed body or its length | the unpacking |
| `receipt-status` | a receipt | the receipts root |
| `receipts-cut`, `receipts-count` | the receipts file | the receipts' decoder |
| `header-missing`, `body-missing`, `receipts-missing` | never uploaded | not a failed check: "not published" |
| `control` | nothing | |

**Accepted without an error:** no reader compares the origin record's `first_block_hash` with
anything. That lets no false block through, since every block is proven on its own, but the
field says nothing a reader may rely on.

**Seen in the explorer** on 2026-12-29: all 26 cases, made from real blocks of period 1870 on a
separate Wasp and opened in Chromium, ended as `cases.html` says.

## Not covered

- **What a node must get wrong itself:** chunk bytes that do not match their address, a wrong
  signature or signer (Wasp refuses to store either), time-outs, server errors. They need a
  fault mode in Wasp.
- **Blocks of a period still open,** which are verified by walking parent hashes through group
  records, and head blocks: a copy of them is out of date within about a day. `src/blocks1/read.rs` and
  `crates/wasm/js/test/blocks1.test.mjs` test those checks.
- **The other datasets:** the light client, tx1, addr1, state1.
- **Checks no stored data can reach**, because an earlier one refuses it: the logs bloom (the
  receipts root covers the same receipts) and a transaction without a sender.
