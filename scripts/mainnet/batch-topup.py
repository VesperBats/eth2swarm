#!/usr/bin/env python3
"""The daily top-up of the small mainnet batches on devcon1 (docs/rolling-batches.md, *The
small batches' top-up*; .claude/agent/postage.md, rule 3, *Exception: the small mainnet
batches*).

Run daily by e2s-batch-topup.timer, from a copy the owner installs outside the checkout
(docs/mainnet-run.md, *What runs*). For each batch of COVERED, in that order, read from
$DIR/batch-<index>: one that lives less than 10 days more is topped up by 15 days at the
current price, within the limits below. It never buys or dilutes, and never touches another
batch: not the head's (head-roll.py's), not a replaced batch-<index>.<n>. A top-up leaves the
price of the next head batch in the wallet on top of its floor.

Resumable: every top-up is written to the ledger ($STATE/ledger.json) as `pending` before
the node is asked, and is `done` only once the batch's amount or lifetime on the node shows
it. It is never sent again to find out: one not seen 40 minutes later is `unknown`, counts
as spent, and holds its batch back for 7 days like any other. No top-up is sent while one is
pending. Every top-up, refusal and error is mailed to $MAIL_TO, the same refusal or error at
most once a day; a mail the mail command refuses is kept in $STATE/unsent and sent at a
later run. It also mails when the wallet runs low and when a covered batch fills up.

Environment: DIR (required: the run directory holding the batch-<index> files), BEE
(http://127.0.0.1:1633), STATE ($DIR/topup, where head-roll.py reads it: leave it there; not
batch-*, which batch-watch.sh reads as batch files), MAIL_TO (required), MAIL_FROM, MAIL_CMD ("sendmail -t -i"), CONFIRM_WAIT (600:
seconds a run waits to see a top-up on the node), DRY_RUN (1: read the node and log what it
would do; it writes, mails and sends nothing).
"""

import email.message
import email.utils
import fcntl
import glob
import http.client
import json
import math
import os
import shlex
import subprocess
import sys
import time
import urllib.error
import urllib.request

XBZZ = 10**16  # PLUR

# The settings proposed to the owner on 2026-12-29 (.claude/agent/postage.md, rule 3, says
# whether they are approved). Not read from the environment: other settings need a new approval.
#
# (index, depth, stop), highest priority first. A file that names a batch of another depth is
# refused, so a larger batch is never paid for. `stop` is how the index's publisher stops:
# "sink", src/sink.rs's --max-fill; "full", only at a full bucket (addr-upload's capacity
# check for lc1, tx1 and addr1; publish-webapp.sh has no check and fails there).
COVERED = (
    ("webapp", 18, "full"),
    ("lc1", 19, "full"),
    ("tx1", 22, "full"),
    ("addr1", 24, "full"),
    ("control1", 21, "sink"),
)
RENEW_SECS = 10 * 86400
DAYS = 15
MIN_GAP_SECS = 7 * 86400  # between two top-ups of one batch
MAX_MONTH = 300 * XBZZ
FLOOR = 100 * XBZZ
MIN_GAS_WEI = 10**15  # 0.001 xDAI
CHAIN = 100  # Gnosis Chain; anything else is no Swarm mainnet node
BLOCK_SECS = 5


def max_topup(depth):
    """The most one top-up may cost: 100 xBZZ at depth 24, half of it for each depth less, so
    a price above about 230,000 PLUR stops every one of them alike."""
    return 100 * XBZZ >> (24 - depth)


