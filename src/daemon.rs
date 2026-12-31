//! The daemon (keyd's `daemon.c` and `evloop.c`): one thread around epoll. Devices, the socket and its clients,
//! the device directory and one timer are all in the same epoll set; nothing blocks.
//!
//! The path of a key: the device's file is readable, one `read` takes all its queued events, each goes through
//! its keyboard (`keyboard.rs`), and what comes out is written to the virtual keyboard in one `write` (see
//! `output.rs`). Nothing on that path allocates.

use std::io;
use std::mem::MaybeUninit;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

use rustix::event::epoll;
use rustix::fs::inotify;
use rustix::net::SocketFlags;
use rustix::time::{Itimerspec, TimerfdClockId, TimerfdFlags, TimerfdTimerFlags, Timespec};

use crate::config::{Config, Diagnostics, ID_KEY, ID_KEYBOARD, ID_MOUSE, ID_TRACKPAD, LayerType};
use crate::evdev::{CAP_KEY, CAP_KEYBOARD, CAP_MOUSE, CAP_MOUSE_ABS, Device, DeviceEvent, Filter};
use crate::input::{EV_SYN, EVENT_SIZE, Event, KEY_BITS_LEN, LED_CAPSL, SYN_DROPPED, SYN_REPORT};
use crate::ipc::{self, MESSAGE_SIZE, Message};
use crate::keyboard::{self, Keyboard, LayerChange};
use crate::keys::{
    KEYD_BACKSPACE, KEYD_ENTER, KEYD_ESC, KEYD_EXTERNAL_MOUSE_BUTTON, KEYD_LEFTSHIFT,
    KEYD_SCROLL_DOWN, KEYD_SCROLL_LEFT, KEYD_SCROLL_RIGHT, KEYD_SCROLL_UP, KEYD_SPACE, KEYD_TAB,
    MOD_SHIFT,
};
use crate::log;
use crate::output::{Output, now_ns};
use crate::uinput::VirtualDevices;

pub const MAX_DEVICES: usize = 64;
const MAX_CONNECTIONS: usize = 64;
const MAX_LISTENERS: usize = 32;
/// keyd gives a client a second to send its request.
const CLIENT_TIMEOUT_MS: i64 = 1000;
/// Scroll steps taken from one wheel event: a device can report any value.
const MAX_SCROLL_TICKS: i32 = 64;

const T_TIMER: u64 = 1;
const T_INOTIFY: u64 = 2;
const T_SERVER: u64 = 3;
const T_DEVICE: u64 = 4;
const T_CONN: u64 = 5;
const T_LISTENER: u64 = 6;

/// An epoll token: what the file is, its slot, and the slot's generation, so that an event for a file that has
/// been closed (and whose number or slot was reused) in the same round is recognized and dropped.
fn token(kind: u64, slot: usize, generation: u32) -> epoll::EventData {
    epoll::EventData::new_u64(kind << 56 | (slot as u64) << 32 | u64::from(generation))
}

fn untoken(data: epoll::EventData) -> (u64, usize, u32) {
    let v = data.u64();
    (
        v >> 56,
        usize::try_from(v >> 32 & 0xff_ffff).unwrap_or(usize::MAX),
        (v & 0xffff_ffff) as u32,
    )
}

pub struct Paths {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub socket: PathBuf,
    pub input_dir: PathBuf,
}

impl Default for Paths {
    fn default() -> Self {
        Self {
            config_dir: "/etc/keyd".into(),
            data_dir: "/usr/share/keyd".into(),
            socket: ipc::SOCKET_PATH.into(),
            input_dir: "/dev/input".into(),
        }
    }
}

/// The milliseconds of keyd's clock (`CLOCK_MONOTONIC`, truncated).
fn now_ms() -> i64 {
    i64::try_from(now_ns() / 1_000_000).unwrap_or(i64::MAX)
}

struct ConfigEnt {
    kbd: Keyboard,
    /// When the keyboard wants its timeout, in ms. keyd keeps one, for the keyboard that saw the last event:
    /// another keyboard's pending timeout was lost.
    deadline: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DevState {
    /// keyd's own virtual devices: only their LEDs matter.
    Virtual,
    /// Watched but not remapped.
    Ignored,
    /// To be grabbed once no key is held: keys held during the grab would stay pressed for everyone else.
    AwaitingGrab,
    Grabbed,
}

struct Dev {
    dev: Device,
    generation: u32,
    state: DevState,
    /// The keyboard, when grabbed (keyd's `dev->data`).
    kbd: Option<usize>,
    /// The keyd codes the device has pressed on its keyboard and not released.
    held: [bool; 256],
    warned_busy: bool,
    /// Deadline after a close and the index of the next delay.
    retry: Option<(i64, usize)>,
    /// After `SYN_DROPPED`: the events up to the next report are incomplete.
    dropping: bool,
}

struct Conn {
    fd: OwnedFd,
    generation: u32,
    buf: Box<Message>,
    len: usize,
    deadline: i64,
    /// Waiting for the output its request made before the reply goes out.
    replying: bool,
}

/// Lines to listeners: `/layout`, `+layer` and `-layer`.
fn layer_line<'a>(buf: &'a mut [u8; 80], prefix: u8, name: &[u8]) -> &'a [u8] {
    let n = name.len().min(buf.len() - 2);
    buf[0] = prefix;
    buf[1..=n].copy_from_slice(&name[..n]);
    buf[n + 1] = b'\n';
    &buf[..n + 2]
}

/// Writes a line to every listener, and drops those that don't take it whole at once. keyd waits up to 50 ms
/// for each slow one, holding up the keyboard.
fn notify(listeners: &mut [Option<OwnedFd>; MAX_LISTENERS], line: &[u8]) {
    for slot in listeners.iter_mut() {
        if let Some(fd) = slot {
            let ok = matches!(
                rustix::net::send(&*fd, line, rustix::net::SendFlags::NOSIGNAL | rustix::net::SendFlags::DONTWAIT),
                Ok(n) if n == line.len()
            );
            if !ok {
                *slot = None;
            }
        }
    }
}

