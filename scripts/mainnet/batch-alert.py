#!/usr/bin/env python3
"""Mail alerts for the batches of the Swarm mainnet Bee on devcon1 (docs/mainnet-run.md,
*What runs*, e2s-mainnet-batch-watch). Buys nothing (.claude/agent/postage.md).

`batch-alert.py`, run by batch-watch.sh after each of its 10-minute rounds: mails $MAIL_TO
about every batch the node holds that lives less than 3 days more or has its fullest
bucket 90 % full, at most once a day per batch; and about a `batch-<index>` file in $DIR
whose batch the node does not know (expired or never bought), at most once a day per
file. From 08:00 Berlin, once a day, it also mails the summary below.

`batch-alert.py --summary` (now): one mail with every batch the node holds (fill, days
left, the `batch-<index>` files that name it), the node wallet, and the head auto-buy's
purchases this month (head-roll.py's ledger).

Environment: DIR (~/eth2swarm-mainnet), BEE (http://127.0.0.1:1633), STATE
($DIR/alerts), MAIL_TO (required), MAIL_FROM, MAIL_CMD ("sendmail -t -i").
"""

import email.message
import glob
import json
import os
import shlex
import subprocess
import sys
import time
import urllib.error
import urllib.request
import zoneinfo

TTL_SECS = 3 * 86400
FILL = 0.90
REPEAT_SECS = 86400

DIR = os.path.expanduser(os.environ.get("DIR", "~/eth2swarm-mainnet"))
BEE = os.environ.get("BEE", "http://127.0.0.1:1633").rstrip("/")
# Not batch-*: batch-watch.sh reads every batch-* in $DIR as an index's batch file.
STATE = os.environ.get("STATE", os.path.join(DIR, "alerts"))
MAIL_TO = os.environ.get("MAIL_TO", "")
MAIL_FROM = os.environ.get("MAIL_FROM", "")
MAIL_CMD = shlex.split(os.environ.get("MAIL_CMD", "sendmail -t -i"))
MAILED = os.path.join(STATE, "mailed.json")
HEAD_LEDGER = os.path.join(DIR, "head-roll", "ledger.json")
HEAD_LAST_RUN = os.path.join(DIR, "head-roll", "last-run")
# head-roll.py replaces the head batch at 2 days or 75 %: it is an alert only past these.
HEAD_TTL_SECS = 86400
HEAD_FILL = 0.90
HEAD_STALE_SECS = 3 * 3600
SUMMARY_DAY = os.path.join(STATE, "summary-day")
SUMMARY_HOUR = 8  # Berlin


def log(msg):
    print(time.strftime("%FT%TZ", time.gmtime()), msg, flush=True)


def get(path):
    with urllib.request.urlopen(BEE + path, timeout=30) as r:
        return json.loads(r.read())


def send(subject, body):
    msg = email.message.EmailMessage()
    msg["To"] = MAIL_TO
    if MAIL_FROM:
        msg["From"] = MAIL_FROM
    msg["Subject"] = "[e2s batches] " + subject
    msg.set_content(body + "\n\n-- scripts/mainnet/batch-alert.py on devcon1\n", cte="8bit")
    subprocess.run(MAIL_CMD, input=msg.as_bytes(), check=True, timeout=120)


def write_atomic(path, text):
    tmp = "%s.tmp.%d" % (path, os.getpid())
    with open(tmp, "w") as f:
        f.write(text)
        f.flush()
        os.fsync(f.fileno())
    os.replace(tmp, path)


def replaced(index):
    """batch-<index>.<n>: a batch the index stamped on before, left to expire."""
    return "." in index and index.rpartition(".")[2].isdigit()


def files():
    """{batch ID: [index, ...]} from $DIR/batch-<index> (replaced ones, batch-<index>.<n>, too)."""
    named = {}
    for f in sorted(glob.glob(os.path.join(DIR, "batch-*"))):
        if f.endswith(".json") or ".tmp." in f or not os.path.isfile(f):
            continue
        try:
            with open(f) as h:
                bid = h.read().strip().lower().removeprefix("0x")
        except OSError:
            continue
        if bid:
            named.setdefault(bid, []).append(os.path.basename(f)[len("batch-"):])
    return named


