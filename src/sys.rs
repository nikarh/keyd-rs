//! The calls into the kernel and libc that need `unsafe`: ioctls on input devices, `posix_spawn` and
//! `sched_setscheduler`. Everything else goes through rustix. Each function here checks what it can, so that its
//! callers stay safe code.

#![allow(unsafe_code)]

use std::ffi::{CStr, c_char, c_int, c_ulong};
use std::io;
use std::os::fd::{AsFd, AsRawFd};

const IOC_NONE: u32 = 0;
const IOC_WRITE: u32 = 1;
const IOC_READ: u32 = 2;

/// An ioctl request number, as the kernel's `_IOC` makes it.
///
/// # Panics
///
/// For a size that doesn't fit in the 14 bits of the request (at compile time for the constants here).
#[must_use]
#[allow(clippy::cast_possible_truncation)]
pub const fn ioc(dir: u32, ty: u8, nr: u8, size: usize) -> c_ulong {
    // The size field is 14 bits.
    assert!(size < (1 << 14));
    ((dir << 30) | ((size as u32) << 16) | ((ty as u32) << 8) | nr as u32) as c_ulong
}

// <linux/input.h>
#[must_use]
pub const fn eviocgbit(ev: u8, len: usize) -> c_ulong {
    ioc(IOC_READ, b'E', 0x20 + ev, len)
}
#[must_use]
pub const fn eviocgname(len: usize) -> c_ulong {
    ioc(IOC_READ, b'E', 0x06, len)
}
#[must_use]
pub const fn eviocgkey(len: usize) -> c_ulong {
    ioc(IOC_READ, b'E', 0x18, len)
}
#[must_use]
pub const fn eviocgabs(abs: u8) -> c_ulong {
    ioc(IOC_READ, b'E', 0x40 + abs, size_of::<libc::input_absinfo>())
}
pub const EVIOCGID: c_ulong = ioc(IOC_READ, b'E', 0x02, size_of::<libc::input_id>());
pub const EVIOCGRAB: c_ulong = ioc(IOC_WRITE, b'E', 0x90, size_of::<c_int>());
pub const EVIOCSMASK: c_ulong = ioc(IOC_WRITE, b'E', 0x93, size_of::<InputMask>());

// <linux/uinput.h>
pub const UI_DEV_CREATE: c_ulong = ioc(IOC_NONE, b'U', 1, 0);
pub const UI_SET_EVBIT: c_ulong = ioc(IOC_WRITE, b'U', 100, size_of::<c_int>());
pub const UI_SET_KEYBIT: c_ulong = ioc(IOC_WRITE, b'U', 101, size_of::<c_int>());
pub const UI_SET_RELBIT: c_ulong = ioc(IOC_WRITE, b'U', 102, size_of::<c_int>());
pub const UI_SET_ABSBIT: c_ulong = ioc(IOC_WRITE, b'U', 103, size_of::<c_int>());
pub const UI_SET_LEDBIT: c_ulong = ioc(IOC_WRITE, b'U', 105, size_of::<c_int>());

/// `struct input_mask`.
#[repr(C)]
struct InputMask {
    ty: u32,
    codes_size: u32,
    codes_ptr: u64,
}

fn check(ret: c_int) -> io::Result<c_int> {
    if ret < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(ret)
    }
}

/// An ioctl that reads into `buf`, whose length the request number must carry (`EVIOCGBIT`, `EVIOCGNAME`,
/// `EVIOCGKEY`). Returns what the ioctl returns: for these, the number of bytes written.
///
/// # Panics
///
/// If the request's size isn't `buf`'s length.
pub fn ioctl_read_bytes(fd: impl AsFd, req: c_ulong, buf: &mut [u8]) -> io::Result<usize> {
    let size = (req >> 16) & 0x3fff;
    assert_eq!(
        usize::try_from(size).ok(),
        Some(buf.len()),
        "the request must carry the buffer's size"
    );
    // SAFETY: the request writes at most its size field's bytes, which is `buf`'s length.
    let ret = check(unsafe { libc::ioctl(fd.as_fd().as_raw_fd(), req as _, buf.as_mut_ptr()) })?;
    Ok(usize::try_from(ret).unwrap_or(0))
}

/// `EVIOCGID`.
pub fn input_id(fd: impl AsFd) -> io::Result<libc::input_id> {
    let mut id = libc::input_id {
        bustype: 0,
        vendor: 0,
        product: 0,
        version: 0,
    };
    // SAFETY: EVIOCGID writes one `struct input_id`.
    check(unsafe { libc::ioctl(fd.as_fd().as_raw_fd(), EVIOCGID as _, &raw mut id) })?;
    Ok(id)
}

/// `EVIOCGABS(abs)`.
pub fn input_absinfo(fd: impl AsFd, abs: u8) -> io::Result<libc::input_absinfo> {
    let mut info = libc::input_absinfo {
        value: 0,
        minimum: 0,
        maximum: 0,
        fuzz: 0,
        flat: 0,
        resolution: 0,
    };
    // SAFETY: EVIOCGABS writes one `struct input_absinfo`.
    check(unsafe { libc::ioctl(fd.as_fd().as_raw_fd(), eviocgabs(abs) as _, &raw mut info) })?;
    Ok(info)
}