/// A keyboard's output: the daemon's output, plus the devices for the layer indicator and the listeners.
struct KbdOut<'a> {
    idx: usize,
    out: &'a mut Output,
    devices: &'a [Option<Dev>],
    listeners: &'a mut [Option<OwnedFd>; MAX_LISTENERS],
}

impl keyboard::Output for KbdOut<'_> {
    fn send_key(&mut self, code: u8, pressed: bool) {
        self.out.key(code, pressed);
    }

    fn sleep_us(&mut self, us: u64) {
        self.out.sleep_us(us);
    }

    fn layer_changed(&mut self, c: LayerChange<'_>) {
        if let Some(on) = c.indicator {
            for d in self.devices.iter().flatten() {
                if d.state == DevState::Grabbed && d.kbd == Some(self.idx) {
                    d.dev.set_led(LED_CAPSL, i32::from(on));
                }
            }
        }

        if self.listeners.iter().all(Option::is_none) {
            return;
        }

        let prefix = match (c.kind, c.active) {
            (LayerType::Layout, _) => b'/',
            (_, true) => b'+',
            (_, false) => b'-',
        };
        let mut buf = [0; 80];
        notify(self.listeners, layer_line(&mut buf, prefix, c.name));
    }

    fn run_command(&mut self, cmd: &[u8]) {
        self.out.command(cmd);
    }
}

pub struct Daemon {
    paths: Paths,
    epoll: OwnedFd,
    timer: OwnedFd,
    timer_armed: Option<u64>,
    inotify: OwnedFd,
    watching_closes: bool,
    grab_delays: Vec<u32>,
    server: ipc::Server,
    accepting: bool,
    configs: Vec<ConfigEnt>,
    active_kbd: Option<usize>,
    devices: Vec<Option<Dev>>,
    conns: Vec<Option<Conn>>,
    listeners: [Option<OwnedFd>; MAX_LISTENERS],
    generation: u32,
    out: Output,
    /// Enter, backspace and escape held: the panic sequence.
    panic: [bool; 3],
}

/// Sets what a device's file receives. Kernels before 4.4 lack the filters: everything then arrives, and is dealt
/// with all the same.
fn set_filter(dev: &mut Device, filter: Filter) {
    if let Err(e) = dev.set_filter(filter) {
        crate::debug!(1, "event filter of {}: {e}", dev.path.display());
    }
}

fn fatal(what: &str, e: impl std::fmt::Display) -> ! {
    log::die(&format!("{what}: {e}"))
}

impl Daemon {
    /// Sets up the daemon: the socket (which fails if another daemon runs), the virtual devices, real-time
    /// scheduling, locked memory, then the configs and devices, as keyd does.
    #[must_use]
    pub fn new(paths: Paths) -> Self {
        let grab_delays = match std::env::var("KEYD_GRAB_RETRY_MS") {
            Ok(value) => value
                .split(',')
                .map(str::parse::<u32>)
                .collect::<Result<Vec<_>, _>>()
                .unwrap_or_else(|_| {
                    log::die("KEYD_GRAB_RETRY_MS expects comma-separated delays in milliseconds")
                }),
            Err(std::env::VarError::NotPresent) => vec![10, 50],
            Err(e) => fatal("KEYD_GRAB_RETRY_MS", e),
        };

        let group = crate::sys::group_id(c"keyd").ok().flatten();
        if group.is_none() {
            log::log(
                "WARNING: failed to set effective group to \"keyd\" (make sure the group exists)\n",
            );
        }

        let server = match ipc::Server::create(&paths.socket, group) {
            Ok(s) => s,
            Err(ipc::ServerError::Locked) => log::die(&format!(
                "failed to create {} (another instance already running?)",
                paths.socket.display()
            )),
            Err(ipc::ServerError::Io(what, e)) => {
                fatal(&format!("{what} {}", paths.socket.display()), e)
            }
        };

        let vkbd = VirtualDevices::create()
            .unwrap_or_else(|e| fatal("failed to create the uinput devices", e));

        if let Err(e) = crate::sys::ignore_child_and_pipe_signals() {
            fatal("signal", e);
        }
        if let Err(e) = crate::sys::set_fifo_scheduler(49) {
            fatal("sched_setscheduler", e);
        }

        let epoll =
            epoll::create(epoll::CreateFlags::CLOEXEC).unwrap_or_else(|e| fatal("epoll_create", e));
        let timer = rustix::time::timerfd_create(
            TimerfdClockId::Monotonic,
            TimerfdFlags::CLOEXEC | TimerfdFlags::NONBLOCK,
        )
        .unwrap_or_else(|e| fatal("timerfd_create", e));
        let inotify = inotify::init(inotify::CreateFlags::CLOEXEC | inotify::CreateFlags::NONBLOCK)
            .unwrap_or_else(|e| fatal("inotify", e));
        // Before the scan: a device added meanwhile is then seen twice, rather than not at all.
        inotify::add_watch(&inotify, &paths.input_dir, inotify::WatchFlags::CREATE)
            .unwrap_or_else(|e| fatal("inotify", e));

        let add = |fd: &OwnedFd, t| {
            epoll::add(&epoll, fd, t, epoll::EventFlags::IN)
                .unwrap_or_else(|e| fatal("epoll_ctl", e));
        };
        add(&timer, token(T_TIMER, 0, 0));
        add(&inotify, token(T_INOTIFY, 0, 0));
        add(&server.socket, token(T_SERVER, 0, 0));

        let mut d = Self {
            paths,
            epoll,
            timer,
            timer_armed: None,
            inotify,
            watching_closes: false,
            grab_delays,
            server,
            accepting: true,
            configs: Vec::new(),
            active_kbd: None,
            devices: (0..MAX_DEVICES).map(|_| None).collect(),
            conns: (0..MAX_CONNECTIONS).map(|_| None).collect(),
            listeners: Default::default(),
            generation: 0,
            out: Output::new(vkbd),
            panic: [false; 3],
        };

        d.reload();

        // rustix finds the vDSO's clock_gettime on its first use (a prctl for the auxiliary vector): now, rather
        // than with the first key.
        let _ = now_ns();

        // After everything is allocated: the daemon then never waits for memory to be paged in.
        if let Err(e) = rustix::mm::mlockall(
            rustix::mm::MlockAllFlags::CURRENT | rustix::mm::MlockAllFlags::FUTURE,
        ) {
            fatal("mlockall", e);
        }

        log::log(&format!(
            "Starting keyd-rs {} (keyd 2.6.0)\n",
            env!("KEYD_RS_VERSION")
        ));
        d.scan_devices();
        d
    }

