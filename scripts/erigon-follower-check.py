#!/usr/bin/env python3
"""Check that an execution node serves what a block follower needs.

Usage: scripts/erigon-follower-check.py [RPC_URL] [WINDOW_BLOCKS] [SAMPLES] [WORKERS] [AT]

Milestone M0 of the one-week explorer plan: before `ethswarm follow` is built,
confirm that the node answers every request the follower makes, at the
finalized head and at the start of the window (WINDOW_BLOCKS behind it,
default 50,400, one week of mainnet), and how fast.

Per sampled block it asks for:
- eth_getBlockByNumber with full transactions   (blocks1, tx1, addr1)
- eth_getBlockReceipts                           (blocks1, addr1)
- trace_block                                    (addr1 TRACE; TRACES=0 in the
                                                  environment skips it, for a
                                                  node without trace_*)
- debug_traceBlockByNumber, prestateTracer in diff mode
                                                 (state1 before Amsterdam,
                                                  docs/state-on-swarm.md)
- debug_getModifiedAccountsByNumber              (every account the block
                                                  changed, system calls and
                                                  withdrawals included)

Checked: the answers' counts agree with the block (one receipt and one
prestate result per transaction), and which accounts the block changed that
no transaction's prestate diff names. Not checked here: header hashes and
roots, which the Rust fetch path (src/addr/fetch.rs) verifies on every block.

A heavy client in the sense of docs/runbook.md, step 0: WORKERS blocks in
flight, each re-executed for the prestate tracer and for trace_block. Run it
only when the node's heavy-client slot is free.

Then it fetches SAMPLES consecutive blocks with WORKERS requests in flight and
reports blocks per second for the follower's requests together, the rate a
backfill would run at. AT picks where: "head" (default, the blocks below the
finalized one, as a follower that keeps up sees them) or "window" (from the
window start up, as a backfill of the window starts; older history is colder
in the node's caches).

Python 3 standard library only.
"""
import concurrent.futures
import json
import os
import statistics
import sys
import time
import urllib.request

RPC = sys.argv[1] if len(sys.argv) > 1 else os.environ.get(
    "ETH2SWARM_RPC", "http://127.0.0.1:8645")
WINDOW = int(sys.argv[2]) if len(sys.argv) > 2 else 50_400
SAMPLES = int(sys.argv[3]) if len(sys.argv) > 3 else 200
WORKERS = int(sys.argv[4]) if len(sys.argv) > 4 else 16
AT = sys.argv[5] if len(sys.argv) > 5 else "head"
TRACES = os.environ.get("TRACES", "1") != "0"

# System contracts written outside any transaction (Cancun and Prague).
SYSTEM = {
    "0x000f3df6d732807ef1319fb7b8bb8522d0beac02": "EIP-4788 beacon roots",
    "0x0000f90827f1c53a10cb7a02335b175320002935": "EIP-2935 block hashes",
    "0x00000961ef480eb55e80d19ad83579a64c007002": "EIP-7002 withdrawal requests",
    "0x0000bbddc7ce488642fb579f8b00f3a590007251": "EIP-7251 consolidations",
}
PRESTATE = {"tracer": "prestateTracer", "tracerConfig": {"diffMode": True}}


def call(method, params, timeout=120):
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method,
                       "params": params}).encode()
    req = urllib.request.Request(RPC, body, {"Content-Type": "application/json"})
    start = time.monotonic()
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        raw = resp.read()
    secs = time.monotonic() - start
    answer = json.loads(raw)
    if "error" in answer:
        raise RuntimeError(f"{method}: {answer['error']}")
    return answer["result"], secs, len(raw)


def block_requests(n):
    """Every request the follower makes for block n: {method: (result, secs, bytes)}."""
    h = hex(n)
    out = {
        "eth_getBlockByNumber": call("eth_getBlockByNumber", [h, True]),
        "eth_getBlockReceipts": call("eth_getBlockReceipts", [h]),
        "debug_traceBlockByNumber": call("debug_traceBlockByNumber", [h, PRESTATE]),
        "debug_getModifiedAccountsByNumber":
            call("debug_getModifiedAccountsByNumber", [n]),
    }
    if TRACES:
        out["trace_block"] = call("trace_block", [h])
    return out


