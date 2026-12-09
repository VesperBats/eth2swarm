# State for the one-week explorer: options (sizing)

Status: **options for owner decision 3 of [explorer-follower-plan.md](explorer-follower-plan.md),
nothing built** (2026-12-04). Figures are *measured* where marked, on mainnet; the rest are
estimates derived from them. Hours are the owner's time to understand, steer and review
the code, as in the plan; the code itself is mostly generated.

The explorer's address page needs a verified balance and nonce, and shows whether the
address holds code. The plan gets it
from state1 ([state-on-swarm.md](state-on-swarm.md), issue #52): a filtered base at the
window's start plus one slice per block (option A below). That needs parts 0–7 of the
state plan first and writes about 18 M slice chunks in a week, an unmeasured estimate. The
question here: how much smaller is it to publish only the state the week touched, verified
against a state root the browser already holds, and how much work is that?

## Summary

| | What is published | Chunks for the week | Owner hours | Fits "only the scale differs" |
|---|---|---|---|---|
| **A. Plan as written** | state1: filtered base at the window's start, presence map, a slice per block | about 23–25 M (slices unmeasured) | M5 20–35, after #52 parts 0–7 (130–195) | yes, apart from the presence map |
| **B1. Proofs per block** | `eth_getProof` multiproof of each block's touched keys, against that block's root | about 53–73 M | 30–50 | no: a second format |
| **B2. Proofs at the window's end** | one proof per touched account against the last block's root | about 2.0–3.1 M lean, 9–11 M one record per key | 30–50, plus 10–15 for slots | no: a second format |
| **C. state1 account base at the window's end** (recommended) | state1's base for the whole account trie at the last block; no code, no slices, no storage | about 9.4 M; 16.4 M with all code | 50–80, all of it #52 work done early | the format, yes; the content is smaller (below) |
| C′. Same, filtered to touched buckets | C plus a presence map, only the touched buckets | about 4.6–7.2 M | C plus 8–12 | as A |

Accounts only, and no contract code, in B2 and C (*Code* under C, and *Storage*, below). Storage
slots would add about 3–12 M chunks to B2 and 8–15 M to C; the explorer does not need them
for a balance.

**Recommendation: C.** It is state1's own format, so nothing is thrown away when state1
reaches full scale: the base reader the browser runs for the week is the full-scale reader
with an empty cover. It does not wait for slices, merges, head following or storage tries,
which are most of #52, and it shows the balance of **every** address, not only the touched
ones, so the "not in this dataset" case disappears for balances. Filtering (C′) saves only
a quarter to a half of the chunks, because a touched account needs its whole bucket and 4.7 M touched
accounts already touch 43 % of the 2^23 buckets.

**What C gives up against the rule "the week is the full design, just smaller":**

- Balances are known at one block, the window's last, not at every block in it.
- **No balance while the week runs.** The base can only be built once the window's last
  block is final: hold a node, dump and sort about 440 M accounts, then upload about 9.4 M
  chunks, about 2.4 days at the plan's 45 chunks a second (M0). Until then the address page
  shows history only (the app plan's G8), and the base's batch starts days after the
  others. Under A it shows the balance at the newest published block from the start.
- No slice is published, so the per-block update path is first exercised at full scale.
- Storage tries and contract code are left out (state1's spec does not cover storage yet
  either: *Open questions* in state-on-swarm.md). The page proves whether an address has
  code, by its code hash, but does not show the code.
- **The base block must be a generation boundary.** state1 puts a base at `S`, a multiple
  of the generation length (2^16 blocks in the plan's short generation), and the plan's
  window does not end on one. Either the window ends at a multiple of 2^16 blocks, so the
  base sits on state1's grid with nothing in the format changed (proposed), or the head
  record names a generation start off the grid, which is a format change. Settled
  2026-12-05 the second way, which [state1.md](state1.md) specifies from the start as
  `generation_bits = 0`, so no format changes: blocks1 ends the window on a beacon
  period's last block, which is almost never a multiple of 2^16.

B1 and B2 break the rule harder: they are a second format that disappears at full scale, which is why the plan already dropped an `eth_getProof`
snapshot once.

## What the week touches (measured)

Measured on 2026-12-04 on the nuc's Erigon archive node (Erigon 3, reached over
Tailscale) and zbox's geth, with `scripts/state-touched.py`. The week is blocks
26,506,847 up to, not including, 26,557,247 (50,400 blocks, ending about 200 blocks below the
finalized head).

- **Written accounts, the whole week**, from Erigon's change sets
  (`debug_getModifiedAccountsByNumber` in segments of 1,008 blocks): **4.32 M distinct**.
  After 1,008 blocks 0.18 M, a day (7,056 blocks) 0.75 M, two days 1.23 M, half a week
  2.04 M. The union keeps growing almost linearly: about 0.62 M new accounts a day.
- **Read and written keys per block**, from the prestate tracer: 128 consecutive blocks
  (26,557,216–26,557,343) and 101 blocks spread evenly over the week (every 504th).

| Per block (mean of the 101 spread blocks) | |
|---|---|
| Accounts read or written | 663 |
| Storage slots read or written | 2,030 |
| Code hashes (contracts executed or read) | 330 |
| Addresses only in log topics, as an indexed argument (token recipients and the like) | 310 |

How the union grows (consecutive blocks):

| Blocks | Distinct accounts | Share of the sum | Distinct slots | Share of the sum |
|---|---|---|---|---|
| 1 | 845 | 100 % | 1,838 | 100 % |
| 8 | 3,973 | 67 % | 11,431 | 74 % |
| 32 | 10,942 | 47 % | 38,069 | 55 % |
| 128 | 31,404 | 33 % | 108,835 | 41 % |

**Extrapolated to the week** by a power law through the spread sample's unions at 25 and
101 blocks (estimates). The same fit on accounts that the week wrote gives 4.74 M against
the measured 4.32 M, so the fit runs about 10 % high, and the figures below are corrected
by that:

| | Week |
|---|---|
| Accounts written (measured) | 4.32 M |
| Accounts only read, never written | about 0.35 M |
| **Accounts the state touched** | **about 4.7 M** |
| Addresses only in indexed log topics, never read or written | about 4.4 M (exponent 0.99: mostly fresh addresses that receive tokens, airdrops and address poisoning) |
| **Every address addr1 lists for the week** | **about 9–11 M** |
| Storage slots read or written | about 20 M (15–25 M) |
| Distinct code hashes | about 0.2 M |

The 9 M (touched plus indexed-topic addresses) is a lower bound for addr1: addr1 also lists
address-shaped words in calldata and log data (`WORD`) and reads topics more widely.
`address-index.md` (*Slice length*) measured 4.41 M distinct addresses in 16,384 blocks,
growing 2.9–3.2 times per fourfold length, which carries to roughly 10–11 M for a week
(that sample leans high). An address page should show a balance for every address addr1
lists, so a touched-only dataset has to cover 9–11 M, not only the 4.7 M the state touched.
This moves the touched-only options (A's base, B2, C′), not C.

## Proofs (measured)

`eth_getProof` on zbox's geth, every request of a run at the head block the run started at
(26,558,396 to 26,558,430), for the keys of the first 32 consecutive blocks and of two of them alone:

| | Per key | Nodes |
|---|---|---|
| Account proof | 3,830 B | 8.9; depth 0–5 are full branch nodes of 532 B, depth 6 438 B, below it about 205 B per account |
| Storage slot proof | 1,960 B | 5.2 |

| Keys of | One proof per key | Deduplicated by node (one root) |
|---|---|---|
| block 26,557,216 (845 accounts, 1,838 slots) | 6.9 MB | 4.3 MB: accounts 2.0, storage 2.3 |
| block 26,557,247 (1,075 accounts, 3,149 slots) | 9.8 MB | 5.9 MB: accounts 2.5, storage 3.4 |
| blocks 26,557,216–26,557,247 (10,942 accounts, 38,069 slots) | 116.5 MB | 55.9 MB: accounts 20.3, storage 35.6 |

The account figures match the node-size model below (2.0 and 20.4 MB), so the model is
used for the week.

- **Per block against each block's root (B1)** shares nothing between blocks: about 4–6 MB
  a block (4.3 and 5.9 MB in the two measured blocks), 0.22–0.30 TB, **about 53–73 M chunks
  a week**,
  more than a complete state1 base of the whole mainnet state (45–55 M). Out.
- **Per window against the last block's root (B2).** Deduplicated, the account part of a
  multiproof for K random keys follows from the node sizes: every node down to depth 5
  (1.1 M of them, 0.59 GB) is in it once K passes a few million; of the 16.8 M depth-6
  nodes (438 B) K = 4.7 M keys reach 4.1 M and K = 11 M reach 8.1 M; below them about
  205 B per key. For K = 4.7 M that is 3.3 GB, for K = 11 M 6.4 GB. Storage deduplicated to
  about 935 B per slot over 32 blocks; at 20 M slots, about 16–20 GB.

## The options in detail

### A. The plan as written

Unchanged from [explorer-follower-plan.md](explorer-follower-plan.md), *State1 for a week*,
with the base now sized from the measurements: the filtered base at the window's start
covers 3.6 M buckets for 4.7 M accounts or 6.1 M for 11 M, plus 1.0 M path chunks:
**4.6–7.2 M**, not 3–5 M. The slices stay at the design's estimate of about 18 M written a
week. Balances at every block of the week. Needs #52 parts 0–7 (130–195 h) and M5
(20–35 h).

### B2. Proofs of the touched accounts at the window's end

The publisher collects the window's addresses (the state the blocks touched plus addr1's
addresses), asks a node for `eth_getProof` at the last block `E`, and publishes:

- **Upper records:** for each 5-nibble key prefix, the trie nodes from the root down to
  depth 5 on that path (about 3.2 KB). About 1.0 M chunks; every prefix occurs.
- **Account records:** per account, the depth-6 node and the nodes below it (about 640 B,
  repeated where two accounts share a depth-6 node), in 2^20 bins by key prefix, sorted
  by key: 2.9 KB a bin for 4.7 M accounts, 6.7 KB for 11 M, so **1.0–2.1 M chunks**.
- No code (as in C); a record can say whether its contract's code is published, if some
  code is.

A read is two chunks whose addresses follow from the key (one round trip), checked
against `E`'s state root from the verified header. An address in no record shows
"not in this dataset": that is the publisher's word, not a proof, which is fine for an
explorer and the same as with C′. Without the split, one self-contained proof per key is
about one chunk each: 9–11 M chunks.

The catch is the proof source. **The nuc's Erigon answers `eth_getProof` only at
`latest`** (a one-off call at the finalized block failed with "witness root … does not
match header root"). It runs `--prune.mode=archive` without commitment history; Erigon 3
is said to serve older proofs with `--prune.include-commitment-history`, not checked here
and a re-sync if so. geth proves only its last 128 blocks, about 25 minutes. One request at
a time, geth answered 7–370 accounts a second in five runs, depending on its load, and
Erigon 10. For 9–11 M accounts that is 7 to a few hundred hours on geth and 250–300 on
Erigon, far past geth's 128 blocks even with parallel requests. The publisher therefore
needs a node frozen at `E` for that time (its consensus client stopped after `E`), or
builds the proofs itself from a flat state dump, which is C's source anyway.

Work (owner hours): record format note 3–5; proof collector against a frozen node with
parallel requests and a local check of every proof against `E`'s root 6–10; encoder,
decoder and bins 5–8; upload through the follower's sinks 3–5; Rust reader with
Merkle-Patricia proof verification and vectors 5–8; wasm and app wiring 3–5; bee-factory
end-to-end test 4–6; run and postage 2–4. **About 30–50 h**, plus 10–15 h for storage
slots. Almost none of it is reused at full scale: state1's reader rebuilds subtrees from
leaves and does not verify `eth_getProof` paths.

### C. state1's account base at the window's end (recommended)

A state1 generation whose base is at `E`, the window's last block, with an empty cover:

- **Leaf buckets for the whole account trie:** 2^23, **8.4 M chunks**.
- **Path chunks:** 16^5, **1.0 M**. Crown: 3 chunks.
- **A head record** for `E`'s block hash, naming the generation, its cut depths and an
  empty cover.

About **9.4 M chunks**, written once, a batch of depth 25. `E` is blocks1's last block,
with `generation_bits = 0` (owner, 2026-12-05; see *What C gives up*).

**Code.** A code record is found by its hash alone, and state1 requires that every address a
reader computes exists. Publishing only the code of contracts the week touched (about 0.2 M
hashes) would make the code of every other contract a probe that ends in a timeout. So
either **no code** (proposed: the page shows the proven code hash and whether the address is
a contract), or **all code**, about 7 M chunks more (16.4 M in all, a batch of depth 26),
or a list of the published code hashes, which is a presence structure like C′'s. The reader is state1's reader:
head record, then path chunk, leaf bucket and crown in one wave, rebuilt up to `E`'s state
root. Every address of mainnet gets a verified balance at `E`, the 4.7 M touched ones and
the 435 M others alike, and an absent account is proven absent.

What it takes from #52, cut down to the account trie and one base:

| #52 part | For C | Owner hours |
|---|---|---|
| 1. Spec | account leaf bucket, path chunk, crown, head record; identifiers | 8–12 |
| 2. Trie core | slim accounts, subtree rebuild, hash groups and crown, property tests against `eth_getProof` | 10–15 |
| 3. Formats | the base records only, split buckets included | 6–10 |
| 4. Base builder | the flat account state at `E` in key-hash order, external sort, root check before upload, `--out` | 12–20 |
| 7. Reader and end-to-end test | `state-get account` on a base with an empty cover; tampered bucket rejected | 10–15 |
| M5, M7, M8 | upload in the week's run, wasm reader, address page | 4–8 |
| **Total** | | **about 50–80 h** |

Every hour of it is work #52 needs anyway; it only comes earlier. What #52 still needs
afterwards is storage tries, slices and merges, the follower, head reads and handover
(parts 5, 6, 8–11 and the storage half of 1–4).

**The flat-state source** is the open cost. The base needs all about 440 M accounts at `E`,
sorted by key hash. Three ways, each the owner's call because it occupies a node:

- `geth snapshot dump --nocode --nostorage <E>` on zbox's geth, stopped at `E`. It reads the
  flat snapshot, which is in key-hash order, so no external sort, and prints every account
  by key hash without needing its address preimage. (An earlier version of this line named
  `--incompletes`, which geth 1.17's `snapshot dump` does not have: checked in the help of
  geth 1.17.7, zbox's node. Corrected in M5 part 4, whose `state1-dump` runs this command and
  made its fixture with it on a geth 1.17.11 dev chain.) Hours, during which
  Myotis loses that serving node.
- #52 part 4's Erigon helper (`tools/erigon-state-export`) on the nuc. Erigon keeps
  accounts by plain address, so the helper hashes and sorts about 440 M entries (about
  25 GB) externally; the nuc is IO-bound already (79 % iowait while measuring this).
- Myotis's snap client, downloading account ranges from peers at a recent root: no local
  node held still, but snap serves only recent roots, so a range that takes too long has
  to be healed like a snap sync.

**C′, filtered:** only the buckets that hold a touched address (3.6 M for the 4.7 M
touched accounts, 6.1 M for 11 M addr1 addresses), the path chunks, and a presence
map (2^23 bits, 1 MiB) that the head record names, so the reader does not probe. **About
4.6–7.2 M chunks**, the same reader change as option A, 8–12 h more. Above about 5.7 M
chunks it needs C's batch depth (*Postage*), so at the addr1 end it saves nothing on
postage, and it turns every untouched address into "not in this dataset". Not recommended.

### Storage

The explorer shows ETH balances. Token balances would need slots, and the address page
would have to know each token's storage layout, which the app plan does not include.
If slots are wanted, they are the larger part in every option:

- B2: about 20 M slot proofs, 3–6 M chunks deduplicated per contract, 7–12 M as one record
  per slot.
- C: storage buckets of the touched contracts, about 8–15 M chunks (rough: touched slots
  cluster in a few large contracts), once state1's spec covers storage tries.

## Postage

At the plan's sizing rule (the fullest of a batch's 65,536 buckets at most half full, as
`stamps plan` computes it; the fullest is about the mean plus 4.5 standard deviations) and
$0.72–1.44 per million slots a month (2026-12-02):

| Option | Chunks | Depth | Slots | A month |
|---|---|---|---|---|
| A | base 4.6–7.2 M, slices about 18 M | base 24–25, slices 26 | 84–101 M | $60–145 |
| B2, lean | 2.0–3.1 M | 23 up to about 2.3 M, else 24 | 8.4–16.8 M | $6–24 |
| C | about 9.4 M | 25 | 33.6 M | $24–48 |
| C with all code | about 16.4 M | 26 | 67 M | $48–97 |
| C′ | 4.6–7.2 M | 24 up to about 5.7 M, else 25 | 16.8–33.6 M | $12–48 |

Batches are proposed to the owner and never bought (`.claude/agent/postage.md`).

## Owner decisions

1. **Which option** for the week's balances: A, B2, C (recommended) or C′; for C, no code
   (recommended) or all code, and a window that ends at a multiple of 2^16 blocks.
2. **For B2 or C, the flat-state or proof source**, and which node is held at `E` for how
   long (zbox's geth or the nuc's Erigon). **Decided 2026-12-05:** zbox's geth and
   `geth snapshot dump`. **Replaced 2026-12-09** (owner: no node that feeds Swarm is
   stopped): the nuc's Erigon archive, read over paged RPC while it runs
   (`state1-dump-erigon`, state1.md, *Publishing*).
3. **Storage slots** in the week: left out (recommended) or included.