    fn next_generation(&mut self) -> u32 {
        self.generation = self.generation.wrapping_add(1);
        self.generation
    }

    // --------------------------------------------------------------------------------------------------------
    // Configs.

    /// keyd's `load_configs`: every `*.conf` of the config directory, in directory order; on equal rank the last
    /// one read wins.
    fn load_configs(&mut self) {
        self.configs.clear();

        let dir = match std::fs::read_dir(&self.paths.config_dir) {
            Ok(d) => d,
            Err(e) => fatal(&format!("opendir {}", self.paths.config_dir.display()), e),
        };

        for ent in dir.flatten() {
            if ent.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let path = self.paths.config_dir.join(ent.file_name());
            if !path.as_os_str().as_encoded_bytes().ends_with(b".conf") {
                continue;
            }

            log::log(&format!("CONFIG: parsing b{{{}}}\n", path.display()));
            let parsed = Config::parse_file(&path, &self.paths.data_dir);
            log::warnings(&parsed.warnings);

            match parsed.config {
                Some(config) => {
                    let (kbd, warning) = Keyboard::new(config);
                    if let Some(w) = warning {
                        log::log(&w);
                    }
                    self.configs.insert(
                        0,
                        ConfigEnt {
                            kbd,
                            deadline: None,
                        },
                    );
                }
                None => log::log(&format!(
                    "DEVICE: y{{WARNING}} failed to parse {}\n",
                    path.display()
                )),
            }
        }
    }

    /// keyd's `lookup_config_ent`: the config whose `[ids]` match the device best.
    fn lookup_config(&self, id: &str, flags: u8) -> Option<usize> {
        let mut found = None;
        let mut rank = 0;
        for (i, ent) in self.configs.iter().enumerate() {
            let r = ent.kbd.config.check_match(id.as_bytes(), flags);
            if r > rank {
                found = Some(i);
                rank = r;
            }
        }

        // The wildcard should not match mice or trackpads.
        if rank == 1 && !(flags & ID_KEYBOARD != 0 && flags & ID_TRACKPAD == 0) {
            return None;
        }
        if flags & ID_TRACKPAD != 0 {
            log::log(&format!(
                "y{{WARNING}}: {id} appears to be a trackpad, which is current unsupported. Mouse movement is likely to break(YMMV)\n"
            ));
        }
        found
    }

    /// keyd's `reload`: the configs again, every device matched again, every key released.
    fn reload(&mut self) {
        self.load_configs();
        // keyd 2.6.0 kept a pointer to the freed keyboard here (fixed upstream in #1319).
        self.active_kbd = None;

        for i in 0..self.devices.len() {
            if let Some(d) = &mut self.devices[i] {
                d.held = [false; 256];
            }
            self.manage_device(i);
        }

        self.out.release_all();
    }

    // --------------------------------------------------------------------------------------------------------
    // Devices.

    fn scan_devices(&mut self) {
        let dir = match std::fs::read_dir(&self.paths.input_dir) {
            Ok(d) => d,
            Err(e) => fatal(&format!("opendir {}", self.paths.input_dir.display()), e),
        };

        let paths: Vec<PathBuf> = dir
            .flatten()
            .filter(|e| !e.file_type().is_ok_and(|t| t.is_dir()))
            .filter(|e| e.file_name().as_encoded_bytes().starts_with(b"event"))
            .map(|e| e.path())
            .collect();

        // In parallel, as keyd: some devices are slow to open.
        let opened: Vec<_> = std::thread::scope(|s| {
            let handles: Vec<_> = paths
                .iter()
                .map(|p| {
                    std::thread::Builder::new()
                        .stack_size(64 * 1024)
                        .spawn_scoped(s, move || Device::open(p))
                        .map_err(|e| (p, e))
                })
                .collect();
            handles
                .into_iter()
                .zip(&paths)
                .map(|(h, p)| match h {
                    Ok(h) => h
                        .join()
                        .unwrap_or_else(|_| Err(io::ErrorKind::Other.into())),
                    Err((_, e)) => Device::open(p).map_err(|_| e),
                })
                .collect()
        });

        for (path, dev) in paths.iter().zip(opened) {
            match dev {
                Ok(Some(dev)) => self.add_device(dev),
                Ok(None) => {}
                Err(_) => log::log(&format!("failed to open {}\n", path.display())),
            }
        }
    }

