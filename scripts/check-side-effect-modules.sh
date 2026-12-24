#!/bin/bash
set -u

root=$(git rev-parse --show-toplevel) || exit 2
cd "$root" || exit 2
[ -r scripts/coverage_ignore.txt ] || { echo "check-side-effect-modules: cannot read scripts/coverage_ignore.txt" >&2; exit 2; }
allowed=$(grep -Ev '^\s*(#|$)' scripts/coverage_ignore.txt | sed 's#^#src/#; s#$#.rs#')

found=$(find src -name '*.rs' ! -path src/main.rs | sort | while IFS= read -r file; do
	printf '%s\n' "$allowed" | grep -qxF "$file" && continue
	awk -v file="$file" '
	/^[[:space:]]*#\[cfg\(test\)\]/ { exit }
	/std::(fs|net|process)|Command::new|File::(open|create)|OpenOptions|env::(var|vars|args|current_dir|temp_dir|set_var)|SystemTime|Instant::now|io::(stdin|stdout|stderr)|(^|[^a-z_])e?print(ln)?!|thread::(sleep|spawn)/ {
		printf "%s:%d: %s\n", file, FNR, $0
	}' "$file"
done)

if [ -n "$found" ]; then
	echo "side effects outside the modules listed in scripts/coverage_ignore.txt:" >&2
	printf '%s\n' "$found" >&2
	exit 1
fi
