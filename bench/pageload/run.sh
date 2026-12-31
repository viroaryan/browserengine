#!/usr/bin/env bash
# Page-load benchmark: builds the corpus (if missing) and runs the pageload_bench example
# (release), which serves the corpus on 127.0.0.1 itself.
#   bench/pageload/run.sh [--runs N] [--warm|--warm-up] [--json FILE] [page ...]
# PAGELOAD_LATENCY_MS=50 adds a delay per response, like a mobile network's round trip.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
repo="$(cd "$here/../.." && pwd)"
[ -d "$here/corpus" ] || python3 "$here/make_corpus.py"
cd "$repo"
cargo build -q --release -p nirvana_android --example pageload_bench
target/release/examples/pageload_bench --serve "$here/corpus" --latency-ms "${PAGELOAD_LATENCY_MS:-0}" "$@"
