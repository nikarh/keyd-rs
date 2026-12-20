//! The keyboard core, timed against keyd's: the same events through keyd-rs's `Keyboard` and keyd's
//! `kbd_process_events()` (reference/bench.c, built with keyd's own -O3), timeouts at their deadlines as the
//! daemons do. Prints ns, instructions and cycles per event (user space, from `perf_event_open`), and checks that
//! both made the same output.
//!
//! `cargo bench --bench core` (mise run bench). `BENCH_PASSES` sets how many times each stream is played;
//! `BENCH_PROFILE=1` also prints where keyd-rs's instructions go, by function, from samples of the instruction
//! pointer (perf and valgrind need not be installed).

#![allow(
    clippy::print_stdout,
    clippy::cast_precision_loss,
    clippy::expect_used,
    clippy::many_single_char_names
)]

use std::fmt::Write as _;
use std::os::fd::{FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use keyd::config::Config;
use keyd::keyboard::{Keyboard, LayerChange, Output};

struct Scenario {
    name: &'static str,
    config: &'static str,
    /// The keys typed, by name; the first `holds` of them are also held while others are typed.
    keys: &'static [&'static str],
    holds: usize,
}

const SCENARIOS: &[Scenario] = &[
    Scenario {
        name: "plain typing",
        config: "[ids]\n*\n[main]\na = b\n",
        keys: &[
            "a", "s", "d", "f", "j", "k", "l", "e", "r", "u", "i", "o", "space",
        ],
        holds: 0,
    },
    Scenario {
        name: "layers and overloads",
        config: "[ids]
*
[main]
capslock = overload(nav, esc)
leftshift = oneshot(shift)
space = overload(sym, space)
tab = toggle(sym)
[nav]
h = left
j = down
k = up
l = right
[sym]
a = !
s = @
d = #
",
        keys: &[
            "capslock",
            "space",
            "leftshift",
            "tab",
            "h",
            "j",
            "k",
            "l",
            "a",
            "s",
            "d",
            "e",
        ],
        holds: 2,
    },
    Scenario {
        name: "chords and timeouts",
        config: "[ids]
*
[global]
chord_timeout = 40
[main]
j+k = esc
d+f = backspace
a = timeout(a, 120, b)
s = lettermod(nav, s, 150, 200)
[nav]
h = left
",
        keys: &["j", "k", "d", "f", "a", "s", "h", "e", "r"],
        holds: 1,
    },
    Scenario {
        name: "macros",
        config: "[ids]
*
[main]
a = macro(h e l l o space w o r l d)
s = C-S-t
d = é
",
        keys: &["a", "s", "d", "e", "r"],
        holds: 0,
    },
];

/// A deterministic stream of events: taps, and keys held over other taps, every key released at the end.
fn events(s: &Scenario, n: usize) -> Vec<(u8, bool, i64)> {
    let code = |name: &str| {
        let c = keyd::keys::lookup_keycode(name.as_bytes());
        assert!(c != 0, "{name}");
        c
    };
    let mut rng = 0x2545_f491_4f6c_dd1d_u64;
    let mut next = |m: u64| {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng % m
    };
    let mut t = 0i64;
    let mut out = Vec::with_capacity(n + 8);
    let mut gap = |next: &mut dyn FnMut(u64) -> u64| {
        t += 5 + i64::try_from(next(80)).unwrap_or(0);
        t
    };
    while out.len() < n {
        let k = s.keys[usize::try_from(next(s.keys.len() as u64)).unwrap_or(0)];
        let held = s.holds > 0 && s.keys[..s.holds].contains(&k) && next(2) == 0;
        out.push((code(k), true, gap(&mut next)));
        if held {
            for _ in 0..=next(3) {
                let o = s.keys
                    [s.holds + usize::try_from(next((s.keys.len() - s.holds) as u64)).unwrap_or(0)];
                out.push((code(o), true, gap(&mut next)));
                out.push((code(o), false, gap(&mut next)));
            }
        }
        out.push((code(k), false, gap(&mut next)));
    }
    out
}

