#!/bin/sh
# Builds reference/bench.c against keyd's sources (see fetch.sh) into target/reference/bench, optimized as keyd's
# Makefile builds keyd (-O3).
set -eu
here=$(cd "$(dirname "$0")" && pwd)
src=$("$here/fetch.sh")/src
out=$here/../target/reference/bench

if [ "$out" -nt "$here/bench.c" ] && [ "$out" -nt "$here/build-bench.sh" ]; then
    echo "$out"
    exit 0
fi

cc -O3 -D_DEFAULT_SOURCE -D_GNU_SOURCE \
    -DVERSION='"reference"' -DSOCKET_PATH='"/nonexistent"' -DCONFIG_DIR='"/nonexistent"' \
    -DDATA_DIR='"/nonexistent-keyd-data"' -Dfork=bench_fork -Dusleep=bench_usleep \
    -iquote "$src" -o "$out" "$here/bench.c" \
    "$src/config.c" "$src/device.c" "$src/dbg.c" "$src/ini.c" "$src/keyboard.c" "$src/keys.c" "$src/log.c" "$src/macro.c" "$src/string.c" \
    "$src/unicode.c"

echo "$out"