# head-roll.py's, for the reserve and the wallet warning.
HEAD_DEPTH = 23
HEAD_DAYS = 9
# A head purchase not seen on the node is set aside this long, as head-roll.py does with a
# top-up: past the next daily run, which settles that, and less than the two days it has to buy.
# This script's own top-ups are set aside as long as they are looked for (LOOK_SECS).
ASIDE_SECS = 36 * 3600
WARN_DAYS = 14  # the wallet above its floor should pay the covered batches and the head this long
MAX_FILL = 0.9  # --max-fill's default
MIN_FREE = 16  # src/sink.rs MIN_FREE
WARN_FILL = 0.75  # of the publisher's stop
MAX_LAG_BLOCKS = 120  # ten minutes; a node in step is a few blocks behind the chain's tip
TOPUP_WAIT = 15 * 60  # the node answers once its two transactions are in blocks
SETTLE_SECS = TOPUP_WAIT + 25 * 60
LOOK_SECS = 7 * 86400  # an `unknown` top-up is still looked for this long
HEAD_LOCK_WAIT = 45 * 60  # a run of head-roll.py ends within its unit's 40 minutes
REPEAT_SECS = 86400  # the same refusal or error is mailed again after this long
FILL_REPEAT_SECS = 7 * 86400

DIR = os.path.expanduser(os.environ.get("DIR", ""))
BEE = os.environ.get("BEE", "http://127.0.0.1:1633").rstrip("/")
STATE = os.environ.get("STATE", os.path.join(DIR, "topup"))
MAIL_TO = os.environ.get("MAIL_TO", "")
MAIL_FROM = os.environ.get("MAIL_FROM", "")
MAIL_CMD = shlex.split(os.environ.get("MAIL_CMD", "sendmail -t -i"))
CONFIRM_WAIT = float(os.environ.get("CONFIRM_WAIT", "600"))
DRY_RUN = os.environ.get("DRY_RUN") == "1"
LEDGER = os.path.join(STATE, "ledger.json")
MAILED = os.path.join(STATE, "mailed.json")
UNSENT = os.path.join(STATE, "unsent")
LAST_RUN = os.path.join(STATE, "last-run")
HEAD_STATE = os.path.join(DIR, "head-roll")


def log(msg):
    print(time.strftime("%FT%TZ", time.gmtime()), msg, flush=True)


def xbzz(plur):
    return "%.4f xBZZ" % (plur / XBZZ)


def when(at):
    return time.strftime("%F %TZ", time.gmtime(at))


class BeeDown(Exception):
    """The node could not be asked (transport, 5xx): says nothing about a batch."""


class Unfit(Exception):
    """A covered batch that is not topped up as it is; the owner looks."""


def bee(method, path, timeout=30):
    """(status, parsed JSON or None). 4xx come back as a status; transport and 5xx raise."""
    req = urllib.request.Request(BEE + path, method=method)
    try:
        with urllib.request.urlopen(req, timeout=timeout) as r:
            body = r.read()
            return r.status, (json.loads(body) if body else None)
    except urllib.error.HTTPError as e:
        if e.code >= 500:
            raise BeeDown("%s %s: HTTP %d" % (method, path, e.code)) from e
        try:
            body = json.loads(e.read() or b"null")
        except (ValueError, OSError, http.client.HTTPException):
            body = None
        return e.code, body
    except (OSError, ValueError, http.client.HTTPException) as e:
        raise BeeDown("%s %s: %r" % (method, path, e)) from e


def get(path):
    status, body = bee("GET", path)
    if status != 200:
        raise BeeDown("GET %s: HTTP %d" % (path, status))
    return body


def write_atomic(path, text):
    tmp = "%s.tmp.%d" % (path, os.getpid())
    with open(tmp, "w") as f:
        f.write(text)
        f.flush()
        os.fsync(f.fileno())
    os.replace(tmp, path)
    d = os.open(os.path.dirname(path), os.O_RDONLY)
    try:
        os.fsync(d)
    finally:
        os.close(d)


def load(path, empty):
    try:
        with open(path) as f:
            return json.load(f)
    except FileNotFoundError:
        return empty
    except ValueError as e:
        raise ValueError("%s cannot be read: %s" % (path, e)) from e


def save_ledger(ledger):
    write_atomic(LEDGER, json.dumps(ledger, indent=2) + "\n")


