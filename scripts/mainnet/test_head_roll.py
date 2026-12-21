#!/usr/bin/env python3
"""Tests of head-roll.py and batch-alert.py against a fake Bee (no network, no funds):
python3 scripts/mainnet/test_head_roll.py"""

import http.server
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
OLD = "aa" * 32
NEW = "bb" * 32
# 2026-12-09's price: a depth-23, 9-day batch costs about 27.6 xBZZ.
PRICE = 211554


class Bee:
    def __init__(self):
        self.chain = 100
        self.price = PRICE
        self.bzz = 1000 * 10**16
        self.native = 10**18
        self.stamps = {}
        self.buy_status = 201
        self.bought = []

    def batch(self, bid, fill=0.1, ttl_days=8.0, depth=23, label="", usable=True, immutable=True):
        self.stamps[bid] = {"batchID": bid, "utilization": int(fill * 2 ** (depth - 16)),
                            "depth": depth, "bucketDepth": 16, "batchTTL": int(ttl_days * 86400),
                            "usable": usable, "immutableFlag": immutable, "label": label,
                            "exists": True}


def handler(bee):
    class H(http.server.BaseHTTPRequestHandler):
        def log_message(self, *a):
            pass

        def reply(self, status, body):
            data = json.dumps(body).encode()
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def do_GET(self):
            p = urllib.parse.urlparse(self.path).path
            if p == "/wallet":
                return self.reply(200, {"chainID": bee.chain, "bzzBalance": str(bee.bzz),
                                        "nativeTokenBalance": str(bee.native)})
            if p == "/chainstate":
                return self.reply(200, {"block": 1000, "currentPrice": str(bee.price)})
            if p == "/stamps":
                return self.reply(200, {"stamps": list(bee.stamps.values())})
            if p.startswith("/stamps/"):
                s = bee.stamps.get(p[len("/stamps/"):])
                return self.reply(200, s) if s else self.reply(404, {"message": "not found"})
            self.reply(404, {})

        def do_POST(self):
            u = urllib.parse.urlparse(self.path)
            parts = u.path.split("/")
            label = urllib.parse.parse_qs(u.query).get("label", [""])[0]
            bee.bought.append({"amount": int(parts[2]), "depth": int(parts[3]), "label": label,
                               "immutable": self.headers.get("immutable")})
            if bee.buy_status == 500:
                # Bought, but the answer is lost.
                bee.batch(NEW, fill=0, ttl_days=9, label=label)
                return self.reply(500, {"message": "boom"})
            if bee.buy_status != 201:
                return self.reply(bee.buy_status, {"message": "refused"})
            bee.batch(NEW, fill=0, ttl_days=9, label=label)
            self.reply(201, {"batchID": NEW, "txHash": "0x00"})
    return H


class Base(unittest.TestCase):
    def setUp(self):
        self.bee = Bee()
        self.srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler(self.bee))
        threading.Thread(target=self.srv.serve_forever, daemon=True).start()
        self.tmp = tempfile.mkdtemp()
        self.dir = os.path.join(self.tmp, "run")
        os.makedirs(self.dir)
        self.mails = os.path.join(self.tmp, "mails")
        self.calls = os.path.join(self.tmp, "calls")
        with open(os.path.join(self.dir, "batch-head"), "w") as f:
            f.write(OLD + "\n")
        self.env = dict(os.environ, DIR=self.dir, BEE="http://127.0.0.1:%d" % self.srv.server_port,
                        MAIL_TO="owner@example.invalid",
                        MAIL_CMD="sh -c %s" % shlex.quote("cat >> %s; echo =====END >> %s" % (self.mails, self.mails)),
                        SYSTEMCTL="sh -c %s x" % shlex.quote('echo "$@" >> %s' % self.calls))

    def tearDown(self):
        self.srv.shutdown()
        self.srv.server_close()

    def run_script(self, name="head-roll.py", *args, ok=True):
        r = subprocess.run([sys.executable, os.path.join(HERE, name), *args], env=self.env,
                           capture_output=True, text=True, timeout=120)
        if ok:
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        return r

    def mail_list(self):
        try:
            with open(self.mails) as f:
                return [m for m in f.read().split("=====END\n") if m.strip()]
        except FileNotFoundError:
            return []

    def head(self, suffix=""):
        with open(os.path.join(self.dir, "batch-head" + suffix)) as f:
            return f.read().strip()

    def ledger_file(self):
        with open(os.path.join(self.dir, "head-roll", "ledger.json")) as f:
            return json.load(f)

    def ledger(self):
        with open(os.path.join(self.dir, "head-roll", "ledger.json")) as f:
            return json.load(f)["purchases"]


