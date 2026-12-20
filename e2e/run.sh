#!/bin/sh
# Runs the end-to-end tests (tests/e2e.rs) as root in throwaway VMs: virtme-ng boots the host's kernel over a
# read-only view of the host's files, with /etc, /tmp and /run writable in memory only, and the VM is gone when
# its test ends. Nothing privileged runs on the host.
#
# Each test gets its own VM (a VM boots in about a second), and they run side by side: the tests start daemons
# that share a socket path and device names, so in one VM they would have to take turns.
#
# Usage: e2e/run.sh [substring of test names]
# Environment: E2E_KEYD_RS, the keyd-rs binary to test (default: a release build, made here; mise run e2e:musl
# tests the static musl build); E2E_KERNEL, a kernel for vng --run (default: the host's); E2E_TIMEOUT, seconds
# per test (120);
# E2E_JOBS, how many VMs at once (half the CPUs: the comparisons play timeouts of tens of milliseconds, which an
# overloaded host would stretch differently for each daemon).
set -eu
cd "$(dirname "$0")/.."

if [ -n "${E2E_KEYD_RS:-}" ]; then
    keyd_rs=$(realpath "$E2E_KEYD_RS")
else
    cargo build --release --locked --quiet
    keyd_rs=$PWD/target/release/keyd
fi
keyd_c=$(reference/build-keyd.sh)
# The test's own artifact: cargo also reports the keyd binary that integration tests get built with.
test_bin=$(cargo test --release --locked --quiet --test e2e --no-run --message-format=json 2>/dev/null |
    grep '"target":{"kind":\["test"\],"crate_types":\["bin"\],"name":"e2e"' |
    sed -n 's/.*"executable":"\([^"]*\)".*/\1/p')
[ "$(printf '%s\n' "$test_bin" | wc -l)" = 1 ] && [ -x "$test_bin" ] || {
    echo "e2e: no test binary" >&2
    exit 1
}

# Listing runs nothing.
tests=$("$test_bin" --list --format terse 2>/dev/null | sed -n "s/: test\$//p" | grep -F -- "${1:-}" || true)
[ -n "$tests" ] || {
    echo "e2e: no test matches '${1:-}'" >&2
    exit 1
}

# Logs and reports come back through a directory shared writable with the guests.
out=$PWD/target/e2e
rm -rf "$out"
mkdir -p "$out"

guest_script=$out/guest.sh
cat >"$guest_script" <<GUEST
# /etc and /run are writable here in memory only: the tests' /etc/keyd never reaches the host's. No init runs,
# so no keyd service of the host starts either.
modprobe uinput || exit 1
mkdir -p /run/e2e
cd /run/e2e
export KEYD_E2E=1 KEYD_RS_BIN='$keyd_rs' KEYD_C_BIN='$keyd_c' KEYD_E2E_OUT='$out'
# A test that hangs fails in time instead of holding its VM.
timeout -k 5 ${E2E_TIMEOUT:-120} '$test_bin' --include-ignored --exact "\$1" >'$out'/"\$1".log 2>&1
status=\$?
grep -q '^test result: ok\. 1 passed' '$out'/"\$1".log || status=1
echo \$status >'$out'/"\$1".status
GUEST

jobs=${E2E_JOBS:-$(($(nproc) / 2))}
[ "$jobs" -ge 1 ] || jobs=1
export E2E_KERNEL guest_script out
E2E_KERNEL=${E2E_KERNEL:-}
# One test name per line (they have no spaces); the script is single-quoted for the sh it runs in.
# shellcheck disable=SC2016,SC2086
printf '%s\n' $tests | xargs -P "$jobs" -I '{}' sh -c '
    vng --run $E2E_KERNEL --user root --cpus 2 --memory 512M --rwdir "$out" \
        -e "sh '"'"'$guest_script'"'"' {}" >"$out/{}.vm.log" 2>&1 </dev/null
' || true

failed=0
for t in $tests; do
    if [ "$(cat "$out/$t.status" 2>/dev/null)" = 0 ]; then
        echo "ok      $t"
    else
        echo "FAILED  $t"
        failed=$((failed + 1))
        # The test's own log, or the VM's when the test never ran.
        sed 's/^/    /' "$out/$t.log" 2>/dev/null || sed 's/^/    /' "$out/$t.vm.log"
    fi
done
for r in "$out"/*.report; do
    [ -f "$r" ] && cat "$r"
done
[ "$failed" = 0 ]
