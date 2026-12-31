#!/usr/bin/env python3
"""Static server for the page-load corpus.

HTTP/1.1 with keep-alive, a deep accept backlog (Python's default of 5 drops
connections when the engine opens a dozen at once, and the kernel's one-second SYN
retry then shows up as a fake one-second network stall), no Nagle delay, and an optional delay per
response to model a mobile network's round trip.

Usage: serve.py PORT DIR [--latency-ms N]
"""

import http.server
import socket
import socketserver
import sys
import time

port = int(sys.argv[1])
root = sys.argv[2]
latency = 0.0
if "--latency-ms" in sys.argv:
    latency = float(sys.argv[sys.argv.index("--latency-ms") + 1]) / 1000.0


class Handler(http.server.SimpleHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def __init__(self, *a, **kw):
        super().__init__(*a, directory=root, **kw)

    def setup(self):
        super().setup()
        # Real servers send without Nagle's delay; without this the body waits for the
        # client's delayed ACK of the headers (about 40 ms per reused connection).
        self.connection.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)

    def end_headers(self):
        self.send_header("Cache-Control", "no-store")
        super().end_headers()

    def send_head(self):
        if latency:
            time.sleep(latency)
        return super().send_head()

    def log_message(self, *args):
        pass


class Server(socketserver.ThreadingMixIn, http.server.HTTPServer):
    daemon_threads = True
    allow_reuse_address = True
    request_queue_size = 256


Server(("127.0.0.1", port), Handler).serve_forever()
