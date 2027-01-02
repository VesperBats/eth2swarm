#!/usr/bin/env python3
"""Tests of batch-topup.py against a fake Bee (no network, no funds):
python3 scripts/mainnet/test_batch_topup.py"""

import calendar
import fcntl
import http.server
import importlib.util
import json
import os
import shlex
import subprocess
import sys
import tempfile
import threading
import time
import unittest
import urllib.parse

HERE = os.path.dirname(os.path.abspath(__file__))
SCRIPT = os.path.join(HERE, "batch-topup.py")
X = 10**16
PRICE = 174722  # 2026-12-29's: 15 days cost about 76 xBZZ at depth 24
AMOUNT = PRICE * 15 * 17280
DEPTHS = {"webapp": 18, "lc1": 19, "tx1": 22, "addr1": 24, "control1": 21}
ID = {"webapp": "a1" * 32, "lc1": "a2" * 32, "tx1": "a3" * 32, "addr1": "a4" * 32,
      "control1": "a5" * 32, "head": "cc" * 32}


def module():
    spec = importlib.util.spec_from_file_location("batch_topup", SCRIPT)
    m = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(m)
    return m


class Bee:
    """answer: ok; lost (paid, HTTP 500); slow (202, never seen on the batch); drop (500,
    nothing paid); or a 4xx status."""

    def __init__(self):
        self.chain = 100
        self.price = PRICE
        self.lag = 8
        self.bzz = 1000 * X
        self.native = 10**18
        self.stamps = {}
        self.answer = "ok"
        self.keeps_amount = True
        self.asked = []
        self.others = []
        self.sells = False  # a purchase by head-roll.py is answered
        self.bought = []

    def batch(self, index, days, fill=1, depth=None, immutable=True):
        d = depth or DEPTHS.get(index, 23)
        self.stamps[ID[index]] = {
            "batchID": ID[index], "utilization": fill, "depth": d, "bucketDepth": 16, "usable": True,
            "immutableFlag": immutable, "exists": True, "label": index, "amount": str(PRICE * 30 * 17280),
            "batchTTL": int(days * 86400)}

    def credit(self, bid, amount):
        s = self.stamps[bid]
        s["batchTTL"] += amount // self.price * 5
        if self.keeps_amount:
            s["amount"] = str(int(s["amount"]) + amount)
        self.bzz -= amount << s["depth"]


def handler(bee):
    class H(http.server.BaseHTTPRequestHandler):
        def log_message(self, *a):
            pass

        def reply(self, status, body):
            data = json.dumps(body).encode()
            self.send_response(status)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def do_GET(self):
            p = urllib.parse.urlparse(self.path).path
            if p == "/wallet":
                return self.reply(200, {"chainID": bee.chain, "bzzBalance": str(bee.bzz),
                                        "nativeTokenBalance": str(bee.native)})
            if p == "/chainstate":
                return self.reply(200, {"chainTip": 5000, "block": 5000 - bee.lag,
                                        "currentPrice": str(bee.price)})
            s = bee.stamps.get(p.removeprefix("/stamps/"))
            self.reply(200, s) if s else self.reply(404, {"message": "issuer does not exist"})

        def do_PATCH(self):
            _, stamps, what, bid, amount = self.path.split("/")
            assert (stamps, what) == ("stamps", "topup"), self.path
            bee.asked.append((bid, int(amount)))
            if isinstance(bee.answer, int):
                return self.reply(bee.answer, {"message": "refused"})
            if bee.answer in ("ok", "lost"):
                bee.credit(bid, int(amount))
            if bee.answer in ("lost", "drop"):
                return self.reply(500, {"message": "cannot topup batch"})
            self.reply(202, {"batchID": bid, "txHash": "0xfeed"})

        def other(self):  # a dilution, or a purchase by batch-topup.py: never
            if bee.sells and self.command == "POST":
                _, _, amount, depth = urllib.parse.urlparse(self.path).path.split("/")
                bee.bought.append(int(amount) << int(depth))
                bee.bzz -= bee.bought[-1]
                bee.stamps["dd" * 32] = dict(bee.stamps[ID["head"]], batchID="dd" * 32, batchTTL=9 * 86400)
                return self.reply(201, {"batchID": "dd" * 32})
            bee.others.append((self.command, self.path))
            self.reply(400, {})
        do_POST = do_PUT = do_DELETE = other
    return H


