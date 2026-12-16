#!/usr/bin/env python3
"""Postage model for state1 with a version every block (docs/state1-versions.md).

Every figure here is an estimate built from the measurements cited in
docs/state-on-swarm.md and docs/explorer-state-options.md; the inputs are the constants
below, so a later measurement replaces one line. Prints, per scenario, the chunks written a
day, the chunks stored at steady state, and xBZZ per 14 days and per 30 days.

Uploads: as the address index, every block's own level-0 slice and, at a boundary, only
the one merged slice the cover gains (a block is uploaded in about half of the levels).

Batches: the base and every slice of level 14 and up on a batch of its own, sized from its
staged chunks (one whole depth, or two batches with --two-batches); the version records,
crowns and slices of levels 0 to 13 on a stream of batches that fill until the sink's
--max-fill 0.9 stops them (which keeps at least 16 chunks free in a bucket) and then live
as long as their longest-lived chunk. Each scenario is shown with a new stream batch at
most daily and at most weekly (the owner buys each one), and with three streams for
everything instead (fewer purchases). Every batch lives its modelled need plus
--grace-days, the only slack for a stopped publisher, a late purchase or a price rise.

The accounts-only scenarios are run for each generation length in --generation-bits
(2^20, 2^18 and 2^16 by default).

Usage: scripts/state1-cost.py [--price PLUR] [--grace-days D] [--upload-rate R] [--two-batches]
                              [--generation-bits B,B,...]
"""

import argparse
import math

# Ethereum mainnet
BLOCKS_PER_DAY = 7200  # 12 s slots
# Changes per block (the Myotis note, measured 2026-11-05)
ACCTS_PER_BLOCK = 494
SLOTS_PER_BLOCK = 913
# Union of distinct keys over n consecutive blocks: c * n^x. Accounts fitted to the
# written accounts measured on 2026-12-04 (1,008 blocks 0.18 M, a day 0.75 M, a week
# 4.32 M: x = 0.83 to 0.85); slots to the read-and-written union over 32 and 128 blocks
# (x = 0.82 to 0.83), nudged up because written slots repeat less than read ones.
ACCT_X = 0.84
SLOT_X = 0.85
ACCOUNTS_TOTAL = 440e6
SLOTS_TOTAL = 1.69e9
# Entry sizes in a slice, bytes
LEAF_ACCT = 60  # key 32, length 1, slim account about 27 (changed accounts are often contracts)
LEAF_SLOT = 50  # key 32, length 1, value about 17
HASH_ENTRY = 35  # position 3, hash 32
STORAGE_HASH_PER_SLOT = 1.6  # very rough (state-on-swarm.md: about 1,500 for 913 slots)
CHUNK_PAYLOAD = 4096 - 16  # a slice chunk's room for entries, after its header
# Base, chunks (state1.md, state-on-swarm.md *Estimates*)
BASE_ACCOUNTS = 9.4e6
BASE_STORAGE = (31e6, 38e6)  # buckets 29-35 M, storage path chunks 2-3 M
BASE_CODE = 7e6
# Per block outside the slices: version record, crown (3 chunks), the slot's ready record
PER_BLOCK_FIXED = 5
# Postage (Gnosis Chain)
GNOSIS_BLOCK_SECS = 5
PRICE_PLUR = 213_041  # PLUR per chunk per Gnosis block, Bee /chainstate 2026-12-07
PLUR_PER_BZZ = 1e16
BUCKETS = 65536  # a batch's buckets (bucket depth 16)
# chunks a second into the nuc's mainnet Bee: the state1 nibble-0 upload stored 589,362
# chunks from 23:31:19 to 01:01:56 (2026-12-06/07), beside the explorer's other uploads.
# One run; the explorer plan assumed 45 (--upload-rate 45).
UPLOAD_PER_SEC = 108
FINAL_LAG_BLOCKS = 100  # finalized trails the head by 64-96 blocks
READ_GRACE_DAYS = 1.0  # --grace-days: slack on every batch beyond its modelled need
TWO_BATCHES = False  # --two-batches: a staged set may span two batches (a sink feature not built)