/// An ioctl that takes an integer argument by value (`EVIOCGRAB`, `UI_SET_*BIT`) or none (`UI_DEV_CREATE`).
///
/// # Panics
///
/// For any other request.
pub fn ioctl_int(fd: impl AsFd, req: c_ulong, arg: c_int) -> io::Result<()> {
    assert!(matches!(
        req,
        EVIOCGRAB
            | UI_DEV_CREATE
            | UI_SET_EVBIT
            | UI_SET_KEYBIT
            | UI_SET_RELBIT
            | UI_SET_ABSBIT
            | UI_SET_LEDBIT
    ));
    // SAFETY: these requests read no memory: the argument is the value itself.
    check(unsafe {
        libc::ioctl(
            fd.as_fd().as_raw_fd(),
            req as _,
            c_ulong::from(arg.unsigned_abs()),
        )
    })?;
    Ok(())
}

/// `EVIOCSMASK`: which codes of event type `ty` this file receives (type 0: which event types), the first
/// `long` of the bitmap (enough for the types and the relative axes): the kernel takes a bitmap of whole `long`s
/// only, and fails anything else with `EINVAL`.
pub fn set_event_mask(fd: impl AsFd, ty: u32, bits: libc::c_ulong) -> io::Result<()> {
    let codes = bits.to_ne_bytes();
    let mask = InputMask {
        ty,
        codes_size: u32::try_from(codes.len()).unwrap_or(u32::MAX),
        codes_ptr: codes.as_ptr() as u64,
    };
    // SAFETY: the kernel reads `codes_size` bytes from `codes_ptr`, which `codes` holds for the call.
    check(unsafe { libc::ioctl(fd.as_fd().as_raw_fd(), EVIOCSMASK as _, &raw const mask) })?;
    Ok(())
}

/// Runs the calling thread at the scheduler policy `SCHED_FIFO` and `priority`, with `SCHED_RESET_ON_FORK`: the
/// kernel gives every process and thread it starts the normal policy back, so `command()`s don't run in real time.
///
/// The system call itself, not libc's wrapper: musl's `sched_setscheduler` is a stub that fails with ENOSYS (the
/// call sets a thread's policy, not a process's, as POSIX would have it). glibc's wrapper is this same call.
pub fn set_fifo_scheduler(priority: c_int) -> io::Result<()> {
    // The kernel's struct sched_param is this one int; libc's may be larger (musl's is).
    let param: c_int = priority;
    // SAFETY: plain syscall; the kernel reads one int from the pointer, which `param` holds for the call.
    let ret = unsafe {
        libc::syscall(
            libc::SYS_sched_setscheduler,
            0,
            libc::SCHED_FIFO | libc::SCHED_RESET_ON_FORK,
            &raw const param,
        )
    };
    if ret < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

unsafe extern "C" {
    static environ: *const *const c_char;
}

/// The attributes and file actions of a spawn, destroyed on drop.
struct Spawn {
    attr: libc::posix_spawnattr_t,
    actions: libc::posix_spawn_file_actions_t,
}

impl Drop for Spawn {
    fn drop(&mut self) {
        // SAFETY: both were initialized in `spawn_shell`, which only builds a `Spawn` after that.
        unsafe {
            libc::posix_spawnattr_destroy(&raw mut self.attr);
            libc::posix_spawn_file_actions_destroy(&raw mut self.actions);
        }
    }
}

fn check_errno(ret: c_int) -> io::Result<()> {
    if ret == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(ret))
    }
}