struct Sink {
    checksum: u64,
}

impl Output for Sink {
    fn send_key(&mut self, code: u8, pressed: bool) {
        self.checksum = (self.checksum ^ u64::from(code)).wrapping_mul(0x100_0000_01b3);
        self.checksum = (self.checksum ^ u64::from(pressed)).wrapping_mul(0x100_0000_01b3);
    }
    fn sleep_us(&mut self, _: u64) {}
    fn layer_changed(&mut self, _: LayerChange<'_>) {}
    fn run_command(&mut self, _: &[u8]) {}
}

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;

/// The counter config of a generic hardware event (0: cycles, 1: instructions). On a hybrid CPU each core type
/// has its own PMU, and a generic event counts on one of them only: the event goes to the performance cores'
/// one, where `pin` keeps the bench and the C bench it starts.
fn hw(event: u64) -> u64 {
    match std::fs::read_to_string("/sys/devices/cpu_core/type") {
        Ok(t) => t.trim().parse::<u64>().map_or(event, |t| (t << 32) | event),
        Err(_) => event,
    }
}

/// Keeps this thread, and the processes it starts, on one CPU (a performance core on a hybrid CPU), against
/// migrations.
fn pin() {
    let cpus = std::fs::read_to_string("/sys/devices/cpu_core/cpus").unwrap_or_default();
    let first = cpus
        .trim()
        .split(['-', ','])
        .next()
        .and_then(|c| c.parse::<usize>().ok())
        .unwrap_or(0);
    // The one after the first: CPU 0 takes more of the interrupts.
    for cpu in [first + 1, first] {
        let mut set = rustix::thread::CpuSet::new();
        set.set(cpu);
        if rustix::thread::sched_setaffinity(None, &set).is_ok() {
            return;
        }
    }
}

/// A user-space hardware counter of this thread, or `None` where the kernel does not allow it.
fn counter(config: u64) -> Option<OwnedFd> {
    // struct perf_event_attr, as far as it is used: type, size, config, then the flags word at 40.
    let mut attr = [0u8; 128];
    attr[4..8].copy_from_slice(&128u32.to_ne_bytes());
    attr[8..16].copy_from_slice(&config.to_ne_bytes());
    // disabled (bit 0), exclude_kernel (5), exclude_hv (6).
    attr[40..48].copy_from_slice(&(1u64 | 1 << 5 | 1 << 6).to_ne_bytes());
    // SAFETY: a valid perf_event_attr of the size it says; the result is a new descriptor or -1.
    #[allow(unsafe_code)]
    let fd = unsafe { libc::syscall(libc::SYS_perf_event_open, attr.as_ptr(), 0, -1, -1, 0) };
    let fd = i32::try_from(fd).ok().filter(|&fd| fd >= 0)?;
    // SAFETY: the descriptor was just returned, and is owned by nobody else.
    #[allow(unsafe_code)]
    Some(unsafe { OwnedFd::from_raw_fd(fd) })
}

const PERF_EVENT_IOC_ENABLE: u8 = 0;
const PERF_EVENT_IOC_DISABLE: u8 = 1;

fn toggle(fd: Option<&OwnedFd>, request: u8) {
    if let Some(fd) = fd {
        // _IO('$', n)
        let req = (u32::from(b'$') << 8) | u32::from(request);
        // SAFETY: an ioctl without an argument on a perf event descriptor.
        #[allow(unsafe_code)]
        unsafe {
            libc::ioctl(
                std::os::fd::AsRawFd::as_raw_fd(fd),
                libc::c_ulong::from(req),
                0,
            );
        }
    }
}

fn read_counter(fd: Option<&OwnedFd>) -> i64 {
    let mut b = [0u8; 8];
    match fd.map(|fd| rustix::io::read(fd, &mut b)) {
        Some(Ok(8)) => i64::from_ne_bytes(b),
        _ => -1,
    }
}

struct Result {
    events: usize,
    ns: i64,
    instructions: i64,
    cycles: i64,
    checksum: u64,
}

impl Result {
    fn per_event(&self, v: i64) -> String {
        if v < 0 {
            "-".into()
        } else {
            format!("{:.1}", v as f64 / self.events as f64)
        }
    }
}

fn pass(
    kbd: &mut Keyboard,
    sink: &mut Sink,
    events: &[(u8, bool, i64)],
    offset: i64,
    deadline: &mut Option<i64>,
) {
    for &(code, pressed, time) in events {
        let time = time + offset;
        while let Some(d) = *deadline
            && time >= d
        {
            let t = kbd.process(sink, 0, false, d);
            *deadline = (t > 0).then(|| d + t);
        }
        let t = kbd.process(sink, code, pressed, time);
        *deadline = (t > 0).then(|| time + t);
    }
}

fn run_rust(config: &Path, events: &[(u8, bool, i64)], passes: i64) -> Result {
    let parsed = Config::parse_file(config, Path::new("/nonexistent"));
    let (mut kbd, _) = Keyboard::new(parsed.config.expect("config"));
    let mut sink = Sink {
        checksum: FNV_OFFSET,
    };
    let span = events.last().map_or(0, |e| e.2) + 10_000;
    let mut deadline = None;

    pass(&mut kbd, &mut sink, events, 0, &mut deadline);
    sink.checksum = FNV_OFFSET;

    let instructions = counter(hw(1));
    let cycles = counter(hw(0));
    toggle(instructions.as_ref(), PERF_EVENT_IOC_ENABLE);
    toggle(cycles.as_ref(), PERF_EVENT_IOC_ENABLE);
    let start = Instant::now();
    for p in 1..=passes {
        pass(&mut kbd, &mut sink, events, p * span, &mut deadline);
    }
    let ns = i64::try_from(start.elapsed().as_nanos()).unwrap_or(i64::MAX);
    toggle(instructions.as_ref(), PERF_EVENT_IOC_DISABLE);
    toggle(cycles.as_ref(), PERF_EVENT_IOC_DISABLE);

    Result {
        events: events.len() * usize::try_from(passes).unwrap_or(0),
        ns,
        instructions: read_counter(instructions.as_ref()),
        cycles: read_counter(cycles.as_ref()),
        checksum: std::hint::black_box(sink.checksum),
    }
}

fn run_c(bench: &Path, config: &Path, events: &Path, passes: i64) -> Result {
    let out = Command::new(bench)
        .arg(config)
        .arg(events)
        .arg(passes.to_string())
        .arg(hw(1).to_string())
        .arg(hw(0).to_string())
        .output()
        .expect("bench");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).unwrap_or_default();
    let f: Vec<&str> = text.split_whitespace().collect();
    let num = |i: usize| f[i].parse::<i64>().unwrap_or(-1);
    Result {
        events: f[0].parse().unwrap_or(0),
        ns: num(1),
        instructions: num(2),
        cycles: num(3),
        checksum: u64::from_str_radix(f[4], 16).unwrap_or(0),
    }
}