    fn add_device(&mut self, mut dev: Device) {
        if self
            .devices
            .iter()
            .flatten()
            .any(|d| d.dev.rdev == dev.rdev)
        {
            return;
        }

        let Some(slot) = self.devices.iter().position(Option::is_none) else {
            log::log(&format!(
                "y{{WARNING:}} more than {MAX_DEVICES} input devices, ignoring {}\n",
                dev.path.display()
            ));
            return;
        };

        let generation = self.next_generation();
        if let Err(e) = epoll::add(
            &self.epoll,
            &dev.fd,
            token(T_DEVICE, slot, generation),
            epoll::EventFlags::IN,
        ) {
            log::log(&format!("could not watch {}: {e}\n", dev.path.display()));
            return;
        }

        let state = if dev.is_virtual {
            DevState::Virtual
        } else {
            DevState::Ignored
        };
        if dev.is_virtual {
            set_filter(&mut dev, Filter::LedOnly);
        }

        self.devices[slot] = Some(Dev {
            dev,
            generation,
            state,
            kbd: None,
            held: [false; 256],
            warned_busy: false,
            retry: None,
            dropping: false,
        });
        self.manage_device(slot);
    }

    /// keyd's `manage_device`: grabs a device that a config matches and lets go of one that none does.
    fn manage_device(&mut self, slot: usize) {
        let Some(d) = &self.devices[slot] else { return };
        if d.state == DevState::Virtual {
            return;
        }

        let caps = d.dev.capabilities;
        let mut flags = 0;
        if caps & CAP_KEY != 0 {
            flags |= ID_KEY;
        }
        if caps & CAP_KEYBOARD != 0 {
            flags |= ID_KEYBOARD;
        }
        if caps & CAP_MOUSE_ABS != 0 {
            flags |= ID_TRACKPAD;
        }
        if caps & CAP_MOUSE != 0 {
            flags |= ID_MOUSE;
        }

        let found = self.lookup_config(d.dev.id(), flags);
        let Some(d) = &mut self.devices[slot] else {
            return;
        };

        if let Some(k) = found {
            d.kbd = Some(k);
            if d.state == DevState::Grabbed {
                self.log_match(slot);
                return;
            }

            set_filter(&mut d.dev, Filter::Keys);
            d.state = DevState::AwaitingGrab;
            // Watch before checking the keys or trying the grab. Even a key already held at startup
            // could be released into another program's grab.
            self.watch_closes(true);
            self.try_grab(slot);
        } else {
            d.kbd = None;
            d.warned_busy = false;
            d.retry = None;
            if d.state == DevState::Grabbed {
                let _ = d.dev.grab(false);
            }
            d.state = DevState::Ignored;
            let filter = if d.dev.capabilities & CAP_MOUSE != 0 {
                Filter::KeysAndWheels
            } else {
                Filter::Keys
            };
            set_filter(&mut d.dev, filter);
            log::log(&format!(
                "DEVICE: r{{ignoring}} {}  ({})\n",
                d.dev.id(),
                String::from_utf8_lossy(d.dev.name())
            ));
        }
    }

    fn log_match(&self, slot: usize) {
        let Some(d) = &self.devices[slot] else { return };
        let Some(ent) = d.kbd.and_then(|k| self.configs.get(k)) else {
            return;
        };
        log::log(&format!(
            "DEVICE: g{{match}}    {}  {}\t({})\n",
            d.dev.id(),
            ent.kbd.config.path.display(),
            String::from_utf8_lossy(d.dev.name())
        ));
    }

    fn watch_closes(&mut self, enable: bool) {
        if self.watching_closes == enable {
            return;
        }
        let mut flags = inotify::WatchFlags::CREATE;
        if enable {
            flags |= inotify::WatchFlags::CLOSE;
        }
        inotify::add_watch(&self.inotify, &self.paths.input_dir, flags)
            .unwrap_or_else(|e| fatal("inotify", e));
        self.watching_closes = enable;
    }

    fn try_grab(&mut self, slot: usize) {
        let Some(d) = &mut self.devices[slot] else {
            return;
        };
        // Another grab can hide either half of a keystroke. Take a fresh snapshot, which also
        // discards queued key events from before the grab. The check and grab aren't atomic.
        let mut keys = [0; KEY_BITS_LEN];
        if d.dev.key_state(&mut keys).is_err() || keys.iter().any(|&b| b != 0) {
            return;
        }

        if let Err(e) = d.dev.grab(true) {
            crate::debug!(1, "grab {}: {e}", d.dev.path.display());
            let busy = e.raw_os_error() == Some(libc::EBUSY);
            if !d.warned_busy {
                log::log(&format!(
                    "DEVICE: y{{WARNING}} Failed to grab {}{}\n",
                    d.dev.path.display(),
                    if busy {
                        ": another program has it, waiting for it"
                    } else {
                        ""
                    }
                ));
            }
            if busy {
                d.warned_busy = true;
                return;
            }
            d.kbd = None;
            d.warned_busy = false;
            d.retry = None;
            d.state = DevState::Ignored;
            let filter = if d.dev.capabilities & CAP_MOUSE != 0 {
                Filter::KeysAndWheels
            } else {
                Filter::Keys
            };
            set_filter(&mut d.dev, filter);
            return;
        }

        d.state = DevState::Grabbed;
        d.warned_busy = false;
        d.retry = None;
        d.dropping = false;
        d.held = [false; 256];
        set_filter(&mut d.dev, Filter::All);
        self.log_match(slot);
    }

    fn retry_grabs(&mut self, now: i64) {
        for slot in 0..self.devices.len() {
            if let Some(d) = &mut self.devices[slot]
                && let Some((at, next)) = d.retry
                && at <= now
            {
                d.retry = self
                    .grab_delays
                    .get(next)
                    .map(|&delay| (now + i64::from(delay), next + 1));
                self.try_grab(slot);
            }
        }
    }

    fn remove_device(&mut self, slot: usize, now: i64) {
        let Some(d) = self.devices[slot].take() else {
            return;
        };
        log::log(&format!(
            "DEVICE: r{{removed}}\t{} {}\n",
            d.dev.id(),
            String::from_utf8_lossy(d.dev.name())
        ));

        // Keys held on a device that goes away would stay pressed: keyd leaves them so.
        if d.state == DevState::Grabbed
            && let Some(k) = d.kbd
        {
            for code in 0..=255u8 {
                if d.held[usize::from(code)] {
                    self.process_key(k, code, false, now);
                }
            }
        }
    }