def check_block(n, label):
    print(f"\n{label}: block {n:,}")
    answers = block_requests(n)
    for method, (_, secs, size) in answers.items():
        print(f"  {method:36} {secs*1000:8.0f} ms {size/1024:9.0f} KiB")
    block = answers["eth_getBlockByNumber"][0]
    txs = len(block["transactions"])
    receipts = len(answers["eth_getBlockReceipts"][0])
    pre = answers["debug_traceBlockByNumber"][0]
    print(f"  transactions {txs}, receipts {receipts}, prestate results {len(pre)}"
          f", withdrawals {len(block.get('withdrawals') or [])}")
    problems = []
    if receipts != txs:
        problems.append(f"{receipts} receipts for {txs} transactions")
    if len(pre) != txs:
        problems.append(f"{len(pre)} prestate results for {txs} transactions")
    in_diffs = set()
    for tx in pre:
        if "error" in tx:
            problems.append(f"prestate error in {tx.get('txHash')}: {tx['error']}")
            continue
        for side in ("pre", "post"):
            in_diffs |= {a.lower() for a in tx["result"].get(side, {})}
    modified = {a.lower() for a in answers["debug_getModifiedAccountsByNumber"][0]}
    withdrawn = {w["address"].lower() for w in block.get("withdrawals") or []}
    missing = sorted(modified - in_diffs)
    print(f"  accounts changed: {len(modified)}; named by no transaction's diff: {len(missing)}")
    for a in missing:
        why = SYSTEM.get(a) or ("withdrawal recipient" if a in withdrawn else "UNEXPLAINED")
        print(f"    {a}  {why}")
        if why == "UNEXPLAINED":
            problems.append(f"{a} changed outside every transaction, not a known system write")
    for p in problems:
        print(f"  PROBLEM: {p}")
    return not problems


def main():
    print(f"node: {call('web3_clientVersion', [])[0]} at {RPC}")
    chain = int(call("eth_chainId", [])[0], 16)
    tags = {}
    for t in ("latest", "safe", "finalized"):
        block = call("eth_getBlockByNumber", [t, False])[0]
        if block is None:
            raise SystemExit(f"the node has no {t} block (still syncing?)")
        tags[t] = int(block["number"], 16)
    print(f"chain {chain}; latest {tags['latest']:,}, safe {tags['safe']:,}, "
          f"finalized {tags['finalized']:,} ({tags['latest'] - tags['finalized']} behind latest)")

    fin = tags["finalized"]
    if AT not in ("head", "window"):
        raise SystemExit(f"AT must be head or window, not {AT!r}")
    if fin <= max(WINDOW, SAMPLES):
        raise SystemExit(f"finalized block {fin:,} must be above max(WINDOW, SAMPLES) = "
                         f"{max(WINDOW, SAMPLES):,}")
    if AT == "window" and SAMPLES > WINDOW:
        raise SystemExit("AT=window samples blocks from the window start up: SAMPLES must not exceed WINDOW")
    ok = check_block(fin, "finalized head")
    ok &= check_block(fin - WINDOW, f"window start ({WINDOW:,} blocks back)")

    if AT == "window":
        numbers = range(fin - WINDOW, fin - WINDOW + SAMPLES)
    else:
        numbers = range(fin - SAMPLES, fin)
    print(f"\nthroughput: blocks {numbers.start:,} to {numbers.stop - 1:,}, "
          f"{WORKERS} in flight, every request above")
    per_method = {}
    start = time.monotonic()
    with concurrent.futures.ThreadPoolExecutor(WORKERS) as pool:
        for answers in pool.map(block_requests, numbers):
            for method, (_, secs, size) in answers.items():
                per_method.setdefault(method, []).append((secs, size))
    wall = time.monotonic() - start
    print(f"  {SAMPLES / wall:.1f} blocks/s ({wall:.1f} s); a window of {WINDOW:,} blocks "
          f"takes about {WINDOW / (SAMPLES / wall) / 3600:.1f} h to backfill")
    for method, rows in per_method.items():
        secs = [r[0] for r in rows]
        print(f"  {method:36} median {statistics.median(secs)*1000:6.0f} ms, "
              f"p95 {sorted(secs)[int(len(secs)*0.95)]*1000:6.0f} ms, "
              f"mean {statistics.mean(r[1] for r in rows)/1024:6.0f} KiB")
    without_traces = sum(statistics.mean(r[0] for r in rows)
                         for m, rows in per_method.items() if m != "trace_block")
    print(f"  sum of the mean latencies with {WORKERS} in flight, without trace_block: "
          f"{without_traces:.2f} s (a slot is 12 s; check_block above times one block's "
          f"requests one after the other)")
    print("\nall checks passed" if ok else "\nPROBLEMS above")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
