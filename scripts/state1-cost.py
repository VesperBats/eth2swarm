#!/usr/bin/env python3
"""Postage model for state1 with a version every block (docs/state1-versions.md).

Every figure here is an estimate built from the measurements cited in
docs/state-on-swarm.md and docs/explorer-state-options.md; the inputs are the constants
below, so a later measurement replaces one line. Prints, per scenario, the chunks written a
day, the chunks stored at steady state, and xBZZ per 14 days and per 30 days.

Usage: scripts/state1-cost.py [--price PLUR_PER_CHUNK_PER_GNOSIS_BLOCK]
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
LEAF_ACCT = 50  # key 32, length 1, slim account about 16
LEAF_SLOT = 50  # key 32, length 1, value about 17
HASH_ENTRY = 35  # position 3, hash 32
STORAGE_HASH_PER_SLOT = 1.6  # very rough (state-on-swarm.md: about 1,500 for 913 slots)
CHUNK_FILL = 2800  # bytes of entries per slice chunk, the address index's target
# Base, chunks (state1.md, state-on-swarm.md *Estimates*)
BASE_ACCOUNTS = 9.4e6
BASE_STORAGE = (31e6, 38e6)  # buckets 29-35 M, storage path chunks 2-3 M
BASE_CODE = 7e6
# Per block outside the slices: the version record and the crown (3 chunks)
PER_BLOCK_FIXED = 4
# Postage (Gnosis Chain)
GNOSIS_BLOCK_SECS = 5
PRICE_PLUR = 213_041  # PLUR per chunk per Gnosis block, Bee /chainstate 2026-12-07
PLUR_PER_BZZ = 1e16
BUCKETS = 65536  # a batch's buckets (bucket depth 16)
UPLOAD_PER_SEC = 45  # chunks a second, M0's measured rate on one node
FINAL_LAG_BLOCKS = 100  # finalized trails the head by 64-96 blocks


def union(per_block, n, x, cap):
    return min(per_block * n**x, cap)


def changed_nodes(u, depths):
    """Distinct trie nodes at the given depths touched by u random keys."""
    return sum(16**d * (1 - math.exp(-u / 16**d)) for d in depths)


def section(nbytes):
    """Chunks of one key-sorted section, at least one if it holds anything."""
    return max(1, math.ceil(nbytes / CHUNK_FILL)) if nbytes > 0 else 0


def slice_chunks(level, storage):
    n = 2**level
    ua = union(ACCTS_PER_BLOCK, n, ACCT_X, ACCOUNTS_TOTAL)
    c = section(ua * LEAF_ACCT)
    # the hash entries of the account trie below the crown: children at depths 3 to 6,
    # one section per tier, so a reader takes one chunk a tier
    for d in (3, 4, 5, 6):
        c += section(changed_nodes(ua, (d,)) * HASH_ENTRY)
    if storage:
        us = union(SLOTS_PER_BLOCK, n, SLOT_X, SLOTS_TOTAL)
        c += section(us * LEAF_SLOT) + section(us * STORAGE_HASH_PER_SLOT * 40)
    return c


def fullest(mean):
    """Expected fullest of BUCKETS Poisson buckets with this mean."""
    if mean <= 0:
        return 0
    # smallest k with BUCKETS * P(X >= k) <= 1, by summing the tail
    k = int(mean)
    term = math.exp(-mean + k * math.log(mean) - math.lgamma(k + 1))
    tail = 0.0
    j = k
    t = term
    while t > 1e-30:
        tail += t
        j += 1
        t *= mean / j
    # walk up until the tail drops below 1/BUCKETS
    while BUCKETS * tail > 1:
        tail -= term
        k += 1
        term *= mean / k
    return k


def efficiency(max_fill, depth):
    """Share of a batch's slots used when its fullest bucket reaches max_fill."""
    cap = 2 ** (depth - 16)
    lo, hi = 0.0, float(cap)
    for _ in range(50):
        m = (lo + hi) / 2
        if fullest(m) <= max_fill * cap:
            lo = m
        else:
            hi = m
    return lo / cap


def depth_for(chunks, max_fill):
    for d in range(17, 41):
        if fullest(chunks / BUCKETS) <= max_fill * 2 ** (d - 16):
            return d
    raise ValueError(chunks)


def bzz_per_slot_day(price):
    return price * (86400 / GNOSIS_BLOCK_SECS) / PLUR_PER_BZZ