def union(per_block, n, x, cap):
    return min(per_block * n**x, cap)


def changed_nodes(u, d):
    """Distinct trie nodes at depth d touched by u random keys."""
    return 16**d * (1 - math.exp(-u / 16**d))


def fullest(mean, bins):
    """The median fullest of `bins` Poisson bins with this mean: the largest k with
    bins * P(X >= k) >= ln 2. Entries are treated as independent; sections cut on group
    boundaries (state1-versions.md, *Slices*) clump a little more."""
    if mean <= 0:
        return 0
    k = int(mean)
    term = math.exp(-mean + k * math.log(mean) - math.lgamma(k + 1))
    tail, j, t = 0.0, k, term
    while t > 1e-30:
        tail += t
        j += 1
        t *= mean / j
    # tail = P(X >= k); step up while P(X >= k + 1) still reaches ln 2 / bins
    while bins * (tail - term) >= math.log(2):
        tail -= term
        k += 1
        term *= mean / k
    return k


def section(entries, entry_bytes):
    """Chunks of one section cut into m ranges, m the smallest that fits the fullest range
    in a chunk (state1-versions.md, *Slices*); one if it is empty. Entries are treated as
    independent, though the ranges are cut on bucket and parent-group boundaries."""
    cap = CHUNK_PAYLOAD // entry_bytes
    if entries <= cap:
        return 1
    m = math.ceil(entries / cap)
    while fullest(entries / m, m) > cap:
        m = max(m + 1, int(m * 1.01))
    return m


def slice_chunks(level, storage):
    """Chunks of one slice of 2^level blocks: account leaves, the account trie's hash
    entries at depths 3 to 6 (one section each), and storage's two sections."""
    n = 2**level
    ua = union(ACCTS_PER_BLOCK, n, ACCT_X, ACCOUNTS_TOTAL)
    c = section(ua, LEAF_ACCT)
    for d in (3, 4, 5, 6):
        c += section(changed_nodes(ua, d), HASH_ENTRY)
    if storage:
        us = union(SLOTS_PER_BLOCK, n, SLOT_X, SLOTS_TOTAL)
        c += section(us, LEAF_SLOT) + section(us * STORAGE_HASH_PER_SLOT, 40)
    return c


