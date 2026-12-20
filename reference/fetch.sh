#!/bin/sh
# Prints the path of upstream keyd's source tree, at the release keyd-rs is compatible with, downloading and
# patching it first if needed. Used to generate src/tables/ and to build the C reference for the differential tests.
#
# The patches (patches/) are the memory-safety fixes the Arch package builds keyd with: the reference must not
# crash or corrupt memory on the inputs the differential tests throw at it.
set -eu

version=2.6.0
sha256=697089681915b89d9e98caf93d870dbd4abce768af8a647d54650a6a90744e26

here=$(cd "$(dirname "$0")" && pwd)
dest=${KEYD_REFERENCE_DIR:-$here/../target/reference}
tree=$dest/keyd-$version

# Tests and builds run side by side: one downloads and patches, the others wait for it and find it done.
mkdir -p "$dest"
exec 9>"$dest/.fetch.lock"
flock 9

if [ ! -f "$tree/.patched" ]; then
    mkdir -p "$dest"
    tarball=$dest/keyd-$version.tar.gz
    if [ ! -f "$tarball" ] || ! echo "$sha256  $tarball" | sha256sum -c --quiet - 2>/dev/null; then
        curl -fsSL -o "$tarball.part" "https://github.com/rvaiya/keyd/archive/refs/tags/v$version.tar.gz"
        echo "$sha256  $tarball.part" | sha256sum -c --quiet -
        mv "$tarball.part" "$tarball"
    fi
    rm -rf "$tree"
    tar -xzf "$tarball" -C "$dest"
    for p in "$here"/patches/*.patch; do
        patch -s -d "$tree" -p1 < "$p"
    done
    touch "$tree/.patched"
fi

echo "$tree"
