#!/usr/bin/env python3
"""The tamper demo's second step (docs/tamper-demo.md): signs copies of honest records under a
test key of its own, some of them altered, and uploads them to a bee-factory node, so that a
test build of the explorer that trusts that key shows the app refusing them.

  forge.py data <bee> <batch> <key-file> <socs.json> <tampers.json>
      the SOCs collect.mjs wrote, each signed anew with the key; the records the tampers
      name are altered first (below). Bodies are uploaded as new files.
  forge.py lc1 <bee> <batch> <key-file> <honest-owner> <beacon> <period> <block-root>
      an lc1 dataset of two records under the key: `bootstrap:<period>` for <block-root>,
      honest, from the beacon node, and `update:<period>`, the honest owner's record with
      its sync committee's signature broken. A build anchored at (<period>, <block-root>)
      refuses it on its first sync.
  forge.py site <bee> <batch> <dir>
      uploads <dir>, which holds no links, as a website (POST /bzz, index.html; hidden
      files left out) and prints its reference

Tampers (a JSON list):
  {"kind": "body-value", "block": n, "tx": i, "factor": f}   the value of transaction i of
      block n's body multiplied by f: a new body file the header record names
  {"kind": "header-beneficiary", "block": n, "to": "0x…"}   the fee recipient in the header
      record's header changed: its hash is no longer the block's
  {"kind": "addr1-entry", "address": "0x…", "block": n, "slot": s, "roles": r}   an entry
      added to the address's record in the slice that holds block n (the address must have
      a record there, inline). The slice record is copied as it is: its `appearances` and
      `buckets_root` still count the honest bucket, which no reader checks
      (docs/address-index.md, *SliceRecord*). Block n must be in the plan's `blocks` or
      `extraHeaders`, so that the forged entry's block has a header record to check it with

Mainnet only (chain 1 in the lc1 identifiers, Electra or Fulu objects).
Refuses a mutable batch (.claude/agent/postage.md, rule 5), an unusable or full one, and any
node that does not report bee-factory's chain 1337 (GET /wallet), or does not answer: the demo's data never goes to a real network. Needs eth_keys and eth_utils.
"""
from http.client import HTTPException
import json
import sys
import urllib.error
import urllib.request

from eth_keys import keys
from eth_utils import keccak

SPAN = 8


def http(method, url, body=None, headers=None):
    req = urllib.request.Request(url, data=body, method=method, headers=headers or {})
    with urllib.request.urlopen(req, timeout=120) as r:
        return r.read()


def ask(bee, path):
    """GET <path> as a JSON object, or a refusal that names what went wrong."""
    try:
        out = json.loads(http("GET", f"{bee}{path}"))
    except urllib.error.HTTPError as e:
        sys.exit(f"{bee} answers {e.code} to GET {path}: refusing to upload")
    except (OSError, ValueError, HTTPException) as e:
        sys.exit(f"{bee} gives no usable answer to GET {path} ({e}): refusing to upload")
    if not isinstance(out, dict):
        sys.exit(f"{bee} answers GET {path} with no JSON object: refusing to upload")
    return out


def bee_factory(bee, batch):
    """A bee-factory node (chain 1337) and an immutable, usable batch with room left."""
    chain = ask(bee, "/wallet").get("chainID")
    if chain != 1337:
        sys.exit(f"{bee} reports chain {chain}, not bee-factory's 1337: refusing to upload")
    stamp = ask(bee, f"/stamps/{batch}")
    if not stamp.get("immutableFlag"):
        sys.exit(f"batch {batch} is not immutable: refusing to upload (.claude/agent/postage.md, rule 5)")
    if not stamp.get("usable"):
        sys.exit(f"batch {batch} is not usable (yet): refusing to upload")
    depth, bucket_depth = stamp.get("depth"), stamp.get("bucketDepth")
    if not isinstance(depth, int) or not isinstance(bucket_depth, int):
        sys.exit(f"batch {batch} reports no depth and bucket depth: refusing to upload")
    if stamp.get("utilization", 0) >= 2 ** (depth - bucket_depth):
        sys.exit(f"batch {batch} is already full: refusing to upload")


