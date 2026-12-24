#!/bin/bash
set -u

root=$(git rev-parse --show-toplevel) || exit 2
cd "$root" || exit 2
cargo llvm-cov --version >/dev/null 2>&1 || { echo "test-small: cargo-llvm-cov not found; run scripts/setup-tools.sh" >&2; exit 2; }
strace -qq -o /dev/null true || { echo "test-small: strace cannot trace processes here" >&2; exit 2; }
host=$(rustc -vV | sed -n 's/^host: //p') || exit 2
runner="CARGO_TARGET_$(printf '%s' "$host" | tr 'a-z-' 'A-Z_')_RUNNER"

mkdir -p out || exit 2
exec 9>out/small.lock || exit 2
flock 9 || exit 2
rm -rf out/small.lcov out/traces
mkdir -p out/traces || exit 2
cargo llvm-cov clean --profraw-only || exit 2
env "$runner=$root/scripts/trace-exec.sh" TRACE_DIR="$root/out/traces" \
	cargo llvm-cov --quiet --no-clean --lib --lcov --output-path out/small.lcov || exit 1