def mail(kind, subject, body, key=None, repeat=REPEAT_SECS):
    """Mails the owner. `key` set: the same key is mailed at most once in `repeat` seconds."""
    if DRY_RUN:
        log("DRY_RUN: not mailed: %s: %s" % (kind, subject))
        return
    mailed = load(MAILED, {})
    now = time.time()
    if key is not None and now - mailed.get(key, 0) < repeat - 3600:  # a daily run drifts
        log("not mailed again yet: %s" % subject)
        return
    msg = email.message.EmailMessage()
    msg["To"] = MAIL_TO
    if MAIL_FROM:
        msg["From"] = MAIL_FROM
    msg["Subject"] = "[e2s batch-topup] %s: %s" % (kind, subject)
    msg["Date"] = email.utils.formatdate()  # the event's time, also for a mail sent later
    msg.set_content(body + "\n\n-- scripts/mainnet/batch-topup.py on devcon1, ledger %s\n" % LEDGER,
                    cte="8bit")
    if not send(msg.as_bytes()):
        # Kept, and sent at a later run: a top-up never goes unreported.
        os.makedirs(UNSENT, exist_ok=True)
        with open(os.path.join(UNSENT, "%d-%d.eml" % (now * 1000, os.getpid())), "wb") as f:
            f.write(msg.as_bytes())
        log("MAIL FAILED, kept for a later run: %s" % subject)
    if key is not None:
        mailed[key] = now
        mailed = {k: t for k, t in mailed.items() if now - t < 14 * 86400}
        write_atomic(MAILED, json.dumps(mailed, indent=2) + "\n")


def send(raw):
    try:
        subprocess.run(MAIL_CMD, input=raw, check=True, timeout=120)
        return True
    except (OSError, subprocess.SubprocessError) as e:
        log("mail command failed: %s" % e)
        return False


def send_unsent():
    if not os.path.isdir(UNSENT):
        return
    for name in sorted(os.listdir(UNSENT)):
        path = os.path.join(UNSENT, name)
        with open(path, "rb") as f:
            if not send(f.read()):
                return
        os.remove(path)
        log("sent a kept mail: %s" % name)


def month_of(at):
    return time.strftime("%Y-%m", time.gmtime(at))


def counted(ledger):
    """What counts against the limits: every top-up the node did not refuse."""
    return [t for t in ledger["topups"] if t["status"] != "refused"]


def month_spent(ledger, now):
    return sum(int(t["cost"]) for t in counted(ledger) if month_of(t["at"]) == month_of(now))


def refusal(ledger, batch, depth, cost, wallet_bzz, wallet_native, reserve, now):
    """(key, why) when a limit refuses the top-up, else (None, None)."""
    if cost <= 0:
        return "price", "the node reports a storage price of 0"
    if cost > max_topup(depth):
        return "max-topup", "it costs %s, more than the %s a top-up of depth %d may" % (
            xbzz(cost), xbzz(max_topup(depth)), depth)
    last = max((t["at"] for t in counted(ledger) if t["batch"] == batch), default=None)
    if last is not None and now - last < MIN_GAP_SECS:
        return "gap", "its last top-up was %.1f days ago, less than the 7 days between two" % (
            (now - last) / 86400)
    spent = month_spent(ledger, now)
    if spent + cost > MAX_MONTH:
        return "month", "%s spent in %s; %s more would pass the %s a month" % (
            xbzz(spent), month_of(now), xbzz(cost), xbzz(MAX_MONTH))
    if wallet_bzz - cost < FLOOR + reserve:
        return "floor", ("the wallet holds %s free of what is under way; %s would leave less than the "
                         "%s it keeps and the %s of the next head batch" % (
                             xbzz(wallet_bzz), xbzz(cost), xbzz(FLOOR), xbzz(reserve)))
    if wallet_native < MIN_GAS_WEI:
        return "gas", "the wallet holds %d wei of xDAI, less than 0.001 xDAI for gas" % wallet_native
    return None, None


SHORT = ("month", "floor", "gas")  # out of money: whatever comes later is refused too


