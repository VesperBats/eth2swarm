#!/usr/bin/env python3
"""Measure the state a range of mainnet blocks touches, and what proofs of it cost.

Usage:
  scripts/state-touched.py modified ARCHIVE_RPC FIRST LAST OUT_DIR
  scripts/state-touched.py trace    ARCHIVE_RPC OUT_DIR BLOCK...
  scripts/state-touched.py analyze  TRACE_DIR [WRITTEN_JSON]
  scripts/state-touched.py proofs   PROOF_RPC TRACE_DIR [MAX_BLOCKS [latest]]

modified: the distinct accounts written in [FIRST, LAST), from Erigon's change
  sets (`debug_getModifiedAccountsByNumber`, whose end block is exclusive: Erigon 3
  refuses an equal start and end), asked in segments of 1,008 blocks
  and joined here. Prints the union after 1, 7, 14, 25 and 50 segments and
  writes OUT_DIR/written.json. Cheap: about 10 s a segment on Erigon 3.
trace: per block, every account and storage slot read or written (prestate
  tracer, code left out) and the block's receipts, one request at a time. It
  re-executes blocks on the archive node, which makes it a heavy job in the
  sense of runbook.md, step 0: about 20-60 s a block on a busy Erigon archive
  node, so keep samples small and run one at a time.
analyze: per-block means, and the union of a growing number of traced blocks in
  20 random orders: accounts, slots, code hashes, addresses that appear only in
  indexed log topics (never read or written in the traced blocks), and, given
  WRITTEN_JSON, the accounts read but never written in the measured range, the
  log-only addresses never written, and the accounts written (to compare the
  fit with the measured count). Each curve is extrapolated to a week (50,400
  blocks) by a power law through its points at 25 and 101 blocks.
proofs: eth_getProof for every account and slot the first MAX_BLOCKS traced
  blocks touched, all at the node's head block when the run starts (a full node
  proves only its last 128 blocks; node sizes barely change from block to block).
  Erigon 3 without commitment history proves only `latest`: pass `latest` after
  MAX_BLOCKS for it, and the deduplicated sizes then mix the roots the run saw.
  Prints the request rate, the mean proof size and node count per key, the mean
  node size by position in the proof, and the size of all proofs deduplicated by
  node.

Measurements in docs/explorer-state-options.md were made with this script,
except two one-off checks the doc names: an `eth_getProof` at Erigon's
finalized block, and the code sizes of one block traced with code.
Python 3 standard library only.
"""
import glob
import json
import math
import os
import random
import re
import statistics
import sys
import time
import urllib.request

WEEK = 50_400
SEGMENT = 1_008


def rpc(url, method, params, timeout=600):
    request = urllib.request.Request(
        url,
        data=json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).encode(),
        headers={"content-type": "application/json"},
    )
    with urllib.request.urlopen(request, timeout=timeout) as response:
        answer = json.load(response)
    if "error" in answer:
        raise RuntimeError(f"{method}: {answer['error']}")
    return answer["result"]


def modified(url, first, last, out_dir):
    os.makedirs(out_dir, exist_ok=True)
    written = set()
    for i, start in enumerate(range(first, last, SEGMENT)):
        end = min(start + SEGMENT, last)
        written |= {a.lower() for a in rpc(url, "debug_getModifiedAccountsByNumber", [start, end])}
        if i + 1 in (1, 7, 14, 25, 50):
            print(f"{end - first} blocks: {len(written)} distinct accounts written")
    with open(os.path.join(out_dir, "written.json"), "w") as f:
        json.dump(sorted(written), f)


def trace(url, out_dir, blocks):
    os.makedirs(out_dir, exist_ok=True)
    for b in blocks:
        path = os.path.join(out_dir, f"p{b}.json")
        if os.path.exists(path):
            continue
        tag = hex(b)
        pre = rpc(url, "debug_traceBlockByNumber",
                  [tag, {"tracer": "prestateTracer", "tracerConfig": {"disableCode": True}}])
        receipts = rpc(url, "eth_getBlockReceipts", [tag], timeout=60)
        with open(os.path.join(out_dir, f"r{b}.json"), "w") as f:
            json.dump(receipts, f)
        with open(path, "w") as f:
            json.dump(pre, f)
        print(b, flush=True)


def traced_blocks(trace_dir):
    return sorted(int(m.group(1)) for f in glob.glob(os.path.join(trace_dir, "p*.json"))
                  if (m := re.search(r"p(\d+)\.json$", f)))


def block_sets(trace_dir, b):
    accounts, slots, codes = set(), set(), set()
    with open(os.path.join(trace_dir, f"p{b}.json")) as f:
        for tx in json.load(f):
            for address, account in tx["result"].items():
                address = address.lower()
                accounts.add(address)
                if account.get("codeHash"):
                    codes.add(account["codeHash"])
                for slot in account.get("storage") or {}:
                    slots.add((address, slot))
    logged = set()
    with open(os.path.join(trace_dir, f"r{b}.json")) as f:
        for receipt in json.load(f):
            for log in receipt["logs"]:
                for topic in log["topics"][1:]:
                    # an indexed address argument: 12 zero bytes, then 20 bytes whose
                    # first four are not all zero. That leaves out indexed small numbers
                    # (token ids, amounts) and the rare address with 8 leading zero digits.
                    if topic.startswith("0x" + "0" * 24) and topic[26:34] != "0" * 8:
                        logged.add("0x" + topic[26:])
    return accounts, slots, codes, logged


