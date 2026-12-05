#!/usr/bin/env python3
"""Fill the bee-factory cluster past its reserves and record what it keeps.

Usage:
  scripts/bee-factory-fill.py run   --dir DIR --batch ID --stages K --stage-chunks N
  scripts/bee-factory-fill.py probe --dir DIR

Milestone M0 of the one-week explorer plan: how many chunks the five-node
cluster holds in total, what it evicts once a node's reserve (2^22 chunks in
Bee 2.8.3) is full, and whether pinned chunks stay retrievable.

`run` takes DIR up to K stages. A stage uploads N filler chunks through the
upload node (random 4 MiB files on POST /bytes, no erasure coding, not
deferred: a request returns once Bee has pushed its chunks) and TRACERS
single-chunk files whose addresses it records. Stage 0 also uploads PINNED
tracers with Swarm-Pin, so the upload node pins them. After each stage the
script waits until every node's pull sync is idle and its reserve stops
changing, then probes.

`probe` records, for every node: reserveSize, storageRadius and pull sync
rate from GET /status; for every tracer, whether each node holds it locally
(HEAD /chunks, which asks only the local store); and for the tracers the
queen does not hold, whether the queen retrieves them from the network (GET
/chunks with Swarm-Cache: false, which keeps the copy out of the queen's cache
but not out of the nodes the retrieval passes: per-node counts include copies
earlier probes left). 200 is held; 404 is missing; Bee's 500 "read chunk
failed" on every try is tried again a minute and a half later and, if it
holds, counted as not retrieved and also under queen_read_failed, so a reader
can tell it from a 404 (a 404 on the second ask counts as plain missing, an
error on it as a probe error). Any other answer, or a transport failure, is counted
under probe_errors, never as missing.

Safety: refuses to run unless every node reports chain 1337 on GET /wallet
(.claude/agent/postage.md: bee-factory), and refuses a mutable batch. It never
buys a batch. Filling evicts chunks that are already on the cluster.

Everything goes to DIR, one directory per stage: stage-NN/uploaded.json (its
filler chunks and upload rate, written once its uploads are all done) and
stage-NN/tracers.jsonl (address, pinned), stage-NN/upload_secs_before (the
upload time of the stage's attempts so far, so stage_upload_secs sums the time
the script spent uploading it, not the time between attempts), and stages.jsonl (one record per
probed stage). A run that stops resumes where it stopped: a stage whose
uploads finished is settled and probed again; a stage whose uploads did not
is uploaded again, and the filler of the interrupted attempt is not counted
(filler_total is then a lower bound; the record says so). A filler file
whose upload keeps timing out (Bee can stall on one once the reserves are
full) is counted under failed_files and the stage goes on; some of its
chunks may have arrived, so filler_total is again a lower bound. A refusal
(HTTP 4xx, such as a full batch) still ends the run.
Tracers that stall the same way are skipped and counted under failed_tracers
and failed_pinned in uploaded.json. A stage record with nodes_stale: true
holds an earlier poll's node status (or null): the last /status call after
settling failed. Each record also names the batch, its TTL when the stage was
checked to start (or to settle, for a resumed one), its TTL after the probe
(batch_ttl_after_probe and batch_usable_after_probe; batch_gone on a 404), and
the nodes' overlays. A positive TTL on a usable batch after the probe shows a
record untouched by an expiry. A DIR is tied to its first batch, and a stage
does not start while the batch's TTL is below twice the longest
recorded stage (all its uploads, settling and probing; records from before
stage_upload_secs count the filler alone) or two hours, whichever is longer,
or, for a stage that only settles and probes, twice an hour plus 1.5 times the
longest probe (at least half an hour) but never more than a whole stage would
need. Top the batch up when it refuses, or an expiry during the stage would
read as eviction. That check is a backstop: the first stage past a reserve
took 4.5 times the longest before it.

Python 3 standard library only.
"""
import argparse
import concurrent.futures
import http.client
import json
import os
import pathlib
import sys
import time
import urllib.error
import urllib.request

# A transport failure: a refused or reset connection, a timeout, or a reply cut off
# mid-read (http.client.IncompleteRead is no OSError).
TRANSPORT = (OSError, http.client.HTTPException)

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


