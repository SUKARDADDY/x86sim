#!/bin/bash
# The places in Apple's code that x86sim replaces or steps into (patch_found in linux/arm64jit), and whether each runtime has them:
# a table with a column per runtime. Exit 1 if one is missing. Run it when a new runtime comes out.
# Usage: tests/arm64/patches.sh [RuntimeRoot...]   default: every arm64 runtime of this installation. A process per runtime, no phone.
X86SIM_ROOT=${X86SIM_ROOT:-$(cd "$(dirname "$0")/../.." && pwd)}; export X86SIM_ROOT; here=$(cd "$(dirname "$0")" && pwd)
[ $# -gt 0 ] || set -- "$X86SIM_ROOT"/runtimes/*-arm64/RuntimeRoot
for r in "$@"; do
	n=$(basename "$(dirname "$r")"); n=${n%-arm64}
	case $n in tvos*) bin=icstress-tvos.sim ;; watchos*) bin=icstress-watchos.sim ;; xros* | visionos*) bin=icstress-xros.sim ;; *) bin=hello.sim ;; esac
	echo "runtime $n"
	# its own container: the environment of one that runs already would win
	X86SIM_A64_PATCHES=1 A64_RUNTIME=$(realpath "$r") A64_DPREFIX=${X86SIM_SCRATCH:-/tmp}/patches-$$-$n "$here/run.sh" "$here/$bin" 2>&1 < /dev/null
done | awk '
	/^runtime / { col[++n] = $2; next }
	match($0, /arm64host: patch .*: (not )?found/) { s = substr($0, RSTART + 17, RLENGTH - 17); ok = s !~ /not found$/; sub(/: (not )?found$/, "", s)
		if (!(s in row)) { row[s] = ++m; name[m] = s } v[s, n] = ok ? "yes" : "MISSING"; bad += !ok; seen[n]++ }
	END { printf "%-40s", ""; for (c = 1; c <= n; c++) printf " %-18s", col[c]; print ""
		for (i = 1; i <= m; i++) { printf "%-40s", name[i]; for (c = 1; c <= n; c++) printf " %-18s", ((name[i], c) in v) ? v[name[i], c] : "-"; print "" }
		for (c = 1; c <= n; c++) if (!seen[c]) { print col[c] ": nothing reported (the process did not start)"; bad++ }
		print bad ? bad " missing" : "all found"; exit bad > 0 }'
