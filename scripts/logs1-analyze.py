#!/usr/bin/env python3
"""Size a log index from logs1-measure.py output (docs/log-index.md, *Measurements*).

Usage: [SPILL=<bytes>] logs1-analyze.py <dir> <window> [fingerprint bytes] <len>:<samples> ...
For each slice length, takes <samples> aligned slices spread over the window and prints
per-slice averages for three entry encodings:
  E1 block-level: varint(block delta) | roles u8 | varint(count)
  E2 block-level: varint(block delta) | roles u8
  E3 log-level:   varint(block delta) | varint(log index delta) | roles u8
Records: fp (8) | varint(n<<1|spill) | entries, spilled above SPILL bytes (default 1024) into a file of
4096-byte pages (6-byte page header); buckets B = ceil(record bytes / 2816).
"""
import gzip, math, sys
from collections import defaultdict

D, W = sys.argv[1], sys.argv[2]
SPILL = int(__import__("os").environ.get("SPILL", "1024"))
FP = int(sys.argv[3]) if sys.argv[3].isdigit() else 8
specs = sys.argv[4:] if sys.argv[3].isdigit() else sys.argv[3:]


def vl(x):
    n = 1
    while x >= 128:
        x >>= 7
        n += 1
    return n


def file_chunks(entry_bytes):
    # a page holds 4090 bytes of entries after its 6-byte header (count u16, first_block u32)
    pages = max(1, math.ceil(entry_bytes / 4090))
    c, level = pages, pages
    while level > 1:
        level = math.ceil(level / 128)
        c += level
    return c


# per block: dict key -> [roles, count, [(logindex, roles)]]
blocks = defaultdict(dict)
nlogs = 0
with gzip.open(f"{D}/{W}.logs.gz", "rt") as f:
    for line in f:
        p = line.split()
        b, li = int(p[0]), int(p[2])
        ks = p[4:]
        nlogs += 1
        per_log = {}
        per_log[ks[0]] = 1  # emitter
        for j, k in enumerate(ks[1:]):
            per_log[k] = per_log.get(k, 0) | (2 << j)  # topic j
        bd = blocks[b]
        for k, r in per_log.items():
            e = bd.get(k)
            if e is None:
                bd[k] = [r, 1, [(li, r)]]
            else:
                e[0] |= r
                e[1] += 1
                e[2].append((li, r))
with open(f"{D}/{W}.blocks") as bf:
    nblocks = sum(1 for _ in bf)  # every block of the window, with logs or not
pairs = sum(len(v) for v in blocks.values())
logent = sum(len(e[2]) for v in blocks.values() for e in v.values())
print(f"window {W}: {nblocks} blocks, {nlogs/nblocks:.1f} logs/block, "
      f"{pairs/nblocks:.1f} (key,block) pairs/block, {logent/nblocks:.1f} (key,log) entries/block")

for spec in specs:
    S, samples = map(int, spec.split(":"))
    nsl = nblocks // S
    if nsl == 0:
        continue
    step = max(1, nsl // samples)
    picks = list(range(0, nsl, step))[:samples]
    acc = defaultdict(float)
    for s in picks:
        recs = defaultdict(list)  # key -> [(block, entry)]
        for b in range(s * S, (s + 1) * S):
            for k, e in blocks.get(b, {}).items():
                recs[k].append((b - s * S, e))
        acc["keys"] += len(recs)
        for enc in ("E1", "E2", "E3"):
            inline = 0
            spill_chunks = 0
            spilled = 0
            entries = 0
            for k, lst in recs.items():
                prev = 0
                eb = 0
                n = 0
                for b, e in lst:
                    if enc == "E3":
                        pl = None
                        for li, r in e[2]:
                            eb += vl(b - prev if pl is None else 0) + vl(li if pl is None else li - pl) + 1
                            pl = li
                            n += 1
                    else:
                        eb += vl(b - prev) + 1 + (vl(e[1]) if enc == "E1" else 0)
                        n += 1
                    prev = b
                entries += n
                if eb > SPILL:
                    spilled += 1
                    inline += FP + vl(n << 1 | 1) + 32
                    spill_chunks += file_chunks(eb)
                else:
                    inline += FP + vl(n << 1) + eb
            B = max(1, math.ceil(inline / 2816))
            acc[enc + "_entries"] += entries
            acc[enc + "_bytes"] += inline + 0  # bucket bytes
            acc[enc + "_spillchunks"] += spill_chunks
            acc[enc + "_spilled"] += spilled
            acc[enc + "_chunks"] += B + 1 + spill_chunks
    m = len(picks)
    line = [f"S={S:6d} n={m:3d} keys/slice={acc['keys']/m:10.0f}"]
    for enc in ("E1", "E2", "E3"):
        ch = acc[enc + "_chunks"] / m
        ent = acc[enc + "_entries"] / m
        line.append(f"{enc}: chunks/slice={ch:9.1f} chunks/block={ch/S:7.3f} "
                    f"chunks/1000ent={1000*ch/max(ent,1):5.2f} spilled={acc[enc+'_spilled']/m:7.0f}")
    print(" | ".join(line), flush=True)