/// Starts `/bin/sh -c <cmd>` with the daemon's environment and stdin, stdout and stderr on `/dev/null`, as keyd
/// does, but with the default scheduler policy (the daemon's `SCHED_RESET_ON_FORK`, see `set_fifo_scheduler`) and
/// default signal dispositions: keyd's commands inherit its real-time priority and its ignored SIGPIPE. Every other descriptor of the daemon is close-on-exec. The child
/// is not waited for: the daemon ignores SIGCHLD, so the kernel reaps it.
pub fn spawn_shell(cmd: &CStr) -> io::Result<()> {
    const SH: &CStr = c"/bin/sh";
    const DASH_C: &CStr = c"-c";
    const DEV_NULL: &CStr = c"/dev/null";

    // SAFETY: zeroed is a valid bit pattern for these plain C structs, which are then initialized by their init
    // functions before any other use.
    let mut s: Spawn = unsafe { std::mem::zeroed() };
    // SAFETY: valid pointers to the structs above.
    unsafe {
        check_errno(libc::posix_spawnattr_init(&raw mut s.attr))?;
        if let Err(e) = check_errno(libc::posix_spawn_file_actions_init(&raw mut s.actions)) {
            libc::posix_spawnattr_destroy(&raw mut s.attr);
            std::mem::forget(s);
            return Err(e);
        }
    }

    // SAFETY: the attributes and actions are initialized; the strings are NUL-terminated and outlive the calls.
    unsafe {
        let mut all: libc::sigset_t = std::mem::zeroed();
        libc::sigfillset(&raw mut all);
        let mut none: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&raw mut none);

        check_errno(libc::posix_spawnattr_setsigdefault(
            &raw mut s.attr,
            &raw const all,
        ))?;
        check_errno(libc::posix_spawnattr_setsigmask(
            &raw mut s.attr,
            &raw const none,
        ))?;
        // Not POSIX_SPAWN_SETSCHEDULER: musl refuses it (ENOSYS), and the kernel resets the policy anyway.
        let flags = libc::POSIX_SPAWN_SETSIGDEF | libc::POSIX_SPAWN_SETSIGMASK;
        check_errno(libc::posix_spawnattr_setflags(
            &raw mut s.attr,
            flags.try_into().unwrap_or(0),
        ))?;

        for fd in 0..3 {
            check_errno(libc::posix_spawn_file_actions_addopen(
                &raw mut s.actions,
                fd,
                DEV_NULL.as_ptr(),
                libc::O_RDWR,
                0,
            ))?;
        }

        let argv = [SH.as_ptr(), DASH_C.as_ptr(), cmd.as_ptr(), std::ptr::null()];
        let mut pid: libc::pid_t = 0;
        check_errno(libc::posix_spawn(
            &raw mut pid,
            SH.as_ptr(),
            &raw const s.actions,
            &raw const s.attr,
            argv.as_ptr().cast::<*mut c_char>(),
            environ.cast::<*mut c_char>(),
        ))?;
    }

    Ok(())
}

/// Blocks `signals` in this thread and returns a file that reads them (`signalfd`), so that they arrive as
/// events instead of interrupting.
pub fn signalfd(signals: &[c_int]) -> io::Result<std::os::fd::OwnedFd> {
    use std::os::fd::FromRawFd;

    // SAFETY: zeroed is a valid `sigset_t`, initialized by sigemptyset before use.
    let mut set: libc::sigset_t = unsafe { std::mem::zeroed() };
    // SAFETY: valid pointers.
    unsafe {
        libc::sigemptyset(&raw mut set);
        for &s in signals {
            libc::sigaddset(&raw mut set, s);
        }
        check_errno(libc::pthread_sigmask(
            libc::SIG_BLOCK,
            &raw const set,
            std::ptr::null_mut(),
        ))?;
    }
    // SAFETY: valid pointer; the returned descriptor is new and owned by nobody else.
    let fd = check(unsafe {
        libc::signalfd(-1, &raw const set, libc::SFD_CLOEXEC | libc::SFD_NONBLOCK)
    })?;
    // SAFETY: `fd` was just returned by signalfd.
    Ok(unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) })
}

/// The id of the group `name`, through NSS (`getgrnam_r`).
pub fn group_id(name: &CStr) -> io::Result<Option<u32>> {
    let mut buf = vec![0 as c_char; 4096];
    loop {
        // SAFETY: zeroed is valid for `struct group`, which getgrnam_r fills in.
        let mut grp: libc::group = unsafe { std::mem::zeroed() };
        let mut result: *mut libc::group = std::ptr::null_mut();
        // SAFETY: valid pointers; `buf` is as long as said.
        let ret = unsafe {
            libc::getgrnam_r(
                name.as_ptr(),
                &raw mut grp,
                buf.as_mut_ptr(),
                buf.len(),
                &raw mut result,
            )
        };
        match ret {
            0 if result.is_null() => return Ok(None),
            0 => return Ok(Some(grp.gr_gid)),
            libc::ERANGE if buf.len() < 1 << 20 => buf.resize(buf.len() * 2, 0),
            e => return Err(io::Error::from_raw_os_error(e)),
        }
    }
}

/// Ignores `SIGCHLD`, so that the kernel reaps the commands the daemon starts, and `SIGPIPE`.
pub fn ignore_child_and_pipe_signals() -> io::Result<()> {
    for sig in [libc::SIGCHLD, libc::SIGPIPE] {
        // SAFETY: SIG_IGN is a valid disposition for both.
        if unsafe { libc::signal(sig, libc::SIG_IGN) } == libc::SIG_ERR {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_numbers_match_the_kernel_headers() {
        // Values of the C macros on Linux (x86_64 and aarch64 share them).
        assert_eq!(EVIOCGRAB, 0x4004_4590);
        assert_eq!(EVIOCGID, 0x8008_4502);
        assert_eq!(eviocgname(64), 0x8040_4506);
        assert_eq!(eviocgkey(96), 0x8060_4518);
        assert_eq!(eviocgbit(1, 96), 0x8060_4521);
        assert_eq!(eviocgabs(0), 0x8018_4540);
        assert_eq!(EVIOCSMASK, 0x4010_4593);
        assert_eq!(UI_DEV_CREATE, 0x5501);
        assert_eq!(UI_SET_EVBIT, 0x4004_5564);
        assert_eq!(UI_SET_LEDBIT, 0x4004_5569);
    }
}
