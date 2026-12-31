#!/usr/bin/env bash
# Page-load benchmark: builds the corpus (if missing), serves it on 127.0.0.1 and runs
# the pageload_bench example (release) over it.
#   bench/pageload/run.sh [--runs N] [--json FILE] [page ...]
# PAGELOAD_LATENCY_MS=50 adds a delay per response, like a mobile network's round trip.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
repo="$(cd "$here/../.." && pwd)"
[ -d "$here/corpus" ] || python3 "$here/make_corpus.py"
port="${PAGELOAD_PORT:-8765}"
python3 "$here/serve.py" "$port" "$here/corpus" --latency-ms "${PAGELOAD_LATENCY_MS:-0}" >/dev/null 2>&1 &
server=$!
trap 'kill $server 2>/dev/null' EXIT
cd "$repo"
cargo build -q --release -p nirvana_android --example pageload_bench
for _ in $(seq 50); do
  curl -s --noproxy 127.0.0.1 -o /dev/null "http://127.0.0.1:$port/news/index.html" && break
  sleep 0.1
done
target/release/examples/pageload_bench "http://127.0.0.1:$port" "$@"