def describe(s, named):
    fill = s["utilization"] / 2 ** (s["depth"] - 16)
    return fill, "%s  %-34s d%-2d fill %3.0f%%  %6.2f d  %s%s" % (
        s["batchID"][:8], (s.get("label") or "-")[:34], s["depth"], 100 * fill,
        s["batchTTL"] / 86400, ", ".join(named.get(s["batchID"].lower(), [])) or "no batch- file",
        "" if s.get("usable") else "  NOT USABLE")


def judge(s, named, head_roll_live):
    """The reasons batch `s` needs the owner: none for a replaced head batch (batch-head.<n>,
    left to expire); for the current one, head-roll's own thresholds passed while head-roll
    runs (`head_roll_live`), the usual ones otherwise."""
    idx = named.get(s["batchID"].lower(), [])
    fill = s["utilization"] / 2 ** (s["depth"] - 16)
    if idx and all(i.startswith("head.") and replaced(i) for i in idx):
        return []
    head = "head" in idx and head_roll_live
    ttl_limit, fill_limit = (HEAD_TTL_SECS, HEAD_FILL) if head else (TTL_SECS, FILL)
    reasons = []
    if s["batchTTL"] < ttl_limit:
        reasons.append("lives %.2f days more" % (s["batchTTL"] / 86400))
    if fill >= fill_limit:
        reasons.append("fullest bucket %.0f%% full" % (100 * fill))
    if head and reasons:
        reasons.append("head-roll.py has not replaced it (check e2s-head-roll)")
    return reasons


def head_roll_ran():
    """(text, stale): head-roll.py's last run from its stamp; stale when it is older than 3
    hours (an hourly timer). No stamp: not installed yet, which is no alert of its own (the
    head batch then gets the usual thresholds)."""
    try:
        with open(HEAD_LAST_RUN) as f:
            text = f.read().strip()
        age = time.time() - os.path.getmtime(HEAD_LAST_RUN)
    except OSError:
        return "never (not installed?)", False
    return text, age > HEAD_STALE_SECS


def alerts():
    stamps = get("/stamps").get("stamps", [])
    named = files()
    mailed = {}
    try:
        with open(MAILED) as f:
            mailed = json.load(f)
    except FileNotFoundError:
        pass
    now = time.time()
    due = []
    held = set()
    ran, stale = head_roll_ran()
    live = not stale and not ran.startswith("never")
    for s in stamps:
        bid = s["batchID"].lower()
        held.add(bid)
        line = describe(s, named)[1]
        reasons = judge(s, named, live)
        if reasons and now - mailed.get(bid, 0) >= REPEAT_SECS:
            due.append((bid, "%s: %s\n  %s" % (bid[:8], " and ".join(reasons), line)))
    for bid, idx in named.items():
        # A replaced batch (batch-<index>.<n>) that expired is expected, not an alert.
        idx = [i for i in idx if not replaced(i)]
        if idx and bid not in held and now - mailed.get("file:" + bid, 0) >= REPEAT_SECS:
            due.append(("file:" + bid, "batch-%s names %s, which the node does not hold "
                        "(expired or never bought)" % (", batch-".join(idx), bid[:8])))
    if stale and now - mailed.get("head-roll", 0) >= REPEAT_SECS:
        due.append(("head-roll", "head-roll.py has not run for 3 hours (last: %s): is "
                    "e2s-head-roll.timer enabled and its script in place?" % ran))
    if not due:
        log("no alert due (%d batches)" % len(stamps))
        return
    send("%d batch%s need attention" % (len(due), "" if len(due) == 1 else "es"),
         "\n\n".join(t for _, t in due) + "\n\nA top-up or a new batch is the owner's: "
         ".claude/agent/postage.md. The head batch is replaced by head-roll.py (alerted here "
         "only past its own thresholds); replaced head batches (batch-head.<n>) are left to expire.")
    for key, _ in due:
        mailed[key] = now
    mailed = {k: t for k, t in mailed.items() if now - t < 7 * 86400}
    os.makedirs(STATE, exist_ok=True)
    write_atomic(MAILED, json.dumps(mailed, indent=2) + "\n")
    log("mailed %d alert(s)" % len(due))