/// Samples the instruction pointer of this thread every `period` user-space instructions, into a ring buffer.
struct Sampler {
    fd: OwnedFd,
    ring: *mut u8,
    len: usize,
}

const RING_PAGES: usize = 1 << 12;

impl Sampler {
    fn new(period: u64) -> Option<Self> {
        let mut attr = [0u8; 128];
        attr[4..8].copy_from_slice(&128u32.to_ne_bytes());
        attr[8..16].copy_from_slice(&hw(1).to_ne_bytes()); // instructions
        attr[16..24].copy_from_slice(&period.to_ne_bytes());
        attr[24..32].copy_from_slice(&1u64.to_ne_bytes()); // PERF_SAMPLE_IP
        attr[40..48].copy_from_slice(&(1u64 | 1 << 5 | 1 << 6).to_ne_bytes());
        // SAFETY: a valid perf_event_attr of the size it says.
        #[allow(unsafe_code)]
        let fd = unsafe { libc::syscall(libc::SYS_perf_event_open, attr.as_ptr(), 0, -1, -1, 0) };
        let fd = i32::try_from(fd).ok().filter(|&fd| fd >= 0)?;
        // SAFETY: just returned, owned by nobody else.
        #[allow(unsafe_code)]
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        let len = (1 + RING_PAGES) * 4096;
        // SAFETY: a new shared mapping of the event's ring buffer, unmapped in drop.
        #[allow(unsafe_code)]
        let ring = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                std::os::fd::AsRawFd::as_raw_fd(&fd),
                0,
            )
        };
        (ring != libc::MAP_FAILED).then(|| Self {
            fd,
            ring: ring.cast(),
            len,
        })
    }

    /// The instruction pointers sampled.
    fn ips(&self) -> Vec<u64> {
        // SAFETY: the ring's first page is the kernel's struct perf_event_mmap_page: data_head at 1024; the data
        // follows that page. The kernel no longer writes once the event is disabled.
        #[allow(unsafe_code)]
        let (head, data) = unsafe {
            let head = std::ptr::read_volatile(self.ring.add(1024).cast::<[u8; 8]>());
            let head = u64::from_ne_bytes(head);
            (
                head,
                std::slice::from_raw_parts(self.ring.add(4096), RING_PAGES * 4096),
            )
        };
        let head = usize::try_from(head).unwrap_or(0);
        assert!(
            head <= data.len(),
            "the sample ring overflowed: raise the period"
        );
        let mut ips = Vec::new();
        let mut at = 0;
        while at + 8 <= head {
            let size = usize::from(u16::from_ne_bytes([data[at + 6], data[at + 7]]));
            let ty = u32::from_ne_bytes(data[at..at + 4].try_into().unwrap_or_default());
            if ty == 9 && size >= 16 {
                ips.push(u64::from_ne_bytes(
                    data[at + 8..at + 16].try_into().unwrap_or_default(),
                ));
            }
            if size == 0 {
                break;
            }
            at += size;
        }
        ips
    }
}