    fn panic_check(&mut self, code: u8, pressed: bool) {
        match code {
            KEYD_ENTER => self.panic[0] = pressed,
            KEYD_BACKSPACE => self.panic[1] = pressed,
            KEYD_ESC => self.panic[2] = pressed,
            _ => return,
        }
        if self.panic == [true; 3] {
            log::die("panic sequence detected");
        }
    }

    fn process_key(&mut self, k: usize, code: u8, pressed: bool, now: i64) {
        let Some(ent) = self.configs.get_mut(k) else {
            return;
        };
        let mut out = KbdOut {
            idx: k,
            out: &mut self.out,
            devices: &self.devices,
            listeners: &mut self.listeners,
        };
        let t = ent.kbd.process(&mut out, code, pressed, now);
        ent.deadline = (t > 0).then(|| now + t);
    }

    fn process_keypress(&mut self, k: usize, code: u8, now: i64) {
        self.process_key(k, code, true, now);
        self.process_key(k, code, false, now);
    }

    /// Reads what a device has queued.
    fn read_device(&mut self, slot: usize, now: i64) {
        let mut buf = [0u8; EVENT_SIZE * 64];

        loop {
            let Some(d) = &self.devices[slot] else { return };
            let n = match rustix::io::read(&d.dev.fd, &mut buf) {
                Ok(n) => n,
                Err(rustix::io::Errno::AGAIN | rustix::io::Errno::INTR) => return,
                Err(_) => {
                    self.remove_device(slot, now);
                    return;
                }
            };

            for bytes in buf[..n].as_chunks::<EVENT_SIZE>().0 {
                self.device_event(slot, Event::from_bytes(bytes), now);
                if self.devices[slot].is_none() {
                    return;
                }
            }

            if let Some(d) = &self.devices[slot]
                && d.state == DevState::AwaitingGrab
            {
                self.try_grab(slot);
            }

            // A short read took everything queued.
            if n < buf.len() {
                return;
            }
        }
    }

    fn device_event(&mut self, slot: usize, ev: Event, now: i64) {
        let Some(d) = &mut self.devices[slot] else {
            return;
        };

        if d.state == DevState::Grabbed {
            if d.dropping {
                if ev.ty == EV_SYN && ev.code == SYN_REPORT {
                    d.dropping = false;
                    self.resync(slot, now);
                }
                return;
            }
            if ev.ty == EV_SYN && ev.code == SYN_DROPPED {
                // The kernel dropped events: what follows up to the next report is incomplete.
                crate::debug!(1, "events dropped on {}", d.dev.path.display());
                d.dropping = true;
                d.dev.conv.reset();
                return;
            }
        }

        let Some(de) = d.dev.conv.convert(ev) else {
            return;
        };
        let (state, kbd, caps) = (d.state, d.kbd, d.dev.capabilities);

        if state != DevState::Virtual
            && let DeviceEvent::Key { code, pressed } = de
        {
            self.panic_check(code, pressed != 0);
        }

        match state {
            DevState::Grabbed => {
                let Some(k) = kbd else { return };
                self.active_kbd = Some(k);
                self.grabbed_event(slot, k, de, now);
            }
            DevState::Ignored => {
                if caps & CAP_MOUSE != 0
                    && matches!(
                        de,
                        DeviceEvent::Key { .. } | DeviceEvent::MouseScroll { .. }
                    )
                    && let Some(k) = self.active_kbd
                {
                    self.process_keypress(k, KEYD_EXTERNAL_MOUSE_BUTTON, now);
                }
            }
            DevState::Virtual => {
                // LEDs that programs set on the virtual keyboard go to the devices it stands for.
                if let DeviceEvent::Led { code, value } = de {
                    for d in self.devices.iter().flatten() {
                        if d.state == DevState::Grabbed {
                            d.dev.set_led(code.into(), value.into());
                        }
                    }
                }
            }
            DevState::AwaitingGrab => {}
        }
    }

    fn grabbed_event(&mut self, slot: usize, k: usize, de: DeviceEvent, now: i64) {
        match de {
            DeviceEvent::Key { code, pressed } => {
                if let Some(d) = &mut self.devices[slot] {
                    d.held[usize::from(code)] = pressed != 0;
                }
                crate::debug!(
                    1,
                    "input {} {}",
                    key_name(code),
                    if pressed != 0 { "down" } else { "up" }
                );
                self.process_key(k, code, pressed != 0, now);
            }
            DeviceEvent::MouseMove { x, y } => {
                let Some(ent) = self.configs.get_mut(k) else {
                    return;
                };
                let s = &mut ent.kbd.scroll;
                if s.active {
                    if s.sensitivity == 0 {
                        return;
                    }
                    s.y = s.y.wrapping_add(y);
                    s.x = s.x.wrapping_add(x);
                    let yticks = s.y.wrapping_div(s.sensitivity);
                    s.y = s.y.wrapping_rem(s.sensitivity);
                    let xticks = s.x.wrapping_div(s.sensitivity);
                    s.x = s.x.wrapping_rem(s.sensitivity);
                    self.out.scroll(0, yticks.wrapping_neg());
                    // keyd sends these as vertical scrolling too.
                    self.out.scroll(xticks, 0);
                } else {
                    self.out.mouse_move(x, y);
                }
            }
            DeviceEvent::MouseMoveAbs { x, y } => self.out.mouse_move_abs(x, y),
            DeviceEvent::MouseScroll { x, y } => {
                let steps = |v: i32| v.unsigned_abs().min(MAX_SCROLL_TICKS.unsigned_abs());
                for (v, pos, neg) in [
                    (x, KEYD_SCROLL_RIGHT, KEYD_SCROLL_LEFT),
                    (y, KEYD_SCROLL_UP, KEYD_SCROLL_DOWN),
                ] {
                    let code = if v > 0 { pos } else { neg };
                    for _ in 0..steps(v) {
                        self.process_keypress(k, code, now);
                    }
                }
            }
            DeviceEvent::Led { .. } => {}
        }
    }

