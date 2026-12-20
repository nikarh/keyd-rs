#!/bin/sh
# Builds keyd's daemon from the reference tree (see fetch.sh) into target/reference/keyd, for the VM tests that
# run it side by side with keyd-rs.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
tree=$("$here/fetch.sh")
out=$here/../target/reference/keyd

# One build at a time (tests run side by side), and the binary is renamed into place, so nothing runs it half
# written. A lock of its own: fetch.sh, which this runs, takes another.
mkdir -p "$(dirname "$out")"
exec 9>"$out.lock"
flock 9

if [ "$out" -nt "$tree/.patched" ] && [ "$out" -nt "$here/build-keyd.sh" ]; then
    echo "$out"
    exit 0
fi

make -s -C "$tree" PREFIX=/usr COMMIT=reference >/dev/null
cp "$tree/bin/keyd" "$out.tmp"
mv "$out.tmp" "$out"
echo "$out"