impl Drop for Sampler {
    fn drop(&mut self) {
        // SAFETY: the mapping made in new.
        #[allow(unsafe_code)]
        unsafe {
            libc::munmap(self.ring.cast(), self.len);
        }
    }
}

/// Where the instructions of a run go, by function (the innermost, inlined ones included).
fn profile(config: &Path, events: &[(u8, bool, i64)]) -> String {
    let sampler = Sampler::new(20_000).expect("perf_event_open");
    let parsed = Config::parse_file(config, Path::new("/nonexistent"));
    let (mut kbd, _) = Keyboard::new(parsed.config.expect("config"));
    let mut sink = Sink {
        checksum: FNV_OFFSET,
    };
    let span = events.last().map_or(0, |e| e.2) + 10_000;
    let mut deadline = None;
    toggle(Some(&sampler.fd), PERF_EVENT_IOC_ENABLE);
    for p in 0..100 {
        pass(&mut kbd, &mut sink, events, p * span, &mut deadline);
    }
    toggle(Some(&sampler.fd), PERF_EVENT_IOC_DISABLE);
    let ips = sampler.ips();

    // Addresses in the executable: its mapping's start, less the file offset.
    let exe = std::fs::read_link("/proc/self/exe").expect("exe");
    let maps = std::fs::read_to_string("/proc/self/maps").expect("maps");
    let base = maps
        .lines()
        .filter(|l| l.ends_with(exe.to_str().unwrap_or_default()))
        .find_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            let start = u64::from_str_radix(f[0].split('-').next()?, 16).ok()?;
            let off = u64::from_str_radix(f[2], 16).ok()?;
            Some(start - off)
        })
        .expect("the executable's mapping");
    let addrs = ips.iter().fold(String::new(), |mut s, ip| {
        let _ = writeln!(s, "{:x}", ip.wrapping_sub(base));
        s
    });
    let mut child = Command::new("addr2line")
        .args(["-f", "-C", "-e"])
        .arg(&exe)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("addr2line");
    let mut stdin = child.stdin.take().expect("stdin");
    let writer =
        std::thread::spawn(move || std::io::Write::write_all(&mut stdin, addrs.as_bytes()));
    let out = child.wait_with_output().expect("addr2line");
    let _ = writer.join();
    let text = String::from_utf8_lossy(&out.stdout);

    let mut by_fn = std::collections::HashMap::<String, usize>::new();
    for (i, line) in text.lines().enumerate() {
        if i % 2 == 0 {
            // Without the hash and the generic arguments.
            let name = line.split("::h").next().unwrap_or(line);
            *by_fn.entry(name.to_string()).or_default() += 1;
        }
    }
    let mut v: Vec<_> = by_fn.into_iter().collect();
    v.sort_by_key(|e| std::cmp::Reverse(e.1));
    let total = ips.len().max(1);
    v.iter().take(15).fold(String::new(), |mut s, (f, n)| {
        let _ = writeln!(s, "  {:5.1}%  {f}", *n as f64 * 100.0 / total as f64);
        s
    })
}

