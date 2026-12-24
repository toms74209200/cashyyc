#!/bin/bash
set -u

root=$(git rev-parse --show-toplevel) || exit 2
command -v uv >/dev/null || { echo "test-acceptance: uv not found; run scripts/setup-tools.sh" >&2; exit 2; }
docker info >/dev/null 2>&1 || { echo "test-acceptance: docker is not available" >&2; exit 2; }
cd "$root" || exit 2
cargo build --quiet --bin cyyc || exit 1
cd tests/acceptance || exit 2
uv sync --quiet || exit 2
uv run pytest -vv
case $? in
0) exit 0 ;;
1) exit 1 ;;
*) exit 2 ;;
esac
