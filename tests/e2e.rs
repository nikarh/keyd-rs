//! End-to-end tests of the daemon, run as root in a throwaway VM by `e2e/run.sh`, never on the host: they create
//! input devices, write `/etc/keyd` and start daemons. On the host they are ignored, and do nothing if run anyway.
//!
//! Most of them play the same scenario against keyd's own daemon (built from the reference sources) and keyd-rs:
//! a config, keys typed on a virtual keyboard made for the test, commands; and compare what comes out of each
//! daemon's virtual keyboard and pointer, step by step.

use std::fmt::Write as _;
use std::io::{BufRead, BufReader};
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use keyd::input::{
    BTN_LEFT, BTN_RIGHT, EV_KEY, EV_LED, EV_REL, EV_SYN, EVENT_SIZE, Event, LED_CAPSL, LED_NUML,
    REL_WHEEL, REL_X, REL_Y,
};
use keyd::sys::{self, UI_DEV_CREATE, UI_SET_EVBIT, UI_SET_KEYBIT, UI_SET_LEDBIT, UI_SET_RELBIT};
use rustix::fs::{Mode, OFlags};

/// One daemon at a time: they share the socket, `/etc/keyd` and the virtual devices' names.
static SERIAL: Mutex<()> = Mutex::new(());

/// Counts the allocations of the threads that ask for it: the daemon's in `no_allocations`.
struct Counting;

static ALLOCATIONS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