def request(method, url, body=None, headers=None, timeout=300, tries=3):
    """(status, body); transport errors are retried, then raised."""
    for attempt in range(tries):
        req = urllib.request.Request(url, data=body, method=method, headers=headers or {})
        try:
            with urllib.request.urlopen(req, timeout=timeout) as resp:
                return resp.status, resp.read()
        except urllib.error.HTTPError as e:
            return e.code, e.read()
        except TRANSPORT:
            if attempt == tries - 1:
                raise
            time.sleep(2 ** attempt)


def get_json(url):
    status, body = request("GET", url, timeout=60)
    if status != 200:
        raise RuntimeError(f"GET {url}: HTTP {status} {body[:200]!r}")
    return json.loads(body)


class UploadStalled(RuntimeError):
    """Every attempt timed out or got a server error; not a refusal."""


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
            status, body = request("POST", NODES[UPLOAD] + "/bytes", data, headers, tries=1)
        except TRANSPORT as e:
            status, body = None, str(e).encode()
        if status in (200, 201):
            return json.loads(body)["reference"]
        if status is not None and status < 500:
            raise RuntimeError(f"upload refused: HTTP {status} {body[:300]!r}")
        time.sleep(2 ** attempt)
    raise UploadStalled(f"upload failed after retries: {status} {body[:300]!r}")


def upload_all(count, make, workers, progress=None):
    """Run make(i) for i in range(count) on `workers` threads; results in order.
    The first failure cancels everything not started yet and is raised."""
    pool = concurrent.futures.ThreadPoolExecutor(workers)
    try:
        futs = [pool.submit(make, i) for i in range(count)]
        for i, fut in enumerate(concurrent.futures.as_completed(futs), 1):
            fut.result()
            if progress:
                progress(i)
        return [f.result() for f in futs]
    finally:
        pool.shutdown(wait=True, cancel_futures=True)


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
        if not isinstance(s, dict):
            raise RuntimeError(f"{name}: /status is not a JSON object")
        out[name] = {k: s.get(k) for k in
                     ("overlay", "reserveSize", "reserveSizeWithinRadius", "storageRadius",
                      "pullsyncRate")}
    return out


def settle(max_wait=3600, quiet_polls=3, poll=20):
    """Wait until pull sync is idle everywhere and no reserve size moved for `quiet_polls`
    polls. Returns (status, seconds, settled, stale): stale when the last status call
    failed and status is an earlier poll's (or None)."""
    start = time.monotonic()
    last, quiet, status = None, 0, None
    while time.monotonic() - start < max_wait:
        try:
            status = node_status()
        except (*TRANSPORT, RuntimeError, ValueError) as e:
            print(f"  settle: status failed ({e}), retrying", flush=True)
            last, quiet = None, 0
            time.sleep(poll)
            continue
        sizes = {n: s["reserveSize"] for n, s in status.items()}
        idle = all((s["pullsyncRate"] or 0) == 0 for s in status.values())
        quiet = quiet + 1 if (idle and sizes == last) else 0
        print(f"  settle {time.monotonic() - start:5.0f} s: "
              + " ".join(f"{n}={s['reserveSize'] or 0:,}/r{s['storageRadius']}" for n, s in status.items())
              + ("" if idle else " (syncing)"), flush=True)
        if quiet >= quiet_polls:
            return status, time.monotonic() - start, True, False
        last = sizes
        time.sleep(poll)
    print("  settle: gave up waiting; the stage record says settled: false", flush=True)
    try:
        return node_status(), time.monotonic() - start, False, False
    except (*TRANSPORT, RuntimeError, ValueError) as e:
        print(f"  settle: final status failed ({e}); the record keeps the last one", flush=True)
        return status, time.monotonic() - start, False, True


def stage_dirs(d):
    return sorted(p for p in d.glob("stage-*") if (p / "uploaded.json").exists())


def load_tracers(d):
    out = []
    for sd in stage_dirs(d):
        stage = int(sd.name.split("-")[1])
        with (sd / "tracers.jsonl").open() as f:
            out += [{"stage": stage, **json.loads(line)} for line in f]
    return out


READ_FAILED = "read chunk failed"


