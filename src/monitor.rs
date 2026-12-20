//! `keyd monitor` (keyd's `monitor.c`): prints the key events of every input device, keyd's virtual keyboard
//! included, without grabbing any.

use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::path::Path;

use rustix::event::epoll;
use rustix::fs::inotify;
use rustix::termios::{LocalModes, OptionalActions};

use crate::evdev::{Device, DeviceEvent, Filter};
use crate::input::{EVENT_SIZE, Event};
use crate::log;
use crate::tables::keys::KEYCODE_TABLE;

const T_SIGNAL: u64 = u64::MAX;
const T_INOTIFY: u64 = u64::MAX - 1;
const T_STDOUT: u64 = u64::MAX - 2;

fn set_tflags(flags: LocalModes, on: bool) {
    let stdin = rustix::stdio::stdin();
    if !rustix::termios::isatty(stdin) {
        return;
    }
    if let Ok(mut t) = rustix::termios::tcgetattr(stdin) {
        t.local_modes.set(flags, on);
        let _ = rustix::termios::tcsetattr(stdin, OptionalActions::Now, &t);
    }
}

/// keyd's monitor cleanup: drains what was typed meanwhile from the terminal (useful for scripting) and turns
/// echo back on.
fn cleanup() {
    set_tflags(LocalModes::ICANON, false);
    let stdin = rustix::stdio::stdin();
    if let Ok(flags) = rustix::fs::fcntl_getfl(stdin) {
        let _ = rustix::fs::fcntl_setfl(stdin, flags | rustix::fs::OFlags::NONBLOCK);
        let mut buf = [0u8; 4096];
        while matches!(rustix::io::read(stdin, &mut buf), Ok(n) if n > 0) {}
        let _ = rustix::fs::fcntl_setfl(stdin, flags);
    }
    set_tflags(LocalModes::ICANON | LocalModes::ECHO, true);
}

fn exit(code: i32) -> ! {
    cleanup();
    std::process::exit(code);
}

struct Monitor {
    epoll: OwnedFd,
    devices: Vec<Option<Device>>,
    time: bool,
    last_time: Option<i64>,
}

fn now_ms() -> i64 {
    i64::try_from(crate::output::now_ns() / 1_000_000).unwrap_or(0)
}

impl Monitor {
    fn add(&mut self, mut dev: Device) {
        if self.devices.iter().flatten().any(|d| d.rdev == dev.rdev) {
            return;
        }
        let slot = self
            .devices
            .iter()
            .position(Option::is_none)
            .unwrap_or(self.devices.len());
        let _ = dev.set_filter(Filter::Keys);
        if epoll::add(
            &self.epoll,
            &dev.fd,
            epoll::EventData::new_u64(slot as u64),
            epoll::EventFlags::IN,
        )
        .is_err()
        {
            return;
        }
        log::log(&format!(
            "device added: {} {} ({})\n",
            dev.id(),
            String::from_utf8_lossy(dev.name()),
            dev.path.display()
        ));
        if slot == self.devices.len() {
            self.devices.push(Some(dev));
        } else {
            self.devices[slot] = Some(dev);
        }
        self.last_time = Some(now_ms());
    }

    fn open(&mut self, path: &Path) {
        match Device::open(path) {
            Ok(Some(dev)) => self.add(dev),
            Ok(None) => {}
            Err(_) => log::log(&format!("failed to open {}\n", path.display())),
        }
    }

