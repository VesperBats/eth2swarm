#!/usr/bin/env python3
"""Measure logs on a mainnet node for the log-index spec (read-only, one request at a time).

Usage: logs1-measure.py <rpc> <outdir> <name>:<first>:<count> ...
Per window writes <outdir>/<name>.logs.gz (one line per log) and <outdir>/<name>.blocks
(one line per block), and <outdir>/<name>.keys.gz (key id -> address-shaped flag).
"""
import gzip, json, os, subprocess, sys, time, urllib.request

RPC = sys.argv[1]
OUT = sys.argv[2]
os.makedirs(OUT, exist_ok=True)


def call(method, params):
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).encode()
    for attempt in range(6):
        try:
            req = urllib.request.Request(RPC, body, {"Content-Type": "application/json"})
            with urllib.request.urlopen(req, timeout=120) as r:
                res = json.load(r)
            if "error" in res:
                raise RuntimeError(res["error"])
            return res["result"]
        except Exception as e:  # back off, never hammer the node
            time.sleep(2 ** attempt)
            last = e
    raise last


def rlp_len(n):
    return b"" if n == 0 else n.to_bytes((n.bit_length() + 7) // 8, "big")


def rlp_bytes(b):
    if len(b) == 1 and b[0] < 0x80:
        return b
    if len(b) <= 55:
        return bytes([0x80 + len(b)]) + b
    l = rlp_len(len(b))
    return bytes([0xB7 + len(l)]) + l + b


def rlp_list(items):
    p = b"".join(items)
    if len(p) <= 55:
        return bytes([0xC0 + len(p)]) + p
    l = rlp_len(len(p))
    return bytes([0xF7 + len(l)]) + l + p


def rlp_int(n):
    return rlp_bytes(rlp_len(n))


def hb(h):
    return bytes.fromhex(h[2:])


def zstd_len(b):
    return len(subprocess.run(["zstd", "-3", "-q", "-c"], input=b, capture_output=True, check=True).stdout)


for spec in sys.argv[3:]:
    name, first, count = spec.split(":")
    first, count = int(first), int(count)
    ids = {}
    flags = []

    def kid(v):
        i = ids.get(v)
        if i is None:
            i = len(ids)
            ids[v] = i
            flags.append(1 if v[:24] == "0" * 24 else 0)
        return i

    t0 = time.time()
    with gzip.open(f"{OUT}/{name}.logs.gz", "wt") as lf, open(f"{OUT}/{name}.blocks", "w") as bf:
        for n in range(first, first + count):
            blk = call("eth_getBlockByNumber", [hex(n), False])
            recs = call("eth_getBlockReceipts", [hex(n)])
            bloom = hb(blk["logsBloom"])
            bits = sum(bin(x).count("1") for x in bloom)
            lean = []
            nlogs = 0
            datab = 0
            for r in recs:
                logs = []
                for lg in r["logs"]:
                    a = lg["address"].lower()[2:].rjust(64, "0")
                    tops = [t.lower()[2:] for t in lg["topics"]]
                    row = [n - first, int(lg["transactionIndex"], 16), int(lg["logIndex"], 16),
                           len(hb(lg["data"])), kid(a)] + [kid(t) for t in tops]
                    lf.write(" ".join(map(str, row)) + "\n")
                    nlogs += 1
                    datab += len(hb(lg["data"]))
                    logs.append(rlp_list([rlp_bytes(hb(lg["address"])),
                                          rlp_list([rlp_bytes(hb(t)) for t in lg["topics"]]),
                                          rlp_bytes(hb(lg["data"]))]))
                st = r.get("root") or r.get("status") or "0x0"
                stb = hb(st) if len(st) == 66 else rlp_len(int(st, 16))
                if n < 4_370_000 and "root" not in r:
                    # Erigon 3 drops the pre-Byzantium post-state root, which blocks1 keeps:
                    # count 32 bytes in its place, so the size is blocks1's
                    stb = bytes(32)
                lean.append(rlp_list([rlp_int(int(r.get("type", "0x0"), 16)), rlp_bytes(stb),
                                      rlp_int(int(r["cumulativeGasUsed"], 16)), rlp_list(logs)]))
            leanb = rlp_list(lean)
            z = zstd_len(leanb) if n % 4 == 0 else -1
            bf.write(f"{n} {len(recs)} {nlogs} {datab} {bits} {len(leanb)} {z}\n")
    with gzip.open(f"{OUT}/{name}.keys.gz", "wt") as kf:
        kf.write("".join(map(str, flags)))
    print(name, first, count, f"{time.time() - t0:.0f}s", len(ids), "keys", flush=True)