def chunk_answer(method, url, headers=None, tries=3):
    """True for 200, False for 404, READ_FAILED for the 500 "read chunk failed" Bee
    2.8.3 gives a GET no node can serve (checked on bee-factory, 2026-12-05) when every
    try says it. Any other status or a transport error is retried and then None, which
    the probe counts under probe_errors, never as missing."""
    missing = True
    for attempt in range(tries):
        try:
            status, body = request(method, url, headers=headers, timeout=60, tries=1)
        except TRANSPORT:
            status, body = None, b""
        if status == 200:
            if method == "HEAD" or len(body) > 8:
                return True
            # a 200 without a chunk's body falls through: retried, then a probe error
        if status == 404:
            return False
        # A HEAD has no body, so a HEAD 500 is never "read chunk failed": it ends as a
        # probe error. Bee answers a HEAD for a chunk the node lacks with 404.
        # Bee also says "read chunk failed" for a retrieval that failed in passing, so
        # it counts as missing only when every try says it.
        missing = missing and status == 500 and b"read chunk failed" in body
        if attempt < tries - 1:
            time.sleep(2 ** attempt)
    return READ_FAILED if missing else None


def probe(d, stage):
    tracers = load_tracers(d)

    def local(t):
        return {name: chunk_answer("HEAD", f"{api}/chunks/{t['address']}")
                for name, api in NODES.items()}

    with concurrent.futures.ThreadPoolExecutor(32) as pool:
        held = list(pool.map(local, tracers))

    def retrieve(t):
        return chunk_answer("GET", f"{NODES[QUEEN]}/chunks/{t['address']}",
                            headers={"Swarm-Cache": "false"})

    need = [t for t, h in zip(tracers, held) if h[QUEEN] is False]
    with concurrent.futures.ThreadPoolExecutor(16) as pool:
        got = dict(zip((t["address"] for t in need), pool.map(retrieve, need)))
        # Bee skips a peer that failed to deliver a chunk for a while, so tries seconds
        # apart can be one sample: ask once more for every read failure after 90 s.
        again = [t for t in need if got[t["address"]] == READ_FAILED]
        if again:
            print(f"  {len(again)} tracers read failed; asking again in 90 s", flush=True)
            time.sleep(90)
            # A read failure counts only when the second ask confirms it; an error on
            # the second ask makes the tracer a probe error.
            got.update(zip((t["address"] for t in again), pool.map(retrieve, again)))

    groups = {}
    for t, h in zip(tracers, held):
        key = f"stage{t['stage']}" + ("-pinned" if t["pinned"] else "")
        g = groups.setdefault(key, {"tracers": 0, "on_no_node": 0, "queen_retrieves": 0,
                                    "queen_read_failed": 0, "probe_errors": 0,
                                    **{f"on_{n}": 0 for n in NODES}})
        g["tracers"] += 1
        fetched = got.get(t["address"])
        if None in h.values() or (h[QUEEN] is False and fetched is None):
            g["probe_errors"] += 1
            continue
        for n in NODES:
            g[f"on_{n}"] += h[n]
        g["on_no_node"] += not any(h.values())
        g["queen_read_failed"] += fetched == READ_FAILED
        g["queen_retrieves"] += h[QUEEN] or fetched is True
    return {"probed_stage": stage, "tracer_groups": groups}


