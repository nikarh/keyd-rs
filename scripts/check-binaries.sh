#!/usr/bin/env bash
# Checks release binaries without running them, so that it works for an architecture the machine can't run.
# gnu: they need no glibc newer than 2.28 and no library but glibc's own (the glibc image carries only those, see
# Dockerfile.ci; a -sys crate that found a system library with pkg-config would show here). musl: they are static.
# Both: they carry the list of crates they are built from (cargo-auditable's .dep-v0 section).
#
#   scripts/check-binaries.sh <gnu|musl> <binary>...
set -euo pipefail

if [[ $# -lt 2 ]]; then
  echo "usage: $0 <gnu|musl> <binary>..." >&2
  exit 2
fi
libc=$1
shift
case "${libc}" in gnu | musl) ;; *) echo "unknown C library: ${libc}" >&2 && exit 2 ;; esac
glibc=2.28
export LC_ALL=C

failed=
fail() {
  echo "$1: $2" >&2
  failed=1
}
needed() { readelf -dW "$1" | sed -n 's/.*(NEEDED).*\[\(.*\)\]$/\1/p'; }

for binary in "$@"; do
  grep -q ' \.dep-v0 ' < <(readelf -SW "${binary}") || fail "${binary}" "has no dependency list (not built with cargo auditable)"
  if [[ ${libc} == musl ]]; then
    if [[ -n $(needed "${binary}") ]] || grep -q 'program interpreter' < <(readelf -lW "${binary}"); then
      fail "${binary}" "not static"
    fi
    continue
  fi
  grep -qx 'libc.so.6' < <(needed "${binary}") || fail "${binary}" "not linked against glibc"
  while IFS= read -r library; do
    case "${library}" in
      libc.so.6 | libm.so.6 | libpthread.so.0 | libdl.so.2 | librt.so.1 | ld-linux-*) ;;
      *) fail "${binary}" "needs ${library}, which is not glibc's" ;;
    esac
  done < <(needed "${binary}")
  newest=$(readelf -VW "${binary}" | grep -o 'GLIBC_[0-9.]*' | sed 's/GLIBC_//' | sort -uV | tail -1)
  [[ $(printf '%s\n' "${newest}" "${glibc}" | sort -V | tail -1) == "${glibc}" ]] \
    || fail "${binary}" "needs glibc ${newest}, newer than ${glibc}"
done
[[ -z ${failed} ]] || exit 1
echo "ok: $*"