fn main() {
    pin();
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let out = Command::new(root.join("reference/build-bench.sh"))
        .output()
        .expect("build-bench.sh");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let bench = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());

    let dir = root.join("target/bench");
    std::fs::create_dir_all(&dir).expect("target/bench");
    let passes = std::env::var("BENCH_PASSES")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(200);

    let mut table = String::from(
        "| scenario | keyd ns/event | keyd-rs ns/event | keyd instructions/event | keyd-rs instructions/event | keyd cycles/event | keyd-rs cycles/event |\n|---|---|---|---|---|---|---|\n",
    );
    for (i, s) in SCENARIOS.iter().enumerate() {
        let config = dir.join(format!("{i}.conf"));
        std::fs::write(&config, s.config).expect("config");
        let evs = events(s, 10_000);
        let file = dir.join(format!("{i}.events"));
        let text = evs.iter().fold(String::new(), |mut t, (c, p, time)| {
            let _ = writeln!(t, "{c} {} {time}", u8::from(*p));
            t
        });
        std::fs::write(&file, text).expect("events");

        // The best of a few runs of each, alternated, against noise.
        let mut c_best: Option<Result> = None;
        let mut rs_best: Option<Result> = None;
        for _ in 0..5 {
            let c = run_c(&bench, &config, &file, passes);
            let rs = run_rust(&config, &evs, passes);
            assert_eq!(c.checksum, rs.checksum, "{}: the outputs differ", s.name);
            assert_eq!(c.events, rs.events);
            if c_best.as_ref().is_none_or(|b| c.ns < b.ns) {
                c_best = Some(c);
            }
            if rs_best.as_ref().is_none_or(|b| rs.ns < b.ns) {
                rs_best = Some(rs);
            }
        }
        let (c, rs) = (c_best.expect("runs"), rs_best.expect("runs"));
        if std::env::var_os("BENCH_PROFILE").is_some() {
            println!("{}:\n{}", s.name, profile(&config, &evs));
        }
        let _ = writeln!(
            table,
            "| {} | {} | {} | {} | {} | {} | {} |",
            s.name,
            c.per_event(c.ns),
            rs.per_event(rs.ns),
            c.per_event(c.instructions),
            rs.per_event(rs.instructions),
            c.per_event(c.cycles),
            rs.per_event(rs.cycles),
        );
    }
    println!("{table}");
}