def upload_stage(sd, stage, args, restarted):
    """Upload a stage's filler and tracers; uploaded.json marks it complete."""
    # Upload time of earlier attempts, kept in the stage directory, so a restarted
    # upload still counts it (and not the time the script was not running).
    sd.mkdir(exist_ok=True)
    spent = sd / "upload_secs_before"
    try:
        before = float(spent.read_text())
    except (OSError, ValueError):
        before = 0.0
    attempt_start = time.monotonic()

    def save_spent(_=None):
        try:
            tmp = sd / "upload_secs_before.tmp"
            tmp.write_text(f"{before + time.monotonic() - attempt_start:.1f}\n")
            tmp.rename(spent)
        except OSError as e:  # bookkeeping only: never end a stage over it
            print(f"  could not save the upload time ({e})", flush=True)
    per_file = file_chunks(FILE_BYTES)
    files = -(-args.stage_chunks // per_file)
    print(f"stage {stage}: {files} files of {FILE_BYTES >> 20} MiB "
          f"({files * per_file:,} chunks) + {TRACERS} tracers", flush=True)
    tracers = []
    if stage == 0:
        def pinned(_):
            try:
                return upload(os.urandom(4096), args.batch, pin=True)
            except UploadStalled as e:
                print(f"  a pinned tracer failed, skipped: {e}", flush=True)
                return None

        refs = upload_all(PINNED, pinned, args.workers, save_spent)
        tracers += [{"address": r, "pinned": True} for r in refs if r]
        failed_pinned = sum(1 for r in refs if not r)
    else:
        failed_pinned = 0
    start = time.monotonic()

    def progress(i):
        save_spent()
        if i % 100 == 0 or i == files:
            print(f"  {i}/{files} files, {i * per_file / (time.monotonic() - start):,.0f} chunks/s",
                  flush=True)

    def filler(_):
        try:
            upload(os.urandom(FILE_BYTES), args.batch)
            return True
        except UploadStalled as e:
            print(f"  a filler file failed, counted and skipped: {e}", flush=True)
            return False

    ok = upload_all(files, filler, args.workers, progress)
    failed = ok.count(False)
    upload_secs = time.monotonic() - start
    def tracer(_):
        try:
            return upload(os.urandom(4096), args.batch)
        except UploadStalled as e:
            print(f"  a tracer failed, skipped: {e}", flush=True)
            return None

    refs = upload_all(TRACERS, tracer, args.workers, save_spent)
    tracers += [{"address": r, "pinned": False} for r in refs if r]
    failed_tracers = sum(1 for r in refs if not r)
    with (sd / "tracers.jsonl").open("w") as f:
        f.writelines(json.dumps(t) + "\n" for t in tracers)
    uploaded = {"filler_chunks": (files - failed) * per_file, "failed_files": failed,
                "stage_upload_secs": round(before + time.monotonic() - attempt_start, 1),
                "failed_tracers": failed_tracers, "failed_pinned": failed_pinned,
                "upload_secs": round(upload_secs, 1),
                "chunks_per_sec": round((files - failed) * per_file / upload_secs),
                "workers": args.workers, "after_interrupted_upload": restarted}
    tmp = sd / "uploaded.json.tmp"
    tmp.write_text(json.dumps(uploaded))
    tmp.rename(sd / "uploaded.json")
    return uploaded


def run(args):
    d = pathlib.Path(args.dir)
    d.mkdir(parents=True, exist_ok=True)
    args.batch = batch = args.batch.strip().lower().removeprefix("0x")
    if not batch:
        raise SystemExit("--batch is empty")
    info = check_cluster(batch)
    print(f"batch {batch}: depth {info['depth']}, utilization {info['utilization']}, "
          f"TTL {info['batchTTL']} s")
    # DIR belongs to one batch: after a bee-factory restart the cluster is empty, and
    # going on in the same DIR with a new batch would record every earlier tracer as lost.
    bound = d / "batch"
    if bound.exists():
        if bound.read_text().strip().lower().removeprefix("0x") != batch:
            raise SystemExit(f"{d} was filled with batch {bound.read_text().strip()}, "
                             f"not {batch}: use a new --dir for a new cluster")
    elif (d / "stages.jsonl").exists() or any(d.glob("stage-*")):
        raise SystemExit(f"{d} holds stages from before the script recorded its batch: if they "
                         f"were filled with {batch}, write that id into {bound}; otherwise use a "
                         f"new --dir")
    else:
        bound.write_text(batch + "\n")
    records = d / "stages.jsonl"
    probed, keep = set(), []
    if records.exists():
        # A run stopped while appending leaves a cut-off last line, or a whole record
        # without its newline: keep what parses, drop a broken last line, and write the
        # file back newline-terminated before anything is appended.
        text = records.read_text()
        lines = [l for l in text.splitlines() if l.strip()]
        for i, line in enumerate(lines):
            try:
                probed.add(json.loads(line)["stage"])
                keep.append(line)
            except (json.JSONDecodeError, KeyError, TypeError):
                if i != len(lines) - 1:
                    raise
                print(f"stages.jsonl: dropping a last line that is no stage record: {line[:200]!r}",
                      flush=True)
        fixed = "".join(l + "\n" for l in keep)
        if fixed != text:
            tmp = records.with_suffix(".jsonl.tmp")
            tmp.write_text(fixed)
            tmp.rename(records)
    def stage_secs(r):
        return ((r.get("stage_upload_secs") or r.get("upload_secs") or 0)
                + (r.get("settle_secs") or 0) + (r.get("probe_secs") or 0))

    # The longest recorded stage and probe, so a resumed run checks its first stage too.
    old = [json.loads(l) for l in keep]
    longest = max(map(stage_secs, old), default=0)
    longest_probe = max(((r.get("probe_secs") or 0) for r in old), default=0)
    for stage in range(args.stages):
        if stage in probed:
            continue
        # An expiring batch leaves every reserve, which a probe would read as eviction.
        sd = d / f"stage-{stage:02}"
        for attempt in range(10):  # a passing blip between stages must not end the run
            try:
                ttl = check_cluster(batch)["batchTTL"]
                break
            except (*TRANSPORT, RuntimeError, ValueError) as e:
                # A refusal (an unknown or expired batch: 404) ends the run at once.
                if attempt == 9 or (isinstance(e, RuntimeError) and " HTTP 4" in str(e)):
                    raise
                print(f"  batch check failed ({e}), retrying in a minute", flush=True)
                time.sleep(60)
        # Twice the longest stage so far, and at least two hours; a stage whose uploads
        # are done only settles (an hour at most) and probes.
        if (sd / "uploaded.json").exists():
            # Each probe covers every stage so far and grows: half as long again as the
            # longest one, and at least half an hour.
            need = min(2 * (3600 + max(1.5 * longest_probe, 1800)),
                       max(2 * longest, 2 * 3600))
        else:
            need = max(2 * longest, 2 * 3600)
        if ttl < need:
            raise SystemExit(f"batch TTL {ttl} s is below the {need:.0f} s stage {stage} may "
                             f"take twice over: top the batch up first")
        restarted = sd.exists() and not (sd / "uploaded.json").exists()
        if (sd / "uploaded.json").exists():
            print(f"stage {stage}: uploads done earlier, settling and probing again", flush=True)
            uploaded = json.loads((sd / "uploaded.json").read_text())
        else:
            uploaded = upload_stage(sd, stage, args, restarted)
        status, settle_secs, settled, stale = settle()
        probe_start = time.monotonic()
        probed_now = probe(d, stage)
        # The exact check, where the one before the stage only guesses: a batch still
        # alive after the probe means no expiry touched this record.
        try:
            info = get_json(f"{NODES[UPLOAD]}/stamps/{batch}")
            after = {"batch_ttl_after_probe": info["batchTTL"],
                     "batch_usable_after_probe": info.get("usable")}
        except RuntimeError as e:
            after = {"batch_gone": " HTTP 404" in str(e), "batch_check_error": str(e)[:200]}
        except (*TRANSPORT, ValueError, KeyError) as e:
            after = {"batch_check_error": str(e)[:200]}
        done = [json.loads((p / "uploaded.json").read_text()) for p in stage_dirs(d)]
        total = sum(u["filler_chunks"] for u in done)
        record = {
            "stage": stage,
            "time": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
            "batch": batch,
            "batch_ttl_at_check": ttl,
            **uploaded,
            "filler_total": total,
            "filler_total_is_lower_bound": any(
                u["after_interrupted_upload"] or u.get("failed_files") for u in done),
            "settled": settled,
            "settle_secs": round(settle_secs),
            "nodes": status,
            "nodes_stale": stale,
            "probe_secs": round(time.monotonic() - probe_start),
            **after,
            **probed_now,
        }
        with records.open("a") as f:
            f.write(json.dumps(record) + "\n")
        print(json.dumps(record, indent=1), flush=True)
        longest = max(longest, stage_secs(record))
        longest_probe = max(longest_probe, record["probe_secs"])


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    r = sub.add_parser("run")
    r.add_argument("--dir", required=True)
    r.add_argument("--batch", required=True)
    r.add_argument("--stages", type=int, default=1, help="stages the DIR ends up with")
    r.add_argument("--stage-chunks", type=int, default=1_000_000)
    r.add_argument("--workers", type=int, default=16)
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
