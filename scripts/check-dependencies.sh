#!/bin/bash
set -u

root=$(git rev-parse --show-toplevel) || exit 2
cd "$root" || exit 2
command -v jq >/dev/null || { echo "check-dependencies: jq not found" >&2; exit 2; }
metadata=$(cargo metadata --quiet --format-version 1 --no-deps) || exit 2
allowed=$(grep -vE '^\s*(#|$)' scripts/allowed-crates.txt | awk '{print $1 " " $2}')
used=$(printf '%s' "$metadata" | jq -r '.packages[].dependencies[] | "\(.kind // "normal") \(.name)"' | sort -u) || exit 2

violations=$(printf '%s\n' "$used" | while read -r kind name; do
	[ -n "$name" ] || continue
	printf '%s\n' "$allowed" | grep -qxF "$kind $name" || echo "- $kind dependency $name is not in scripts/allowed-crates.txt"
done)
if [ -n "$violations" ]; then
	echo "dependencies not allowed (adding one is a decision for a human):" >&2
	printf '%s\n' "$violations" >&2
	exit 1
fi
