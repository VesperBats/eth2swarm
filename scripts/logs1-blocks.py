#!/usr/bin/env python3
"""Summarize <dir>/*.blocks: logs, lean receipts size (raw, zstd), header bloom fill."""
import glob, math, os, sys

D = sys.argv[1]


def chunks(n):
    p = max(1, math.ceil(n / 4096))
    c, l = p, p
    while l > 1:
        l = math.ceil(l / 128)
        c += l
    return c


rows = []
for path in glob.glob(f"{D}/*.blocks"):
    name = os.path.basename(path)[:-7]
    L = [list(map(int, l.split())) for l in open(path)]
    if not L:
        continue
    n = len(L)
    z = [r for r in L if r[6] >= 0]
    fill = [r[4] / 2048 for r in L]
    fp1 = sum(f ** 3 for f in fill) / n  # chance the bloom passes one absent key
    fp2 = sum(f ** 6 for f in fill) / n  # two absent keys (address and topic0)
    rows.append((L[0][0], name, n, sum(r[1] for r in L) / n, sum(r[2] for r in L) / n,
                 sum(r[3] for r in L) / n, sum(r[5] for r in L) / n,
                 sum(r[6] for r in z) / max(1, len(z)), sum(chunks(r[6]) for r in z) / max(1, len(z)),
                 sum(fill) / n, fp1, fp2))
rows.sort()
print("first_block name blocks txs/blk logs/blk data_B/blk lean_B/blk zstd_B/blk zstd_chunks/blk bloom_fill P(pass,1key) P(pass,2keys)")
for r in rows:
    print(f"{r[0]:>10} {r[1]:>5} {r[2]:>6} {r[3]:7.1f} {r[4]:8.1f} {r[5]:9.0f} {r[6]:9.0f} {r[7]:9.0f} {r[8]:6.2f} {r[9]:6.3f} {r[10]:7.4f} {r[11]:7.4f}")
