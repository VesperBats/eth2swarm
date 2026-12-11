#!/usr/bin/env python3
# Usage: beacon-proxy.py PORT BEACON LODESTAR BLOCKS_BEACON (scripts/mainnet-week.sh proxy).
# Beacon proxy (also carries mainnet lc1's historical_summaries): Lodestar's historical_summaries route from
# the public node and beacon blocks by slot number from BLOCKS_BEACON, everything else from the local beacon node. Routes to a
# node other than the local one retry 429 and 5xx; for blocks, a 404, an answer that is not SSZ after all
# retries, or exhausted retries fall back to the local node.
import http.server, socketserver, sys, time, urllib.error, urllib.request
port, local, lodestar, blocks = int(sys.argv[1]), sys.argv[2], sys.argv[3], sys.argv[4]
class H(http.server.BaseHTTPRequestHandler):
    def get(self, base, hdrs):
        try:
            r = urllib.request.urlopen(urllib.request.Request(base + self.path, headers=hdrs), timeout=180)
            return r.status, r.read(), r.headers
        except urllib.error.HTTPError as e:
            return e.code, e.read(), e.headers
        except Exception as e:  # transport failure
            return 502, str(e).encode(), {}
    def handle_one_request(self):
        try:
            super().handle_one_request()
        except (BrokenPipeError, ConnectionResetError):  # the client gave up
            pass
    def do_GET(self):
        if self.path.startswith("/eth/v1/lodestar/"):
            base = lodestar
        elif self.path.startswith("/eth/v2/beacon/blocks/") and self.path[22:].isdigit():
            base = blocks
        else:
            base = local
        hdrs = {k: v for k, v in self.headers.items() if k.lower() == "accept"}
        for wait in (0, 1, 2, 5, 10, 20, 30, 60):
            time.sleep(wait)
            code, body, rh = self.get(base, hdrs)
            if base == local:
                break
            # Some of a public node's backends answer a block in JSON whatever Accept says.
            ssz = base != blocks or code != 200 or (rh.get("content-type") or "").startswith("application/octet-stream")
            if code == 404 and base == blocks:  # a missed slot, or a backend that pruned it:
                code, body, rh = self.get(local, hdrs)  # the local node decides
                break
            if code != 429 and code < 500 and ssz:
                break
        else:
            if base == blocks and blocks != local:  # the local node
                code, body, rh = self.get(local, hdrs)
        self.send_response(code)
        for k in ("content-type", "eth-consensus-version"):
            if rh.get(k):
                self.send_header(k, rh.get(k))
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def log_message(self, *a):
        pass
class S(socketserver.ThreadingMixIn, http.server.HTTPServer):
    daemon_threads = True
S(("127.0.0.1", port), H).serve_forever()
