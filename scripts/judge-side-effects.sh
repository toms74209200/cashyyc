#!/bin/bash
set -u

[ $# -eq 1 ] || { echo "usage: judge-side-effects.sh <traces>" >&2; exit 2; }
root=$(git rev-parse --show-toplevel) || exit 2
traces=("$1"/*.trace)
[ -e "${traces[0]}" ] || { echo "judge-side-effects: no traces in $1; run scripts/test-small.sh" >&2; exit 2; }

found=$(awk -v target="${CARGO_TARGET_DIR:-$root/target}/" '
function allowed(path, call) {
	if (path == "" || index(path, target) == 1) return 1
	if (call ~ /^mkdir(at)?$/ && index(target, path) == 1) return 1
	if (path == "/dev/urandom" || path ~ /\/\.?terminfo(\/|$)/) return 1
	if (path == "/etc/ld.so.cache" || path == "/etc/ld.so.preload" || path ~ /^\/(usr\/)?lib(64|32|x32)?\//) return 1
	if (path ~ /\/toolchains\/[^\/]+\/lib\//) return 1
	if (index(path, "/proc/self/") == 1 || index(path, "/sys/fs/cgroup/") == 1 || index(path, "/sys/devices/system/cpu/") == 1 || path == "/proc/sys/vm/overcommit_memory") return 1
	return 0
}
FNR == 1 { started = 0 }
{
	line = $0
	sub(/^[0-9]+ +/, "", line)
	call = line
	sub(/\(.*/, "", call)
}
call == "execve" && !started { started = 1; next }
call ~ /^(execve|execveat|fork|vfork)$/ || (call ~ /^clone3?$/ && line !~ /CLONE_THREAD/) { print line; next }
call ~ /^(socket|socketpair|connect|bind|listen|accept|accept4|sendto|recvfrom|sendmsg|recvmsg|sendmmsg|recvmmsg|shutdown|getsockopt|setsockopt|getsockname|getpeername)$/ { print line; next }
{
	rest = line
	while (match(rest, /"[^"]*"/)) {
		path = substr(rest, RSTART + 1, RLENGTH - 2)
		rest = substr(rest, RSTART + RLENGTH)
		if (!allowed(path, call)) { print line; break }
	}
}' "${traces[@]}") || exit 2

if [ -n "$found" ]; then
	echo "small tests reached the file system, the network or other processes:" >&2
	printf '%s\n' "$found" | sort | uniq -c | sort -rn | head -50 >&2
	exit 1
fi
