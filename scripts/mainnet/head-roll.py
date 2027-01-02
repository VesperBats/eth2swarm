#!/usr/bin/env python3
"""The head batch's auto-buy on devcon1 (docs/rolling-batches.md, *The head batch on
mainnet*; .claude/agent/postage.md, rule 3, *Exception: the mainnet head batch*).

Run hourly by e2s-head-roll.timer, from a copy the owner installs outside the checkout
(docs/mainnet-run.md, *What runs*), so that no branch switch changes what spends. When the head batch ($DIR/batch-head) has a bucket at
least 75 % full, less than 2 days left, or is unknown to the node, it buys a new immutable
depth-23 batch for 9 days, writes its ID to batch-head (the old ID moves to the first free
batch-head.<n>) and restarts e2s-mainnet-head. Within the limits the owner approved
(2026-12-21): at most 40 xBZZ a purchase, 5 days between purchases, 160 xBZZ in a calendar
month (UTC), and 100 xBZZ always left in the node wallet, after what a top-up of
batch-topup.py may still take is set aside (both proposed on 2026-12-29; 500 before). It never
tops up or dilutes.

Resumable: every purchase is written to the ledger ($STATE/ledger.json) as `pending`
before the node is asked, and as `bought` after. A run that finds one pending looks for
its label among the node's batches; not found 40 minutes after it was asked, it is
`unknown` and counted as spent (and still used if it shows up within 14 days). So a crash
costs at most one batch more, never a second purchase in the same 5 days. A lost answer is
found by its label, or as the one batch no purchase names that the node lists as
`recovered` or unlabelled. A head batch the node does not know (404, and not in its list)
is bought for only when the lifetime it had when last seen has run out: a node that is
behind answers 404 too, and that is mailed, not bought for. Every purchase, refusal and error is mailed to $MAIL_TO;
the same refusal or error at most once a day (the hourly run would repeat it). A mail the
mail command refuses is kept in $STATE/unsent and sent at a later run.

Environment: DIR (required: the run directory holding batch-head), BEE (http://127.0.0.1:1633), STATE
($DIR/head-roll), MAIL_TO (required), MAIL_FROM, MAIL_CMD ("sendmail -t -i"), SYSTEMCTL
("systemctl --user"), HEAD_UNIT (e2s-mainnet-head), DRY_RUN (1: read the node and log
what it would do; it writes, mails, buys and restarts nothing).
"""

import email.message
import email.utils
import fcntl
import glob
import json
import os
import shlex
import subprocess
import sys
import time
import urllib.error
import urllib.request

# The settings the owner approved, 2026-12-21 (FLOOR: proposed 2026-12-29). Not read
# from the environment: other settings need a new approval (.claude/agent/postage.md, rule 3).
DEPTH = 23
DAYS = 9
RENEW_FILL = 0.75  # of the fullest bucket's 2^(depth-16) chunks
RENEW_SECS = 2 * 86400
MAX_BUY = 40 * 10**16  # PLUR (1 xBZZ = 10^16 PLUR)
MIN_GAP_SECS = 5 * 86400
MAX_MONTH = 160 * 10**16
FLOOR = 100 * 10**16
MIN_GAS_WEI = 10**15  # 0.001 xDAI
CHAIN = 100  # Gnosis Chain; anything else is no Swarm mainnet node
BLOCK_SECS = 5
LABEL = "eth2swarm mainnet head"
BUY_WAIT = 15 * 60  # the node answers a purchase once its transactions are in blocks
# A pending purchase not found this long after it was asked is `unknown` (counted as spent;
# still looked for by its label for 14 days, and installed if it shows up).
SETTLE_SECS = BUY_WAIT + 25 * 60
EXPIRY_MARGIN = 3600  # a head batch the node does not know: bought for from an hour before it was due to end
USABLE_WAIT = 10 * 60  # a bought batch is waited for this long in the run that bought it
ASIDE_SECS = 36 * 3600  # an unsettled top-up is set aside this long, as in batch-topup.py
REPEAT_SECS = 86400  # the same refusal or error is mailed again after this long