def summary():
    stamps = get("/stamps").get("stamps", [])
    wallet = get("/wallet")
    named = files()
    lines = [describe(s, named)[1] for s in sorted(stamps, key=lambda s: s["batchTTL"])]
    held = {s["batchID"].lower() for s in stamps}
    missing = ["batch-%s: %s not held by the node" % (", batch-".join(i), b[:8])
               for b, i in ((b, [i for i in i if not replaced(i)])
                            for b, i in named.items()) if i and b not in held]
    month = time.strftime("%Y-%m", time.gmtime())
    ran, stale = head_roll_ran()
    live = not stale and not ran.startswith("never")
    try:
        with open(HEAD_LEDGER) as f:
            ledger = json.load(f)["purchases"]
    except FileNotFoundError:
        ledger = []
    buys = ["#%d %s %s %s %s" % (p["n"], time.strftime("%F %H:%MZ", time.gmtime(p["at"])),
                                 (p.get("batch") or "-")[:8], "%.4f xBZZ" % (int(p["cost"]) / 1e16),
                                 p["status"])
            for p in ledger if time.strftime("%Y-%m", time.gmtime(p["at"])) == month]
    body = ("Batches on the node, soonest expiry first (ID, label, depth, fullest bucket, days "
            "left, batch- files):\n" + "\n".join(lines or ["(none)"]) +
            ("\n\nNamed in a batch- file but not held:\n" + "\n".join(missing) if missing else "") +
            "\n\nWallet: %.4f xBZZ, %.4f xDAI" % (int(wallet["bzzBalance"]) / 1e16,
                                                 int(wallet["nativeTokenBalance"]) / 1e18) +
            "\n\nHead auto-buy in %s:\n%s" % (month, "\n".join(buys) or "(no purchase)") +
            "\nhead-roll.py last run: %s%s" % (ran, " (STALE)" if stale else ""))
    alarm = sum(1 for s in stamps if judge(s, named, live)) + stale
    send("daily summary: %d batches, %d need attention" % (len(stamps), alarm + len(missing)), body)
    log("summary mailed")


def summary_due():
    """Today's (Berlin) summary not sent yet, and it is 08:00 or later there."""
    now = time.time()
    berlin = __import__("datetime").datetime.fromtimestamp(now, zoneinfo.ZoneInfo("Europe/Berlin"))
    if berlin.hour < SUMMARY_HOUR:
        return None
    day = berlin.strftime("%F")
    try:
        with open(SUMMARY_DAY) as f:
            if f.read().strip() == day:
                return None
    except FileNotFoundError:
        pass
    return day


def main():
    if not MAIL_TO:
        if sys.argv[1:] == ["--summary"]:
            sys.exit("MAIL_TO is not set (EnvironmentFile ~/.config/e2s/mail.env)")
        return  # batch-watch.sh without mail: its journal lines only
    try:
        if sys.argv[1:] == ["--summary"]:
            summary()
            return
        try:
            alerts()
        finally:
            # Not held back by a failing alert check.
            day = summary_due()
            if day:
                summary()
                os.makedirs(STATE, exist_ok=True)
                write_atomic(SUMMARY_DAY, day + "\n")
    except (OSError, ValueError, KeyError, subprocess.SubprocessError) as e:
        log("ERROR: %r" % e)
        # At most once a day: the hourly run would repeat it while the node is down.
        mark = os.path.join(STATE, "error-mailed")
        try:
            if time.time() - os.path.getmtime(mark) < REPEAT_SECS:
                sys.exit(1)
        except OSError:
            pass
        try:
            send("ERROR: no batch check", "The batch check failed: %r\nNode: %s" % (e, BEE))
            os.makedirs(STATE, exist_ok=True)
            with open(mark, "w") as f:
                f.write(time.strftime("%FT%TZ\n", time.gmtime()))
        except (OSError, subprocess.SubprocessError) as e2:
            log("MAIL FAILED: %r" % e2)
        sys.exit(1)


if __name__ == "__main__":
    main()
