keyd-rs is a reimplementation of keyd (https://github.com/rvaiya/keyd) that must stay a drop-in replacement: the same
configuration format and results, the same socket protocol, the same device ids and virtual device names. The
command line may differ.

When adding dependencies to the project don't edit files - use package managers to always get the latest version.
Commit your changes. Use conventional commits. Split logical changes to individual commits.
Before committing run `mise run check` (fmt, clippy, tests, action pins, dependency audit). Changes reach `main`
through pull requests; `docs/releasing.md` describes the release workflows.

## Compatibility is checked, not assumed

- `src/config.rs`, `src/ini.rs`, `src/macros.rs` and `src/keyboard.rs` are ports of keyd's C. Keep them ports: when
  keyd does something odd, do the same and say so in a comment. Deviate only where keyd crashes, aborts, has
  undefined behaviour or plainly misbehaves, and document the deviation in README.md ("Where keyd-rs behaves
  differently").
- `src/tables/` is generated from keyd's sources by `reference/gen-tables.sh`; never edit it by hand.
- `reference/` builds keyd's own code (with the Arch package's memory-safety patches) for the differential tests,
  which compare it with this code on random configs and inputs. A difference is a bug here until shown otherwise.
- `tests/upstream/` holds keyd's own keyboard tests, unchanged.

## Hot path

Nothing on the way from an input event to an output event allocates, blocks or sleeps. The e2e test
`no_allocations` runs the daemon under a counting allocator, and `syscalls` holds a key event to at most one wait,
one read and one write; keep them passing. Pauses (macro delays, the mouse button delay) are scheduled, not slept.

`mise run bench` compares the keyboard core with keyd's (instructions per event are the stable number; the bench
pins itself to one performance core, as counters on a hybrid CPU miss what runs on the other core type).
`BENCH_PROFILE=1` shows where the instructions go. A change to `src/keyboard.rs` for speed must keep the
differential tests passing with many cases: `DIFF_CASES=20000 cargo test --release --test differential`.

## Privileged tests

Anything that needs root (uinput, grabbing devices, the real socket) runs only in the disposable VMs of `e2e/`
(`mise run e2e`, and `mise run e2e:musl` for the static build), never on the host. CI runs them against both release
builds.

## Release builds

Releases ship a glibc build (2.28 and later) and a static musl build. Both must pass the e2e tests:

- musl's libc stubs some calls (`sched_setscheduler`, posix_spawn's scheduler attributes return ENOSYS). Make the
  system call itself where libc only wraps it, and check musl's source (zig ships it) before relying on a libc
  function.
- The musl build keeps musl's allocator, not mimalloc: the daemon allocates only while it loads configs, and
  `mlockall` would make mimalloc's reserved 1 GiB arena resident (the daemon is OOM-killed in the e2e VMs).

Commit messages, code, tests and docs describe bugs and their fixes in general terms: what goes wrong, under which
conditions, and what changed.
