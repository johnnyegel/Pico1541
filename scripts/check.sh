#!/bin/sh
# Single fail-fast verification runner for all Pico1541 host checks.
#   sh scripts/check.sh [--mutate]
# No pipes hide exit codes: set -euo pipefail aborts on the first failure.
set -euo pipefail
cd "$(dirname "$0")/.."

echo "== cargo test =="
cargo test

echo "== Klaus Dormann 6502 functional test =="
cargo test --package racc6502v4 --test functional -- --ignored --nocapture

echo "== sound negative control =="
cargo test --package pico1541-common --test sound_tests >/dev/null
if cargo test --package pico1541-common --test sound_tests --features negative_control_no_sound >/dev/null 2>&1; then
    echo "FAIL: sound tests passed with stepper knock / motor output disabled" >&2
    exit 1
fi
echo "ok: sound tests fail when stepper knock / motor output is disabled"

echo "== real-FAT32 host twin =="
sh scripts/fwtwin.sh

echo "== RP2350 release firmware build =="
cargo build --package pico1541-rp2350 --target thumbv8m.main-none-eabihf --release

for arg in "$@"; do
    if [ "$arg" = "--mutate" ]; then
        echo "== mutation testing =="
        sh scripts/mutate.sh
    fi
done

echo "ALL HOST CHECKS PASS"