# --- Swarm ---------------------------------------------------------------------------


def bmt_root(payload):
    level = payload + bytes(4096 - len(payload))
    while len(level) > 32:
        level = b"".join(keccak(level[i:i + 64]) for i in range(0, len(level), 64))
    return level


def cac_address(span, payload):
    return keccak(span + bmt_root(payload))


def sign_soc(key, ident, span, payload):
    """EIP-191 personal-sign over keccak256(identifier ‖ cac), as r ‖ s ‖ v (27/28)."""
    digest = keccak(ident + cac_address(span, payload))
    msg = keccak(b"\x19Ethereum Signed Message:\n32" + digest)
    sig = key.sign_msg_hash(msg)
    return sig.r.to_bytes(32, "big") + sig.s.to_bytes(32, "big") + bytes([sig.v + 27])


def put_soc(bee, batch, key, ident, payload):
    span = len(payload).to_bytes(SPAN, "little")
    assert len(payload) <= 4096, f"SOC payload of {len(payload)} bytes"
    sig = sign_soc(key, ident, span, payload)
    owner = key.public_key.to_canonical_address().hex()
    http("POST", f"{bee}/soc/{owner}/{ident.hex()}?sig={sig.hex()}", span + payload,
         {"Swarm-Postage-Batch-Id": batch, "Swarm-Deferred-Upload": "false",
          "Content-Type": "application/octet-stream"})
    return keccak(ident + key.public_key.to_canonical_address())


def put_file(bee, batch, data):
    out = http("POST", f"{bee}/bytes", data,
               {"Swarm-Postage-Batch-Id": batch, "Swarm-Deferred-Upload": "false",
                "Swarm-Redundancy-Level": "0", "Content-Type": "application/octet-stream"})
    return bytes.fromhex(json.loads(out)["reference"])


def get_file(bee, ref):
    return http("GET", f"{bee}/bytes/{ref.hex()}")


# --- RLP ------------------------------------------------------------------------------


def rlp_decode(b, i=0):
    """(item, next offset): bytes, or a list of items."""
    p = b[i]
    if p < 0x80:
        return b[i:i + 1], i + 1
    if p < 0xb8:
        n = p - 0x80
        return b[i + 1:i + 1 + n], i + 1 + n
    if p < 0xc0:
        ll = p - 0xb7
        n = int.from_bytes(b[i + 1:i + 1 + ll], "big")
        s = i + 1 + ll
        return b[s:s + n], s + n
    if p < 0xf8:
        n, s = p - 0xc0, i + 1
    else:
        ll = p - 0xf7
        n = int.from_bytes(b[i + 1:i + 1 + ll], "big")
        s = i + 1 + ll
    out, j = [], s
    while j < s + n:
        x, j = rlp_decode(b, j)
        out.append(x)
    assert j == s + n, "RLP list length"
    return out, s + n


