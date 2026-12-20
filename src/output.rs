//! The daemon's output: events to the virtual keyboard and pointer, with the pauses keyd makes between them
//! (macro steps, the delay before a mouse button, `keyd input -t`), commands and replies to clients, in order.
//!
//! keyd sleeps for those pauses, which stops the whole daemon: no input is read meanwhile, and what was typed
//! gets the time at which keyd wakes up. Here a pause holds back what comes after it in a queue, and the daemon
//! goes on reading input, at its real time; the output stays in keyd's order. The queue is allocated once. Should
//! it ever fill up, the output falls back to keyd's way: it waits for the pauses then and there.

use std::collections::VecDeque;
use std::ffi::CStr;
use std::os::fd::AsFd;
use std::time::Duration;

use crate::input::{
    ABS_X, ABS_Y, BTN_BACK, BTN_EXTRA, BTN_FORWARD, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, BTN_SIDE,
    EV_ABS, EV_KEY, EV_REL, EVENT_SIZE, Event, KEY_VOICECOMMAND, KEY_ZOOM, REL_HWHEEL, REL_WHEEL,
    REL_X, REL_Y,
};
use crate::keys::{
    KEYD_LEFT_MOUSE, KEYD_MIDDLE_MOUSE, KEYD_MOUSE_1, KEYD_MOUSE_2, KEYD_MOUSE_BACK,
    KEYD_MOUSE_FORWARD, KEYD_RIGHT_MOUSE, KEYD_SCROLL_DOWN, KEYD_SCROLL_LEFT, KEYD_SCROLL_RIGHT,
    KEYD_SCROLL_UP, KEYD_VOICECOMMAND, KEYD_ZOOM,
};
use crate::uinput::VirtualDevices;

const QUEUE_CAPACITY: usize = 1 << 16;
const COMMAND_SLOTS: usize = 16;
/// keyd's `struct command` holds 256 bytes; one more for the NUL.
const COMMAND_LEN: usize = 257;
const BATCH: usize = 64;
/// keyd waits this long before a mouse button, so that the keys before it arrive first.
const BUTTON_DELAY_US: u32 = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Target {
    Keyboard,
    Pointer,
}

#[derive(Debug, Clone, Copy)]
enum Op {
    Event(Target, Event),
    Sleep(u32),
    /// A reply that a client waits for, after the output its request made.
    Reply(u16, u32),
    Command(u8),
}

/// The output, and the keys it has pressed on the virtual keyboard.
pub struct Output {
    devices: VirtualDevices,
    queue: VecDeque<Op>,
    /// When the pause at the head of the queue ends, in nanoseconds of `CLOCK_MONOTONIC`.
    paused_until: Option<u64>,
    batch: [u8; EVENT_SIZE * BATCH],
    batch_len: usize,
    batch_target: Target,
    /// Replies due, for the daemon to send.
    pub replies: Vec<(u16, u32)>,
    commands: Box<[[u8; COMMAND_LEN]; COMMAND_SLOTS]>,
    commands_used: [bool; COMMAND_SLOTS],
    /// The keys pressed through the daemon's `send_key`, which a reload releases (keyd's `keystate`).
    keystate: [bool; 256],
}

/// The monotonic clock in nanoseconds.
#[must_use]
pub fn now_ns() -> u64 {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    u64::try_from(t.tv_sec).unwrap_or(0) * 1_000_000_000 + u64::try_from(t.tv_nsec).unwrap_or(0)
}

impl Output {
    #[must_use]
    pub fn new(devices: VirtualDevices) -> Self {
        Self {
            devices,
            queue: VecDeque::with_capacity(QUEUE_CAPACITY),
            paused_until: None,
            batch: [0; EVENT_SIZE * BATCH],
            batch_len: 0,
            batch_target: Target::Keyboard,
            replies: Vec::with_capacity(256),
            commands: Box::new([[0; COMMAND_LEN]; COMMAND_SLOTS]),
            commands_used: [false; COMMAND_SLOTS],
            keystate: [false; 256],
        }
    }