    fn read(&mut self, slot: usize) {
        let mut buf = [0u8; EVENT_SIZE * 64];
        loop {
            let Some(Some(dev)) = self.devices.get_mut(slot) else {
                return;
            };
            let n = match rustix::io::read(&dev.fd, &mut buf) {
                Ok(n) => n,
                Err(rustix::io::Errno::AGAIN | rustix::io::Errno::INTR) => return,
                Err(_) => {
                    log::log(&format!(
                        "device removed: {} {} ({})\n",
                        dev.id(),
                        String::from_utf8_lossy(dev.name()),
                        dev.path.display()
                    ));
                    self.devices[slot] = None;
                    self.last_time = Some(now_ms());
                    return;
                }
            };

            let now = now_ms();
            for bytes in buf[..n].as_chunks::<EVENT_SIZE>().0 {
                let Some(dev) = self.devices.get_mut(slot).and_then(Option::as_mut) else {
                    return;
                };
                let Some(DeviceEvent::Key { code, pressed }) =
                    dev.conv.convert(Event::from_bytes(bytes))
                else {
                    continue;
                };
                if self.time
                    && let Some(last) = self.last_time
                {
                    log::log(&format!("r{{+{}}} ms\t", now - last));
                }
                // keyd prints a key without a name with printf's "(null)".
                let name = KEYCODE_TABLE[usize::from(code)]
                    .name
                    .map_or("(null)".into(), String::from_utf8_lossy);
                log::write_raw(
                    format!(
                        "{}\t{}\t{name} {}\n",
                        String::from_utf8_lossy(dev.name()),
                        dev.id(),
                        if pressed != 0 { "down" } else { "up" }
                    )
                    .as_bytes(),
                );
                self.last_time = Some(now);
            }

            if n < buf.len() {
                return;
            }
        }
    }
}

/// Runs `keyd monitor`, with `-t` for the time between events.
pub fn run(input_dir: &Path, time: bool) -> ! {
    let signals = crate::sys::signalfd(&[libc::SIGINT, libc::SIGTERM])
        .unwrap_or_else(|e| log::die(&format!("signalfd: {e}")));

    let stdout = rustix::stdio::stdout();
    if rustix::termios::isatty(stdout) {
        set_tflags(LocalModes::ECHO, false);
    }

    let epoll = epoll::create(epoll::CreateFlags::CLOEXEC)
        .unwrap_or_else(|e| log::die(&format!("epoll: {e}")));
    let inotify = inotify::init(inotify::CreateFlags::CLOEXEC | inotify::CreateFlags::NONBLOCK)
        .unwrap_or_else(|e| log::die(&format!("inotify: {e}")));
    if let Err(e) = inotify::add_watch(&inotify, input_dir, inotify::WatchFlags::CREATE) {
        log::die(&format!("inotify: {e}"));
    }

    let add = |fd: BorrowedFd<'_>, t: u64, flags| {
        if let Err(e) = epoll::add(&epoll, fd, epoll::EventData::new_u64(t), flags) {
            log::die(&format!("epoll: {e}"));
        }
    };
    add(signals.as_fd(), T_SIGNAL, epoll::EventFlags::IN);
    add(inotify.as_fd(), T_INOTIFY, epoll::EventFlags::IN);
    // If stdout is a pipe, end when its reader does.
    if rustix::fs::fstat(stdout)
        .is_ok_and(|st| rustix::fs::FileType::from_raw_mode(st.st_mode).is_fifo())
    {
        add(stdout, T_STDOUT, epoll::EventFlags::ERR);
    }

    let mut m = Monitor {
        epoll,
        devices: Vec::new(),
        time,
        last_time: None,
    };

    if let Ok(dir) = std::fs::read_dir(input_dir) {
        let mut paths: Vec<_> = dir
            .flatten()
            .filter(|e| e.file_name().as_encoded_bytes().starts_with(b"event"))
            .map(|e| e.path())
            .collect();
        paths.dedup();
        for p in paths {
            m.open(&p);
        }
    }

    let mut events = [MaybeUninit::<epoll::Event>::uninit(); 32];
    loop {
        let (ready, _) = match epoll::wait(&m.epoll, &mut events, None) {
            Ok(r) => r,
            Err(rustix::io::Errno::INTR) => continue,
            Err(e) => log::die(&format!("epoll: {e}")),
        };

        for ev in ready.iter() {
            match ev.data.u64() {
                T_SIGNAL | T_STDOUT => exit(0),
                T_INOTIFY => {
                    let mut buf = [MaybeUninit::<u8>::uninit(); 4096];
                    let mut names = Vec::new();
                    let mut reader = inotify::Reader::new(&inotify, &mut buf);
                    while let Ok(e) = reader.next() {
                        if let Some(n) = e.file_name()
                            && n.to_bytes().starts_with(b"event")
                        {
                            names.push(input_dir.join(
                                <std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(
                                    n.to_bytes(),
                                ),
                            ));
                        }
                    }
                    for p in names {
                        m.open(&p);
                    }
                }
                slot => m.read(usize::try_from(slot).unwrap_or(usize::MAX)),
            }
        }
    }
}