class HeadRoll(Base):
    def test_healthy_head_buys_nothing(self):
        self.bee.batch(OLD, fill=0.5, ttl_days=5)
        self.run_script()
        self.assertEqual(self.bee.bought, [])
        self.assertEqual(self.mail_list(), [])

    def test_full_head_buys_rotates_and_restarts(self):
        self.bee.batch(OLD, fill=0.75, ttl_days=5)
        self.run_script()
        self.assertEqual(len(self.bee.bought), 1)
        b = self.bee.bought[0]
        self.assertEqual((b["depth"], b["immutable"], b["label"]), (23, "true", "eth2swarm mainnet head #1"))
        self.assertEqual(b["amount"], PRICE * 9 * 86400 // 5)
        self.assertEqual(self.head(), NEW)
        self.assertEqual(self.head(".1"), OLD)
        with open(self.calls) as f:
            self.assertEqual(f.read().split(), ["try-restart", "e2s-mainnet-head", "is-active", "--quiet", "e2s-mainnet-head"])
        self.assertEqual([p["status"] for p in self.ledger()], ["installed"])
        mails = self.mail_list()
        self.assertEqual(len(mails), 1)
        self.assertIn("BOUGHT", mails[0])

    def test_short_ttl_and_unknown_head_buy(self):
        self.bee.batch(OLD, fill=0.1, ttl_days=1.9)
        self.run_script()
        self.assertEqual(len(self.bee.bought), 1)

    def write_ledger(self, ledger):
        os.makedirs(os.path.join(self.dir, "head-roll"), exist_ok=True)
        with open(os.path.join(self.dir, "head-roll", "ledger.json"), "w") as f:
            json.dump(ledger, f)

    def test_expired_head_buys_after_50_minutes(self):
        self.run_script()  # the node does not know OLD: noted, nothing bought yet
        self.assertEqual(self.bee.bought, [])
        self.run_script()
        self.assertEqual(self.bee.bought, [])
        led = self.ledger_file()
        led["missing"]["since"] -= 51 * 60
        self.write_ledger(led)
        self.run_script()
        self.assertEqual(self.head(), NEW)

    def test_missing_head_that_reappears_is_forgotten(self):
        self.run_script()
        self.bee.batch(OLD, fill=0.1)
        self.run_script()
        led = self.ledger_file()
        self.assertNotIn("missing", led)

    def test_failed_restart_is_retried(self):
        self.env["SYSTEMCTL"] = "false"
        self.bee.batch(OLD, fill=0.9)
        self.run_script()
        self.assertEqual(self.head(), NEW)
        self.assertEqual([p.get("restarted") for p in self.ledger()], [False])
        self.assertIn("ERROR", self.mail_list()[0])
        self.run_script()  # still failing: mailed once more (a key of its own), head still checked
        self.assertIn("still not restarted", self.mail_list()[1])
        self.env["SYSTEMCTL"] = "sh -c %s x" % shlex.quote('echo "$@" >> %s' % self.calls)
        self.run_script()
        self.assertEqual([p.get("restarted") for p in self.ledger()], [True])
        with open(self.calls) as f:
            self.assertEqual(f.read().split(), ["try-restart", "e2s-mainnet-head", "is-active", "--quiet", "e2s-mainnet-head"])
        self.assertEqual(len(self.bee.bought), 1)

    def test_unknown_purchase_found_later_is_used(self):
        self.write_ledger({"purchases": [{"n": 1, "label": "eth2swarm mainnet head #1", "batch": None,
                                          "depth": 23, "amount": "1", "cost": str(10**17),
                                          "at": int(time.time()) - 3600, "status": "unknown"}]})
        self.bee.batch(OLD, fill=0.1)
        self.bee.batch(NEW, fill=0, ttl_days=9, label="eth2swarm mainnet head #1")
        self.run_script()
        self.assertEqual(self.head(), NEW)
        self.assertEqual(self.head(".1"), OLD)
        self.assertEqual(self.bee.bought, [])

    def test_unknown_purchase_behind_a_refused_one_is_used(self):
        base = {"depth": 23, "amount": "1", "cost": str(10**17), "batch": None}
        self.write_ledger({"purchases": [
            dict(base, n=1, label="eth2swarm mainnet head #1", at=int(time.time()) - 3600, status="unknown"),
            dict(base, n=2, label="eth2swarm mainnet head #2", at=int(time.time()) - 60, status="refused")]})
        self.bee.batch(OLD, fill=0.1)
        self.bee.batch(NEW, fill=0, ttl_days=9, label="eth2swarm mainnet head #1")
        self.run_script()
        self.assertEqual(self.head(), NEW)

    def test_old_entry_killed_after_rewrite_is_not_kept_twice(self):
        # A `bought` entry without `replaces`, batch-head already rewritten.
        self.write_ledger({"purchases": [{"n": 1, "label": "eth2swarm mainnet head #1", "batch": NEW,
                                          "depth": 23, "amount": "1", "cost": str(10**17),
                                          "at": int(time.time()), "status": "bought"}]})
        with open(os.path.join(self.dir, "batch-head.1"), "w") as f:
            f.write("0x" + OLD.upper() + "\n")
        with open(os.path.join(self.dir, "batch-head"), "w") as f:
            f.write(NEW + "\n")
        self.bee.batch(NEW, fill=0, ttl_days=9)
        self.run_script()
        self.assertFalse(os.path.exists(os.path.join(self.dir, "batch-head.2")))
        self.assertEqual(self.head(), NEW)

    def test_crash_after_rotation_mails_the_old_batch(self):
        # Killed after batch-head was rewritten: the ledger still says bought.
        self.write_ledger({"purchases": [{"n": 1, "label": "eth2swarm mainnet head #1", "batch": NEW,
                                          "depth": 23, "amount": "1", "cost": str(10**17),
                                          "at": int(time.time()), "status": "bought",
                                          "replaces": OLD}]})
        with open(os.path.join(self.dir, "batch-head.1"), "w") as f:
            f.write(OLD + "\n")
        with open(os.path.join(self.dir, "batch-head"), "w") as f:
            f.write(NEW + "\n")
        self.bee.batch(NEW, fill=0, ttl_days=9)
        self.run_script()
        self.assertFalse(os.path.exists(os.path.join(self.dir, "batch-head.2")))
        self.assertIn("old batch %s is kept in batch-head.1" % OLD, self.mail_list()[0])

    def test_bad_batch_head_is_reported(self):
        with open(os.path.join(self.dir, "batch-head"), "w") as f:
            f.write("\n")
        r = self.run_script(ok=False)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("does not hold a batch ID", self.mail_list()[0])

    def test_gap_refuses_and_mails_once_a_day(self):
        self.bee.batch(OLD, fill=0.9, ttl_days=5)
        self.run_script()
        self.bee.batch(NEW, fill=0.9, ttl_days=5)
        self.run_script()
        self.run_script()
        self.assertEqual(len(self.bee.bought), 1)
        mails = self.mail_list()
        self.assertEqual(len(mails), 2, mails)
        self.assertIn("REFUSED", mails[1])
        self.assertIn("5 days", mails[1])

    def test_price_cap(self):
        self.bee.price = 40 * 10**16 // (155520 << 23) + 1
        self.bee.batch(OLD, fill=0.9)
        self.run_script()
        self.assertEqual(self.bee.bought, [])
        self.assertIn("more than the 40.0000 xBZZ", self.mail_list()[0])

    def test_wallet_floor(self):
        self.bee.bzz = 520 * 10**16
        self.bee.batch(OLD, fill=0.9)
        self.run_script()
        self.assertEqual(self.bee.bought, [])
        self.assertIn("500.0000 xBZZ", self.mail_list()[0])

    def test_month_cap(self):
        os.makedirs(os.path.join(self.dir, "head-roll"))
        now = int(time.time())
        old = [{"n": i, "label": "x #%d" % i, "batch": "cc" * 32, "depth": 23, "amount": "1",
                "cost": str(45 * 10**16), "at": now - 6 * 86400, "status": "installed"}
               for i in (1, 2, 3)]
        # The same calendar month (the test may run on the 1st to the 6th: then none counts).
        same = time.strftime("%Y-%m", time.gmtime(now - 6 * 86400)) == time.strftime("%Y-%m")
        with open(os.path.join(self.dir, "head-roll", "ledger.json"), "w") as f:
            json.dump({"purchases": old}, f)
        self.bee.batch(OLD, fill=0.9)
        self.run_script()
        if same:
            self.assertEqual(self.bee.bought, [])
            self.assertIn("a month", self.mail_list()[0])
        else:
            self.assertEqual(len(self.bee.bought), 1)

    def test_lost_answer_is_settled_by_label(self):
        self.bee.batch(OLD, fill=0.9)
        self.bee.buy_status = 500
        self.run_script()
        self.assertEqual([p["status"] for p in self.ledger()], ["pending"])
        self.assertEqual(self.head(), OLD)
        self.bee.buy_status = 201
        self.run_script()
        self.assertEqual(len(self.bee.bought), 1)  # never asked again
        self.assertEqual(self.head(), NEW)
        self.assertEqual([p["status"] for p in self.ledger()], ["installed"])

    def test_pending_not_found_becomes_unknown(self):
        os.makedirs(os.path.join(self.dir, "head-roll"), exist_ok=True)
        with open(os.path.join(self.dir, "head-roll", "ledger.json"), "w") as f:
            json.dump({"purchases": [{"n": 1, "label": "eth2swarm mainnet head #1", "batch": None,
                                      "depth": 23, "amount": "1", "cost": str(10**17),
                                      "at": int(time.time()) - 41 * 60, "status": "pending"}]}, f)
        self.bee.batch(OLD, fill=0.9)
        self.run_script()
        self.assertEqual([p["status"] for p in self.ledger()], ["unknown"])
        self.assertEqual(self.bee.bought, [])
        self.assertIn("not found", self.mail_list()[0])
        self.run_script()  # counted as spent: the 5-day gap holds
        self.assertEqual(self.bee.bought, [])

    def test_node_refusal_spends_nothing(self):
        self.bee.batch(OLD, fill=0.9)
        self.bee.buy_status = 402
        self.run_script()
        self.assertEqual([p["status"] for p in self.ledger()], ["refused"])
        self.bee.buy_status = 201
        self.run_script()  # a refused purchase holds nothing back
        self.assertEqual(self.head(), NEW)

    def test_rotation_keeps_earlier_files(self):
        with open(os.path.join(self.dir, "batch-head.1"), "w") as f:
            f.write("dd" * 32 + "\n")
        self.bee.batch(OLD, fill=0.9)
        self.run_script()
        self.assertEqual((self.head(".1"), self.head(".2"), self.head()), ("dd" * 32, OLD, NEW))

    def test_other_chain_buys_nothing(self):
        self.bee.chain = 1337
        self.bee.batch(OLD, fill=0.9)
        self.run_script()
        self.assertEqual(self.bee.bought, [])
        self.assertIn("not 100", self.mail_list()[0])


class Alerts(Base):
    def setUp(self):
        super().setUp()
        os.makedirs(os.path.join(self.dir, "alerts"))
        self.today_sent()

    def today_sent(self, day=None):
        import datetime
        import zoneinfo
        berlin = datetime.datetime.now(zoneinfo.ZoneInfo("Europe/Berlin"))
        with open(os.path.join(self.dir, "alerts", "summary-day"), "w") as f:
            f.write((day or berlin.strftime("%F")) + "\n")
        return berlin

    def test_summary_once_a_day_from_8_berlin(self):
        berlin = self.today_sent("2000-01-01")
        self.bee.batch(OLD, fill=0.5, ttl_days=4, label="head")
        self.run_script("batch-alert.py")
        self.run_script("batch-alert.py")
        sent = [m for m in self.mail_list() if "daily summary" in m]
        self.assertEqual(len(sent), 1 if berlin.hour >= 8 else 0)

    def test_no_mail_to_is_quiet(self):
        del self.env["MAIL_TO"]
        self.bee.batch(OLD, fill=0.95, ttl_days=1)
        self.run_script("batch-alert.py")
        self.assertEqual(self.mail_list(), [])

    def test_alert_once_a_day(self):
        self.bee.batch(OLD, fill=0.95, ttl_days=10, label="head")
        self.bee.batch(NEW, fill=0.1, ttl_days=2.5, label="tx1")
        self.bee.batch("ee" * 32, fill=0.1, ttl_days=20, label="lc1")
        with open(os.path.join(self.dir, "batch-tx1"), "w") as f:
            f.write("ff" * 32)
        self.run_script("batch-alert.py")
        self.run_script("batch-alert.py")
        mails = self.mail_list()
        self.assertEqual(len(mails), 1)
        self.assertIn("3 batches need attention", mails[0])
        self.assertIn("95% full", mails[0])
        self.assertIn("2.50 days", mails[0])
        self.assertIn("batch-tx1 names ffffffff", mails[0])
        self.assertNotIn("eeeeeeee", mails[0])
        self.assertTrue(os.path.isdir(os.path.join(self.dir, "alerts")))

    def test_expired_replaced_batch_is_no_alert(self):
        self.bee.batch(OLD, fill=0.1, ttl_days=10)
        with open(os.path.join(self.dir, "batch-head.1"), "w") as f:
            f.write("ff" * 32)
        self.run_script("batch-alert.py")
        self.assertEqual(self.mail_list(), [])

    def test_summary(self):
        self.bee.batch(OLD, fill=0.5, ttl_days=4, label="head")
        self.run_script("batch-alert.py", "--summary")
        m = self.mail_list()[0]
        self.assertIn("daily summary: 1 batches, 0 need attention", m)
        self.assertIn("head", m)
        self.assertIn("1000.0000 xBZZ", m)


if __name__ == "__main__":
    unittest.main()