def scenario(name, gen_bits, storage, code, base_chunks, rotation_days, price, base_fill):
    """Steady-state cost of one generation length, all figures per day."""
    per_slot_day = bzz_per_slot_day(price)
    gen_blocks = 2**gen_bits
    gen_days = gen_blocks / BLOCKS_PER_DAY
    written = 0.0
    slot_days = 0.0
    stream_eff = efficiency(0.9, 24)  # streams rotate by fill at 90 % (sink's --max-fill)
    rows = []
    # Per-block fixed records: needed while the block is between finalized and head, kept
    # on the daily class.
    fixed = PER_BLOCK_FIXED * BLOCKS_PER_DAY
    written += fixed
    slot_days += fixed * (rotation_days + 1) / stream_eff
    for k in range(gen_bits):
        per_day = BLOCKS_PER_DAY / 2**k * slice_chunks(k, storage)
        # a slice of level k is in the head's cover from its last block until its
        # successor of the same level completes (2^k blocks) and their merge is uploaded,
        # and readers of the finalized version use it 100 blocks longer
        merge_upload = slice_chunks(k + 1, storage) / UPLOAD_PER_SEC / 12  # in blocks
        life_days = (2**k + FINAL_LAG_BLOCKS + merge_upload) / BLOCKS_PER_DAY
        life_days = max(life_days, 1.0)  # a batch lives at least about a day
        batch_days = rotation_days + life_days
        written += per_day
        slot_days += per_day * batch_days / stream_eff
        rows.append((k, slice_chunks(k, storage), per_day, life_days))
    # The base: one batch of a whole depth, sized from its staged chunks (known before it
    # is bought), live for the generation plus the next base's upload (handover), and the
    # next base's batch from the start of that upload.
    upload_days = base_chunks / UPLOAD_PER_SEC / 86400
    base_depth = depth_for(base_chunks, base_fill)
    base_slot_days = 2**base_depth * (gen_days + 2 * upload_days) / gen_days
    written += base_chunks / gen_days
    if code:
        written += 5000  # new code a day, roughly, on the base's batches
    total_slot_days = slot_days + base_slot_days
    return {
        "name": name,
        "gen_days": gen_days,
        "written_per_day": written,
        "stream_slots": slot_days,
        "base_slots": base_slot_days,
        "bzz_14": total_slot_days * per_slot_day * 14,
        "bzz_30": total_slot_days * per_slot_day * 30,
        "base_bzz_14": base_slot_days * per_slot_day * 14,
        "upload_days": upload_days,
        "base_depth": base_depth,
        "rows": rows,
    }


def one_batch(base_chunks, per_day, days, price, max_fill):
    """The coordinator's check: everything on one batch that lives `days`."""
    chunks = base_chunks + per_day * days
    d = depth_for(chunks, max_fill)
    return d, 2**d * bzz_per_slot_day(price) * days


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--price", type=float, default=PRICE_PLUR)
    args = ap.parse_args()
    p = args.price
    print(f"price {p:.0f} PLUR/chunk/block: {bzz_per_slot_day(p) * 14 * 2**22:.1f} xBZZ "
          f"for depth 22 over 14 days (the nibble-0 batch cost 21.6)")
    print(f"stream fill at rotation (depth 24, 90 %): {efficiency(0.9, 24):.2f}")
    print()
    print("level  blocks   chunks/slice (acct / full)")
    for k in (0, 1, 2, 3, 5, 8, 10, 13, 16, 19):
        print(f"{k:5}  {2**k:7}  {slice_chunks(k, False):8.0f} / {slice_chunks(k, True):8.0f}")
    print()
    full_lo = BASE_ACCOUNTS + BASE_STORAGE[0] + BASE_CODE
    full_hi = BASE_ACCOUNTS + BASE_STORAGE[1] + BASE_CODE
    cases = []
    for gen in (16, 18, 20):
        for rot in (1, 7):
            cases.append(scenario(f"accounts, gen 2^{gen}, rotate {rot} d", gen, False, False,
                                  BASE_ACCOUNTS, rot, p, 0.9))
    for gen in (18, 20):
        for rot in (1, 7):
            for lab, b in (("lo", full_lo), ("hi", full_hi)):
                cases.append(scenario(f"full {lab}, gen 2^{gen}, rotate {rot} d", gen, True,
                                      True, b, rot, p, 0.9))
    hdr = (f"{'scenario':34} {'base d':>6} {'gen d':>6} {'written/d':>10} {'stream slots':>13} "
           f"{'base slots':>11} {'base/14d':>9} {'xBZZ/14d':>9} {'xBZZ/30d':>9}")
    print(hdr)
    for c in cases:
        print(f"{c['name']:34} {c['base_depth']:6} {c['gen_days']:6.1f} {c['written_per_day'] / 1e6:9.2f}M "
              f"{c['stream_slots'] / 1e6:12.1f}M {c['base_slots'] / 1e6:10.1f}M "
              f"{c['base_bzz_14']:9.0f} {c['bzz_14']:9.0f} {c['bzz_30']:9.0f}")
    print()
    print("Merge fanout (accounts, 2^20 blocks): chunks written a day by the slices, and"
          " slices in a cover")
    for f in (2, 4, 16):
        levels = [f**j for j in range(64) if f**j < 2**20]
        w = sum(BLOCKS_PER_DAY / n * slice_chunks(int(math.log2(n)), False) for n in levels)
        print(f"  fanout {f:2}: {w / 1e6:.2f} M a day, cover up to {(f - 1) * len(levels)},"
              f" about {(f - 1) * len(levels) / 2:.0f} on average")
    print()
    print("Base upload at", UPLOAD_PER_SEC, "chunks/s:",
          f"accounts {BASE_ACCOUNTS / UPLOAD_PER_SEC / 86400:.1f} d,",
          f"full {full_lo / UPLOAD_PER_SEC / 86400:.1f}-{full_hi / UPLOAD_PER_SEC / 86400:.1f} d")
    print()
    print("One batch for 14 days holding the base and 14 days of writes:")
    for lab, base, storage in (("accounts", BASE_ACCOUNTS, False), ("full", full_hi, True)):
        per_day = scenario("", 20, storage, storage, base, 1, p, 0.9)["written_per_day"]
        for mf in (0.5, 0.9):
            d, bzz = one_batch(base, per_day, 14, p, mf)
            print(f"  {lab:8} max-fill {mf}: {(base + 14 * per_day) / 1e6:.0f} M chunks, "
                  f"depth {d}, {bzz:.0f} xBZZ")


if __name__ == "__main__":
    main()