# Required: on devcon1 the run directory is /data/e2s/eth2swarm-mainnet (the unit sets it).
DIR = os.path.expanduser(os.environ.get("DIR", ""))
BEE = os.environ.get("BEE", "http://127.0.0.1:1633").rstrip("/")
STATE = os.environ.get("STATE", os.path.join(DIR, "head-roll"))
MAIL_TO = os.environ.get("MAIL_TO", "")
MAIL_FROM = os.environ.get("MAIL_FROM", "")
MAIL_CMD = shlex.split(os.environ.get("MAIL_CMD", "sendmail -t -i"))
SYSTEMCTL = shlex.split(os.environ.get("SYSTEMCTL", "systemctl --user"))
HEAD_UNIT = os.environ.get("HEAD_UNIT", "e2s-mainnet-head")
DRY_RUN = os.environ.get("DRY_RUN") == "1"
HEAD_FILE = os.path.join(DIR, "batch-head")
TOPUP_LEDGER = os.path.join(DIR, "topup", "ledger.json")  # batch-topup.py's
LEDGER = os.path.join(STATE, "ledger.json")
MAILED = os.path.join(STATE, "mailed.json")
UNSENT = os.path.join(STATE, "unsent")  # mails the mail command refused, sent at a later run
LAST_RUN = os.path.join(STATE, "last-run")  # batch-alert.py's summary shows it


def log(msg):
    print(time.strftime("%FT%TZ", time.gmtime()), msg, flush=True)


def xbzz(plur):
    return "%.4f xBZZ" % (plur / 10**16)


class BeeDown(Exception):
    """The node could not be asked (transport, 5xx): says nothing about a batch."""


def bee(method, path, timeout=30, headers=None):
    """(status, parsed JSON or None). 4xx come back as a status; transport and 5xx raise."""
    req = urllib.request.Request(BEE + path, method=method, headers=headers or {})
    try:
        with urllib.request.urlopen(req, timeout=timeout) as r:
            body = r.read()
            return r.status, (json.loads(body) if body else None)
    except urllib.error.HTTPError as e:
        if e.code >= 500:
            raise BeeDown("%s %s: HTTP %d" % (method, path, e.code)) from e
        try:
            body = json.loads(e.read() or b"null")
        except ValueError:
            body = None
        return e.code, body
    except (OSError, ValueError) as e:
        raise BeeDown("%s %s: %s" % (method, path, e)) from e


def write_atomic(path, text):
    if DRY_RUN:
        log("DRY_RUN: %s not written" % path)
        return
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


def save_ledger(ledger):
    write_atomic(LEDGER, json.dumps(ledger, indent=2) + "\n")


def mail(kind, subject, body, key=None):
    """Mails Dirk. `key` set: the same key is mailed at most once in REPEAT_SECS."""
    mailed = load(MAILED, {})
    now = time.time()
    if key is not None and now - mailed.get(key, 0) < REPEAT_SECS:
        log("not mailed again today: %s" % subject)
        return
    msg = email.message.EmailMessage()
    msg["To"] = MAIL_TO
    if MAIL_FROM:
        msg["From"] = MAIL_FROM
    msg["Subject"] = "[e2s head-roll] %s: %s" % (kind, subject)
    msg["Date"] = email.utils.formatdate()  # the event's time, also for a mail sent later
    msg.set_content(body + "\n\n-- scripts/mainnet/head-roll.py on devcon1, ledger %s\n" % LEDGER, cte="8bit")
    if DRY_RUN:
        log("DRY_RUN: not mailed: %s" % msg["Subject"])
        return
    if not send(msg.as_bytes()):
        # Kept, and sent at a later run: a purchase never goes unreported.
        os.makedirs(UNSENT, exist_ok=True)
        with open(os.path.join(UNSENT, "%d-%d.eml" % (time.time() * 1000, os.getpid())), "wb") as f:
            f.write(msg.as_bytes())
        log("MAIL FAILED, kept for a later run: %s" % subject)
    if key is not None:
        mailed[key] = now
        # Keys of a week ago are of no use any more.
        mailed = {k: t for k, t in mailed.items() if now - t < 7 * 86400}
        write_atomic(MAILED, json.dumps(mailed, indent=2) + "\n")


