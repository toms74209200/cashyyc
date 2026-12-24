#!/bin/bash
set -u

[ $# -ge 1 ] && [ $# -le 2 ] || { echo "usage: check-sg.sh <rule-id> [<limit>]" >&2; exit 2; }
limit=${2:-0}
root=$(git rev-parse --show-toplevel) || exit 2
cd "$root" || exit 2
[ -r "sg/rules/$1.yml" ] || { echo "check-sg: no rule sg/rules/$1.yml" >&2; exit 2; }

report=$(scripts/ast-grep.sh scan --rule "sg/rules/$1.yml" --json=compact src 2>/dev/null)
[ $? -le 1 ] || { echo "check-sg: ast-grep failed" >&2; exit 2; }
count=$(printf '%s' "$report" | jq length) || exit 2
[ -n "$count" ] || { echo "check-sg: ast-grep printed no report" >&2; exit 2; }
[ "$count" -gt "$limit" ] || exit 0

echo "$1: $count violations, at most $limit allowed" >&2
if [ "$limit" -eq 0 ]; then
	printf '%s' "$report" | jq -r '.[] | "\(.file):\(.range.start.line + 1): \(.text | split("\n")[0])"' >&2
else
	base=$(git merge-base HEAD origin/master 2>/dev/null || git merge-base HEAD master) || exit 2
	added=$(git diff "$base" -- src | grep '^+')
	printf '%s' "$report" | jq -r '.[] | "\(.file):\(.range.start.line + 1): \(.text | split("\n")[0])"' | while IFS= read -r line; do
		grep -qF -- "${line#*: }" <<<"$added" && printf '%s\n' "$line"
	done >&2
fi
printf '%s' "$report" | jq -r '.[0].message' >&2
exit 1