def read_id(path):
    with open(path) as f:
        return f.read().strip().lower().removeprefix("0x")


def batch_id(index):
    """The batch $DIR/batch-<index> names, unless another batch file names it too (the head's,
    a replaced one, another index's)."""
    path = os.path.join(DIR, "batch-" + index)
    try:
        bid = read_id(path)
    except (OSError, UnicodeDecodeError) as e:
        raise Unfit("%s cannot be read: %s" % (path, e)) from e
    if len(bid) != 64 or any(c not in "0123456789abcdef" for c in bid):
        raise Unfit("%s does not hold a batch ID (64 hex digits): %r" % (path, bid[:80]))
    for other in sorted(glob.glob(os.path.join(DIR, "batch-*"))):
        if other == path or ".json" in other or ".tmp." in other or not os.path.isfile(other):
            continue
        try:
            same = read_id(other) == bid
        except (OSError, UnicodeDecodeError):
            continue
        if same:
            raise Unfit("%s and %s name the same batch %s" % (path, other, bid))
    return bid


def batch_info(index, depth):
    """(batch ID, the node's view of it) for a covered index; Unfit when it is not the live,
    immutable batch of the expected depth."""
    bid = batch_id(index)
    status, info = bee("GET", "/stamps/" + bid)
    if status != 200:
        raise Unfit("the node does not hold batch %s (HTTP %d): it expired, was never this "
                    "node's, or the node is behind. An expired batch cannot be topped up" % (bid, status))
    if info.get("depth") != depth:
        raise Unfit("batch %s has depth %s, not the %d approved for %s" % (
            bid, info.get("depth"), depth, index))
    if info.get("immutableFlag") is not True:
        raise Unfit("batch %s is not immutable" % bid)
    if info["batchTTL"] <= 0:
        raise Unfit("batch %s has no lifetime left (batchTTL %d)" % (bid, info["batchTTL"]))
    return bid, info


