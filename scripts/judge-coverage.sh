#!/bin/bash
set -u

threshold=95
[ $# -eq 1 ] || { echo "usage: judge-coverage.sh <lcov>" >&2; exit 2; }
root=$(git rev-parse --show-toplevel) || exit 2
[ -r "$1" ] || { echo "judge-coverage: cannot read $1" >&2; exit 2; }
[ -r "$root/scripts/coverage_ignore.txt" ] || { echo "judge-coverage: cannot read scripts/coverage_ignore.txt" >&2; exit 2; }

awk -v root="$root/" -v threshold="$threshold" -v list="$root/scripts/coverage_ignore.txt" '
BEGIN {
	while ((getline line < list) > 0)
		if (line !~ /^[[:space:]]*(#|$)/) excluded["src/" line ".rs"] = 1
}
/^SF:/ {
	file = substr($0, 4)
	if (index(file, root) == 1) file = substr(file, length(root) + 1)
	skip = (file in excluded) || file !~ /^src\//
	next
}
/^DA:/ && !skip {
	split(substr($0, 4), f, ",")
	total[file]++
	if (f[2] > 0) hit[file]++
}
END {
	for (file in total) {
		all += total[file]
		covered += hit[file]
		if (hit[file] < total[file]) printf "%s: %d/%d lines\n", file, hit[file], total[file]
	}
	if (all == 0) { print "judge-coverage: no lines in the report"; exit 2 }
	pct = 100 * covered / all
	printf "small-test coverage of pure code: %.2f%% (%d/%d lines, threshold %d%%)\n", pct, covered, all, threshold
	exit (pct < threshold) ? 1 : 0
}' "$1"