def sink_limit(cap, max_fill=0.9):
    """The fullest bucket at which the sink stops (src/sink.rs, FillCheck): it keeps
    max(ceil(cap * (1 - max_fill)), min(16, cap / 2)) chunks free."""
    return cap - max(math.ceil(cap * (1 - max_fill)), min(16, cap // 2))


def efficiency(max_fill, depth):
    """Share of a stream batch's slots in use when the sink stops filling it."""
    cap = 2 ** (depth - 16)
    lo, hi = 0.0, float(cap)
    for _ in range(40):
        m = (lo + hi) / 2
        if fullest(m, BUCKETS) <= sink_limit(cap, max_fill):
            lo = m
        else:
            hi = m
    return lo / cap


def base_batches(chunks, max_fill=0.9):
    """The cheapest batch for a staged set of chunks, or with --two-batches the cheapest
    one or two (the sink stamping each chunk on the first with room in its bucket, which it
    cannot today): (slots, depths)."""
    need = fullest(chunks / BUCKETS, BUCKETS)
    best = None
    for d1 in range(17, 36):
        for d2 in [None] + (list(range(17, d1 + 1)) if TWO_BATCHES else []):
            room = sink_limit(2 ** (d1 - 16), max_fill)
            if d2:
                room += sink_limit(2 ** (d2 - 16), max_fill)
            if room >= need:
                slots = 2**d1 + (2**d2 if d2 else 0)
                if best is None or (slots, d2 is not None) < (best[0], len(best[1]) > 1):
                    best = (slots, (d1,) if d2 is None else (d1, d2))
    return best


def bzz_per_slot_day(price):
    return price * (86400 / GNOSIS_BLOCK_SECS) / PLUR_PER_BZZ


def stream(per_day, life_days, min_fill_days):
    """A class written at per_day chunks a day, each chunk needed for life_days: the
    cheapest depth whose batch takes at least min_fill_days to fill. Returns (depth, fill
    days, slots held on average)."""
    best = None
    for d in range(17, 36):
        fill = 2**d * efficiency(0.9, d) / per_day
        if fill < min_fill_days:
            continue
        slots = 2**d * (fill + life_days) / fill
        if best is None or slots < best[2]:
            best = (d, fill, slots)
    return best


def per_day_uploaded(level, gen_bits):
    """Slices of a level uploaded a day: every block's level-0 slice, and at a boundary
    the one merged slice the cover gains, so level k >= 1 once in 2^(k + 1) blocks; the
    top slice once a generation."""
    if level == 0:
        return BLOCKS_PER_DAY
    if level == gen_bits:
        return BLOCKS_PER_DAY / 2**gen_bits
    return BLOCKS_PER_DAY / 2 ** (level + 1)


class Rates:
    """The upload queue of one scenario (state1-versions.md, *Reading, and never
    probing*): a block's own chunks first, then merges, lowest level first, then the top
    slice and the base. Rates in chunks a second."""

    def __init__(self, gen_bits, storage, base_chunks):
        self.gen_bits, self.storage = gen_bits, storage
        self.total = UPLOAD_PER_SEC
        self.block = (PER_BLOCK_FIXED + slice_chunks(0, storage)) * BLOCKS_PER_DAY / 86400
        self.merges = sum(per_day_uploaded(k, gen_bits) * slice_chunks(k, storage)
                          for k in range(1, gen_bits)) / 86400
        self.base = self.total - self.block - self.merges  # left for the top slice and base
        gen_days = 2**gen_bits / BLOCKS_PER_DAY
        if self.base <= 0:
            raise ValueError("the block chunks and merges alone exceed %.0f chunks a second"
                             % self.total)
        self.top_days = slice_chunks(gen_bits, storage) / self.base / 86400
        self.base_days = base_chunks / self.base / 86400
        if self.top_days + self.base_days >= gen_days:
            raise ValueError("the top slice and the base take %.0f days at %.0f chunks a "
                             "second, more than a generation"
                             % (self.top_days + self.base_days, self.total))

    def merge_rate(self, level):
        """What a merge of this level gets: the node, less the block chunks and the lower
        merges, which go first."""
        lower = sum(per_day_uploaded(j, self.gen_bits) * slice_chunks(j, self.storage)
                    for j in range(1, level)) / 86400
        return self.total - self.block - lower

    def upload_days(self, level):
        """A slice's own upload, during which its batch already runs."""
        if level == self.gen_bits:
            return self.top_days
        return slice_chunks(level, self.storage) / self.merge_rate(level) / 86400

    def replaced_days(self, level):
        """The longest a slice of this level waits, once its range is covered by a merge,
        for that merge to be stored: the merge can be of any level above it, the top slice
        included (which waits in the base's queue)."""
        return max(self.upload_days(m) for m in range(level + 1, self.gen_bits + 1))

    def life_of(self, level):
        """Days a slice of this level is needed after it is stored: in the head's cover for
        2^level blocks, until the merge that replaces it is stored, then the finalized lag,
        then the grace."""
        return ((2**level + FINAL_LAG_BLOCKS) / BLOCKS_PER_DAY + self.replaced_days(level)
                + READ_GRACE_DAYS)

    def top_need(self):
        """The top slice: bought before its upload, read until the next base is stored."""
        return self.top_days + self.base_days + READ_GRACE_DAYS

    def base_life(self, gen_days):
        """A base's batches are bought when its upload starts, after the top slice, and
        needed until the next base is stored, a generation later, plus the grace."""
        return gen_days + self.base_days + READ_GRACE_DAYS


SHORT_TOP = 13  # levels 0 to 13 (up to 8,192 blocks, needed about two days) share streams
MID_TOP = 16  # three_streams: levels SHORT_TOP + 1 to 16 are its second stream


def scenario(name, gen_bits, storage, base_chunks, min_fill_days, price):
    """Steady state of one choice: the short class as a stream of batches; every slice
    of a higher level, and the top slice read during the handover, on batches of its own
    sized from its staged chunks, living as long as it is needed; the base likewise."""
    per_slot_day = bzz_per_slot_day(price)
    gen_days = 2**gen_bits / BLOCKS_PER_DAY
    rt = Rates(gen_bits, storage, base_chunks)
    rows = []
    # short class: version records and crowns, slices of levels 0 to SHORT_TOP
    per_day = PER_BLOCK_FIXED * BLOCKS_PER_DAY
    life = FINAL_LAG_BLOCKS / BLOCKS_PER_DAY + READ_GRACE_DAYS
    for k in range(min(SHORT_TOP, gen_bits - 1) + 1):
        per_day += per_day_uploaded(k, gen_bits) * slice_chunks(k, storage)
        life = max(life, rt.life_of(k))
    d, fill, slots = stream(per_day, life, min_fill_days)
    rows.append(("0-%d" % min(SHORT_TOP, gen_bits - 1), per_day, life, (d,), fill))
    written, stream_slots = per_day, slots
    # one slice at a time from level SHORT_TOP + 1 up, and the top slice
    for k in range(min(SHORT_TOP + 1, gen_bits), gen_bits + 1):
        chunks = slice_chunks(k, storage)
        need = rt.top_need() if k == gen_bits else rt.life_of(k) + rt.upload_days(k)
        every = 1 / per_day_uploaded(k, gen_bits)
        bslots, depths = base_batches(chunks)
        written += chunks / every
        stream_slots += bslots * need / every
        rows.append((str(k), chunks / every, need, depths, every))
    slots, depths = base_batches(base_chunks)
    base_slots = slots * rt.base_life(gen_days) / gen_days
    written += base_chunks / gen_days
    total = stream_slots + base_slots
    return {
        "name": name, "gen_days": gen_days, "written": written, "classes": rows,
        "stream_slots": stream_slots, "base_slots": base_slots, "base_depths": depths,
        "base_bzz_14": base_slots * per_slot_day * 14, "rates": rt,
        "bzz_14": total * per_slot_day * 14, "bzz_30": total * per_slot_day * 30,
    }


def three_streams(gen_bits, storage, base_chunks, min_fill_days, price):
    """Fewer purchases: every slice on one of three streams of batches (levels 0 to
    SHORT_TOP, to MID_TOP, and above with the top slice), each batch living its fill time plus the longest
    need of its stream. Returns (xBZZ per 14 days, purchases per 14 days)."""
    gen_days = 2**gen_bits / BLOCKS_PER_DAY
    rt = Rates(gen_bits, storage, base_chunks)
    groups = [[FINAL_LAG_BLOCKS / BLOCKS_PER_DAY + READ_GRACE_DAYS,
               PER_BLOCK_FIXED * BLOCKS_PER_DAY], [0, 0.0], [0, 0.0]]
    for k in range(gen_bits + 1):
        g = groups[0] if k <= SHORT_TOP else groups[1] if k <= MID_TOP else groups[2]
        if k == gen_bits:
            g = groups[2]
            g[1] += slice_chunks(k, storage) / gen_days
            g[0] = max(g[0], rt.top_need())
            continue
        g[1] += per_day_uploaded(k, gen_bits) * slice_chunks(k, storage)
        g[0] = max(g[0], rt.life_of(k) + (rt.upload_days(k) if k > SHORT_TOP else 0))
    slots, buys = 0.0, 0.0
    for life, per_day in groups:
        if per_day:
            d, fill, sl = stream(per_day, life, min_fill_days)
            slots += sl
            buys += 14 / fill
    bslots, depths = base_batches(base_chunks)
    slots += bslots * rt.base_life(gen_days) / gen_days
    buys += 14 / gen_days * len(depths)
    return slots * bzz_per_slot_day(price) * 14, buys


def main():
    global TWO_BATCHES, READ_GRACE_DAYS, UPLOAD_PER_SEC
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--price", type=float, default=PRICE_PLUR)
    ap.add_argument("--grace-days", type=float, default=READ_GRACE_DAYS,
                    help="slack on every batch beyond its modelled need")
    ap.add_argument("--upload-rate", type=float, default=UPLOAD_PER_SEC,
                    help="chunks a second the publisher's node stores")
    ap.add_argument("--two-batches", action="store_true",
                    help="let a base or large slice span two batches (the sink stamping "
                    "each chunk on the first with room in its bucket; not built)")
    ap.add_argument("--generation-bits", default="20,18,16",
                    help="comma-separated generation lengths, as powers of two (13 to 24), "
                    "for the accounts-only scenarios")
    args = ap.parse_args()
    try:
        gens = [int(g) for g in args.generation_bits.split(",")]
    except ValueError:
        ap.error("--generation-bits takes integers separated by commas")
    if any(not 13 <= g <= 24 for g in gens):
        ap.error("--generation-bits must be 13 to 24")
    gens = list(dict.fromkeys(gens))
    if not all(map(math.isfinite, (args.grace_days, args.upload_rate, args.price))) or \
            args.grace_days < 0 or args.upload_rate <= 0 or args.price <= 0:
        ap.error("--grace-days must be 0 or more, --upload-rate and --price above 0")
    TWO_BATCHES, READ_GRACE_DAYS, UPLOAD_PER_SEC = (args.two_batches, args.grace_days,
                                                    args.upload_rate)
    p = args.price
    print(f"price {p:.0f} PLUR/chunk/block: {bzz_per_slot_day(p) * 14 * 2**22:.1f} xBZZ "
          f"for depth 22 over 14 days (the nibble-0 batch cost 21.6); grace "
          f"{READ_GRACE_DAYS:g} d; {UPLOAD_PER_SEC:g} chunks/s")
    print()
    full_lo = BASE_ACCOUNTS + BASE_STORAGE[0] + BASE_CODE
    full_hi = BASE_ACCOUNTS + BASE_STORAGE[1] + BASE_CODE
    acct = Rates(20, False, BASE_ACCOUNTS)
    print("Levels for a generation of 2^20, whatever --generation-bits names:")
    print("level  blocks   chunks/slice (accounts / full)  uploaded/day  needed (days, accounts, 2^20)")
    for k in (0, 1, 2, 3, 5, 8, 10, 13, 16, 19):
        need = acct.life_of(k) + (acct.upload_days(k) if k > SHORT_TOP else 0)
        print(f"{k:5}  {2**k:7}  {slice_chunks(k, False):9.0f} / {slice_chunks(k, True):9.0f}"
              f"  {per_day_uploaded(k, 20):12.4g}  {need:8.2f}")
    print(f"   20  {2**20:7}  {slice_chunks(20, False):9.0f} / {slice_chunks(20, True):9.0f}"
          f"  {per_day_uploaded(20, 20):12.4g}  {acct.top_need():8.2f} (top slice)")
    print()
    cases = []
    for gen in gens:
        for mf in (1, 7):
            try:
                cases.append(scenario(f"accounts, 2^{gen}, new batch >= {mf} d", gen, False,
                                      BASE_ACCOUNTS, mf, p))
            except ValueError as e:
                print(f"accounts, 2^{gen}: {e}")
                break
    for mf in (1, 7):
        for lab, b in ((f"{full_lo / 1e6:.0f} M", full_lo), (f"{full_hi / 1e6:.0f} M", full_hi)):
            try:
                cases.append(scenario(f"full {lab}, 2^20, new batch >= {mf} d", 20, True, b,
                                      mf, p))
            except ValueError as e:
                print(f"full {lab}, 2^20: {e}")
    print(f"{'scenario':34} {'base depths':>11} {'written/d':>10} {'slices':>8} "
          f"{'base':>8} {'base/14d':>9} {'xBZZ/14d':>9} {'xBZZ/30d':>9}")
    for c in cases:
        print(f"{c['name']:34} {'+'.join(map(str, c['base_depths'])):>11} "
              f"{c['written'] / 1e6:9.2f}M {c['stream_slots'] / 1e6:7.1f}M "
              f"{c['base_slots'] / 1e6:7.1f}M {c['base_bzz_14']:9.0f} {c['bzz_14']:9.0f} "
              f"{c['bzz_30']:9.0f}")
        buys = sum(14 / every * len(depths) for _, _, _, depths, every in c["classes"])
        buys += 14 / c["gen_days"] * len(c["base_depths"])
        print(f"    purchases per 14 days: {buys:.1f}")
        for lv, per_day, life, depths, every in c["classes"]:
            print(f"    level {lv:5}: {per_day / 1e6:6.3f} M a day, needed {life:5.1f} d, "
                  f"depth {'+'.join(map(str, depths))}, a new batch every {every:5.1f} d")
    print()
    print("Three streams instead of a batch per large slice (2^20 blocks):")
    for lab, b, storage in (("accounts", BASE_ACCOUNTS, False),
                            (f"full {full_lo / 1e6:.0f} M", full_lo, True),
                            (f"full {full_hi / 1e6:.0f} M", full_hi, True)):
        for mf in (1, 7):
            try:
                bzz, buys = three_streams(20, storage, b, mf, p)
            except ValueError as e:
                print(f"  {lab:9}: {e}")
                break
            print(f"  {lab:9} new batch >= {mf} d: {bzz:5.0f} xBZZ/14d, "
                  f"{buys:4.1f} purchases/14d")
    print()
    print("Merge fanout (accounts, 2^20 blocks): slice chunks uploaded a day, slices in a cover")
    for f in (2, 4, 16):
        levels = [j for j in range(64) if f**j < 2**20]
        w = sum(BLOCKS_PER_DAY * slice_chunks(0, False) if j == 0 else
                BLOCKS_PER_DAY / f**j * (f - 1) / f * slice_chunks(int(math.log2(f**j)), False)
                for j in levels)
        print(f"  fanout {f:2}: {w / 1e6:.2f} M a day, cover up to {(f - 1) * len(levels)},"
              f" about {(f - 1) * len(levels) / 2:.0f} on average")
    print()
    for lab, gen, storage, b in (("accounts 2^20", 20, False, BASE_ACCOUNTS),
                                 ("accounts 2^18", 18, False, BASE_ACCOUNTS),
                                 (f"full {full_lo / 1e6:.0f} M", 20, True, full_lo),
                                 (f"full {full_hi / 1e6:.0f} M", 20, True, full_hi)):
        try:
            rt = Rates(gen, storage, b)
        except ValueError as e:
            print(f"Upload queue, {lab}: {e}")
            continue
        print(f"Upload queue, {lab}: block chunks {rt.block:.1f}/s, merges {rt.merges:.1f}/s, "
              f"left for the top slice and base {rt.base:.1f}/s: top slice "
              f"{rt.top_days:.1f} d, then base {rt.base_days:.1f} d")
    print()
    print("One batch for 14 days holding a base and 14 days of writes (a new base every 14 days,"
          " so no slice above 2^16 blocks and no top slice):")
    for lab, base, storage in (("accounts", BASE_ACCOUNTS, False), ("full", full_hi, True)):
        per_day = (PER_BLOCK_FIXED * BLOCKS_PER_DAY
                   + sum(per_day_uploaded(k, 17) * slice_chunks(k, storage) for k in range(17)))
        chunks = base + 14 * per_day
        for mf in (0.5, 0.9):
            need = fullest(chunks / BUCKETS, BUCKETS)
            d = next(d for d in range(17, 40) if sink_limit(2 ** (d - 16), mf) >= need)
            print(f"  {lab:8} max-fill {mf}: {chunks / 1e6:.0f} M chunks, depth {d}, "
                  f"{2**d * bzz_per_slot_day(p) * 14:.0f} xBZZ")


if __name__ == "__main__":
    main()