def rlp_len(n, short, long_):
    if n < 56:
        return bytes([short + n])
    nb = n.to_bytes((n.bit_length() + 7) // 8, "big")
    return bytes([long_ + len(nb)]) + nb


def rlp_encode(x):
    if isinstance(x, list):
        body = b"".join(rlp_encode(y) for y in x)
        return rlp_len(len(body), 0xc0, 0xf7) + body
    if len(x) == 1 and x[0] < 0x80:
        return x
    return rlp_len(len(x), 0x80, 0xb7) + x


def rlp_whole(b):
    x, end = rlp_decode(b)
    assert end == len(b), "bytes after the RLP item"
    return x


# --- blocks1 --------------------------------------------------------------------------
# HeaderRecord (kind 11): "E2S" 01 0b ‖ anchor u8 ‖ header_rlp (u16 length) ‖ body_ref ‖
# receipts_ref ‖ accumulator proof (anchor 1 only), docs/blocks1.md.


def header_record(p):
    assert p[:5] == b"E2S\x01\x0b", "not a blocks1 header record"
    n = int.from_bytes(p[6:8], "big")
    rlp = p[8:8 + n]
    return {"anchor": p[5], "rlp": rlp, "body": p[8 + n:40 + n], "receipts": p[40 + n:72 + n],
            "rest": p[72 + n:]}


def header_payload(r):
    return (b"E2S\x01\x0b" + bytes([r["anchor"]]) + len(r["rlp"]).to_bytes(2, "big") + r["rlp"]
            + r["body"] + r["receipts"] + r["rest"])


def header_number(r):
    return int.from_bytes(rlp_whole(r["rlp"])[8], "big")


def tamper_body_value(bee, batch, rec, t):
    body = rlp_whole(get_file(bee, rec["body"]))
    tx = body[0][t["tx"]]
    assert isinstance(tx, bytes) and tx[0] in (1, 2, 3, 4), "a typed transaction is needed"
    inner = rlp_whole(tx[1:])
    at = 5 if tx[0] == 1 else 6  # value: after to (type 1: chainId, nonce, gasPrice, gas, to)
    value = int.from_bytes(inner[at], "big")
    new = value * t["factor"]
    inner[at] = new.to_bytes((new.bit_length() + 7) // 8, "big")
    body[0][t["tx"]] = tx[:1] + rlp_encode(inner)
    rec["body"] = put_file(bee, batch, rlp_encode(body))
    return f"tx {t['tx']} value {value} -> {new} wei, body {rec['body'].hex()}"


def tamper_beneficiary(rec, t):
    h = rlp_whole(rec["rlp"])
    old = h[2]
    h[2] = bytes.fromhex(t["to"].removeprefix("0x"))
    assert len(h[2]) == 20
    rec["rlp"] = rlp_encode(h)
    return f"beneficiary 0x{old.hex()} -> {t['to']}"


# --- addr1 ----------------------------------------------------------------------------
# SliceRecord (kind 4), BucketRecord (kind 5), docs/address-index.md, *Record formats*.


def varint(b, i):
    v = s = 0
    while True:
        x = b[i]
        v |= (x & 0x7f) << s
        i += 1
        if x < 0x80:
            return v, i
        s += 7


def enc_varint(v):
    out = bytearray()
    while True:
        x = v & 0x7f
        v >>= 7
        if v:
            out.append(x | 0x80)
        else:
            out.append(x)
            return bytes(out)


def slice_record(p):
    assert p[:5] == b"E2S\x01\x04", "not an addr1 slice record"
    return {"level": p[9], "index": int.from_bytes(p[10:14], "big"),
            "first": int.from_bytes(p[14:22], "big"), "last": int.from_bytes(p[22:30], "big"),
            "buckets": int.from_bytes(p[62:66], "big")}


def tamper_addr1_entry(socs, t):
    """The bucket record of the slice holding block t["block"] with the address's record."""
    a = bytes.fromhex(t["address"].removeprefix("0x"))
    hsh = keccak(a)
    fp = hsh[4:12]
    if not any(s["payload"][:5] == b"E2S\x01\x0b" and header_number(header_record(s["payload"])) == t["block"]
               for s in socs):
        sys.exit(f"no header record of block {t['block']}: add it to the plan's blocks or extraHeaders")
    slices = {}
    for s in socs:
        p = s["payload"]
        if p[:5] == b"E2S\x01\x04":
            r = slice_record(p)
            slices[(r["level"], r["index"])] = r
    done, skipped = None, set()
    for s in socs:
        p = s["payload"]
        if p[:5] != b"E2S\x01\x05":
            continue
        level, index, k = p[5], int.from_bytes(p[6:10], "big"), int.from_bytes(p[10:14], "big")
        sl = slices.get((level, index))
        if sl is None:
            skipped.add(f"{level}:{index}")
            continue
        if not sl["first"] <= t["block"] <= sl["last"]:
            continue
        if k != (int.from_bytes(hsh[:4], "big") * sl["buckets"]) >> 32:
            continue
        assert p[14] == 0, "a paged bucket: not supported"
        count = int.from_bytes(p[15:19], "big")
        i = 19
        for _ in range(count):
            start = i
            rfp = p[i:i + 8]
            n_spill, i = varint(p, i + 8)
            n, spilled = n_spill >> 1, n_spill & 1
            if spilled:
                i += 32
                assert rfp != fp, "the address's entries are spilled: not supported"
                continue
            block, entries = sl["first"], []
            for _ in range(n):
                d, i = varint(p, i)
                slot, i = varint(p, i)
                role = p[i]
                i += 1
                block += d
                entries.append((block, slot, role))
            if rfp != fp:
                continue
            if done:
                sys.exit(f"two slices hold block {t['block']} with a record of {t['address']}: not supported")
            if any((b, sl_) == (t["block"], t["slot"]) for (b, sl_, _) in entries):
                sys.exit(f"{t['address']} already has an entry at block {t['block']} slot {t['slot']}")
            new = sorted(entries + [(t["block"], t["slot"], t["roles"])])
            out, prev = bytearray(rfp + enc_varint(len(new) << 1)), sl["first"]
            for (b, sl_, r) in new:
                out += enc_varint(b - prev) + enc_varint(sl_) + bytes([r])
                prev = b
            if len(out) - 8 - len(enc_varint(len(new) << 1)) > 256:
                sys.exit("the forged record's entries pass the 256-byte spill threshold: pick another address")
            payload = p[:start] + bytes(out) + p[i:]
            if len(payload) > 4096:
                sys.exit("the forged bucket passes 4096 bytes: pick another address")
            s["payload"] = payload
            done = f"bucket {level}:{index}:{k}: entry block {t['block']} slot {t['slot']} roles {t['roles']} added to {entries}"
            break
    if done and skipped:
        sys.exit(f"buckets of slices {', '.join(sorted(skipped))} were skipped (their records were not collected): one may hold block {t['block']} too")
    if done:
        return done
    sys.exit(f"no bucket among the SOCs holds {t['address']} in a slice with block {t['block']}"
             + (f"; buckets of slices {', '.join(sorted(skipped))}, whose records were not collected, were skipped and may hold it" if skipped else ""))


# --- the steps ------------------------------------------------------------------------


def load_key(path):
    return keys.PrivateKey(bytes.fromhex(open(path).read().strip().removeprefix("0x")))


def do_data(bee, batch, key_file, socs_file, tampers_file):
    bee_factory(bee, batch)
    key = load_key(key_file)
    kinds = {"blocks1": range(11, 16), "addr1": range(4, 7)}
    socs = []
    for s in json.load(open(socs_file)):
        p = bytes.fromhex(s["payload"])
        # The honest owner signs lc1 too; its records stay the honest owner's.
        if p[:4] == b"E2S\x01" and p[4] in kinds[s["dataset"]]:
            socs.append({**s, "id": bytes.fromhex(s["id"]), "payload": p})
    for t in json.load(open(tampers_file)):
        if t["kind"] == "addr1-entry":
            print("addr1:", tamper_addr1_entry(socs, t))
            continue
        for s in socs:
            if s["payload"][:5] != b"E2S\x01\x0b":
                continue
            rec = header_record(s["payload"])
            if header_number(rec) != t["block"]:
                continue
            if t["kind"] == "body-value":
                what = tamper_body_value(bee, batch, rec, t)
            elif t["kind"] == "header-beneficiary":
                what = tamper_beneficiary(rec, t)
            else:
                sys.exit(f"unknown tamper {t['kind']}")
            s["payload"] = header_payload(rec)
            print(f"blocks1 block {t['block']}: {what}")
            break
        else:
            sys.exit(f"no header record of block {t['block']} among the SOCs")
    for s in socs:
        put_soc(bee, batch, key, s["id"], s["payload"])
    print(f"{len(socs)} SOCs under {key.public_key.to_checksum_address()}")


def lc1_id(kind, key):
    return keccak(f"eth:1:lc1:{kind}:{key}".encode())


def lc1_record(kind_byte, key, fork, obj_ref, length):
    # "E2S" 01 kind ‖ key u64 ‖ fork_version ‖ storage (1: file) ‖ length u32 ‖ reference (docs/lc1.md)
    return (b"E2S\x01" + bytes([kind_byte]) + key.to_bytes(8, "big") + fork + b"\x01"
            + length.to_bytes(4, "big") + obj_ref)


def do_lc1(bee, batch, key_file, honest, beacon, period, root):
    bee_factory(bee, batch)
    key = load_key(key_file)
    period = int(period)
    # bootstrap:<period>, honest, from the beacon node.
    req = urllib.request.Request(f"{beacon}/eth/v1/beacon/light_client/bootstrap/{root}",
                                 headers={"Accept": "application/octet-stream"})
    with urllib.request.urlopen(req, timeout=60) as r:
        boot, version = r.read(), r.headers["Eth-Consensus-Version"]
    forks = {"electra": bytes.fromhex("05000000"), "fulu": bytes.fromhex("06000000")}
    if version not in forks:
        sys.exit(f"the beacon node answers a {version} bootstrap: only Electra and Fulu are known here")
    fork = forks[version]
    put_soc(bee, batch, key, lc1_id("bootstrap", period),
            lc1_record(20, period, fork, put_file(bee, batch, boot), len(boot)))
    # update:<period>: the honest owner's, its signature broken.
    owner = bytes.fromhex(honest.removeprefix("0x"))
    wire = http("GET", f"{bee}/chunks/{keccak(lc1_id('update', period) + owner).hex()}")
    p = wire[105:]
    assert p[:5] == b"E2S\x01\x10" and p[17] == 1, "update record: a file was expected"
    length = int.from_bytes(p[18:22], "big")
    obj = bytearray(get_file(bee, p[22:54])[:length])
    # LightClientUpdate's fixed part ends with sync_aggregate (bits 64, signature 96) and
    # signature_slot (8); the first offset (attested_header's) is where the fixed part ends.
    end = int.from_bytes(obj[0:4], "little")
    bits = end - 8 - 96 - 64
    # One participant left out of the bits: the aggregate key changes, the signature no longer
    # verifies, and well over two thirds still take part.
    i = next((j for j in range(bits, bits + 64) if obj[j]), None)
    if i is None:
        sys.exit("the update's sync-committee bits are all zero")
    obj[i] &= obj[i] - 1
    count = sum(bin(x).count("1") for x in obj[bits:bits + 64])
    # Still a supermajority: the update then fails on its signature, not on participation.
    if 3 * count < 2 * 512 + 30:
        sys.exit(f"only {count} participants left: the update would fail on participation")
    put_soc(bee, batch, key, lc1_id("update", period),
            lc1_record(16, period, p[13:17], put_file(bee, batch, bytes(obj)), length))
    print(f"lc1 bootstrap:{period} and update:{period} (one sync-committee bit cleared) under "
          f"{key.public_key.to_checksum_address()}; anchor {period}:{root}")


def do_site(bee, batch, path):
    import io
    import os
    import tarfile
    bee_factory(bee, batch)
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w") as tar:
        if os.path.islink(path):
            sys.exit(f"{path} is a link: name the directory itself")
        if not os.path.isfile(os.path.join(path, "index.html")):
            sys.exit(f"{path} has no index.html")
        for root, dirs, files in os.walk(path):
            dirs[:] = [d for d in dirs if not d.startswith(".")]
            files = [f for f in files if not f.startswith(".")]
            for d in dirs + files:
                if os.path.islink(os.path.join(root, d)):
                    sys.exit(f"{os.path.join(root, d)} is a link: a site is uploaded without links")
            for f in files:
                full = os.path.join(root, f)
                tar.add(full, arcname=os.path.relpath(full, path))
    out = http("POST", f"{bee}/bzz", buf.getvalue(),
               {"Swarm-Postage-Batch-Id": batch, "Swarm-Deferred-Upload": "false",
                "Swarm-Collection": "true", "Swarm-Index-Document": "index.html",
                "Content-Type": "application/x-tar"})
    print(json.loads(out)["reference"])


if __name__ == "__main__":
    cmd, *args = sys.argv[1:] or [""]
    if cmd == "data" and len(args) == 5:
        do_data(*args)
    elif cmd == "lc1" and len(args) == 7:
        do_lc1(*args)
    elif cmd == "site" and len(args) == 3:
        do_site(*args)
    else:
        sys.exit(__doc__)
