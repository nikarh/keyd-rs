# keyd-rs

[![CI](https://github.com/nikarh/keyd-rs/actions/workflows/ci.yml/badge.svg)](https://github.com/nikarh/keyd-rs/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](LICENSE-MIT)
[![License: Apache-2.0](https://img.shields.io/badge/License-Apache%202.0-blue.svg)](LICENSE-APACHE)

A reimplementation in Rust of [keyd](https://github.com/rvaiya/keyd), the key remapping daemon for Linux, that
works as a drop-in replacement: the same config files, the same socket protocol, the same commands. The binary is
called `keyd`, and keyd's systemd unit, `keyd-application-mapper` (which runs `keyd bind`) and scripts that run
`keyd bind`, `keyd listen` or `keyd input` work with it unchanged.

## Why

keyd runs as root, reads every key you type, and takes input from config files, from any member of the `keyd` group
through its socket, and from every input device. It is written in C, and a review of its code (version 2.6.0) found
it can crash, hang or corrupt its own memory from each of those:

- `keyd reload` freed the keyboards but kept a pointer to the active one, and the next key used freed memory: a
  segfault after reloading (rvaiya/keyd#1320, fixed by #1319).
- A composite layer of more than 8 layers (`[a+b+c+d+e+f+g+h+i]`) wrote past a fixed array: the bound checked a
  counter that was never incremented.
- `keyd bind 'a = swap(a,b,c,d,e,f)'`, a function with more than 5 arguments, aborted the daemon, or without
  asserts wrote past the argument array.
- A section named `[]` passed NULL to `strcpy`; a section name of 256 characters was left unterminated; a config path
  containing `%` was used as a format string.
- A truncated UTF-8 sequence (`keyd input $'\xe2'`) aborted the daemon or read past the end of the string.
- The overload and chord queues (32 events) were written past their end when filled, for instance by turning a mouse
  wheel while an overloaded key is held; a fourth chord held with three others aborted.
- A client that sent half a message and hung up made the daemon spin forever; one that closed before reading its
  reply killed the daemon with `SIGPIPE`.
- An absolute axis whose minimum equals its maximum divided by zero; more than 64 input devices overflowed the device
  table; setting an LED on a device that had just gone away exited the daemon (rvaiya/keyd#1317).
- Event timestamps, milliseconds since boot, were stored in an `int`, which overflows after 24.8 days of uptime.

These are fixed in the patches in [reference/patches/](reference/patches/). But such bugs keep coming back in code
like this. keyd-rs is written so that they cannot: it has no unsafe code outside one module of system calls
([src/sys.rs](src/sys.rs)), every fixed-size table checks its bounds, and every limit keyd has is kept but handled.

It is also faster: see [Performance](#performance).

## Install

Each release has the `keyd` binary for x86_64 and aarch64, in two builds: `-linux-gnu`, linked against glibc 2.28
or later, and `-linux-musl`, static, for any Linux. The archive also has a systemd unit, this README and the
licenses. `latest` is the newest build of `main`, rebuilt on every change.

With keyd's package installed (it brings the layouts, `keyd.compose`, `keyd-application-mapper` and the unit), put
keyd-rs next to it and point the service at it:

```sh
curl -fL https://github.com/nikarh/keyd-rs/releases/latest/download/keyd-rs-x86_64-linux-gnu.tar.gz | tar xz keyd
sudo install -m 0755 keyd /usr/local/bin/keyd
sudo mkdir -p /etc/systemd/system/keyd.service.d
printf '[Service]\nExecStart=\nExecStart=/usr/local/bin/keyd\n' |
    sudo tee /etc/systemd/system/keyd.service.d/keyd-rs.conf
sudo systemctl daemon-reload && sudo systemctl restart keyd
```

Without it, also install the unit from the archive: `sudo install -m 0644 keyd.service /etc/systemd/system/`, then
`sudo systemctl enable --now keyd`. Either way, the configs stay in `/etc/keyd`.

### Verify downloads

`SHA256SUMS` lists the checksums of a release's files and `SHA256SUMS.asc` is its signature, by the key in
[docs/signing-key.asc](docs/signing-key.asc) (ed25519, `5A16 F6F6 1E6E B3F2 46ED  402A BB3B DC0E 1ACA 5B9C`, expires
2029-12-19):

```sh
base=https://github.com/nikarh/keyd-rs/releases/latest/download
curl -fLO "$base/keyd-rs-x86_64-linux-gnu.tar.gz" -fLO "$base/SHA256SUMS" -fLO "$base/SHA256SUMS.asc"
curl -fL https://raw.githubusercontent.com/nikarh/keyd-rs/main/docs/signing-key.asc | gpg --import
gpg --verify SHA256SUMS.asc SHA256SUMS
sha256sum --check --ignore-missing SHA256SUMS
```

Each archive also has its SBOM next to it (`<archive>.spdx.json`), and GitHub attestations of where it was built
and of what: `gh attestation verify keyd-rs-x86_64-linux-gnu.tar.gz -R nikarh/keyd-rs`. The binary carries the list
of crates it is built from, for `cargo audit bin`.

## Compatibility

The config format is keyd 2.6.0's, parsed by a port of keyd's own parser, with its quirks. The tests check this
against keyd's C code itself (see [Tests](#tests)): the same configs give the same warnings and layers, and the same
key events give the same output. The device ids that `[ids]` sections match are computed the same way, and the
socket (`/var/run/keyd.socket`) speaks the same binary protocol, so keyd's and keyd-rs's clients and daemons can be
mixed.

The commands are keyd's: `keyd` alone runs the daemon; `check`, `monitor [-t]`, `list-keys`, `reload`, `listen`,
`bind`, `input [-t <µs>]` and `do [-t <µs>]` talk to it or help write configs, and the old flags `-m`, `-e` and `-c`
still work. Help and version texts differ.

keyd-rs reads includes and layouts from `/usr/share/keyd`, as keyd does, but does not ship them: keep keyd's data
files (from its package) for `include` lines that use them.

### Where keyd-rs behaves differently

Besides the bugs above, which it doesn't have:

- **A macro's pauses don't stop the daemon.** keyd sleeps through `macro(a 500ms b)`, `keyd input -t` and the delay
  before a mouse button; input is read only afterwards. keyd-rs queues its output with the pauses and keeps reading
  input meanwhile. The output is the same and in the same order, but other keyboards stay responsive, and key events
  keep the times at which they happened.
- **Each keyboard has its own timeouts.** keyd keeps one timeout, for the keyboard last used: holding an overloaded
  key on one keyboard while typing on another could resolve it late.
- **Grabbing a device waits for its keys to be released without busy waiting.** keyd spins at real-time priority,
  then sleeps 100 µs and hopes the release reached everyone else. keyd-rs checks the current key state before
  each grab because another program can receive a press or release that keyd-rs misses.
- **A busy keyboard can be taken without a reload.** keyd tries once. keyd-rs waits without polling. When a program
  closes the device or exits, keyd-rs tries to grab it after 10 ms and, if necessary, again 50 ms later. Linux can
  report the close just before it releases the grab. Set the daemon's `KEYD_GRAB_RETRY_MS` environment variable
  to a comma-separated list of delays in milliseconds to change the timing and number of attempts. For example,
  `Environment=KEYD_GRAB_RETRY_MS=20` in a systemd `[Service]` override gives one attempt after 20 ms.
  If the program releases the grab but keeps the device open, the next key event wakes keyd-rs. The first
  keystroke passes through unchanged. Remapping starts once all keys are up.
- **Keys held on a device that goes away are released.** keyd leaves them pressed on its virtual keyboard. When the
  kernel drops events because the daemon fell behind (`SYN_DROPPED`), keyd-rs reads the key state again and releases
  what was released meanwhile; keyd leaves those keys stuck as well.
- **Commands (`command(...)`) start clean.** keyd's children inherit its real-time priority, its ignored `SIGPIPE`,
  and its open socket and lock files, so a long-running command keeps keyd from restarting. keyd-rs's children get
  normal scheduling, default signals and only their standard streams (`/dev/null`).
- **The socket appears ready.** keyd-rs creates it under another name, sets its group (`keyd`) and mode (0660), and
  only then renames it into place. keyd sets its own group id instead, which also applies to everything it creates.
- **Slow clients don't stall the daemon.** A `keyd listen` client that doesn't keep up is dropped at once; keyd waits
  up to 50 ms for it at every layer change. A failed `accept` no longer exits the daemon.
- **Some values keyd mishandles are taken sensibly**: a negative `macro_sequence_timeout` is 0 (keyd sleeps for over
  an hour); a mouse movement in scroll mode scrolls at most 64 notches at once; horizontal movement scrolls
  horizontally (keyd scrolled vertically for both); the voice command key, which keyd forgot to declare, reaches
  programs. A full table of timeouts no longer aborts the daemon.
- **Event filters.** keyd-rs asks the kernel (`EVIOCSMASK`) to send it only the events it uses from each device. A
  mouse that no config takes then costs nothing: keyd wakes up and makes 5 system calls for each of its movements.

## Performance

The core loop allocates no memory and makes the fewest system calls possible: one wait, one read and one write for
a key event, with every event a device has queued read at once and every event of a key written at once.

| Each key event (a remapped key) | keyd | keyd-rs |
| --- | --- | --- |
| system calls | 8 (`poll` ×2, `read` ×4, `write` ×2) | 3 (`epoll_pwait`, `read`, `write`) |
| system calls for a mouse no config takes | 5 per movement | 0 |

The keyboard logic, on the same event streams, pinned to one core of an Intel Core Ultra 9 185H (`mise run bench`,
keyd built with `-O3` as its Makefile does):

| Scenario | keyd ns/event | keyd-rs ns/event | keyd instructions | keyd-rs instructions |
| --- | --- | --- | --- | --- |
| plain typing | 38.8 | 17.5 | 709 | 342 |
| layers and overloads | 50.3 | 24.4 | 772 | 376 |
| chords and timeouts | 56.0 | 35.2 | 901 | 569 |
| macros | 69.5 | 36.8 | 1054 | 558 |

Both are far below what a key costs in the kernel; the system calls matter more. The e2e tests also report the time
from a key to its output in a VM, which mostly measures the VM's scheduling.

## Tests

- **Unit tests**, and **keyd's own test suite** (its 94 `t/*.t` files, run against keyd-rs's keyboard).
- **Differential tests** ([tests/differential.rs](tests/differential.rs)): random configs, bindings and event streams
  run through keyd-rs and through keyd's C code (built with AddressSanitizer and UBSan from the release tarball,
  [reference/](reference/)), comparing the parsed config, warnings, output and timeouts. Also the device event
  conversion and the device ids. `DIFF_CASES=20000 cargo test --release` for more cases than the default 400.
- **End-to-end tests** ([tests/e2e.rs](tests/e2e.rs)), as root in throwaway VMs (virtme-ng, KVM): virtual keyboards
  and mice typed on through uinput, the same scenarios played through keyd's daemon and keyd-rs and their virtual
  devices' output compared; the socket commands, `listen`, `monitor`, LEDs, hotplug and reload, the panic sequence,
  grabbing with a key held, idle waits and recovery after a close or an explicit ungrab, dropped events; a count of
  the system calls of a key; and the running daemon checked to
  allocate nothing (it runs in the test's process, under a counting allocator). Each test boots its own VM; all of
  them take about 11 seconds on a 22-thread laptop.
- **Benchmarks** ([benches/core.rs](benches/core.rs)) against keyd's keyboard code, with instruction and cycle
  counts.

```sh
mise run check   # fmt, clippy, unit, upstream and differential tests
mise run e2e     # the VM tests (needs virtme-ng, QEMU and KVM); mise run e2e <name> for some
mise run e2e:musl  # the same against the static musl build, as released
mise run bench   # BENCH_PROFILE=1 for where the instructions go
mise run deny    # licenses and advisories of the dependencies
```

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

keyd-rs ports keyd's code, and keyd's test files are in [tests/upstream/](tests/upstream/): keyd is © 2020 Raheman
Vaiya, under the MIT license ([LICENSE-keyd](LICENSE-keyd)).
