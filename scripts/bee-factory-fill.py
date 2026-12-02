#!/usr/bin/env python3
"""Fill the bee-factory cluster past its reserves and record what it keeps.

Usage:
  scripts/bee-factory-fill.py run   --dir DIR --batch ID --stages K --stage-chunks N
  scripts/bee-factory-fill.py probe --dir DIR

Milestone M0 of the one-week explorer plan: how many chunks the five-node
cluster holds in total, what it evicts once a node's reserve (2^22 chunks in
Bee 2.8.3) is full, and whether pinned chunks stay retrievable.

`run` appends K stages to DIR. A stage uploads N filler chunks through the
upload node (random 4 MiB files on POST /bytes, no erasure coding, not
deferred: a request returns once Bee has pushed its chunks) and TRACERS
single-chunk files whose addresses it records. The first stage of a DIR also
uploads PINNED tracers with Swarm-Pin, so the upload node pins them. After
each stage the script waits until every node's pull sync is idle and its
reserve stops changing, then probes.

`probe` records, for every node: reserveSize, storageRadius and pull sync
rate from GET /status; for every tracer, whether each node holds it locally
(HEAD /chunks, which asks only the local store); and for the tracers the
queen does not hold, whether the queen retrieves them from the network (GET
/chunks with Swarm-Cache: false, so the probe does not leave a copy behind).

Safety: refuses to run unless every node reports chain 1337 on GET /wallet
(.claude/agent/postage.md: bee-factory), and refuses a mutable batch. It never
buys a batch. Filling evicts chunks that are already on the cluster.

Everything goes to DIR: tracers.jsonl (stage, address, pinned) and
stages.jsonl (one record per stage: upload rate, node status, tracer counts).
Python 3 standard library only.
"""
import argparse
import concurrent.futures
import json
import os
import pathlib
import sys
import time
import urllib.error
import urllib.request

NODES = {  # name -> API, the ports of scripts/patch-bee-factory-ports.sh
    "queen": "http://localhost:1733",
    "worker1": "http://localhost:1735",
    "worker2": "http://localhost:1737",
    "worker3": "http://localhost:1739",
    "worker4": "http://localhost:1741",
}
UPLOAD = "worker1"  # holds bee-factory's batches
QUEEN = "queen"
FILE_BYTES = 4 << 20
TRACERS = 500
PINNED = 500