    fn push(&mut self, op: Op) {
        if self.queue.len() == QUEUE_CAPACITY {
            self.drain_blocking();
        }
        self.queue.push_back(op);
    }

    fn event(&mut self, target: Target, ty: u16, code: u16, value: i32) {
        self.push(Op::Event(target, Event { ty, code, value }));
    }

    fn syn(&mut self, target: Target) {
        self.push(Op::Event(target, Event::SYN));
    }

    /// keyd's `vkbd_send_key`: a key to the virtual keyboard, or a mouse button to the virtual pointer after
    /// keyd's delay.
    pub fn raw_key(&mut self, code: u8, state: i32) {
        let button = match code {
            KEYD_LEFT_MOUSE => Some(BTN_LEFT),
            KEYD_MIDDLE_MOUSE => Some(BTN_MIDDLE),
            KEYD_RIGHT_MOUSE => Some(BTN_RIGHT),
            KEYD_MOUSE_1 => Some(BTN_SIDE),
            KEYD_MOUSE_2 => Some(BTN_EXTRA),
            KEYD_MOUSE_BACK => Some(BTN_BACK),
            KEYD_MOUSE_FORWARD => Some(BTN_FORWARD),
            _ => None,
        };

        if let Some(btn) = button {
            self.push(Op::Sleep(BUTTON_DELAY_US));
            self.event(Target::Pointer, EV_KEY, btn, state);
            self.syn(Target::Pointer);
        } else {
            let code = match code {
                KEYD_ZOOM => KEY_ZOOM,
                KEYD_VOICECOMMAND => KEY_VOICECOMMAND,
                c => c.into(),
            };
            self.event(Target::Keyboard, EV_KEY, code, state);
            self.syn(Target::Keyboard);
        }
    }

    /// keyd's daemon `send_key`: the scroll codes scroll, the others are keys; remembers what is pressed.
    pub fn key(&mut self, code: u8, pressed: bool) {
        self.keystate[usize::from(code)] = pressed;

        match code {
            KEYD_SCROLL_DOWN => {
                if pressed {
                    self.scroll(0, -1);
                }
            }
            KEYD_SCROLL_UP => {
                if pressed {
                    self.scroll(0, 1);
                }
            }
            KEYD_SCROLL_RIGHT => {
                if pressed {
                    self.scroll(1, 0);
                }
            }
            KEYD_SCROLL_LEFT => {
                if pressed {
                    self.scroll(-1, 0);
                }
            }
            _ => self.raw_key(code, i32::from(pressed)),
        }
    }

    /// Releases every key pressed through [`Output::key`] (keyd's `clear_vkbd`).
    pub fn release_all(&mut self) {
        for code in 0..=255u8 {
            if self.keystate[usize::from(code)] {
                self.raw_key(code, 0);
                self.keystate[usize::from(code)] = false;
            }
        }
    }

    /// keyd writes both axes, zero or not; the kernel drops a zero.
    pub fn scroll(&mut self, x: i32, y: i32) {
        self.event(Target::Pointer, EV_REL, REL_WHEEL, y);
        self.event(Target::Pointer, EV_REL, REL_HWHEEL, x);
        self.syn(Target::Pointer);
    }

    pub fn mouse_move(&mut self, x: i32, y: i32) {
        if x != 0 {
            self.event(Target::Pointer, EV_REL, REL_X, x);
        }
        if y != 0 {
            self.event(Target::Pointer, EV_REL, REL_Y, y);
        }
        self.syn(Target::Pointer);
    }

    /// keyd sends no coordinate of 0.
    pub fn mouse_move_abs(&mut self, x: i32, y: i32) {
        if x != 0 {
            self.event(Target::Pointer, EV_ABS, ABS_X, x);
        }
        if y != 0 {
            self.event(Target::Pointer, EV_ABS, ABS_Y, y);
        }
        self.syn(Target::Pointer);
    }