    /// After dropped events: releases the keys the device no longer holds.
    fn resync(&mut self, slot: usize, now: i64) {
        let Some(d) = &mut self.devices[slot] else {
            return;
        };
        let mut bits = [0u8; KEY_BITS_LEN];
        if d.dev.key_state(&mut bits).is_err() {
            return;
        }

        let mut down = [false; 256];
        for evcode in 0..=crate::input::KEY_MAX {
            if crate::input::test_bit(&bits, evcode.into())
                && let Some(c) = crate::evdev::map_key_code(evcode)
            {
                down[usize::from(c)] = true;
            }
        }

        let Some(k) = d.kbd else { return };
        for code in 0..=255u8 {
            let Some(d) = &mut self.devices[slot] else {
                return;
            };
            if d.held[usize::from(code)] && !down[usize::from(code)] {
                d.held[usize::from(code)] = false;
                self.process_key(k, code, false, now);
            }
        }
    }

    fn read_inotify(&mut self) {
        let mut buf = [MaybeUninit::<u8>::uninit(); 4096];
        let mut names = Vec::new();
        {
            let mut reader = inotify::Reader::new(&self.inotify, &mut buf);
            while let Ok(ev) = reader.next() {
                let name = ev
                    .file_name()
                    .map(|n| std::ffi::OsStr::from_bytes(n.to_bytes()));
                if ev.events().contains(inotify::ReadFlags::CREATE) {
                    if let Some(name) = name
                        && name.as_bytes().starts_with(b"event")
                    {
                        names.push(self.paths.input_dir.join(name));
                    }
                    continue;
                }

                // Linux sends fsnotify_close before evdev_release drops the grab. Start a finite
                // schedule without postponing a pending attempt. Overflow may hide any close.
                let overflow = ev.events().contains(inotify::ReadFlags::QUEUE_OVERFLOW);
                let at = now_ms() + i64::from(self.grab_delays[0]);
                for d in self.devices.iter_mut().flatten() {
                    if d.state == DevState::AwaitingGrab
                        && (overflow || d.dev.path.file_name() == name)
                    {
                        d.retry = Some((d.retry.map_or(at, |(old, _)| old.min(at)), 1));
                    }
                }
            }
        }

        for path in names {
            match Device::open(&path) {
                Ok(Some(dev)) => self.add_device(dev),
                Ok(None) => {}
                Err(_) => log::log(&format!("failed to open {}\n", path.display())),
            }
        }
    }

    // --------------------------------------------------------------------------------------------------------
    // Clients.

    fn accept(&mut self, now: i64) {
        loop {
            let Some(slot) = self.conns.iter().position(Option::is_none) else {
                // Full: the rest wait in the backlog until a client is done.
                self.set_accepting(false);
                return;
            };

            let fd = match rustix::net::accept_with(
                &self.server.socket,
                SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
            ) {
                Ok(fd) => fd,
                Err(rustix::io::Errno::AGAIN) => return,
                Err(rustix::io::Errno::INTR | rustix::io::Errno::CONNABORTED) => continue,
                Err(e) => {
                    // keyd exits.
                    log::log(&format!("r{{ERROR:}} accept: {e}\n"));
                    return;
                }
            };

            let generation = self.next_generation();
            if epoll::add(
                &self.epoll,
                &fd,
                token(T_CONN, slot, generation),
                epoll::EventFlags::IN,
            )
            .is_err()
            {
                continue;
            }
            self.conns[slot] = Some(Conn {
                fd,
                generation,
                buf: Box::default(),
                len: 0,
                deadline: now + CLIENT_TIMEOUT_MS,
                replying: false,
            });
        }
    }

    fn set_accepting(&mut self, on: bool) {
        if self.accepting != on {
            let flags = if on {
                epoll::EventFlags::IN
            } else {
                epoll::EventFlags::empty()
            };
            let _ = epoll::modify(
                &self.epoll,
                &self.server.socket,
                token(T_SERVER, 0, 0),
                flags,
            );
            self.accepting = on;
        }
    }

    fn close_conn(&mut self, slot: usize) {
        self.conns[slot] = None;
        self.set_accepting(true);
    }

    fn read_conn(&mut self, slot: usize) {
        let Some(c) = &mut self.conns[slot] else {
            return;
        };
        if c.replying {
            // Nothing is watched on a client waiting for its reply but a hangup, which epoll always reports:
            // the client is gone, the output it asked for goes on.
            self.close_conn(slot);
            return;
        }

        match rustix::io::read(&c.fd, &mut c.buf.0[c.len..]) {
            Ok(0) => self.close_conn(slot),
            Ok(n) => {
                c.len += n;
                if c.len == MESSAGE_SIZE {
                    self.handle_request(slot);
                }
            }
            Err(rustix::io::Errno::AGAIN | rustix::io::Errno::INTR) => {}
            Err(_) => self.close_conn(slot),
        }
    }

    /// Queues the reply to a client, after the output its request made (keyd replies once it has done it all).
    fn reply(&mut self, slot: usize, msg: Message) {
        let Some(c) = &mut self.conns[slot] else {
            return;
        };
        *c.buf = msg;
        c.replying = true;
        let _ = epoll::modify(
            &self.epoll,
            &c.fd,
            token(T_CONN, slot, c.generation),
            epoll::EventFlags::empty(),
        );
        self.out
            .reply(u16::try_from(slot).unwrap_or(u16::MAX), c.generation);
    }