def send(raw):
    try:
        subprocess.run(MAIL_CMD, input=raw, check=True, timeout=120)
        return True
    except (OSError, subprocess.SubprocessError) as e:
        log("mail command failed: %s" % e)
        return False


def send_unsent():
    if DRY_RUN or not os.path.isdir(UNSENT):
        return
    for name in sorted(os.listdir(UNSENT)):
        path = os.path.join(UNSENT, name)
        with open(path, "rb") as f:
            if not send(f.read()):
                return
        os.remove(path)
        log("sent a kept mail: %s" % name)


def spent(p):
    """What a purchase counts against the caps: a refused one nothing, any other its cost."""
    return 0 if p["status"] == "refused" else int(p["cost"])


def refusal(ledger, cost, wallet_bzz, wallet_native, now):
    if cost <= 0:
        return "price", "the node reports a storage price of 0"
    if cost > MAX_BUY:
        return "max-buy", "a batch costs %s, more than the %s a purchase may" % (xbzz(cost), xbzz(MAX_BUY))
    counted = [p for p in ledger["purchases"] if p["status"] != "refused"]
    if counted:
        last = max(p["at"] for p in counted)
        if now - last < MIN_GAP_SECS:
            return "gap", "the last purchase was %.1f days ago, less than the 5 days between purchases" % (
                (now - last) / 86400)
    month = time.strftime("%Y-%m", time.gmtime(now))
    this_month = sum(spent(p) for p in counted if time.strftime("%Y-%m", time.gmtime(p["at"])) == month)
    if this_month + cost > MAX_MONTH:
        return "month", "%s spent in %s; %s more would pass the %s a month" % (
            xbzz(this_month), month, xbzz(cost), xbzz(MAX_MONTH))
    if wallet_bzz - cost < FLOOR:
        return "floor", "the wallet holds %s; buying for %s would leave less than the %s it keeps" % (
            xbzz(wallet_bzz), xbzz(cost), xbzz(FLOOR))
    if wallet_native < MIN_GAS_WEI:
        return "gas", "the wallet holds %d wei of xDAI, less than 0.001 xDAI for gas" % wallet_native
    return None, None


def norm(text):
    return text.strip().lower().removeprefix("0x")


def head_id():
    with open(HEAD_FILE) as f:
        bid = norm(f.read())
    if len(bid) != 64 or any(c not in "0123456789abcdef" for c in bid):
        raise ValueError("%s does not hold a batch ID (64 hex digits): %r" % (HEAD_FILE, bid[:80]))
    return bid


def run_files():
    """The IDs in every $DIR/batch-* file (batch-head and its .<n> among them)."""
    ids = set()
    for path in glob.glob(os.path.join(DIR, "batch-*")):
        try:
            with open(path) as f:
                ids.add(norm(f.read()))
        except OSError:
            pass
    return ids


def rotate(new_id, old):
    """batch-head := new_id; `old` (what it held) to the first free batch-head.<n>, unless one
    holds it already. Crash-safe: a rerun finds the old ID kept, and batch-head new."""
    kept = None
    n = 1
    while os.path.exists("%s.%d" % (HEAD_FILE, n)):
        with open("%s.%d" % (HEAD_FILE, n)) as f:
            if norm(f.read()) == old:
                kept = n
        n += 1
    if kept is None:
        kept = n
        write_atomic("%s.%d" % (HEAD_FILE, n), old + "\n")
    if head_id() != new_id:
        write_atomic(HEAD_FILE, new_id + "\n")
    return kept


