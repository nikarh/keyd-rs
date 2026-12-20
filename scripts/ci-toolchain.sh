#!/usr/bin/env bash
# CI (.github/actions/rust): the toolchain of rust-toolchain.toml with every target a workflow builds for, so that
# every job restores the same cache of it.
set -euo pipefail
cd "$(dirname "$0")/.."
rustup toolchain install
rustup target add x86_64-unknown-linux-musl aarch64-unknown-linux-gnu aarch64-unknown-linux-musl
