#!/bin/sh
# Builds keyd's daemon from the reference tree (see fetch.sh) into target/reference/keyd, for the VM tests that
# run it side by side with keyd-rs.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
tree=$("$here/fetch.sh")
out=$here/../target/reference/keyd

if [ "$out" -nt "$tree/.patched" ] && [ "$out" -nt "$here/build-keyd.sh" ]; then
    echo "$out"
    exit 0
fi

make -s -C "$tree" PREFIX=/usr COMMIT=reference >/dev/null
cp "$tree/bin/keyd" "$out"
echo "$out"