def restart(ledger, p):
    """Restarts the head so it reads batch-head again; a failure is retried by later runs."""
    if DRY_RUN:
        log("DRY_RUN: %s not restarted" % HEAD_UNIT)
        return "not restarted (DRY_RUN)"
    # try-restart: a unit the owner stopped stays stopped, and reads batch-head when started.
    r = subprocess.run(SYSTEMCTL + ["try-restart", HEAD_UNIT], capture_output=True, text=True)
    p["restarted"] = r.returncode == 0
    save_ledger(ledger)
    if r.returncode == 0:
        active = subprocess.run(SYSTEMCTL + ["is-active", "--quiet", HEAD_UNIT]).returncode == 0
        return "restarted" if active else "not running (stopped: it reads batch-head when started)"
    why = "NOT restarted (%s): a later run tries again" % (r.stderr.strip() or r.returncode)
    log("%s %s" % (HEAD_UNIT, why))
    return why


def install(ledger, p):
    """Switches the head to bought purchase `p` once the node finds it usable and
    immutable. False: not yet (a later run tries again)."""
    deadline = time.time() + USABLE_WAIT
    while True:
        status, info = bee("GET", "/stamps/" + p["batch"])
        if status == 200 and info.get("usable") and info.get("immutableFlag") is True:
            break
        if status == 200 and info.get("immutableFlag") is False:
            p["status"] = "failed"
            save_ledger(ledger)
            mail("ERROR", "bought batch %s is mutable" % p["batch"][:8],
                 "The node reports batch %s (%s) as mutable. It is not used; check the node."
                 % (p["batch"], p["label"]))
            return False
        if time.time() >= deadline:
            log("batch %s not usable yet (HTTP %d); a later run installs it" % (p["batch"], status))
            if time.time() - p.get("found", p["at"]) > 6 * 3600:
                mail("ERROR", "bought batch %s still not usable" % p["batch"][:8],
                     "Batch %s (%s), bought %s, found %s, is still not usable on the node 6 hours "
                     "later. batch-head is unchanged." % (
                         p["batch"], p["label"], time.strftime("%F %TZ", time.gmtime(p["at"])),
                         time.strftime("%F %TZ", time.gmtime(p.get("found", p["at"])))),
                     key="unusable:" + p["batch"])
            return False
        time.sleep(30)
    p["batch"] = p["batch"].lower().removeprefix("0x")
    if "replaces" not in p:
        p["replaces"] = head_id()  # saved before batch-head changes, so a rerun knows it
        save_ledger(ledger)
    old = p["replaces"]
    kept = None if old == p["batch"] else rotate(p["batch"], old)
    p["status"] = "installed"
    p["installed"] = int(time.time())
    p["restarted"] = False  # in the same save: a run that ends before the restart is retried
    save_ledger(ledger)
    restarted = restart(ledger, p)
    log("head now on %s, %s %s" % (p["batch"], HEAD_UNIT, restarted))
    switched = ("batch-head already named it (written by hand); nothing was rotated." if kept is None
                else "batch-head now holds it; the old batch %s is kept in batch-head.%s and expires "
                     "with what it holds." % (old, kept))
    body = ("Bought %s: batch %s, depth %d, %d days, %s.\n%s\n%s %s.\n\n"
            "This month (UTC): %s of %s." % (
                p["label"], p["batch"], p["depth"], DAYS, xbzz(int(p["cost"])), switched,
                HEAD_UNIT, restarted, xbzz(month_spent(ledger)), xbzz(MAX_MONTH)))
    mail("BOUGHT" if p["restarted"] else "ERROR", "new head batch %s" % p["batch"][:8], body)
    return True


def newest(ledger):
    """The newest purchase the node did not refuse, or None."""
    counted = [p for p in ledger["purchases"] if p["status"] not in ("refused", "failed")]
    return counted[-1] if counted else None