def analyze(trace_dir, written_json=None):
    written = set(json.load(open(written_json))) if written_json else None
    blocks = traced_blocks(trace_dir)
    data = [block_sets(trace_dir, b) for b in blocks]
    names = ["accounts", "slots", "code hashes", "log-only addresses"]
    print(f"{len(blocks)} blocks, {blocks[0]} to {blocks[-1]}")
    for i, name in enumerate(names):
        per_block = [len(d[i] - d[0]) if i == 3 else len(d[i]) for d in data]
        print(f"  per block, {name}: {statistics.mean(per_block):.0f}")
    if written is not None:
        # the last curve checks the power law: its week figure can be compared
        # with the number of accounts the measured range really wrote
        names += ["accounts read, never written", "log-only, never written",
                  "accounts written in the range (fit check)"]
    curves = {}
    for seed in range(20):
        order = list(range(len(data)))
        random.Random(seed).shuffle(order)
        accounts, slots, codes, logged = set(), set(), set(), set()
        for n, j in enumerate(order, 1):
            accounts |= data[j][0]
            slots |= data[j][1]
            codes |= data[j][2]
            logged |= data[j][3]
            log_only = logged - accounts
            sizes = [len(accounts), len(slots), len(codes), len(log_only)]
            if written is not None:
                sizes += [len(accounts - written), len(log_only - written),
                          len(accounts & written)]
            curves.setdefault(n, []).append(sizes)
    total = len(data)
    lo = min(25, total // 4)
    if lo < 2:
        sys.exit("analyze needs at least 8 traced blocks to fit a power law")
    for i, name in enumerate(names):
        at = {n: statistics.mean(c[i] for c in curves[n]) for n in (lo, total)}
        exponent = math.log(at[total] / at[lo]) / math.log(total / lo) if at[lo] else 0
        week = at[total] * (WEEK / total) ** exponent
        print(f"  {name}: union of {total} blocks {at[total]:.0f}, exponent {exponent:.3f}, "
              f"power law at a week {week / 1e6:.2f} M")


def proofs(url, trace_dir, max_blocks, pin=True):
    keys = {}
    for b in traced_blocks(trace_dir)[:max_blocks]:
        accounts, slots, _, _ = block_sets(trace_dir, b)
        for a in accounts:
            keys.setdefault(a, set())
        for a, s in slots:
            keys[a].add(s)
    # Pinned, every request asks for one block, so the deduplicated sets hold one
    # root; geth proves only its last 128 blocks (about 25 minutes), so a longer run
    # fails there. With `latest` the sets mix the roots the run saw.
    block = rpc(url, "eth_blockNumber", []) if pin else "latest"
    print(f"proofs at block {int(block, 16)}" if pin else "proofs at `latest`, not pinned")
    size = lambda node: (len(node) - 2) // 2
    account_bytes, slot_bytes, account_nodes, storage_nodes = [], [], set(), set()
    account_depths, slot_depths = {}, {}
    started = time.monotonic()
    for address, slots in keys.items():
        slots = sorted(slots)
        for part in [slots[i:i + 200] for i in range(0, len(slots), 200)] or [[]]:
            answer = rpc(url, "eth_getProof", [address, part, block], timeout=60)
            for proof in answer["storageProof"]:
                slot_bytes.append(sum(map(size, proof["proof"])))
                storage_nodes.update(proof["proof"])
                for depth, node in enumerate(proof["proof"]):
                    slot_depths.setdefault(depth, []).append(size(node))
        account_bytes.append(sum(map(size, answer["accountProof"])))
        account_nodes.update(answer["accountProof"])
        for depth, node in enumerate(answer["accountProof"]):
            account_depths.setdefault(depth, []).append(size(node))
    elapsed = time.monotonic() - started
    print(f"{len(keys)} accounts in {elapsed:.0f} s, {len(keys) / elapsed:.1f} a second "
          f"(one request at a time, slots included)")
    for name, sizes, depths in (("account", account_bytes, account_depths),
                                ("slot", slot_bytes, slot_depths)):
        if not sizes:
            continue
        nodes = sum(len(v) for v in depths.values()) / len(sizes)
        print(f"{len(sizes)} {name} proofs, mean {statistics.mean(sizes):.0f} B, {nodes:.1f} nodes")
        print("  node position: proofs reaching it, mean size: " + ", ".join(
            f"{d}: {len(v)}, {statistics.mean(v):.0f} B" for d, v in sorted(depths.items())))
    naive = sum(account_bytes) + sum(slot_bytes)
    print(f"one proof per key: {naive / 1e6:.1f} MB; deduplicated by node: accounts "
          f"{sum(map(size, account_nodes)) / 1e6:.1f} MB, storage "
          f"{sum(map(size, storage_nodes)) / 1e6:.1f} MB")


def main(argv):
    if len(argv) < 3:
        sys.exit(__doc__)
    command = argv[1]
    if command == "modified" and len(argv) == 6:
        modified(argv[2], int(argv[3]), int(argv[4]), argv[5])
    elif command == "trace" and len(argv) >= 5:
        trace(argv[2], argv[3], [int(b) for b in argv[4:]])
    elif command == "analyze":
        analyze(argv[2], argv[3] if len(argv) > 3 else None)
    elif command == "proofs" and 4 <= len(argv) <= 6:
        if len(argv) > 4 and not (argv[4].isascii() and argv[4].isdigit() and int(argv[4]) > 0) or len(argv) == 6 and argv[5] != "latest":
            sys.exit(__doc__)
        proofs(argv[2], argv[3], int(argv[4]) if len(argv) > 4 else 1_000_000,
               pin=len(argv) < 6)
    else:
        sys.exit(__doc__)


if __name__ == "__main__":
    main(sys.argv)
