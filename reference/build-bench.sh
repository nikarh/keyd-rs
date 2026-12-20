#!/bin/sh
# Builds reference/bench.c against keyd's sources (see fetch.sh) into target/reference/bench, optimized as keyd's
# Makefile builds keyd (-O3).
set -eu
here=$(cd "$(dirname "$0")" && pwd)
src=$("$here/fetch.sh")/src
out=$here/../target/reference/bench

# One build at a time (tests run side by side), and the binary is renamed into place, so nothing runs it half
# written. A lock of its own: fetch.sh, which this runs, takes another.
mkdir -p "$(dirname "$out")"
exec 9>"$out.lock"
flock 9

if [ "$out" -nt "$here/bench.c" ] && [ "$out" -nt "$here/build-bench.sh" ]; then
    echo "$out"
    exit 0
fi

cc -O3 -D_DEFAULT_SOURCE -D_GNU_SOURCE \
    -DVERSION='"reference"' -DSOCKET_PATH='"/nonexistent"' -DCONFIG_DIR='"/nonexistent"' \
    -DDATA_DIR='"/nonexistent-keyd-data"' -Dfork=bench_fork -Dusleep=bench_usleep \
    -iquote "$src" -o "$out.tmp" "$here/bench.c" \
    "$src/config.c" "$src/device.c" "$src/dbg.c" "$src/ini.c" "$src/keyboard.c" "$src/keys.c" "$src/log.c" "$src/macro.c" "$src/string.c" \
    "$src/unicode.c"
mv "$out.tmp" "$out"

echo "$out"