def stop_at(depth, stop):
    """Chunks in the fullest bucket at which the publisher stops (module COVERED)."""
    cap = 2 ** (depth - 16)
    if stop == "full":
        return cap
    return cap - max(math.ceil(cap * (1 - MAX_FILL)), min(MIN_FREE, cap // 2))


def chain_state():
    """GET /chainstate, or None (mailed) when the node is behind the chain: lifetimes, and
    top-ups the owner made meanwhile, cannot be judged then."""
    chain = get("/chainstate")
    lag = chain["chainTip"] - chain["block"]
    if lag > MAX_LAG_BLOCKS:
        mail("ERROR", "the node is behind",
             "The node's postage data is at block %d, %d blocks behind the chain's tip. Nothing is "
             "topped up or judged until it has caught up." % (chain["block"], lag), key="behind")
        return None
    return chain


def unsettled(entries, secs, now):
    """What entries of a ledger may still take from the wallet: the `pending` and `unknown` ones
    of the last `secs`."""
    return sum(int(e["cost"]) for e in entries
               if e["status"] in ("pending", "unknown") and now - e["at"] <= secs)


def head_reserve(price):
    """The next head batch, as head-roll.py would buy it at `price`: left to it by every top-up."""
    return price * (HEAD_DAYS * 86400 // BLOCK_SECS) << HEAD_DEPTH


def wallet(ledger):
    """(xBZZ in PLUR less the unsettled top-ups and head purchases, xDAI in wei, what was
    subtracted), or None (mailed) on a node of another chain. A head ledger that cannot be read
    ends the run."""
    head = load(os.path.join(HEAD_STATE, "ledger.json"), {"purchases": []})["purchases"]
    aside = unsettled(ledger["topups"], LOOK_SECS, time.time()) + unsettled(head, ASIDE_SECS, time.time())
    w = get("/wallet")
    if w.get("chainID") != CHAIN:
        mail("ERROR", "not a Swarm mainnet node",
             "%s reports chain %s, not %d. Nothing topped up." % (BEE, w.get("chainID"), CHAIN), key="chain")
        return None
    return int(w["bzzBalance"]) - aside, int(w["nativeTokenBalance"]), aside


def arrived(t, info, price, now):
    """Whether the node shows top-up `t` on its batch: in `amount` (which Bee may forget over a
    restart), or in the balance left per chunk (lifetime × price), which without the top-up only
    falls by the rent since."""
    before = t["before"]
    if before["amount"] is not None and info.get("amount") is not None:
        if int(info["amount"]) - int(before["amount"]) >= int(t["amount"]):
            return True
    then = before["ttl"] // BLOCK_SECS * int(t["price"])
    left = info["batchTTL"] // BLOCK_SECS * price
    rent = int(now - t["at"]) // BLOCK_SECS * (int(t["price"]) + price) // 2
    return left + rent - then > int(t["amount"]) // 2


def settle(ledger, t, price):
    """Marks top-up `t` done if the node shows it. Never sends anything."""
    status, info = bee("GET", "/stamps/" + t["batch"])
    now = time.time()
    if status != 200 or not arrived(t, info, price, now):
        return False
    t["status"], t["seen"], t["ttl_after"] = "done", int(now), info["batchTTL"]
    save_ledger(ledger)
    log("top-up #%d of %s is on the node: %.1f days left" % (t["n"], t["index"], info["batchTTL"] / 86400))
    mail("TOPPED UP", "%s to %.1f days" % (t["index"], info["batchTTL"] / 86400),
         "Batch %s (%s, depth %d) was topped up by %d days for %s at %s: %.1f days left before, "
         "%.1f now.\nTransaction: %s\n\nThis month (UTC): %s of %s." % (
             t["batch"], t["index"], t["depth"], DAYS, xbzz(int(t["cost"])), when(t["at"]),
             t["before"]["ttl"] / 86400, info["batchTTL"] / 86400, t.get("tx") or "not known (the answer was lost)",
             xbzz(month_spent(ledger, now)), xbzz(MAX_MONTH)))
    return True


def settle_earlier(ledger, price):
    """Settles what earlier runs left open. False: one is still pending, so nothing is sent."""
    for t in ledger["topups"]:
        age = time.time() - t["at"]
        if t["status"] not in ("pending", "unknown") or (t["status"] == "unknown" and age > LOOK_SECS):
            continue
        if settle(ledger, t, price) or t["status"] == "unknown":
            continue
        if age <= SETTLE_SECS:
            log("top-up #%d of %s is still pending: nothing sent" % (t["n"], t["index"]))
            return False
        t["status"] = "unknown"
        save_ledger(ledger)
        mail("ERROR", "top-up of %s not seen" % t["index"],
             "The top-up of batch %s (%s) for %s, asked for at %s, does not show in the batch's "
             "amount or lifetime. It is counted as spent and not sent again; this batch waits 7 "
             "days. Check the wallet's transactions (%s): if nothing was spent, set the entry's "
             "status to refused in the ledger (the owner's step), and the next run tops up again."
             % (t["batch"], t["index"], xbzz(int(t["cost"])), when(t["at"]), t.get("tx") or "no hash known"))
    return True


def topup(ledger, index, depth, bid, info, amount, price):
    """Sends one top-up. True once the node shows it; False: nothing more is sent this run."""
    cost = amount << depth
    t = {"n": max((t["n"] for t in ledger["topups"]), default=0) + 1, "index": index, "batch": bid,
         "depth": depth, "amount": str(amount), "cost": str(cost), "price": str(price),
         "at": int(time.time()), "before": {"amount": info.get("amount"), "ttl": info["batchTTL"]},
         "tx": None, "status": "pending"}
    ledger["topups"].append(t)
    save_ledger(ledger)  # before the node is asked: a crash cannot pay twice
    log("topping up %s (%s) by %d days for %s" % (index, bid[:8], DAYS, xbzz(cost)))
    try:
        status, body = bee("PATCH", "/stamps/topup/%s/%d" % (bid, amount), timeout=TOPUP_WAIT)
    except BeeDown as e:
        log("answer lost (%s): pending" % e)
    else:
        # Bee 2.8.3 answers 4xx only before it sends a transaction (402: too little xBZZ, 429:
        # another one under way); a failure after that is a 500.
        if 400 <= status <= 405 or status == 429:
            t["status"] = "refused"
            save_ledger(ledger)
            mail("REFUSED", "the node refused the top-up of %s" % index,
                 "Bee answered HTTP %d to the top-up of batch %s; nothing was spent, and nothing "
                 "more is sent today.\n%s" % (status, bid, json.dumps(body)), key="bee-refused:%s:%d" % (index, status))
            return False
        t["tx"] = (body or {}).get("txHash")
        save_ledger(ledger)
        log("answered HTTP %d, transaction %s" % (status, t["tx"]))
    deadline = time.time() + CONFIRM_WAIT
    while True:
        try:
            if settle(ledger, t, price):
                return True
        except BeeDown as e:
            log("not confirmed yet: %s" % e)
        if time.time() >= deadline:
            break
        time.sleep(min(15, max(0.1, deadline - time.time())))
    mail("PENDING", "top-up of %s asked for, not seen yet" % index,
         "The top-up of batch %s (%s) for %s was asked for (transaction: %s), and the node does not "
         "show it yet. It is not sent again; the next run looks once more. Nothing else is topped "
         "up until then." % (bid, index, xbzz(cost), t["tx"] or "no answer"))
    return False


def daily_cost(price):
    """The covered batches and the head together, a day at `price`."""
    return price * (86400 // BLOCK_SECS) * sum(1 << d for d in [d for _, d, _ in COVERED] + [HEAD_DEPTH])


def warn_fill(index, depth, stop, bid, info):
    limit = stop_at(depth, stop)
    if info["utilization"] < WARN_FILL * limit:
        return
    mail("WARNING", "batch of %s fills up" % index,
         "Batch %s (%s, depth %d) has %d of %d chunks in its fullest bucket; its publisher stops at "
         "%d. A top-up adds no room, and this script never dilutes or buys: the owner decides on a "
         "new batch." % (bid, index, depth, info["utilization"], 2 ** (depth - 16), limit),
         key="fill:" + bid, repeat=FILL_REPEAT_SECS)


def warn_wallet(ledger, price, simulated):
    funds = wallet(ledger)
    if funds is None:
        return
    free, aside = funds[0] - simulated, funds[2]
    held = "%s%s" % (xbzz(funds[0] + aside), " (%s of it set aside for what is under way)" % xbzz(aside) if aside else "")
    day = daily_cost(price)
    above = free - FLOOR
    log("wallet %s, %s a day for these batches and the head" % (held, xbzz(day)))
    if above < WARN_DAYS * day:
        mail("WARNING", "the wallet runs low",
             "The wallet holds %s, %s above the %s it keeps: %.1f days of the covered batches and the "
             "head together, at %s a day. Under %d days this is mailed daily." % (
                 held, xbzz(max(above, 0)), xbzz(FLOOR), max(above, 0) / day if day else 0,
                 xbzz(day), WARN_DAYS), key="wallet")


def run():
    ledger = load(LEDGER, {"topups": []})
    if wallet(ledger) is None:
        return
    chain = chain_state()
    if chain is None:
        return
    price = int(chain["currentPrice"])
    if DRY_RUN and any(t["status"] == "pending" for t in ledger["topups"]):
        log("DRY_RUN: a top-up is pending; nothing done")
        return
    sending = DRY_RUN or settle_earlier(ledger, price)
    amount = price * (DAYS * 86400 // BLOCK_SECS)
    refused = []
    short = None
    simulated = 0  # what a dry run would have spent so far
    for index, depth, stop in COVERED:
        try:
            bid, info = batch_info(index, depth)
        except Unfit as e:
            log("%s: %s" % (index, e))
            mail("ERROR", "batch of %s left alone" % index, "%s. Nothing is topped up for %s; the owner "
                 "decides." % (e, index), key="unfit:" + index)
            continue
        log("%s %s: %d of %d in the fullest bucket, %.1f days left" % (
            index, bid[:8], info["utilization"], 2 ** (depth - 16), info["batchTTL"] / 86400))
        warn_fill(index, depth, stop, bid, info)
        if info["batchTTL"] >= RENEW_SECS or not sending:
            continue
        cost = amount << depth
        if short:
            key, why = "after", "%s comes first and could not be paid" % short
        else:
            funds = wallet(ledger)  # read again: an earlier top-up of this run took from it
            if funds is None:
                return
            key, why = refusal(ledger, bid, depth, cost, funds[0] - simulated, funds[1],
                               head_reserve(price), time.time())
            if key in SHORT:
                short = index
        if why:
            log("%s refused: %s" % (index, why))
            refused.append((index, key, "%s (%s, %.1f days left, %s): %s" % (
                index, bid[:8], info["batchTTL"] / 86400, xbzz(cost), why)))
        elif DRY_RUN:
            log("DRY_RUN: would top up %s by %d days for %s" % (index, DAYS, xbzz(cost)))
            # In memory only, so the next batch is judged as after this one.
            ledger["topups"].append({"batch": bid, "cost": str(cost), "at": int(time.time()), "status": "done"})
            simulated += cost
        else:
            sending = topup(ledger, index, depth, bid, info, amount, price)
    if refused:
        mail("REFUSED", "no top-up of %s" % ", ".join(i for i, _, _ in refused),
             "These batches live less than 10 days more, and their top-up is refused:\n\n" +
             "\n".join(line for _, _, line in refused),
             key="refused:" + ",".join("%s=%s" % (i, k) for i, k, _ in refused))
    warn_wallet(ledger, price, simulated)


def head_lock():
    """head-roll.py's own lock, held for the run, so the two do not send at the same time (its
    hourly run then does nothing and the next one goes on). A top-up still unsettled when the run
    ends is set aside by head-roll.py, which reads this ledger. The directory is made if
    head-roll.py has not run yet: its first run may start at this moment."""
    os.makedirs(HEAD_STATE, exist_ok=True)
    lock = open(os.path.join(HEAD_STATE, "lock"), "a")
    deadline = time.time() + HEAD_LOCK_WAIT
    while True:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            return lock
        except BlockingIOError:
            if time.time() >= deadline:
                raise
            time.sleep(10)


def stamp(text):
    try:
        write_atomic(LAST_RUN, time.strftime("%FT%TZ ", time.gmtime()) + text + "\n")
    except OSError as e:
        log("last-run not written: %s" % e)


def main():
    if not MAIL_TO:
        sys.exit("MAIL_TO is not set (EnvironmentFile ~/.config/e2s/mail.env)")
    if not DIR or not glob.glob(os.path.join(DIR, "batch-*")):
        sys.exit("DIR (%r) is not the run directory holding the batch-<index> files" % DIR)
    if DRY_RUN:  # reads only: no state directory, no lock
        try:
            run()
        except BeeDown as e:
            sys.exit("ERROR: %s" % e)
        return
    os.makedirs(STATE, exist_ok=True)
    with open(os.path.join(STATE, "lock"), "w") as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            log("another run holds %s: nothing done" % os.path.join(STATE, "lock"))
            return
        head = None
        try:
            send_unsent()
            head = head_lock()
            run()
            stamp("ok")
        except BeeDown as e:
            log("ERROR: %s" % e)
            mail("ERROR", "the node does not answer", str(e), key="bee-down")
            stamp("error: node not answering")
            sys.exit(1)
        except Exception as e:  # noqa: BLE001 - mailed, then the unit fails
            log("ERROR: %r" % e)
            mail("ERROR", type(e).__name__, repr(e), key="error:" + type(e).__name__)
            stamp("error: " + type(e).__name__)
            raise
        finally:
            if head is not None:
                head.close()


if __name__ == "__main__":
    main()