thread_local! {
    static COUNTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

// SAFETY: passes everything on to the system allocator; only counts.
#[allow(unsafe_code)]
unsafe impl std::alloc::GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: std::alloc::Layout) -> *mut u8 {
        if COUNTED.with(std::cell::Cell::get) {
            ALLOCATIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        // SAFETY: the caller's contract, passed on.
        unsafe { std::alloc::System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: std::alloc::Layout) {
        // SAFETY: the caller's contract, passed on.
        unsafe { std::alloc::System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: std::alloc::Layout, new_size: usize) -> *mut u8 {
        if COUNTED.with(std::cell::Cell::get) {
            ALLOCATIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        // SAFETY: the caller's contract, passed on.
        unsafe { std::alloc::System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

const KEY_ESC: u16 = 1;
const KEY_1: u16 = 2;
const KEY_2: u16 = 3;
const KEY_3: u16 = 4;
const KEY_BACKSPACE: u16 = 14;
const KEY_A: u16 = 30;
const KEY_S: u16 = 31;
const KEY_D: u16 = 32;
const KEY_F: u16 = 33;
const KEY_G: u16 = 34;
const KEY_H: u16 = 35;
const KEY_J: u16 = 36;
const KEY_K: u16 = 37;
const KEY_L: u16 = 38;
const KEY_ENTER: u16 = 28;
const KEY_C: u16 = 46;
const KEY_B: u16 = 48;
const KEY_X: u16 = 45;
const KEY_CAPSLOCK: u16 = 58;

struct Env {
    rs: PathBuf,
    c: PathBuf,
    _guard: MutexGuard<'static, ()>,
}

fn env() -> Option<Env> {
    std::env::var_os("KEYD_E2E")?;
    let guard = SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    Some(Env {
        rs: std::env::var_os("KEYD_RS_BIN").expect("KEYD_RS_BIN").into(),
        c: std::env::var_os("KEYD_C_BIN").expect("KEYD_C_BIN").into(),
        _guard: guard,
    })
}

fn wait_for<T>(what: &str, timeout: Duration, mut f: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(start.elapsed() < timeout, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// The event device of the input device named `name`.
fn evdev_named(name: &str) -> Option<PathBuf> {
    std::fs::read_dir("/sys/class/input")
        .ok()?
        .flatten()
        .find_map(|e| {
            let n = e.file_name();
            let n = n.to_str()?;
            let dev_name = std::fs::read_to_string(e.path().join("device/name")).ok()?;
            (n.starts_with("event") && dev_name.trim_end() == name)
                .then(|| Path::new("/dev/input").join(n))
        })
}

/// An input device made for the test through uinput.
struct Fake {
    fd: OwnedFd,
    evdev: PathBuf,
}

impl Fake {
    fn new(name: &str, vendor: u16, product: u16, keys: &[u16], rel: &[u16], leds: &[u16]) -> Self {
        let fd = rustix::fs::open(
            "/dev/uinput",
            OFlags::RDWR | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .expect("open /dev/uinput");
        let set = |req, bits: &[u16]| {
            for &b in bits {
                sys::ioctl_int(&fd, req, b.into()).expect("uinput ioctl");
            }
        };
        set(UI_SET_EVBIT, &[EV_SYN, EV_KEY]);
        set(UI_SET_KEYBIT, keys);
        if !rel.is_empty() {
            set(UI_SET_EVBIT, &[EV_REL]);
            set(UI_SET_RELBIT, rel);
        }
        if !leds.is_empty() {
            set(UI_SET_EVBIT, &[EV_LED]);
            set(UI_SET_LEDBIT, leds);
        }
        let dev = keyd::uinput::user_dev(name, vendor, product, &[]);
        assert_eq!(rustix::io::write(&fd, &dev).unwrap(), dev.len());
        sys::ioctl_int(&fd, UI_DEV_CREATE, 0).expect("UI_DEV_CREATE");
        let evdev = wait_for("the test device", Duration::from_secs(2), || {
            evdev_named(name)
        });
        Self { fd, evdev }
    }

    fn keyboard() -> Self {
        let keys: Vec<u16> = (1..=248).collect();
        Self::new(
            "e2e keyboard",
            0x1234,
            0x5678,
            &keys,
            &[],
            &[LED_NUML, LED_CAPSL],
        )
    }

    fn mouse() -> Self {
        Self::new(
            "e2e mouse",
            0x1234,
            0x9abc,
            &[BTN_LEFT, BTN_RIGHT],
            &[REL_X, REL_Y, REL_WHEEL],
            &[],
        )
    }

    fn emit(&self, ty: u16, code: u16, value: i32) {
        let mut b = Vec::new();
        b.extend_from_slice(&Event { ty, code, value }.to_bytes());
        b.extend_from_slice(&Event::SYN.to_bytes());
        keyd::ipc::write_all(&self.fd, &b).unwrap();
    }

    fn key(&self, code: u16, down: bool) {
        self.emit(EV_KEY, code, i32::from(down));
    }

    /// The LED events written to the device, which uinput passes on to its creator.
    fn leds(&self) -> Vec<(u16, i32)> {
        let mut out = Vec::new();
        let mut buf = [0u8; EVENT_SIZE];
        while let Ok(EVENT_SIZE) = rustix::io::read(&self.fd, &mut buf) {
            let e = Event::from_bytes(&buf);
            if e.ty == EV_LED {
                out.push((e.code, e.value));
            }
        }
        out
    }
}

/// A daemon's process, stopped when dropped, by a failed test too, so that the next one can start; and its
/// virtual devices waited out.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = rustix::process::kill_process(
                rustix::process::Pid::from_child(&self.0),
                rustix::process::Signal::TERM,
            );
        }
        let _ = self.0.wait();
        let start = Instant::now();
        while evdev_named("keyd virtual keyboard").is_some()
            && start.elapsed() < Duration::from_secs(5)
        {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

/// A helper process (strace), interrupted and waited for when dropped.
struct Helper(Child);

impl Drop for Helper {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = rustix::process::kill_process(
                rustix::process::Pid::from_child(&self.0),
                rustix::process::Signal::INT,
            );
        }
        let _ = self.0.wait();
    }
}

/// A daemon under test, its log read line by line.
struct Daemon {
    bin: PathBuf,
    child: Running,
    log: Receiver<String>,
    seen: Vec<String>,
    kbd: OwnedFd,
    ptr: OwnedFd,
}

fn write_config(config: &str) {
    let dir = Path::new("/etc/keyd");
    std::fs::create_dir_all(dir).unwrap();
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let _ = std::fs::remove_file(e.path());
    }
    std::fs::write(dir.join("test.conf"), config).unwrap();
}

impl Daemon {
    fn start(bin: &Path, config: &str) -> Self {
        Self::start_with_delays(bin, config, None)
    }

    fn start_with_delays(bin: &Path, config: &str, delays: Option<&str>) -> Self {
        write_config(config);
        let _ = std::fs::remove_file("/tmp/e2e-command");

        let mut command = Command::new(bin);
        command.env_remove("KEYD_GRAB_RETRY_MS");
        if let Some(delays) = delays {
            command.env("KEYD_GRAB_RETRY_MS", delays);
        }
        let mut child = command
            .env("NO_COLOR", "1")
            .env_remove("KEYD_DEBUG")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start the daemon");

        let (tx, log) = channel();
        for r in [
            Box::new(child.stdout.take().unwrap()) as Box<dyn std::io::Read + Send>,
            Box::new(child.stderr.take().unwrap()),
        ] {
            let tx = tx.clone();
            std::thread::spawn(move || {
                for line in BufReader::new(r).lines().map_while(Result::ok) {
                    if tx.send(line).is_err() {
                        break;
                    }
                }
            });
        }

        let child = Running(child);
        // The device node appears just after the device in sysfs.
        let open = |name| {
            wait_for(name, Duration::from_secs(5), || {
                let p = evdev_named(name)?;
                rustix::fs::open(
                    &p,
                    OFlags::RDWR | OFlags::NONBLOCK | OFlags::CLOEXEC,
                    Mode::empty(),
                )
                .ok()
            })
        };
        let kbd = open("keyd virtual keyboard");
        let ptr = open("keyd virtual pointer");

        let mut d = Self {
            bin: bin.to_path_buf(),
            child,
            log,
            seen: Vec::new(),
            kbd,
            ptr,
        };
        d.wait_log("Starting keyd");
        d
    }

    /// Waits for a log line containing `pat`, and returns it.
    fn wait_log(&mut self, pat: &str) -> String {
        if let Some(l) = self.seen.iter().find(|l| l.contains(pat)) {
            return l.clone();
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.log.recv_timeout(left) {
                Ok(l) => {
                    let hit = l.contains(pat);
                    self.seen.push(l.clone());
                    if hit {
                        return l;
                    }
                }
                Err(
                    std::sync::mpsc::RecvTimeoutError::Timeout
                    | std::sync::mpsc::RecvTimeoutError::Disconnected,
                ) => panic!(
                    "{}: no log line with {pat:?}; log:\n{}",
                    self.bin.display(),
                    self.seen.join("\n")
                ),
            }
        }
    }

    /// The id the daemon logged for a device it took, waiting for it.
    fn wait_match(&mut self, name: &str) -> String {
        let l = self.wait_log(&format!("({name})"));
        assert!(
            l.contains("match"),
            "{} did not take {name}: {l}",
            self.bin.display()
        );
        l.split_whitespace().nth(2).unwrap_or_default().to_string()
    }

    /// keyd's client, run with this daemon's binary.
    fn client(&self, args: &[&str]) -> String {
        let out = Command::new(&self.bin)
            .args(args)
            .env("NO_COLOR", "1")
            .output()
            .unwrap();
        format!(
            "exit {} {}",
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).trim_end()
        )
    }

    /// What the virtual devices send until they are quiet for `quiet`, as lines; without repeats, which the kernel
    /// makes up for keys held long (and which would keep them from being quiet).
    fn output(&self, quiet: Duration) -> Vec<String> {
        let start = Instant::now();
        let mut out = Vec::new();
        let mut last = Instant::now();
        let mut buf = [0u8; EVENT_SIZE * 64];
        loop {
            for (name, fd) in [("kbd", &self.kbd), ("ptr", &self.ptr)] {
                while let Ok(n) = rustix::io::read(fd, &mut buf) {
                    if n == 0 {
                        break;
                    }
                    for b in buf[..n].as_chunks::<EVENT_SIZE>().0 {
                        let e = Event::from_bytes(b);
                        if (e.ty == EV_KEY && e.value == 2) || e.ty == EV_SYN {
                            continue;
                        }
                        out.push(format!("{name} {} {} {}", e.ty, e.code, e.value));
                        last = Instant::now();
                    }
                }
            }
            if last.elapsed() >= quiet {
                return out;
            }
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "{}: output does not stop: {out:?}",
                self.bin.display()
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Stops the daemon; returns its exit status if it had already exited.
    fn stop(mut self) -> Option<i32> {
        self.child
            .0
            .try_wait()
            .unwrap()
            .map(|s| s.code().unwrap_or(-1))
    }
}

#[derive(Clone)]
enum Step {
    Key(u16, bool),
    Tap(u16),
    Sleep(u64),
    Client(&'static [&'static str]),
    Mouse(u16, bool),
    Wheel(i32),
}

use Step::{Client, Key, Mouse, Sleep, Tap, Wheel};

/// Plays a scenario against a daemon; returns its transcript, one line per step and its output.
fn play(bin: &Path, config: &str, steps: &[Step]) -> (String, String) {
    let kb = Fake::keyboard();
    let mouse = Fake::mouse();
    let mut d = Daemon::start(bin, config);
    let id = d.wait_match("e2e keyboard");
    let quiet = Duration::from_millis(60);
    let _ = d.output(quiet);

    let mut t = String::new();
    for (i, s) in steps.iter().enumerate() {
        let label = match s {
            Step::Key(c, down) => {
                kb.key(*c, *down);
                format!("key {c} {down}")
            }
            Step::Tap(c) => {
                kb.key(*c, true);
                kb.key(*c, false);
                format!("tap {c}")
            }
            Step::Sleep(ms) => {
                std::thread::sleep(Duration::from_millis(*ms));
                format!("sleep {ms}")
            }
            Step::Client(args) => d.client(args),
            Step::Mouse(c, down) => {
                mouse.emit(EV_KEY, *c, i32::from(*down));
                format!("mouse {c} {down}")
            }
            Step::Wheel(v) => {
                mouse.emit(EV_REL, REL_WHEEL, *v);
                format!("wheel {v}")
            }
        };
        let _ = writeln!(t, "{i}: {label}");
        for l in d.output(quiet) {
            let _ = writeln!(t, "    {l}");
        }
    }

    if Path::new("/tmp/e2e-command").exists() {
        t.push_str("command ran\n");
    }
    assert_eq!(d.stop(), None, "{} exited", bin.display());
    (t, id)
}

/// Plays a scenario against both daemons and compares.
fn compare(env: &Env, config: &str, steps: &[Step]) {
    let (c, c_id) = play(&env.c, config, steps);
    let (rs, rs_id) = play(&env.rs, config, steps);
    // The transcripts, for a look at what was compared.
    if let Some(dir) = std::env::var_os("KEYD_E2E_OUT") {
        let name = std::thread::current()
            .name()
            .unwrap_or("test")
            .replace("::", "-");
        std::fs::write(Path::new(&dir).join(format!("{name}.transcript")), &rs).unwrap();
    }
    assert_eq!(c_id, rs_id, "device ids differ");
    assert!(c == rs, "keyd:\n{c}\nkeyd-rs:\n{rs}");
    // A scenario that nothing comes out of tests nothing.
    assert!(
        rs.contains("    kbd") || rs.contains("    ptr"),
        "no output:\n{rs}"
    );
}

const BASIC: &str = "[ids]
*

[main]
capslock = overload(control, esc)
a = b
s = macro(h e l l o)
d = oneshot(shift)
f = layer(nav)
g = toggle(nav)
j = timeout(k, 150, l)
1 = leftmouse
2 = scrollup
3 = command(touch /tmp/e2e-command)

[nav]
h = left
";

#[test]
#[ignore = "runs as root in a VM: mise run e2e"]
fn basic_bindings() {
    let Some(env) = env() else { return };
    compare(
        &env,
        BASIC,
        &[
            Tap(KEY_A),
            Tap(KEY_CAPSLOCK),
            Key(KEY_CAPSLOCK, true),
            Tap(KEY_C),
            Key(KEY_CAPSLOCK, false),
            Tap(KEY_S),
            Tap(KEY_D),
            Tap(KEY_X),
            Key(KEY_F, true),
            Tap(KEY_H),
            Key(KEY_F, false),
            Tap(KEY_G),
            Tap(KEY_H),
            Tap(KEY_G),
            Tap(KEY_J),
            Sleep(300),
            Key(KEY_J, true),
            Sleep(300),
            Key(KEY_J, false),
            Tap(KEY_1),
            Tap(KEY_2),
            Tap(KEY_3),
            Sleep(100),
        ],
    );
}

#[test]
#[ignore = "runs as root in a VM: mise run e2e"]
fn socket_commands() {
    let Some(env) = env() else { return };
    compare(
        &env,
        "[ids]\n*\n[main]\na = b\n",
        &[
            Tap(KEY_A),
            Client(&["bind", "a = x"]),
            Tap(KEY_A),
            Client(&["bind", "nolayer.a = x"]),
            Client(&["bind", "reset"]),
            Tap(KEY_A),
            Client(&["input", "Hi there é"]),
            Client(&["input", "-t", "2000", "abc"]),
            Client(&["input", "-t", "2000000", "abc"]),
            Client(&["do", "C-a 20ms b"]),
            Client(&["do", "nokey"]),
            Client(&["reload"]),
            Tap(KEY_A),
        ],
    );
}

#[test]
#[ignore = "runs as root in a VM: mise run e2e"]
fn layers_chords_and_mice() {
    let Some(env) = env() else { return };
    compare(
        &env,
        "[ids]
*

[global]
chord_timeout = 40
oneshot_timeout = 500

[main]
j+k = esc
capslock = overload(nav, esc)
d = oneshot(nav)
2 = setlayout(dvorak)

[nav]
h = left
l = macro(C-a 30ms C-e)

[dvorak:layout]
s = o
",
        &[
            Key(KEY_J, true),
            Key(KEY_K, true),
            Key(KEY_J, false),
            Key(KEY_K, false),
            Key(KEY_J, true),
            Sleep(100),
            Key(KEY_J, false),
            Key(KEY_CAPSLOCK, true),
            Tap(KEY_H),
            Tap(KEY_L),
            Key(KEY_CAPSLOCK, false),
            Key(KEY_CAPSLOCK, true),
            Mouse(BTN_LEFT, true),
            Mouse(BTN_LEFT, false),
            Key(KEY_CAPSLOCK, false),
            Tap(KEY_D),
            Sleep(700),
            Tap(KEY_H),
            Tap(KEY_2),
            Tap(KEY_S),
            Wheel(2),
        ],
    );
}

/// A key held when the daemon starts: the device is taken once it is released, and the release reaches the
/// others.
#[test]
#[ignore = "runs as root in a VM: mise run e2e"]
fn key_held_at_start() {
    let Some(env) = env() else { return };
    for bin in [&env.c, &env.rs] {
        let kb = Fake::keyboard();
        // Someone else watching the keyboard: what reaches it.
        let other = rustix::fs::open(
            &kb.evdev,
            OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .unwrap();
        kb.key(KEY_ENTER, true);
        std::thread::sleep(Duration::from_millis(20));

        write_config("[ids]\n*\n[main]\na = b\n");
        let daemon = Running(
            Command::new(bin)
                .env("NO_COLOR", "1")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        std::thread::sleep(Duration::from_millis(300));
        kb.key(KEY_ENTER, false);

        // The release reached the other reader.
        wait_for("the release", Duration::from_secs(2), || {
            let mut buf = [0u8; EVENT_SIZE * 64];
            let mut found = false;
            while let Ok(n) = rustix::io::read(&other, &mut buf) {
                if n == 0 {
                    break;
                }
                found |= buf[..n].as_chunks::<EVENT_SIZE>().0.iter().any(|b| {
                    let e = Event::from_bytes(b);
                    e.ty == EV_KEY && e.code == KEY_ENTER && e.value == 0
                });
            }
            found.then_some(())
        });

        // Then the device is the daemon's: a typed `a` no longer reaches the other reader.
        std::thread::sleep(Duration::from_millis(100));
        kb.key(KEY_A, true);
        kb.key(KEY_A, false);
        std::thread::sleep(Duration::from_millis(50));
        let mut buf = [0u8; EVENT_SIZE * 64];
        let n = rustix::io::read(&other, &mut buf).unwrap_or(0);
        assert_eq!(n, 0, "{}: the device was not taken", bin.display());
        drop(daemon);
    }
}

/// The panic sequence ends both daemons.
#[test]
#[ignore = "runs as root in a VM: mise run e2e"]
fn panic_sequence() {
    let Some(env) = env() else { return };
    for bin in [&env.c, &env.rs] {
        let kb = Fake::keyboard();
        let mut d = Daemon::start(bin, "[ids]\n*\n");
        d.wait_match("e2e keyboard");
        for k in [KEY_BACKSPACE, KEY_ENTER, KEY_ESC] {
            kb.key(k, true);
        }
        let status = wait_for("the daemon to exit", Duration::from_secs(2), || {
            d.child.0.try_wait().unwrap()
        });
        assert_eq!(status.code(), Some(255), "{}", bin.display());
        let _ = d.stop();
    }
}

/// The scheduler policy of a process, from `/proc/<pid>/stat` (field 41; the name before it may hold spaces).
fn sched_policy(stat: &str) -> u32 {
    let after_name = &stat[stat.rfind(')').expect("a stat line") + 2..];
    after_name
        .split(' ')
        .nth(41 - 3)
        .expect("field 41")
        .parse()
        .expect("a policy")
}

/// keyd-rs runs at `SCHED_FIFO`, but what `command()` starts gets the normal policy and SIGPIPE back, as on the
/// static musl build too, where libc can't set either (its `sched_setscheduler` and `posix_spawn`'s scheduler
/// attributes are stubs). keyd's commands inherit both, so only keyd-rs is checked.
#[test]
#[ignore = "runs as root in a VM: mise run e2e"]
fn command_scheduling_and_signals() {
    let Some(env) = env() else { return };
    let out = Path::new("/run/e2e/command.out");
    let _ = std::fs::remove_file(out);
    let kb = Fake::keyboard();
    let mut d = Daemon::start(
        &env.rs,
        "[ids]\n*\n[main]\n3 = command(grep -h -e ^SigIgn -e ^Name /proc/self/status > /run/e2e/command.tmp; \
         cat /proc/self/stat >> /run/e2e/command.tmp; mv /run/e2e/command.tmp /run/e2e/command.out)\n",
    );
    d.wait_match("e2e keyboard");
    let daemon_stat = std::fs::read_to_string(format!("/proc/{}/stat", d.child.0.id())).unwrap();
    assert_eq!(
        sched_policy(&daemon_stat),
        1,
        "the daemon is not SCHED_FIFO: {daemon_stat}"
    );

    kb.key(KEY_3, true);
    kb.key(KEY_3, false);
    let text = wait_for("the command's output", Duration::from_secs(5), || {
        std::fs::read_to_string(out).ok()
    });
    let _ = d.stop();
    let stat = text
        .lines()
        .find(|l| l.contains(") "))
        .expect("cat's stat line");
    assert_eq!(
        sched_policy(stat),
        0,
        "the command is not SCHED_OTHER:\n{text}"
    );
    let ignored = text
        .lines()
        .find_map(|l| l.strip_prefix("SigIgn:"))
        .expect("SigIgn")
        .trim();
    assert_eq!(
        u64::from_str_radix(ignored, 16).unwrap(),
        0,
        "the command ignores signals:\n{text}"
    );
}

/// LEDs set on the virtual keyboard reach the keyboards it stands for, and `layer_indicator` lights capslock.
#[test]
#[ignore = "runs as root in a VM: mise run e2e"]
fn leds() {
    let Some(env) = env() else { return };
    let mut results = Vec::new();
    for bin in [&env.c, &env.rs] {
        let kb = Fake::keyboard();
        let mut d = Daemon::start(
            bin,
            "[ids]\n*\n[global]\nlayer_indicator = 1\n[main]\ng = toggle(nav)\n[nav]\n",
        );
        d.wait_match("e2e keyboard");
        let _ = kb.leds();

        keyd::ipc::write_all(
            &d.kbd,
            &Event {
                ty: EV_LED,
                code: LED_NUML,
                value: 1,
            }
            .to_bytes(),
        )
        .unwrap();
        keyd::ipc::write_all(&d.kbd, &Event::SYN.to_bytes()).unwrap();
        std::thread::sleep(Duration::from_millis(50));
        let propagated = kb.leds();

        kb.key(KEY_G, true);
        kb.key(KEY_G, false);
        std::thread::sleep(Duration::from_millis(50));
        let indicator = kb.leds();
        results.push((propagated, indicator));
        let _ = d.stop();
    }
    assert_eq!(results[0], results[1]);
    assert_eq!(results[1].1, vec![(LED_CAPSL, 1)], "{results:?}");
}

/// `keyd listen` tells the layer changes.
#[test]
#[ignore = "runs as root in a VM: mise run e2e"]
fn listen() {
    let Some(env) = env() else { return };
    let mut results = Vec::new();
    for bin in [&env.c, &env.rs] {
        let kb = Fake::keyboard();
        let mut d = Daemon::start(
            bin,
            "[ids]\n*\n[main]\nf = layer(nav)\ng = toggle(nav)\n[nav]\n",
        );
        d.wait_match("e2e keyboard");
        kb.key(KEY_F, true);
        kb.key(KEY_F, false);
        let _ = d.output(Duration::from_millis(30));

        let listener = Command::new(bin)
            .arg("listen")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(100));
        kb.key(KEY_G, true);
        kb.key(KEY_G, false);
        kb.key(KEY_F, true);
        kb.key(KEY_F, false);
        std::thread::sleep(Duration::from_millis(100));
        let _ = rustix::process::kill_process(
            rustix::process::Pid::from_child(&listener),
            rustix::process::Signal::TERM,
        );
        let out = listener.wait_with_output().unwrap();
        results.push(String::from_utf8_lossy(&out.stdout).into_owned());
        let _ = d.stop();
    }
    assert_eq!(results[0], results[1]);
    assert_eq!(results[1], "/main\n+nav\n+nav\n-nav\n");
}

fn grab_keyboard(kbd: &Fake, mode: OFlags) -> OwnedFd {
    let other = rustix::fs::open(
        &kbd.evdev,
        mode | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .unwrap();
    sys::ioctl_int(&other, sys::EVIOCGRAB, 1).unwrap();

    other
}

/// A close must suffice without any new input. A bystander closing the device while it is
/// still busy must neither start polling nor log another warning.
#[test]
#[ignore = "runs as root in a VM: mise run e2e"]
fn grabbed_by_another_program_close() {
    let Some(env) = env() else { return };
    let kbd = Fake::keyboard();
    let other = grab_keyboard(&kbd, OFlags::RDONLY);
    let mut d = Daemon::start(&env.rs, "[ids]\n*\n[main]\na = b\n");
    d.wait_log("Failed to grab");
    drop(std::fs::File::open(&kbd.evdev).unwrap());
    std::thread::sleep(Duration::from_millis(200));
    let calls = syscalls_during(d.child.0.id(), || {
        std::thread::sleep(Duration::from_millis(1200));
    });
    assert!(
        !calls
            .iter()
            .any(|(name, _)| matches!(name.as_str(), "ioctl" | "timerfd_settime")),
        "{calls:?}"
    );

    let start = Instant::now();
    drop(other);
    d.wait_match("e2e keyboard");
    assert!(start.elapsed() < Duration::from_millis(500));
    assert_eq!(
        d.seen
            .iter()
            .filter(|l| l.contains("Failed to grab"))
            .count(),
        1
    );
    assert_remapped(&kbd, &d);
}

/// A custom delay applies only to the closed device. A second keyboard works while the first is busy.
#[test]
#[ignore = "runs as root in a VM: mise run e2e"]
fn grabbed_by_another_program_custom_delay() {
    let Some(env) = env() else { return };
    let kbd = Fake::keyboard();
    let other = grab_keyboard(&kbd, OFlags::RDWR);
    let keys: Vec<u16> = (1..=248).collect();
    let second = Fake::new("second keyboard", 0x1234, 0x5679, &keys, &[], &[]);
    let mut d = Daemon::start_with_delays(&env.rs, "[ids]\n*\n[main]\na = b\n", Some("250"));
    d.wait_log("Failed to grab");
    d.wait_match("second keyboard");
    assert_remapped(&second, &d);

    let start = Instant::now();
    drop(other);
    d.wait_match("e2e keyboard");
    assert!(start.elapsed() >= Duration::from_millis(240));
    assert_remapped(&kbd, &d);
}

/// An explicit ungrab leaves the file open. The next press and release pass through unchanged.
#[test]
#[ignore = "runs as root in a VM: mise run e2e"]
fn grabbed_by_another_program() {
    let Some(env) = env() else { return };
    let kbd = Fake::keyboard();
    let other = grab_keyboard(&kbd, OFlags::RDWR);
    let mut d = Daemon::start(&env.rs, "[ids]\n*\n[main]\na = b\n");
    d.wait_log("Failed to grab");

    // A snapshot on reload sees S held, but only the other program sees its release.
    kbd.key(KEY_S, true);
    assert!(d.client(&["reload"]).starts_with("exit 0"));
    kbd.key(KEY_S, false);
    sys::ioctl_int(&other, sys::EVIOCGRAB, 0).unwrap();
    std::thread::sleep(Duration::from_millis(1100));
    kbd.key(KEY_A, true);
    assert_eq!(d.output(Duration::from_millis(100)), Vec::<String>::new());
    kbd.key(KEY_A, false);
    d.wait_match("e2e keyboard");
    let mut buf = [0; EVENT_SIZE];
    let mut keys = Vec::new();
    while let Ok(EVENT_SIZE) = rustix::io::read(&other, &mut buf) {
        let ev = Event::from_bytes(&buf);
        if ev.ty == EV_KEY && ev.code == KEY_A {
            keys.push(ev.value);
        }
    }
    assert_eq!(keys, [1, 0]);
    assert_remapped(&kbd, &d);
}

fn assert_remapped(kbd: &Fake, d: &Daemon) {
    kbd.key(KEY_A, true);
    kbd.key(KEY_A, false);
    let mut buf = [0u8; EVENT_SIZE];
    let mut keys = Vec::new();
    wait_for("the remapped key", Duration::from_secs(2), || {
        while let Ok(EVENT_SIZE) = rustix::io::read(&d.kbd, &mut buf) {
            let e = Event::from_bytes(&buf);
            if e.ty == EV_KEY {
                keys.push((e.code, e.value));
            }
        }
        (keys.len() >= 2).then_some(())
    });
    assert_eq!(keys, [(KEY_B, 1), (KEY_B, 0)]);
}

/// keyd-rs only: keys held on a device that goes away are released (keyd leaves them pressed).
#[test]
#[ignore = "runs as root in a VM: mise run e2e"]
fn device_removed_while_held() {
    let Some(env) = env() else { return };
    let kb = Fake::keyboard();
    let mut d = Daemon::start(&env.rs, "[ids]\n*\n[main]\ncapslock = layer(control)\n");
    d.wait_match("e2e keyboard");
    kb.key(KEY_CAPSLOCK, true);
    assert_eq!(d.output(Duration::from_millis(30)), ["kbd 1 29 1"]);
    drop(kb);
    assert_eq!(d.output(Duration::from_millis(100)), ["kbd 1 29 0"]);
    let _ = d.stop();
}

/// Key to output latency through each daemon, from the kernel's time stamps of the input and output events.
#[test]
#[ignore = "runs as root in a VM: mise run e2e"]
fn latency() {
    let Some(env) = env() else { return };
    let mut report = String::new();
    for bin in [&env.c, &env.rs] {
        let kb = Fake::keyboard();
        let mut d = Daemon::start(bin, "[ids]\n*\n[main]\na = b\n");
        d.wait_match("e2e keyboard");
        let _ = d.output(Duration::from_millis(30));

        let mut lat = Vec::new();
        for i in 0..2000 {
            // The device is the daemon's, so nobody else sees its events: the input time is the time of the write,
            // on the clock evdev stamps events with by default.
            let t = rustix::time::clock_gettime(rustix::time::ClockId::Realtime);
            let t_in = t.tv_sec * 1_000_000 + t.tv_nsec / 1000;
            kb.key(KEY_A, i % 2 == 0);
            let t_out = wait_for("an event", Duration::from_secs(1), || {
                let mut b = [0u8; EVENT_SIZE];
                match rustix::io::read(&d.kbd, &mut b) {
                    Ok(EVENT_SIZE) => {
                        let e = Event::from_bytes(&b);
                        // The struct timeval that starts the event.
                        let sec = i64::from_ne_bytes(b[..8].try_into().unwrap());
                        let usec = i64::from_ne_bytes(b[8..16].try_into().unwrap());
                        (e.ty == EV_KEY && e.value != 2).then_some(sec * 1_000_000 + usec)
                    }
                    _ => None,
                }
            });
            lat.push(t_out - t_in);
            // The SYN after it.
            let mut b = [0u8; EVENT_SIZE * 8];
            let _ = rustix::io::read(&d.kbd, &mut b);
        }
        lat.sort_unstable();
        let p = |permille: usize| lat[(lat.len() - 1) * permille / 1000];
        let _ = writeln!(
            report,
            "{}: median {} µs, p99 {} µs, max {} µs",
            bin.display(),
            p(500),
            p(990),
            p(1000)
        );
        let _ = d.stop();
    }
    let _ = std::io::Write::write_all(&mut std::io::stderr(), report.as_bytes());
    if let Some(dir) = std::env::var_os("KEYD_E2E_OUT") {
        std::fs::write(Path::new(&dir).join("latency.report"), report).unwrap();
    }
}

/// The daemon allocates nothing once running, whatever the keys do: it runs here, in this process, on a thread
/// whose allocations are counted, while a scenario that reaches every kind of action plays.
#[test]
#[ignore = "runs as root in a VM: mise run e2e"]
#[allow(clippy::too_many_lines)]
fn no_allocations() {
    let Some(_env) = env() else { return };
    let kb = Fake::keyboard();
    let mouse = Fake::mouse();

    let dir = Path::new("/run/e2e/alloc");
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(
        dir.join("test.conf"),
        "[ids]
*
1234:9abc

[global]
layer_indicator = 1
chord_timeout = 30
macro_repeat_timeout = 50

[main]
capslock = overload(nav, esc)
a = b
s = macro(h e l l o 5ms C-a)
d = oneshot(shift)
f = layer(nav)
g = toggle(nav)
j = timeout(k, 20, l)
h = lettermod(nav, h, 20, 40)
k+l = esc
1 = leftmouse
2 = scrollup
3 = command(true)
4 = swap(nav)
5 = scrollt(2)
0 = scroll(3)
6 = setlayout(dvorak)
7 = clear()
8 = overloadt(nav, x, 20)
9 = M-tab

[nav]
h = left
s = macro2(10, 5, C-c)
x = é

[dvorak:layout]
q = '
",
    )
    .unwrap();

    std::thread::spawn(|| {
        let paths = keyd::daemon::Paths {
            config_dir: "/run/e2e/alloc".into(),
            socket: "/run/e2e/alloc.sock".into(),
            ..keyd::daemon::Paths::default()
        };
        let daemon = keyd::daemon::Daemon::new(paths);
        COUNTED.with(|c| c.set(true));
        daemon.run();
    });

    let open = |name| {
        wait_for(name, Duration::from_secs(5), || {
            let p = evdev_named(name)?;
            rustix::fs::open(
                &p,
                OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .ok()
        })
    };
    let vkbd = open("keyd virtual keyboard");
    // What comes out, counted as it comes: the device's queue holds only so much.
    let out = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let start_counting = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    // Taken once `a` comes out as `b`.
    wait_for("the keyboard to be taken", Duration::from_secs(5), || {
        kb.key(KEY_A, true);
        kb.key(KEY_A, false);
        std::thread::sleep(Duration::from_millis(10));
        let mut b = [0u8; EVENT_SIZE * 64];
        let n = rustix::io::read(&vkbd, &mut b).unwrap_or(0);
        b[..n]
            .as_chunks::<EVENT_SIZE>()
            .0
            .iter()
            .any(|e| Event::from_bytes(e).code == 48)
            .then_some(())
    });

    // A listener: layer changes are written to it.
    let listener = keyd::ipc::connect(Path::new("/run/e2e/alloc.sock")).unwrap();
    keyd::ipc::write_all(
        &listener,
        &keyd::ipc::Message::new(keyd::ipc::LAYER_LISTEN, 0, b"").0,
    )
    .unwrap();
    std::thread::sleep(Duration::from_millis(50));

    {
        let (vkbd, out, start) = (vkbd, out.clone(), start_counting.clone());
        std::thread::spawn(move || {
            let mut b = [0u8; EVENT_SIZE * 64];
            let mut fds = [rustix::event::PollFd::new(
                &vkbd,
                rustix::event::PollFlags::IN,
            )];
            loop {
                let _ = rustix::event::poll(&mut fds, None);
                if let Ok(n) = rustix::io::read(&vkbd, &mut b)
                    && start.load(std::sync::atomic::Ordering::Relaxed)
                {
                    out.fetch_add(n / EVENT_SIZE, std::sync::atomic::Ordering::Relaxed);
                }
            }
        });
    }
    start_counting.store(true, std::sync::atomic::Ordering::Relaxed);

    let before = ALLOCATIONS.load(std::sync::atomic::Ordering::Relaxed);
    let tap = |k| {
        kb.key(k, true);
        kb.key(k, false);
    };
    let ms = |n| std::thread::sleep(Duration::from_millis(n));
    for _ in 0..3 {
        for k in [
            KEY_A, KEY_S, KEY_D, KEY_X, KEY_G, KEY_H, KEY_G, KEY_J, KEY_K, KEY_L, KEY_1, KEY_2,
            KEY_3,
        ] {
            tap(k);
        }
        ms(60);
        kb.key(KEY_CAPSLOCK, true);
        tap(KEY_H);
        tap(KEY_S);
        tap(KEY_X);
        kb.key(KEY_CAPSLOCK, false);
        kb.key(KEY_J, true);
        ms(40);
        kb.key(KEY_J, false);
        kb.key(KEY_K, true);
        kb.key(KEY_L, true);
        kb.key(KEY_K, false);
        kb.key(KEY_L, false);
        kb.key(KEY_H, true);
        ms(60);
        kb.key(KEY_H, false);
        for k in [4, 5, 6, 7, 8, 9, 10, 11] {
            tap(k);
        }
        mouse.emit(EV_REL, REL_X, 5);
        mouse.emit(EV_REL, REL_Y, -3);
        mouse.emit(EV_REL, REL_WHEEL, 1);
        mouse.emit(EV_KEY, BTN_LEFT, 1);
        mouse.emit(EV_KEY, BTN_LEFT, 0);
        tap(6);
        mouse.emit(EV_REL, REL_Y, 7);
        tap(6);
        // A held key, repeated by the virtual keyboard's autorepeat, and the macro's repeat.
        kb.key(KEY_CAPSLOCK, true);
        kb.key(KEY_S, true);
        ms(120);
        kb.key(KEY_S, false);
        kb.key(KEY_CAPSLOCK, false);
        tap(9);
        ms(60);
    }
    ms(100);
    let after = ALLOCATIONS.load(std::sync::atomic::Ordering::Relaxed);

    // The scenario did reach the daemon: its output is there.
    let events = out.load(std::sync::atomic::Ordering::Relaxed);
    assert!(events > 100, "{events} events out");
    assert_eq!(after - before, 0, "the daemon allocated");
}

/// The system calls a process makes while `f` runs, by name, from strace.
fn syscalls_during(pid: u32, f: impl FnOnce()) -> Vec<(String, u32)> {
    let file = "/run/e2e/strace";
    let _ = std::fs::remove_file(file);
    let strace = Helper(
        Command::new("strace")
            .args(["-f", "-c", "-S", "calls", "-o", file, "-p"])
            .arg(pid.to_string())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("strace"),
    );
    std::thread::sleep(Duration::from_millis(300));
    f();
    std::thread::sleep(Duration::from_millis(100));
    // strace writes its summary when interrupted.
    drop(strace);

    // "% time  seconds  usecs/call  calls  [errors]  syscall" rows, then a total.
    std::fs::read_to_string(file)
        .unwrap()
        .lines()
        .filter_map(|line| {
            let f: Vec<&str> = line.split_whitespace().collect();
            let calls = f.get(3)?.parse::<u32>().ok()?;
            (f.len() >= 5).then(|| (f[f.len() - 1].to_string(), calls))
        })
        .collect()
}

fn total(rows: &[(String, u32)]) -> u32 {
    rows.iter().find(|r| r.0 == "total").map_or(0, |r| r.1)
}

/// The system calls each daemon makes for a key event (200 taps of a remapped key), and for the movements of
/// a mouse that no config takes; keyd-rs makes at most one wait, one read and one write a key, and nothing for
/// the mouse, whose movements the kernel keeps from it.
#[test]
#[ignore = "runs as root in a VM: mise run e2e"]
fn syscalls() {
    let Some(env) = env() else { return };
    let mut report = String::new();
    let taps = 200u32;
    let events = f64::from(taps * 2);
    for bin in [&env.c, &env.rs] {
        let kb = Fake::keyboard();
        let mouse = Fake::mouse();
        let mut d = Daemon::start(bin, "[ids]\n*\n[main]\na = b\n");
        d.wait_match("e2e keyboard");
        d.wait_log("(e2e mouse)");
        let pid = d.child.0.id();

        let keys = syscalls_during(pid, || {
            for _ in 0..taps {
                kb.key(KEY_A, true);
                std::thread::sleep(Duration::from_millis(1));
                kb.key(KEY_A, false);
                std::thread::sleep(Duration::from_millis(1));
            }
        });
        let moves = syscalls_during(pid, || {
            for i in 0..400 {
                mouse.emit(EV_REL, REL_X, if i % 2 == 0 { 3 } else { -3 });
                std::thread::sleep(Duration::from_micros(500));
            }
        });

        let breakdown = keys
            .iter()
            .filter(|r| r.0 != "total")
            .map(|r| format!("{} {:.1}", r.0, f64::from(r.1) / events))
            .collect::<Vec<_>>()
            .join(", ");
        let _ = writeln!(
            report,
            "{}: {:.1} system calls per key event ({breakdown}); {} for 400 movements of an ignored mouse",
            bin.display(),
            f64::from(total(&keys)) / events,
            total(&moves)
        );
        if *bin == env.rs {
            // Fewer when events come together: what a device has queued is read, and written, at once.
            assert!(f64::from(total(&keys)) <= events * 3.0, "{keys:?}");
            assert_eq!(total(&moves), 0, "{moves:?}");
        }
        let _ = d.stop();
    }
    let _ = std::io::Write::write_all(&mut std::io::stderr(), report.as_bytes());
    if let Some(dir) = std::env::var_os("KEYD_E2E_OUT") {
        std::fs::write(Path::new(&dir).join("syscalls.report"), report).unwrap();
    }
}

/// A keyboard plugged in after the daemon started (found through inotify), then a changed config and a reload.
#[test]
#[ignore = "runs as root in a VM: mise run e2e"]
fn hotplug_and_reload() {
    let Some(env) = env() else { return };
    let mut transcripts = Vec::new();
    for bin in [&env.c, &env.rs] {
        let mut d = Daemon::start(bin, "[ids]\n*\n[main]\na = b\n");
        let kb = Fake::keyboard();
        d.wait_match("e2e keyboard");
        let quiet = Duration::from_millis(60);
        let _ = d.output(quiet);

        let mut t = Vec::new();
        kb.key(KEY_A, true);
        kb.key(KEY_A, false);
        t.extend(d.output(quiet));

        write_config("[ids]\n*\n[main]\na = c\ns = layer(control)\n");
        t.push(d.client(&["reload"]));
        // The keyboard is taken again, by the new config.
        d.seen.clear();
        d.wait_match("e2e keyboard");
        let _ = d.output(quiet);
        kb.key(KEY_A, true);
        kb.key(KEY_A, false);
        kb.key(KEY_S, true);
        kb.key(KEY_X, true);
        kb.key(KEY_X, false);
        kb.key(KEY_S, false);
        t.extend(d.output(quiet));
        transcripts.push(t);
        let _ = d.stop();
    }
    assert_eq!(transcripts[0], transcripts[1]);
    assert!(
        transcripts[1].iter().any(|l| l == "kbd 1 46 1"),
        "{transcripts:?}"
    );
}

/// keyd-rs only: events the kernel dropped (the daemon stopped while a flood came) are made up for: a key held
/// before, and released within what was dropped, does not stay pressed (keyd leaves it so).
#[test]
#[ignore = "runs as root in a VM: mise run e2e"]
fn dropped_events() {
    let Some(env) = env() else { return };
    let kb = Fake::keyboard();
    let mut d = Daemon::start(&env.rs, "[ids]\n*\n[main]\ncapslock = layer(control)\n");
    d.wait_match("e2e keyboard");
    kb.key(KEY_CAPSLOCK, true);
    assert_eq!(d.output(Duration::from_millis(30)), ["kbd 1 29 1"]);

    let pid = rustix::process::Pid::from_child(&d.child.0);
    rustix::process::kill_process(pid, rustix::process::Signal::STOP).unwrap();
    // Far more than a client's buffer holds; the release in the middle of it.
    for i in 0..2000 {
        if i == 1000 {
            kb.key(KEY_CAPSLOCK, false);
        }
        kb.key(KEY_X, i % 2 == 0);
    }
    kb.key(KEY_X, false);
    rustix::process::kill_process(pid, rustix::process::Signal::CONT).unwrap();
    let _ = d.output(Duration::from_millis(100));

    let vkbd = keyd::evdev::Device::open(&evdev_named("keyd virtual keyboard").unwrap())
        .unwrap()
        .unwrap();
    let mut held = [0u8; keyd::input::KEY_BITS_LEN];
    vkbd.key_state(&mut held).unwrap();
    assert!(held.iter().all(|&b| b == 0), "keys held: {held:?}");
    let _ = d.stop();
}

/// `keyd monitor` prints the same key events, under the same device ids, as keyd's.
#[test]
#[ignore = "runs as root in a VM: mise run e2e"]
fn monitor() {
    let Some(env) = env() else { return };
    let kb = Fake::keyboard();
    let mut outputs = Vec::new();
    for bin in [&env.c, &env.rs] {
        let mut m = Command::new(bin)
            .arg("monitor")
            .env("NO_COLOR", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(200));
        for k in [KEY_A, KEY_CAPSLOCK, KEY_1] {
            kb.key(k, true);
            kb.key(k, false);
        }
        std::thread::sleep(Duration::from_millis(100));
        let _ = rustix::process::kill_process(
            rustix::process::Pid::from_child(&m),
            rustix::process::Signal::TERM,
        );
        let _ = m.wait();
        let mut text = String::new();
        std::io::Read::read_to_string(&mut m.stdout.take().unwrap(), &mut text).unwrap();
        // The devices are listed in directory order, which can differ: the key events only.
        let keys: Vec<String> = text
            .lines()
            .filter(|l| l.starts_with("e2e keyboard\t"))
            .map(String::from)
            .collect();
        assert!(text.contains("device added: "), "{text}");
        outputs.push(keys);
    }
    assert_eq!(outputs[0], outputs[1]);
    assert_eq!(outputs[1].len(), 6, "{:?}", outputs[1]);
}

/// keyd's client works with keyd-rs's daemon, and keyd-rs's with keyd's: the socket protocol is the same.
#[test]
#[ignore = "runs as root in a VM: mise run e2e"]
fn mixed_clients() {
    let Some(env) = env() else { return };
    for (daemon, client) in [(&env.rs, &env.c), (&env.c, &env.rs)] {
        let kb = Fake::keyboard();
        let mut d = Daemon::start(daemon, "[ids]\n*\n[main]\na = b\n");
        d.wait_match("e2e keyboard");
        let quiet = Duration::from_millis(60);
        let _ = d.output(quiet);
        let run = |args: &[&str]| {
            let out = Command::new(client)
                .args(args)
                .env("NO_COLOR", "1")
                .output()
                .unwrap();
            (
                out.status.code(),
                String::from_utf8_lossy(&out.stdout).trim_end().to_string(),
            )
        };

        assert_eq!(run(&["bind", "a = x"]).0, Some(0));
        kb.key(KEY_A, true);
        kb.key(KEY_A, false);
        assert_eq!(
            d.output(quiet),
            ["kbd 1 45 1", "kbd 1 45 0"],
            "{} <- {}",
            daemon.display(),
            client.display()
        );
        assert_eq!(
            run(&["bind", "nolayer.a = x"]),
            (Some(255), "nolayer is not a valid layer".into())
        );
        assert_eq!(run(&["input", "hi"]).0, Some(0));
        assert_eq!(
            d.output(quiet),
            ["kbd 1 35 1", "kbd 1 35 0", "kbd 1 23 1", "kbd 1 23 0"]
        );
        assert_eq!(run(&["reload"]).0, Some(0));
        let _ = d.stop();
    }
}
