#!/bin/sh
# Builds reference/harness.c against keyd's sources (see fetch.sh) into target/reference/harness, with
# AddressSanitizer and UBSan so that a case where keyd's own code misbehaves is never taken as the expected result.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
src=$("$here/fetch.sh")/src
out=$here/../target/reference/harness

if [ "$out" -nt "$here/harness.c" ] && [ "$out" -nt "$here/build-harness.sh" ]; then
    echo "$out"
    exit 0
fi

# shellcheck disable=SC2086
cc -std=c11 -O1 -g -D_DEFAULT_SOURCE -D_GNU_SOURCE -fsanitize=address,undefined -fno-sanitize-recover=undefined \
    -DVERSION='"reference"' -DSOCKET_PATH='"/nonexistent"' -DCONFIG_DIR='"/nonexistent"' \
    -DDATA_DIR='"/nonexistent-keyd-data"' -Dfork=harness_fork -Dusleep=harness_usleep \
    -iquote "$src" -o "$out" "$here/harness.c" \
    "$src/config.c" "$src/device.c" "$src/dbg.c" "$src/ini.c" "$src/keyboard.c" "$src/keys.c" "$src/log.c" "$src/macro.c" "$src/string.c" \
    "$src/unicode.c"

echo "$out"