    pub fn sleep_us(&mut self, us: u64) {
        if us > 0 {
            self.push(Op::Sleep(u32::try_from(us).unwrap_or(u32::MAX)));
        }
    }

    /// A reply to a client, once the output before it is out.
    pub fn reply(&mut self, slot: u16, generation: u32) {
        self.push(Op::Reply(slot, generation));
    }

    /// A shell command, once the output before it is out. If too many are waiting, it runs now.
    pub fn command(&mut self, cmd: &[u8]) {
        let cmd = crate::strutil::cstr(cmd);
        let Some(slot) = self.commands_used.iter().position(|u| !u) else {
            run_command(cmd);
            return;
        };

        let buf = &mut self.commands[slot];
        let n = cmd.len().min(COMMAND_LEN - 1);
        buf[..n].copy_from_slice(&cmd[..n]);
        buf[n] = 0;
        self.commands_used[slot] = true;
        self.push(Op::Command(u8::try_from(slot).unwrap_or(0)));
    }

    /// Whether everything has been written.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    fn flush(&mut self) {
        if self.batch_len == 0 {
            return;
        }
        let fd = match self.batch_target {
            Target::Keyboard => self.devices.keyboard.as_fd(),
            Target::Pointer => self.devices.pointer.as_fd(),
        };
        if let Err(e) = crate::ipc::write_all(fd, &self.batch[..self.batch_len]) {
            // As keyd: the virtual devices are what the daemon is for.
            crate::log::die(&format!("could not write to uinput: {e}"));
        }
        self.batch_len = 0;
    }

    /// Writes out what is due at `now` (nanoseconds of the monotonic clock). Returns when the next pause ends,
    /// if one holds back the rest.
    pub fn run(&mut self, now: u64) -> Option<u64> {
        if let Some(until) = self.paused_until {
            if now < until {
                return Some(until);
            }
            self.paused_until = None;
        }

        while let Some(op) = self.queue.pop_front() {
            match op {
                Op::Event(target, ev) => {
                    if self.batch_target != target || self.batch_len == self.batch.len() {
                        self.flush();
                        self.batch_target = target;
                    }
                    self.batch[self.batch_len..self.batch_len + EVENT_SIZE]
                        .copy_from_slice(&ev.to_bytes());
                    self.batch_len += EVENT_SIZE;
                }
                Op::Sleep(us) => {
                    self.flush();
                    let until = now_ns() + u64::from(us) * 1000;
                    self.paused_until = Some(until);
                    return Some(until);
                }
                Op::Reply(slot, generation) => {
                    self.flush();
                    self.replies.push((slot, generation));
                }
                Op::Command(slot) => {
                    self.flush();
                    let i = usize::from(slot);
                    run_command(crate::strutil::cstr(&self.commands[i]));
                    self.commands_used[i] = false;
                }
            }
        }

        self.flush();
        None
    }

    /// Writes out half the queue, sleeping through its pauses, as keyd would have.
    fn drain_blocking(&mut self) {
        while self.queue.len() > QUEUE_CAPACITY / 2 {
            if let Some(until) = self.run(now_ns()) {
                std::thread::sleep(Duration::from_nanos(until.saturating_sub(now_ns())));
            }
        }
    }
}

fn run_command(cmd: &[u8]) {
    crate::debug!(1, "executing command: {}", String::from_utf8_lossy(cmd));
    let mut buf = [0u8; COMMAND_LEN];
    let n = cmd.len().min(COMMAND_LEN - 1);
    buf[..n].copy_from_slice(&cmd[..n]);
    let Ok(cmd) = CStr::from_bytes_until_nul(&buf) else {
        return;
    };
    if let Err(e) = crate::sys::spawn_shell(cmd) {
        crate::log::log(&format!(
            "r{{ERROR:}} could not run {}: {e}\n",
            cmd.to_string_lossy()
        ));
    }
}
