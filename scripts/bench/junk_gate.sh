#!/bin/sh
# Performance gate for the junk scan (release build, tight budget). Fails if a 30,000-file
# cache tree takes longer than the budget. Override with FP_JUNK_BUDGET_MS.
cd "$(dirname "$0")/../.." || exit 2
cargo test --release -p fp-fs --test junk_perf -- --nocapture 2>&1 | tee /tmp/junk_gate.out | grep -E "junk scan:|test result|FAILED|panicked"
grep -q "test result: ok" /tmp/junk_gate.out