def month_spent(ledger, now=None):
    month = time.strftime("%Y-%m", time.gmtime(now or time.time()))
    return sum(spent(p) for p in ledger["purchases"]
               if time.strftime("%Y-%m", time.gmtime(p["at"])) == month)


def settle(ledger, p):
    """A pending purchase, or an `unknown` one of the last 14 days: found by its label among
    the node's batches, it is bought. False: not found (a later run looks again)."""
    status, body = bee("GET", "/stamps")
    if status != 200:
        raise BeeDown("GET /stamps: HTTP %d" % status)
    stamps = body.get("stamps", [])
    found = [s for s in stamps if s.get("label") == p["label"]]
    if not found and p["status"] == "pending":
        # A node that learned of its own purchase from the chain alone (the answer lost)
        # lists it as `recovered` or with no label (src/rolling.rs does the same): the one
        # batch no purchase names, of its depth, immutable, bought at or after its block.
        named = {norm(q["batch"]) for q in ledger["purchases"] if q.get("batch")}
        named |= run_files()  # every batch-<index> file's batch, the owner's own included
        found = [s for s in stamps
                 if (s.get("label") or "") in ("", "recovered")
                 and norm(s["batchID"]) not in named
                 and s.get("depth") == p["depth"] and s.get("immutableFlag") is True
                 and p.get("block") is not None and (s.get("blockNumber") or 0) >= p["block"]]
        if len(found) > 1:
            log("%s: %d unlabelled batches could be it; none taken" % (p["label"], len(found)))
            found = []
    if found:
        was = p["status"]
        p["status"], p["batch"], p["found"] = "bought", found[0]["batchID"], int(time.time())
        save_ledger(ledger)
        log("%s %s found: %s (label %r)" % (was, p["label"], p["batch"], found[0].get("label", "")))
        return True
    if p["status"] == "pending" and time.time() - p["at"] > SETTLE_SECS:
        p["status"] = "unknown"
        save_ledger(ledger)
        mail("ERROR", "purchase %s not found" % p["label"],
             "%s was asked for at %s and the node lists no batch of that label, nor an unlabelled "
             "one that could be it, 40 minutes later. It is counted as spent (%s); if it shows up "
             "within 14 days it is used. Check the node's batches and the wallet: if the wallet "
             "shows nothing was spent, set the entry's status to refused in the ledger (the owner's "
             "step) and the 5-day gap no longer counts it." % (p["label"], time.strftime("%F %TZ", time.gmtime(p["at"])),
                                  xbzz(int(p["cost"]))))
    return False


def topups_unsettled(now):
    """What top-ups of batch-topup.py may still take from the wallet: its `pending` and
    `unknown` ones of the last ASIDE_SECS. No ledger: it is not installed or has sent
    none, so nothing. A ledger that cannot be read raises ValueError."""
    try:
        with open(TOPUP_LEDGER) as f:
            topups = json.load(f)["topups"]
        return sum(int(t["cost"]) for t in topups
                   if t["status"] in ("pending", "unknown") and now - t["at"] <= ASIDE_SECS)
    except FileNotFoundError:
        log("no top-up ledger (%s): nothing set aside for top-ups" % TOPUP_LEDGER)
        return 0
    except (OSError, ValueError, KeyError, TypeError) as e:
        raise ValueError("%s cannot be read: %r" % (TOPUP_LEDGER, e)) from e