    fn send_replies(&mut self) {
        let replies = std::mem::take(&mut self.out.replies);
        for &(slot, generation) in &replies {
            let slot = usize::from(slot);
            let Some(Some(c)) = self.conns.get(slot) else {
                continue;
            };
            if c.generation != generation {
                continue;
            }
            // A fresh socket's buffer takes the reply whole; a client that went away doesn't care.
            let _ = rustix::net::send(
                &c.fd,
                &c.buf.0,
                rustix::net::SendFlags::NOSIGNAL | rustix::net::SendFlags::DONTWAIT,
            );
            self.close_conn(slot);
        }
        let mut replies = replies;
        replies.clear();
        self.out.replies = replies;
    }

    fn fail(&mut self, slot: usize, text: &str) {
        // keyd's error text lives in a buffer of 2048 bytes.
        let mut end = text.len().min(2047);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        self.reply(slot, Message::fail(&text[..end]));
    }

    fn handle_request(&mut self, slot: usize) {
        let Some(c) = &self.conns[slot] else { return };
        let msg = (*c.buf).clone();

        if msg.sz() >= ipc::MAX_MESSAGE_DATA {
            return self.fail(slot, "maximum message size exceeded");
        }
        if msg.timeout() > 1_000_000 {
            return self.fail(slot, "timeout cannot exceed 1000 ms");
        }

        let data = msg.data();
        let timeout = u64::from(msg.timeout());

        match msg.ty() {
            ipc::MACRO => {
                let mut data = crate::strutil::cstr(data);
                while let [rest @ .., b'\n'] = data {
                    data = rest;
                }
                match crate::macros::Macro::parse(data) {
                    Ok(m) => {
                        m.execute(&mut DaemonSink(&mut self.out), timeout);
                        self.reply(slot, Message::new(ipc::SUCCESS, 0, b""));
                    }
                    Err(e) => self.fail(slot, &e),
                }
            }
            ipc::INPUT => match self.input(crate::strutil::cstr(data), timeout) {
                Ok(()) => self.reply(slot, Message::new(ipc::SUCCESS, 0, b"")),
                Err(e) => self.fail(slot, &e),
            },
            ipc::RELOAD => {
                self.reload();
                self.reply(slot, Message::new(ipc::SUCCESS, 0, b""));
            }
            ipc::LAYER_LISTEN => self.add_listener(slot),
            ipc::BIND => {
                let exp = crate::strutil::cstr(data);
                let mut ok = false;
                let mut err = String::new();
                for ent in &mut self.configs {
                    let mut diag = Diagnostics::default();
                    match ent.kbd.eval(exp, &mut diag) {
                        Ok(()) => ok = true,
                        Err(e) => err = e,
                    }
                    log::warnings(&diag.warnings);
                }
                if ok {
                    self.reply(slot, Message::new(ipc::SUCCESS, 0, b""));
                } else {
                    self.fail(slot, &err);
                }
            }
            _ => self.fail(slot, "Unknown command"),
        }
    }

    /// keyd's `input`: types text on the virtual keyboard, keys for what has a key, the compose sequence for
    /// the rest, with `timeout` µs after each character.
    fn input(&mut self, text: &[u8], timeout: u64) -> Result<(), String> {
        let mut rest = text;
        while let Some((len, cp)) = crate::strutil::utf8_read_char(rest) {
            let mut found = false;

            if len == 1 {
                #[allow(clippy::cast_possible_truncation)] // keyd's `(char)codepoint`.
                let c = cp as u8;
                found = true;
                if let Some((code, mods)) = crate::keys::parse_key_sequence(&[c]) {
                    if mods & MOD_SHIFT != 0 {
                        self.out.raw_key(KEYD_LEFTSHIFT, 1);
                        self.out.raw_key(code, 1);
                        self.out.raw_key(code, 0);
                        self.out.raw_key(KEYD_LEFTSHIFT, 0);
                    } else {
                        self.out.raw_key(code, 1);
                        self.out.raw_key(code, 0);
                    }
                } else {
                    let key = match c {
                        b' ' => Some(KEYD_SPACE),
                        b'\n' => Some(KEYD_ENTER),
                        b'\t' => Some(KEYD_TAB),
                        _ => None,
                    };
                    match key {
                        Some(k) => {
                            self.out.raw_key(k, 1);
                            self.out.raw_key(k, 0);
                        }
                        None => found = false,
                    }
                }
            }

            if !found {
                let Some(idx) = crate::keys::unicode_lookup_index(cp) else {
                    return Err(format!(
                        "ERROR: could not find code for \"{}\"",
                        String::from_utf8_lossy(rest.get(..len).unwrap_or_default())
                    ));
                };
                for code in crate::keys::unicode_sequence(idx) {
                    self.out.raw_key(code, 1);
                    self.out.raw_key(code, 0);
                }
            }

            rest = rest.get(len..).unwrap_or_default();
            self.out.sleep_us(timeout);
        }
        Ok(())
    }