def file_chunks(length):
    """Chunks of a Swarm file of `length` bytes without erasure coding."""
    n = max(1, -(-length // 4096))
    total = n
    while n > 1:
        n = -(-n // 128)
        total += n
    return total


def request(method, url, body=None, headers=None, timeout=300):
    req = urllib.request.Request(url, data=body, method=method, headers=headers or {})
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            return resp.status, resp.read()
    except urllib.error.HTTPError as e:
        return e.code, e.read()


def get_json(url):
    status, body = request("GET", url, timeout=60)
    if status != 200:
        raise RuntimeError(f"GET {url}: HTTP {status} {body[:200]!r}")
    return json.loads(body)


def upload(data, batch, pin=False):
    headers = {
        "Content-Type": "application/octet-stream",
        "Swarm-Postage-Batch-Id": batch,
        "Swarm-Redundancy-Level": "0",
        "Swarm-Deferred-Upload": "false",
    }
    if pin:
        headers["Swarm-Pin"] = "true"
    for attempt in range(5):
        try:
            status, body = request("POST", NODES[UPLOAD] + "/bytes", data, headers)
        except OSError as e:
            status, body = None, str(e).encode()
        if status in (200, 201):
            return json.loads(body)["reference"]
        if status is not None and status < 500:
            raise RuntimeError(f"upload refused: HTTP {status} {body[:300]!r}")
        time.sleep(2 ** attempt)
    raise RuntimeError(f"upload failed after retries: {status} {body[:300]!r}")


def check_cluster(batch=None):
    for name, api in NODES.items():
        chain = get_json(api + "/wallet").get("chainID")
        if chain != 1337:
            raise SystemExit(f"{name} ({api}) reports chain {chain}, not bee-factory's 1337: refused")
    if batch:
        info = get_json(f"{NODES[UPLOAD]}/stamps/{batch}")
        if not info.get("immutableFlag"):
            raise SystemExit(f"batch {batch} is mutable: refused (postage.md rule 5)")
        if not info.get("usable"):
            raise SystemExit(f"batch {batch} is not usable yet")
        return info


def node_status():
    out = {}
    for name, api in NODES.items():
        s = get_json(api + "/status")
        out[name] = {k: s.get(k) for k in
                     ("reserveSize", "reserveSizeWithinRadius", "storageRadius", "pullsyncRate")}
    return out


def settle(max_wait=3600, quiet_polls=3, poll=20):
    """Wait until pull sync is idle everywhere and no reserve size moved for `quiet_polls` polls."""
    start = time.monotonic()
    last, quiet = None, 0
    while time.monotonic() - start < max_wait:
        status = node_status()
        sizes = {n: s["reserveSize"] for n, s in status.items()}
        idle = all((s["pullsyncRate"] or 0) == 0 for s in status.values())
        quiet = quiet + 1 if (idle and sizes == last) else 0
        print(f"  settle {time.monotonic() - start:5.0f} s: "
              + " ".join(f"{n}={s['reserveSize']:,}/r{s['storageRadius']}" for n, s in status.items())
              + ("" if idle else " (syncing)"), flush=True)
        if quiet >= quiet_polls:
            return status, time.monotonic() - start
        last = sizes
        time.sleep(poll)
    print("  settle: gave up waiting", flush=True)
    return node_status(), time.monotonic() - start


def load_tracers(d):
    p = d / "tracers.jsonl"
    return [json.loads(line) for line in p.open()] if p.exists() else []


def probe(d, stage):
    tracers = load_tracers(d)

    def local(t):
        return {name: request("HEAD", f"{api}/chunks/{t['address']}", timeout=60)[0] == 200
                for name, api in NODES.items()}

    with concurrent.futures.ThreadPoolExecutor(32) as pool:
        held = list(pool.map(local, tracers))

    def retrieve(t):
        status, body = request("GET", f"{NODES[QUEEN]}/chunks/{t['address']}",
                               headers={"Swarm-Cache": "false"}, timeout=60)
        return status == 200 and len(body) > 8

    need = [t for t, h in zip(tracers, held) if not h[QUEEN]]
    with concurrent.futures.ThreadPoolExecutor(16) as pool:
        got = dict(zip((t["address"] for t in need), pool.map(retrieve, need)))

    groups = {}
    for t, h in zip(tracers, held):
        key = f"stage{t['stage']}" + ("-pinned" if t["pinned"] else "")
        g = groups.setdefault(key, {"tracers": 0, "on_no_node": 0, "queen_retrieves": 0,
                                    **{f"on_{n}": 0 for n in NODES}})
        g["tracers"] += 1
        for n in NODES:
            g[f"on_{n}"] += h[n]
        g["on_no_node"] += not any(h.values())
        g["queen_retrieves"] += h[QUEEN] or got.get(t["address"], False)
    return {"probed_stage": stage, "tracer_groups": groups}


def run(args):
    d = pathlib.Path(args.dir)
    d.mkdir(parents=True, exist_ok=True)
    info = check_cluster(args.batch)
    print(f"batch {args.batch}: depth {info['depth']}, utilization {info['utilization']}, "
          f"TTL {info['batchTTL']} s")
    done = [json.loads(line) for line in (d / "stages.jsonl").open()] if (d / "stages.jsonl").exists() else []
    first = len(done)
    per_file = file_chunks(FILE_BYTES)
    files = -(-args.stage_chunks // per_file)
    total = sum(s["filler_chunks"] for s in done)
    for stage in range(first, first + args.stages):
        print(f"stage {stage}: {files} files of {FILE_BYTES >> 20} MiB "
              f"({files * per_file:,} chunks) + {TRACERS} tracers", flush=True)
        if stage == 0:
            with (d / "tracers.jsonl").open("a") as f:
                for _ in range(PINNED):
                    ref = upload(os.urandom(4096), args.batch, pin=True)
                    f.write(json.dumps({"stage": 0, "address": ref, "pinned": True}) + "\n")
        start = time.monotonic()
        with concurrent.futures.ThreadPoolExecutor(args.workers) as pool:
            futs = [pool.submit(upload, os.urandom(FILE_BYTES), args.batch) for _ in range(files)]
            for i, fut in enumerate(concurrent.futures.as_completed(futs), 1):
                fut.result()
                if i % 100 == 0 or i == files:
                    secs = time.monotonic() - start
                    print(f"  {i}/{files} files, {i * per_file / secs:,.0f} chunks/s", flush=True)
        upload_secs = time.monotonic() - start
        with (d / "tracers.jsonl").open("a") as f, \
                concurrent.futures.ThreadPoolExecutor(args.workers) as pool:
            for ref in pool.map(lambda _: upload(os.urandom(4096), args.batch), range(TRACERS)):
                f.write(json.dumps({"stage": stage, "address": ref, "pinned": False}) + "\n")
        total += files * per_file
        status, settle_secs = settle()
        record = {
            "stage": stage,
            "time": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
            "filler_chunks": files * per_file,
            "filler_total": total,
            "upload_secs": round(upload_secs, 1),
            "chunks_per_sec": round(files * per_file / upload_secs),
            "settle_secs": round(settle_secs),
            "nodes": status,
            **probe(d, stage),
        }
        with (d / "stages.jsonl").open("a") as f:
            f.write(json.dumps(record) + "\n")
        print(json.dumps(record, indent=1), flush=True)


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    r = sub.add_parser("run")
    r.add_argument("--dir", required=True)
    r.add_argument("--batch", required=True)
    r.add_argument("--stages", type=int, default=1)
    r.add_argument("--stage-chunks", type=int, default=1_000_000)
    r.add_argument("--workers", type=int, default=8)
    p = sub.add_parser("probe")
    p.add_argument("--dir", required=True)
    args = ap.parse_args()
    if args.cmd == "run":
        run(args)
    else:
        check_cluster()
        print(json.dumps({"nodes": node_status(), **probe(pathlib.Path(args.dir), None)}, indent=1))


if __name__ == "__main__":
    sys.exit(main())
