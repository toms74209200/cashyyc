#!/bin/bash
set -u

emojis=' :sparkles: :bug: :recycle: :art: :white_check_mark: :memo: :hammer: :construction_worker: :rotating_light: :see_no_evil: :wrench: :heavy_plus_sign: :heavy_minus_sign: :arrow_up: :fire: :truck: :zap: :pencil2: :rewind: '
verbs=' Add Change Update Bump Fix Remove Rename Move Refactor Clean Replace Apply Revert '

base=$(git merge-base HEAD origin/master 2>/dev/null || git merge-base HEAD master) || exit 2
commits=$(git rev-list --reverse "$base..HEAD") || exit 2

result=0
violate() {
	echo "$1: $2" >&2
	result=1
}

for commit in $commits; do
	subject=$(git log -1 --format=%s "$commit") || exit 2
	name=$(git log -1 --format='%h "%s"' "$commit") || exit 2
	parents=$(git log -1 --format=%P "$commit") || exit 2
	if [ "$(wc -w <<<"$parents")" -gt 1 ]; then
		violate "$name" "a merge commit; a branch is ordinary commits on master"
		continue
	fi
	if [[ $subject =~ ^(:[a-z0-9_]+:)\ ([^\ ]+)\ .+ ]]; then
		[[ $emojis == *" ${BASH_REMATCH[1]} "* ]] || violate "$name" "gitmoji ${BASH_REMATCH[1]} is not one of$emojis"
		[[ $verbs == *" ${BASH_REMATCH[2]} "* ]] || violate "$name" "the verb ${BASH_REMATCH[2]} is not one of$verbs"
	else
		violate "$name" "the subject is not \":<gitmoji>: <Verb> <what>\""
	fi
	[ "${#subject}" -le 72 ] || violate "$name" "the subject is longer than 72 characters"
done
exit $result