def buy(ledger, why):
    status, wallet = bee("GET", "/wallet")
    if status != 200:
        raise BeeDown("GET /wallet: HTTP %d" % status)
    if wallet.get("chainID") != CHAIN:
        mail("ERROR", "not a Swarm mainnet node",
             "%s reports chain %s, not %d. Nothing bought." % (BEE, wallet.get("chainID"), CHAIN),
             key="chain")
        return
    status, chain = bee("GET", "/chainstate")
    if status != 200:
        raise BeeDown("GET /chainstate: HTTP %d" % status)
    price = int(chain["currentPrice"])
    amount = price * (DAYS * 86400 // BLOCK_SECS)
    cost = amount << DEPTH
    now = time.time()
    try:
        aside = topups_unsettled(now)
    except ValueError as e:
        key, why_not = "topup-ledger", ("what batch-topup.py has under way is not known (%s); "
                                        "repair or restore that file; moved away, the top-ups' month and 7 days start again" % e)
    else:
        key, why_not = refusal(ledger, cost, int(wallet["bzzBalance"]) - aside,
                               int(wallet["nativeTokenBalance"]), now)
        if key == "floor" and aside:
            why_not += " (%s set aside for top-ups not seen on the node yet, %s)" % (xbzz(aside), TOPUP_LEDGER)
    if why_not:
        log("refused: " + why_not)
        mail("REFUSED", "no new head batch",
             "The head batch needs replacing (%s), but a purchase is refused: %s.\n"
             "The head goes on stamping on its batch while it takes records." % (why, why_not),
             key="refused:" + key)
        return
    n = max((p["n"] for p in ledger["purchases"]), default=0) + 1
    p = {"n": n, "label": "%s #%d" % (LABEL, n), "batch": None, "depth": DEPTH,
         "amount": str(amount), "cost": str(cost), "at": int(now),
         "block": chain.get("block"), "why": why, "status": "pending"}
    if DRY_RUN:
        log("DRY_RUN: would buy %s: depth %d, amount %d, %s (%s)" % (p["label"], DEPTH, amount, xbzz(cost), why))
        return
    ledger["purchases"].append(p)
    save_ledger(ledger)  # before the node is asked: a crash cannot buy twice
    log("buying %s: depth %d, %d days, %s (%s)" % (p["label"], DEPTH, DAYS, xbzz(cost), why))
    path = "/stamps/%d/%d?label=%s" % (amount, DEPTH, urllib.request.quote(p["label"]))
    try:
        status, body = bee("POST", path, timeout=BUY_WAIT, headers={"immutable": "true"})
    except BeeDown as e:
        # Maybe sent: stays pending, settled by its label in a later run.
        log("purchase answer lost (%s): pending" % e)
        return
    if status in (200, 201) and body and body.get("batchID"):
        p["status"], p["batch"], p["found"] = "bought", body["batchID"], int(time.time())
        save_ledger(ledger)
        log("bought %s: %s" % (p["label"], p["batch"]))
        install(ledger, p)
    elif 400 <= status <= 405 or status == 429:
        p["status"] = "refused"
        save_ledger(ledger)
        mail("REFUSED", "the node refused %s" % p["label"],
             "Bee answered HTTP %d to the purchase (%s); nothing was spent.\n%s"
             % (status, why, json.dumps(body)), key="bee-refused:%d" % status)
    else:
        log("purchase answered HTTP %d: pending" % status)


def run():
    if not DRY_RUN:
        os.makedirs(STATE, exist_ok=True)
    ledger = load(LEDGER, {"purchases": []})
    if DRY_RUN and any(p["status"] in ("pending", "bought") for p in ledger["purchases"]):
        log("DRY_RUN: a purchase is pending or not installed yet; nothing done")
        return
    for p in ledger["purchases"]:
        if p["status"] == "pending" and not settle(ledger, p):
            return  # still pending: no new purchase while one is
    for p in ledger["purchases"]:
        # Only the newest purchase: an older one found late would replace a newer batch.
        if (p["status"] == "unknown" and p is newest(ledger)
                and time.time() - p["at"] < 14 * 86400):
            settle(ledger, p)
    for p in ledger["purchases"]:
        if p["status"] == "bought":
            install(ledger, p)
            return
    installed = [q for q in ledger["purchases"] if q["status"] == "installed"]
    p = installed[-1] if installed else None
    if p and p.get("restarted") is False:
        how = restart(ledger, p)
        if p["restarted"]:
            mail("RESTARTED", "%s on %s" % (HEAD_UNIT, p["batch"][:8]),
                 "%s %s, onto batch %s at last." % (HEAD_UNIT, how, p["batch"]))
        else:
            mail("ERROR", "%s still not restarted" % HEAD_UNIT,
                 "batch-head holds %s since %s, but %s %s. Until it restarts it stamps on "
                 "the old batch, and no new batch is bought: this script cannot judge the "
                 "batch the unit really uses." % (p["batch"], time.strftime("%F %TZ", time.gmtime(p["installed"])),
                                     HEAD_UNIT, how), key="restart:" + p["batch"])
            # The unit stamps on the batch before, which batch-head no longer names:
            # nothing here can judge it. The daily mail goes on until it restarts.
            return
    head = head_id()
    status, info = bee("GET", "/stamps/" + head)
    if status == 404:
        # Also what a node answers while it is behind (after a restart, say). Bought for only
        # when the lifetime it had when last seen has run out since: a batch with days left an
        # hour ago did not expire, and that is an error mail, not a purchase.
        status, body = bee("GET", "/stamps")
        if status != 200:
            raise BeeDown("GET /stamps: HTTP %d" % status)
        if any(norm(s.get("batchID", "")) == head for s in body.get("stamps", [])):
            log("head batch %s: 404 alone, but listed: left alone" % head[:8])
            return
        seen = ledger.get("seen")
        if not seen or seen.get("batch") != head:
            mail("ERROR", "head batch %s unknown to the node" % head[:8],
                 "The node does not know head batch %s, and this script never saw it alive, so it "
                 "cannot tell an expired batch from a node that is behind. Nothing is bought; the "
                 "owner decides." % head, key="unseen:" + head)
            return
        ends = seen["at"] + seen["ttl"]
        if time.time() < ends - EXPIRY_MARGIN:
            mail("ERROR", "head batch %s unknown to the node" % head[:8],
                 "The node does not know head batch %s, which had %.2f days left at %s. A node "
                 "that is behind answers so; nothing is bought while the batch should still live "
                 "(until %s)." % (head, seen["ttl"] / 86400, time.strftime("%F %TZ", time.gmtime(seen["at"])),
                                  time.strftime("%F %TZ", time.gmtime(ends))), key="behind:" + head)
            return
        why = "head batch %s is gone: its lifetime ran out at %s" % (
            head[:8], time.strftime("%F %TZ", time.gmtime(ends)))
    elif status != 200:
        raise BeeDown("GET /stamps/%s: HTTP %d" % (head, status))
    else:
        fill = info["utilization"] / 2 ** (info["depth"] - 16)
        ttl = info["batchTTL"]
        ledger["seen"] = {"batch": head, "ttl": ttl, "at": int(time.time())}
        save_ledger(ledger)
        log("head batch %s: fill %.0f%%, ttl %.2f d" % (head[:8], 100 * fill, ttl / 86400))
        if fill >= RENEW_FILL:
            why = "head batch %s has its fullest bucket %.0f%% full" % (head[:8], 100 * fill)
        elif ttl < RENEW_SECS:
            why = "head batch %s lives %.2f days more" % (head[:8], ttl / 86400)
        else:
            return
    buy(ledger, why)


def stamp(text):
    try:
        write_atomic(LAST_RUN, time.strftime("%FT%TZ ", time.gmtime()) + text + "\n")
    except OSError as e:
        log("last-run not written: %s" % e)


def main():
    if not MAIL_TO:
        sys.exit("MAIL_TO is not set (EnvironmentFile ~/.config/e2s/mail.env)")
    if not DIR or not os.path.isfile(HEAD_FILE):
        sys.exit("DIR (%r) is not the run directory holding batch-head" % DIR)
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
        try:
            send_unsent()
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


if __name__ == "__main__":
    main()