    /// keyd's `add_listener`: the connection becomes a listener, told the current layout and active layers.
    fn add_listener(&mut self, slot: usize) {
        let Some(c) = self.conns[slot].take() else {
            return;
        };
        self.set_accepting(true);

        let Some(free) = self.listeners.iter().position(Option::is_none) else {
            let _ = rustix::net::send(
                &c.fd,
                b"Max listeners exceeded\n\0",
                rustix::net::SendFlags::NOSIGNAL | rustix::net::SendFlags::DONTWAIT,
            );
            return;
        };

        let mut lines = [0u8; 4096];
        let mut len = 0;
        if let Some(ent) = self.active_kbd.and_then(|k| self.configs.get(k)) {
            let kbd = &ent.kbd;
            let layers = kbd.config.layers();
            let layout = (1..layers.len())
                .find(|&i| kbd.layer_active(i) && layers[i].kind == LayerType::Layout)
                .unwrap_or(0);

            let mut push = |prefix, name: &[u8]| {
                let mut buf = [0; 80];
                let line = layer_line(&mut buf, prefix, name);
                if let Some(dst) = lines.get_mut(len..len + line.len()) {
                    dst.copy_from_slice(line);
                    len += line.len();
                }
            };
            push(b'/', layers[layout].name.as_bytes());
            for (i, l) in layers.iter().enumerate().skip(1) {
                if kbd.layer_active(i) && l.kind != LayerType::Layout {
                    push(b'+', l.name.as_bytes());
                }
            }
        }

        if len > 0 {
            let sent = rustix::net::send(
                &c.fd,
                &lines[..len],
                rustix::net::SendFlags::NOSIGNAL | rustix::net::SendFlags::DONTWAIT,
            );
            if !matches!(sent, Ok(n) if n == len) {
                return;
            }
        }

        // Watched for hangups, which keyd only notices on its next write.
        let generation = self.next_generation();
        if epoll::modify(
            &self.epoll,
            &c.fd,
            token(T_LISTENER, free, generation),
            epoll::EventFlags::RDHUP | epoll::EventFlags::IN,
        )
        .is_ok()
        {
            self.listeners[free] = Some(c.fd);
        }
    }

    fn listener_event(&mut self, slot: usize) {
        let Some(fd) = &self.listeners[slot] else {
            return;
        };
        // A listener has nothing to say: anything it sends is dropped, and an end closes it.
        let mut buf = [0u8; 256];
        match rustix::io::read(fd, &mut buf) {
            Ok(n) if n > 0 => {}
            Err(rustix::io::Errno::AGAIN | rustix::io::Errno::INTR) => {}
            _ => self.listeners[slot] = None,
        }
    }

    // --------------------------------------------------------------------------------------------------------
    // The loop.

    fn arm_timer(&mut self, at: Option<u64>) {
        if self.timer_armed == at {
            return;
        }
        let ns = at.unwrap_or(0);
        let value = Timespec {
            tv_sec: i64::try_from(ns / 1_000_000_000).unwrap_or(i64::MAX),
            tv_nsec: i64::try_from(ns % 1_000_000_000).unwrap_or(0),
        };
        let spec = Itimerspec {
            it_interval: Timespec {
                tv_sec: 0,
                tv_nsec: 0,
            },
            it_value: value,
        };
        if let Err(e) =
            rustix::time::timerfd_settime(&self.timer, TimerfdTimerFlags::ABSTIME, &spec)
        {
            fatal("timerfd_settime", e);
        }
        self.timer_armed = at;
    }

    pub fn run(mut self) -> ! {
        let mut events = [MaybeUninit::<epoll::Event>::uninit(); 32];

        loop {
            if self.watching_closes
                && !self
                    .devices
                    .iter()
                    .flatten()
                    .any(|d| d.state == DevState::AwaitingGrab)
            {
                self.watch_closes(false);
            }
            let (ready, _) = match epoll::wait(&self.epoll, &mut events, None) {
                Ok(r) => r,
                Err(rustix::io::Errno::INTR) => continue,
                Err(e) => fatal("epoll_wait", e),
            };
            let now = now_ms();

            // Timeouts first, as in keyd.
            for k in 0..self.configs.len() {
                if let Some(deadline) = self.configs[k].deadline
                    && deadline <= now
                {
                    self.process_key(k, 0, false, now);
                }
            }

            for ev in ready.iter() {
                let (kind, slot, generation) = untoken(ev.data);
                match kind {
                    T_TIMER => {
                        let mut b = [0u8; 8];
                        let _ = rustix::io::read(&self.timer, &mut b);
                        self.timer_armed = None;
                    }
                    T_DEVICE => {
                        if self
                            .devices
                            .get(slot)
                            .and_then(Option::as_ref)
                            .is_some_and(|d| d.generation == generation)
                        {
                            self.read_device(slot, now);
                        }
                    }
                    T_INOTIFY => self.read_inotify(),
                    T_SERVER => self.accept(now),
                    T_CONN => {
                        if self
                            .conns
                            .get(slot)
                            .and_then(Option::as_ref)
                            .is_some_and(|c| c.generation == generation)
                        {
                            self.read_conn(slot);
                        }
                    }
                    T_LISTENER => self.listener_event(slot),
                    _ => {}
                }
            }

            self.retry_grabs(now);

            // Clients that are too slow to send their request.
            for slot in 0..self.conns.len() {
                if let Some(c) = &self.conns[slot]
                    && !c.replying
                    && c.deadline <= now
                {
                    self.close_conn(slot);
                }
            }

            let paused_until = self.out.run(now_ns());
            self.send_replies();

            let next_ms = self
                .configs
                .iter()
                .filter_map(|e| e.deadline)
                .chain(
                    self.conns
                        .iter()
                        .flatten()
                        .filter(|c| !c.replying)
                        .map(|c| c.deadline),
                )
                .chain(
                    self.devices
                        .iter()
                        .flatten()
                        .filter_map(|d| d.retry.map(|(at, _)| at)),
                )
                .min();
            let next = [
                paused_until,
                next_ms.map(|ms| u64::try_from(ms).unwrap_or(0) * 1_000_000),
            ]
            .into_iter()
            .flatten()
            .min();
            self.arm_timer(next);
        }
    }
}

struct DaemonSink<'a>(&'a mut Output);

impl crate::macros::MacroSink for DaemonSink<'_> {
    fn key(&mut self, code: u8, pressed: bool) {
        self.0.key(code, pressed);
    }

    fn sleep_us(&mut self, us: u64) {
        self.0.sleep_us(us);
    }
}

fn key_name(code: u8) -> String {
    String::from_utf8_lossy(crate::keys::key_name(code)).into_owned()
}

/// Runs the daemon until it is killed.
pub fn run(paths: Paths) -> ! {
    Daemon::new(paths).run()
}