class BatchTopup(unittest.TestCase):
    def setUp(self):
        self.bee = Bee()
        self.srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler(self.bee))
        threading.Thread(target=self.srv.serve_forever, daemon=True).start()
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.dir = os.path.join(tmp.name, "run")
        os.makedirs(self.dir)
        self.mails = os.path.join(tmp.name, "mails")
        for index in DEPTHS:
            self.name(index, ID[index])
            self.bee.batch(index, 20)
        self.name("head", ID["head"])
        self.bee.batch("head", 1)
        self.env = dict(os.environ, DIR=self.dir, BEE="http://127.0.0.1:%d" % self.srv.server_port,
                        MAIL_TO="owner@example.invalid", CONFIRM_WAIT="0.3",
                        MAIL_CMD="sh -c %s" % shlex.quote("cat >> %s; echo =====END >> %s" % (self.mails, self.mails)))
        for k in ("STATE", "DRY_RUN", "MAIL_FROM"):
            self.env.pop(k, None)

    def tearDown(self):
        self.srv.shutdown()
        self.srv.server_close()
        self.assertEqual(self.bee.others, [])
        self.assertNotIn(ID["head"], [b for b, _ in self.bee.asked])

    def name(self, index, bid):
        with open(os.path.join(self.dir, "batch-" + index), "w") as f:
            f.write(bid + "\n")

    def run_script(self, ok=True):
        r = subprocess.run([sys.executable, SCRIPT], env=self.env, capture_output=True, text=True, timeout=300)
        if ok:
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        return r

    def mail_list(self):
        try:
            with open(self.mails) as f:
                return [m for m in f.read().split("=====END\n") if m.strip()]
        except FileNotFoundError:
            return []

    def path(self, name):
        return os.path.join(self.dir, "topup", name)

    def ledger(self):
        with open(self.path("ledger.json")) as f:
            return json.load(f)["topups"]

    def write_ledger(self, *topups):
        os.makedirs(os.path.join(self.dir, "topup"), exist_ok=True)
        with open(self.path("ledger.json"), "w") as f:
            json.dump({"topups": list(topups)}, f)

    def entry(self, index, ago, status, ttl_days=9.0, n=1, cost=None):
        """A ledger entry of `ago` seconds ago."""
        return {"n": n, "index": index, "batch": ID[index], "depth": DEPTHS[index], "amount": str(AMOUNT),
                "cost": str(AMOUNT << DEPTHS[index] if cost is None else cost), "price": str(PRICE),
                "at": int(time.time()) - ago, "tx": None, "status": status,
                "before": {"amount": str(PRICE * 30 * 17280), "ttl": int(ttl_days * 86400)}}

    def asked(self):
        return [b for b, _ in self.bee.asked]

    # What it does

    def test_long_lived_batches_are_left_alone(self):
        self.bee.batch("tx1", 10.01)
        self.run_script()
        self.assertEqual((self.bee.asked, self.mail_list()), ([], []))
        with open(self.path("last-run")) as f:
            self.assertIn("ok", f.read())

    def test_short_batch_is_topped_up_by_15_days(self):
        self.bee.batch("tx1", 9.9)
        self.run_script()
        self.assertEqual(self.bee.asked, [(ID["tx1"], AMOUNT)])
        t = self.ledger()[0]
        self.assertEqual((t["status"], t["tx"], t["cost"]), ("done", "0xfeed", str(AMOUNT << 22)))
        mails = self.mail_list()
        self.assertEqual(len(mails), 1)
        self.assertIn("TOPPED UP: tx1 to 24.9 days", mails[0])
        self.run_script()
        self.assertEqual(len(self.bee.asked), 1)

    def test_priority_order(self):
        for index in DEPTHS:
            self.bee.batch(index, 5)
        self.run_script()
        self.assertEqual(self.asked(), [ID[i] for i in ("webapp", "lc1", "tx1", "addr1", "control1")])

    def test_unlisted_and_replaced_batches_are_never_touched(self):
        for name, bid in (("blocks1", "b1" * 32), ("state1", "b2" * 32), ("addr1.1", "b3" * 32)):
            self.name(name, bid)
            ID[name] = bid
            self.addCleanup(ID.pop, name)
            self.bee.batch(name, 1, depth=24)
        self.run_script()
        self.assertEqual(self.bee.asked, [])

    def test_dry_run_changes_nothing(self):
        self.env["DRY_RUN"] = "1"
        self.bee.batch("tx1", 5)
        r = self.run_script()
        self.assertIn("would top up tx1", r.stdout)
        self.assertEqual((self.bee.asked, self.mail_list()), ([], []))
        self.assertFalse(os.path.exists(os.path.join(self.dir, "topup")))

    def test_dry_run_judges_each_batch_after_the_ones_before(self):
        self.env["DRY_RUN"] = "1"
        for index in DEPTHS:
            self.bee.batch(index, 5)
        self.bee.bzz = 200 * X  # addr1 alone would fit, not after webapp, lc1 and tx1
        r = self.run_script()
        self.assertIn("would top up tx1", r.stdout)
        self.assertIn("addr1 refused", r.stdout)
        self.assertNotIn("would top up addr1", r.stdout)

    # Paying at most once

    def test_crash_between_ledger_and_send_never_sends_again(self):
        self.bee.batch("tx1", 8)
        self.write_ledger(self.entry("tx1", 86400, "pending"))
        self.run_script()
        self.assertEqual(self.bee.asked, [])
        self.assertEqual(self.ledger()[0]["status"], "unknown")
        self.assertIn("top-up of tx1 not seen", self.mail_list()[0])
        self.assertIn("less than the 7 days", self.mail_list()[1])

    def test_young_pending_holds_everything_back(self):
        self.bee.batch("tx1", 8)
        self.bee.batch("lc1", 8)
        self.write_ledger(self.entry("tx1", 60, "pending"))
        self.run_script()
        self.assertEqual(self.bee.asked, [])
        self.assertEqual(self.ledger()[0]["status"], "pending")

    def test_ledger_is_written_before_the_node_is_asked(self):
        seen = []
        credit = self.bee.credit
        self.bee.credit = lambda *a: (seen.extend(t["status"] for t in self.ledger()), credit(*a))
        self.bee.batch("tx1", 5)
        self.run_script()
        self.assertEqual(seen, ["pending"])

    def test_lost_answer_is_settled_from_the_batch(self):
        for keeps in (True, False):  # Bee may forget `amount` over a restart: the lifetime shows it
            with self.subTest(keeps_amount=keeps):
                self.bee.asked.clear()
                self.write_ledger()
                self.bee.keeps_amount, self.bee.answer = keeps, "lost"
                self.bee.batch("tx1", 5)
                self.run_script()
                self.assertEqual(len(self.bee.asked), 1)
                self.assertEqual(self.ledger()[0]["status"], "done")

    def test_unseen_top_up_stops_the_run_and_is_never_resent(self):
        self.bee.answer = "slow"
        self.bee.batch("webapp", 5)
        self.bee.batch("lc1", 5)
        self.run_script()
        self.assertEqual(self.asked(), [ID["webapp"]])
        self.assertEqual(self.ledger()[0]["status"], "pending")
        self.assertIn("PENDING", self.mail_list()[0])
        self.run_script()
        self.assertEqual(len(self.bee.asked), 1)
        self.bee.credit(ID["webapp"], AMOUNT)  # it lands
        self.bee.answer = "ok"
        self.run_script()
        self.assertEqual(self.asked(), [ID["webapp"], ID["lc1"]])
        self.assertEqual([t["status"] for t in self.ledger()], ["done", "done"])

    def test_failed_answer_counts_as_spent(self):
        self.bee.answer = "drop"
        self.bee.batch("tx1", 5)
        self.run_script()
        t = self.ledger()[0]
        self.assertEqual(t["status"], "pending")
        self.assertGreater(module().month_spent({"topups": [t]}, t["at"]), 0)

    def test_unknown_top_up_found_later_is_done(self):
        self.bee.batch("tx1", 21)
        self.write_ledger(self.entry("tx1", 3 * 86400, "unknown"))  # 9 - 3 + 15
        self.run_script()
        self.assertEqual(self.ledger()[0]["status"], "done")

    def test_a_price_change_is_not_a_top_up(self):
        m = module()
        t = self.entry("tx1", 86400, "pending", ttl_days=9)
        now = t["at"] + 86400
        for factor in (0.8, 1.0, 1.25):
            price = int(PRICE * factor)
            left = 9 * 17280 * PRICE - 17280 * (PRICE + price) // 2
            for extra, want in ((0, False), (AMOUNT, True)):
                info = {"amount": t["before"]["amount"], "batchTTL": (left + extra) // price * 5}
                self.assertEqual(m.arrived(t, info, price, now), want, (factor, extra))

    def test_node_refusal_spends_nothing_and_stops_the_run(self):
        for status in (402, 429):
            with self.subTest(status=status):
                self.bee.asked.clear()
                self.write_ledger()
                self.bee.answer = status
                self.bee.batch("webapp", 5)
                self.bee.batch("lc1", 5)
                self.run_script()
                self.assertEqual(self.asked(), [ID["webapp"]])
                self.assertEqual(self.ledger()[0]["status"], "refused")
                self.assertIn("HTTP %d" % status, self.mail_list()[-1])
        self.bee.answer = "ok"
        self.run_script()  # a refused one holds nothing back
        self.assertEqual(self.asked()[1:], [ID["webapp"], ID["lc1"]])

    # Limits

    def test_price_rise_is_refused_by_the_cap(self):
        self.bee.price = 230000
        self.bee.batch("webapp", 5)
        self.bee.batch("addr1", 5)
        self.run_script()
        self.assertEqual(self.bee.asked, [])
        m = [m for m in self.mail_list() if "REFUSED" in m]
        self.assertEqual(len(m), 1)
        self.assertIn("more than the 100.0000 xBZZ a top-up of depth 24", m[0])
        self.assertIn("more than the 1.5625 xBZZ a top-up of depth 18", m[0])

    def test_caps(self):
        m = module()
        self.assertEqual([m.max_topup(d) for d in (24, 22, 21, 19, 18)],
                         [100 * X, 25 * X, 12.5 * X, 3.125 * X, 1.5625 * X])

    def test_floor_pays_in_order_and_refuses_the_rest(self):
        for index in DEPTHS:
            self.bee.batch(index, 5)
        # Enough for webapp, lc1, tx1 (22.6) and control1 (9.5), not for addr1 (76).
        self.bee.bzz = 160 * X
        self.run_script()
        self.assertEqual(self.asked(), [ID[i] for i in ("webapp", "lc1", "tx1")])
        refused = [m for m in self.mail_list() if "REFUSED" in m]
        self.assertEqual(len(refused), 1)
        self.assertIn("no top-up of addr1, control1", refused[0])
        self.assertIn("less than the 100.0000 xBZZ it keeps", refused[0])
        self.assertIn("addr1 comes first", refused[0])
        self.assertGreaterEqual(self.bee.bzz, 100 * X)
        n = len(self.mail_list())
        self.run_script()
        self.assertEqual(len(self.mail_list()), n)  # each at most once a day

    def test_pending_head_purchase_is_set_aside(self):
        self.head_roll({"status": "pending", "cost": str(40 * X), "at": int(time.time())})
        self.bee.batch("tx1", 5)
        self.bee.bzz = 165 * X  # enough without it
        self.run_script()
        self.assertEqual(self.bee.asked, [])

    def test_a_top_up_leaves_the_next_head_batch(self):
        head = PRICE * 9 * 17280 << 23  # about 22.8 xBZZ
        self.bee.batch("tx1", 5)
        self.bee.bzz = 100 * X + head + (AMOUNT << 22) - 1
        self.run_script()
        self.assertEqual(self.bee.asked, [])
        self.assertIn("of the next head batch", " ".join(self.mail_list()[0].split()))
        self.bee.bzz += 1
        self.run_script()
        self.assertEqual(self.asked(), [ID["tx1"]])
        self.assertEqual(self.bee.bzz, 100 * X + head)

    def test_a_wallet_not_warned_about_pays_for_all(self):
        # Above the warning's 14 days, all five and the next head batch can be paid, at any price.
        m = module()
        for price in (1000, PRICE, 229000):
            all_five = sum(price * 15 * 17280 << d for d in DEPTHS.values())
            self.assertGreater(m.WARN_DAYS * m.daily_cost(price), all_five + m.head_reserve(price))

    def test_what_counts_as_unsettled(self):
        m = module()
        now = int(time.time())
        led = [{"status": s, "cost": "1", "at": now - ago} for s, ago in (
            ("pending", 0), ("unknown", 36 * 3600), ("pending", 36 * 3600 + 1), ("unknown", 5 * 86400),
            ("done", 0), ("refused", 0))]
        self.assertEqual(m.unsettled(led, m.ASIDE_SECS, now), 2)
        self.assertEqual(m.unsettled(led, m.LOOK_SECS, now), 4)

    def test_unknown_top_up_is_set_aside_from_the_others(self):
        self.write_ledger(self.entry("addr1", 86400, "unknown", ttl_days=12))
        self.bee.batch("addr1", 11)  # nothing arrived
        self.bee.batch("tx1", 5)
        self.bee.bzz = 200 * X  # 76 of it may still go to addr1
        self.run_script()
        self.assertEqual(self.bee.asked, [])

    def test_unreadable_head_ledger_sends_nothing(self):
        self.head_roll()
        with open(os.path.join(self.dir, "head-roll", "ledger.json"), "w") as f:
            f.write("{")
        self.bee.batch("tx1", 5)
        self.assertNotEqual(self.run_script(ok=False).returncode, 0)
        self.assertEqual(self.bee.asked, [])
        self.assertIn("head-roll/ledger.json cannot be read", self.mail_list()[0])

    def test_both_timers_at_the_same_moment(self):
        # The head is due, and so are all five; the wallet reaches for some of it only.
        self.bee.sells = True
        for index in DEPTHS:
            self.bee.batch(index, 5)
        env = dict(self.env, SYSTEMCTL="true")
        scripts = (SCRIPT, os.path.join(HERE, "head-roll.py"))
        for answer in ("ok", "slow"):  # slow: the top-up is still under way when its run ends
            for first in (0, 1):
                with self.subTest(answer=answer, first=first):
                    subprocess.run(["rm", "-rf", self.path(""), os.path.join(self.dir, "head-roll")], check=True)
                    self.name("head", ID["head"])
                    self.bee.answer = answer
                    self.bee.bzz = 150 * X
                    self.bee.asked.clear()
                    self.bee.bought.clear()
                    for index in DEPTHS:
                        self.bee.batch(index, 5)
                    ps = [subprocess.Popen([sys.executable, s], env=env, stdout=subprocess.DEVNULL)
                          for s in (scripts[first], scripts[1 - first])]
                    self.assertEqual([p.wait(timeout=300) for p in ps], [0, 0])
                    subprocess.run([sys.executable, scripts[1]], env=env, check=True, timeout=300,
                                   stdout=subprocess.DEVNULL)  # the next hour
                    late = sum(a << self.bee.stamps[b]["depth"] for b, a in self.bee.asked) if answer == "slow" else 0
                    self.assertEqual(len(self.bee.bought), 1)
                    self.assertGreaterEqual(len(self.bee.asked), 1)
                    self.assertGreaterEqual(self.bee.bzz - late, 100 * X)

    def head_roll(self, *purchases):
        os.makedirs(os.path.join(self.dir, "head-roll"))
        with open(os.path.join(self.dir, "head-roll", "ledger.json"), "w") as f:
            json.dump({"purchases": list(purchases)}, f)

    def test_waits_for_a_running_head_roll(self):
        self.head_roll()
        self.bee.batch("tx1", 5)
        with open(os.path.join(self.dir, "head-roll", "lock"), "w") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            p = subprocess.Popen([sys.executable, SCRIPT], env=self.env, stdout=subprocess.DEVNULL)
            time.sleep(1.5)
            self.assertEqual(self.bee.asked, [])
        self.assertEqual(p.wait(timeout=300), 0)
        self.assertEqual(len(self.bee.asked), 1)

    def test_limits_at_fixed_times(self):
        m = module()
        feb1 = calendar.timegm((2027, 2, 1, 0, 0, 0))
        jan1 = calendar.timegm((2027, 1, 1, 0, 0, 0))
        t0 = calendar.timegm((2027, 1, 20, 12, 0, 0))

        def no(topups, now, cost=76 * X, bzz=10000 * X, gas=10**18, depth=24, batch="b", reserve=0):
            led = {"topups": [{"at": a, "batch": b, "cost": str(c * X), "status": s} for a, b, c, s in topups]}
            return m.refusal(led, batch, depth, cost, bzz, gas, reserve, now)[0]

        # 300 xBZZ a calendar month (UTC).
        full = [(jan1, "x", 100, "done"), (jan1, "y", 100, "unknown"), (jan1, "z", 30, "pending")]
        self.assertEqual(no(full, feb1 - 1), "month")
        self.assertIsNone(no(full, feb1 - 1, cost=70 * X))
        self.assertIsNone(no(full, feb1))
        self.assertIsNone(no(full + [(jan1, "w", 100, "refused")], feb1 - 1, cost=70 * X))
        # 7 days between two of one batch, to the second.
        self.assertEqual(no([(t0, "b", 1, "unknown")], t0 + 7 * 86400 - 1), "gap")
        self.assertIsNone(no([(t0, "b", 1, "unknown")], t0 + 7 * 86400))
        self.assertIsNone(no([(t0, "other", 1, "done")], t0 + 1))
        self.assertIsNone(no([(t0, "b", 1, "refused")], t0 + 1))
        # The cap, the floor and the gas.
        self.assertEqual(no([], feb1, cost=100 * X + 1), "max-topup")
        self.assertIsNone(no([], feb1, cost=100 * X))
        self.assertEqual(no([], feb1, bzz=176 * X - 1), "floor")
        self.assertIsNone(no([], feb1, bzz=176 * X))
        self.assertEqual(no([], feb1, bzz=199 * X - 1, reserve=23 * X), "floor")
        self.assertIsNone(no([], feb1, bzz=199 * X, reserve=23 * X))
        self.assertEqual(no([], feb1, gas=10**15 - 1), "gas")
        self.assertEqual(no([], feb1, cost=0), "price")

    # What it refuses to judge

    def test_unfit_batches_are_left_alone_and_the_others_go_on(self):
        self.bee.batch("webapp", 5)
        for what, change in (
                ("depth 25, not the 24", lambda: self.bee.batch("addr1", 5, depth=25)),
                ("not immutable", lambda: self.bee.batch("addr1", 5, immutable=False)),
                ("does not hold batch", lambda: self.bee.stamps.pop(ID["addr1"])),
                ("no lifetime left", lambda: self.bee.batch("addr1", -1)),
                ("name the same batch", lambda: self.name("addr1", ID["head"])),
                ("does not hold a batch ID", lambda: self.name("addr1", "nonsense")),
                ("cannot be read", self.garbage),
                ("No such file", lambda: os.remove(os.path.join(self.dir, "batch-addr1")))):
            with self.subTest(what=what):
                if os.path.exists(self.path("mailed.json")):
                    os.remove(self.path("mailed.json"))
                change()
                self.run_script()
                self.assertIn(what, [m for m in self.mail_list() if "batch of addr1 left alone" in m][-1])
        self.assertEqual(self.asked(), [ID["webapp"]])

    def garbage(self):
        with open(os.path.join(self.dir, "batch-addr1"), "wb") as f:
            f.write(b"\xff\xfe\x80")

    def test_node_behind_sends_and_settles_nothing(self):
        self.bee.lag = 121
        self.bee.batch("tx1", 5)
        self.write_ledger(self.entry("lc1", 86400, "pending"))
        self.run_script()
        self.assertEqual(self.bee.asked, [])
        self.assertEqual(self.ledger()[0]["status"], "pending")
        self.assertIn("the node is behind", self.mail_list()[0])

    def test_other_chain_sends_nothing(self):
        self.bee.chain = 1337
        self.bee.batch("tx1", 5)
        self.run_script()
        self.assertEqual(self.bee.asked, [])
        self.assertIn("not 100", self.mail_list()[0])

    def test_node_down_and_broken_ledger_are_mailed(self):
        self.bee.batch("tx1", 5)
        os.makedirs(os.path.join(self.dir, "topup"))
        with open(self.path("ledger.json"), "w") as f:
            f.write("{")
        self.assertNotEqual(self.run_script(ok=False).returncode, 0)
        self.assertEqual(self.bee.asked, [])
        self.env["BEE"] = "http://127.0.0.1:1"
        os.remove(self.path("ledger.json"))
        self.assertNotEqual(self.run_script(ok=False).returncode, 0)
        self.assertEqual([("ledger.json cannot be read" in m, "does not answer" in m) for m in self.mail_list()],
                         [(True, False), (False, True)])

    # Warnings

    def test_wallet_warning(self):
        # 14 days of the five batches and the head cost about 136 xBZZ, above the 100 kept.
        self.bee.bzz = 240 * X
        self.run_script()
        self.assertEqual(self.mail_list(), [])
        self.bee.bzz = 230 * X
        self.run_script()
        self.assertIn("WARNING: the wallet runs low", self.mail_list()[0])

    def test_stop_follows_sink_rs(self):
        m = module()
        # src/sink.rs: free = max(ceil(cap * 0.1), min(16, cap / 2)).
        self.assertEqual([m.stop_at(d, "sink") for d in (18, 19, 21, 22, 24)], [2, 4, 16, 48, 230])
        self.assertEqual([m.stop_at(d, "full") for d in (18, 24)], [4, 256])

    def test_fill_warning_once_a_week(self):
        self.bee.batch("control1", 20, fill=11)  # stops at 16 of 32
        self.run_script()
        self.assertEqual(self.mail_list(), [])
        self.bee.batch("control1", 20, fill=12)
        self.run_script()
        self.run_script()
        mails = self.mail_list()
        self.assertEqual(len(mails), 1)
        self.assertIn("12 of 32 chunks in its fullest bucket; its publisher stops at 16", " ".join(mails[0].split()))

    def test_unsent_mail_is_sent_later(self):
        good, self.env["MAIL_CMD"] = self.env["MAIL_CMD"], "false"
        self.bee.batch("tx1", 5)
        self.run_script()
        self.assertEqual(self.ledger()[0]["status"], "done")
        self.env["MAIL_CMD"] = good
        self.run_script()
        self.assertIn("TOPPED UP", self.mail_list()[0])
        self.assertEqual(os.listdir(self.path("unsent")), [])


if __name__ == "__main__":
    unittest.main()
