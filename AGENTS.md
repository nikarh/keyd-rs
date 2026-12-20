keyd-rs is a reimplementation of keyd (https://github.com/rvaiya/keyd) that must stay a drop-in replacement: the same
configuration format and results, the same socket protocol, the same device ids and virtual device names. The
command line may differ.

When adding dependencies to the project don't edit files - use package managers to always get the latest version.
Commit your changes. Use conventional commits. Split logical changes to individual commits.
Before committing run `mise run check` (fmt, clippy, tests).

## Compatibility is checked, not assumed

- `src/config.rs`, `src/ini.rs`, `src/macros.rs` and `src/keyboard.rs` are ports of keyd's C. Keep them ports: when
  keyd does something odd, do the same and say so in a comment. Deviate only where keyd crashes, aborts or has
  undefined behaviour, and document the deviation in README.md ("Differences from keyd").
- `src/tables/` is generated from keyd's sources by `reference/gen-tables.sh`; never edit it by hand.
- `reference/` builds keyd's own code (with the Arch package's memory-safety patches) for the differential tests,
  which compare it with this code on random configs and inputs. A difference is a bug here until shown otherwise.
- `tests/upstream/` holds keyd's own keyboard tests, unchanged.

## Hot path

Nothing on the way from an input event to an output event allocates, blocks or sleeps. `tests/no_alloc.rs` checks
it with a counting allocator; keep it passing. Pauses (macro delays, the mouse button delay) are scheduled, not
slept.

## Privileged tests

Anything that needs root (uinput, grabbing devices, the real socket) runs only in the disposable VMs of `e2e/`
(`mise run e2e`), never on the host.

Commit messages, code, tests and docs describe bugs and their fixes in general terms: what goes wrong, under which
conditions, and what changed.
