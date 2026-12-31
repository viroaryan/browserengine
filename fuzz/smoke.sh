#!/usr/bin/env bash
# Short fuzz run of every target, for CI: any crash, hang (10 s), or memory blow-up
# (2 GB) fails the job and leaves the input in fuzz/artifacts/<target>/.
# Usage: fuzz/smoke.sh [seconds per target, default 20]
set -euo pipefail
cd "$(dirname "$0")"
SECS="${1:-20}"
cargo +nightly fuzz build -O
status=0
for target in $(cargo +nightly fuzz list); do
    echo "==> ${target} (${SECS}s)"
    # js_eval and dom_script run whole scripts under the sanitizer; see
    # fuzz_targets/js_eval.rs.
    limit=10
    case "${target}" in js_eval | dom_script) limit=60 ;; esac
    # JS targets get a word list of real API names (fuzz/dicts/js_dom.dict).
    dict=()
    case "${target}" in js_* | dom_script) dict=(-dict=dicts/js_dom.dict) ;; esac
    mkdir -p "corpus/${target}"
    if ! cargo +nightly fuzz run -O "${target}" -- \
        -max_total_time="${SECS}" -timeout="${limit}" -rss_limit_mb=2048 -max_len=65536 "${dict[@]}" \
        -print_final_stats=1 2>&1 | tail -n 25; then
        echo "::error::fuzz target ${target} failed (see fuzz/artifacts/${target}/)"
        status=1
    fi
done
exit "${status}"
