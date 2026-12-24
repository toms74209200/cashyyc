#!/bin/bash
set -u

branch=$(git symbolic-ref --quiet --short HEAD) || exit 0
[ "$branch" = master ] || exit 0
echo "edits on master are prohibited; create a branch first with git switch -c <name>" >&2
exit 1
