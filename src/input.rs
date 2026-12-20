//! Linux input constants (`<linux/input-event-codes.h>`, `<linux/uinput.h>`) and the raw `struct input_event`.
//! `tests/kernel.rs` checks every value against the C headers.

pub const EV_SYN: u16 = 0;
pub const EV_KEY: u16 = 1;
pub const EV_REL: u16 = 2;
pub const EV_ABS: u16 = 3;
pub const EV_MSC: u16 = 4;
pub const EV_LED: u16 = 17;
pub const EV_REP: u16 = 20;
pub const EV_MAX: u16 = 31;

pub const SYN_REPORT: u16 = 0;
pub const SYN_DROPPED: u16 = 3;

pub const REL_X: u16 = 0;
pub const REL_Y: u16 = 1;
pub const REL_Z: u16 = 2;
pub const REL_HWHEEL: u16 = 6;
pub const REL_WHEEL: u16 = 8;

pub const ABS_X: u16 = 0;
pub const ABS_Y: u16 = 1;
pub const ABS_CNT: usize = 64;

pub const LED_NUML: u16 = 0;
pub const LED_CAPSL: u16 = 1;
pub const LED_MISC: u16 = 8;

pub const KEY_MAX: u16 = 767;
pub const KEY_1: u16 = 2;
pub const KEY_0: u16 = 11;
pub const KEY_Q: u16 = 16;
pub const KEY_W: u16 = 17;
pub const KEY_E: u16 = 18;
pub const KEY_R: u16 = 19;
pub const KEY_T: u16 = 20;
pub const KEY_Y: u16 = 21;
pub const KEY_BRIGHTNESSUP: u16 = 225;
pub const KEY_VOLUMEUP: u16 = 115;
pub const KEY_TOUCHPAD_TOGGLE: u16 = 530;
pub const KEY_TOUCHPAD_OFF: u16 = 532;
pub const KEY_MICMUTE: u16 = 248;
pub const KEY_ZOOM: u16 = 372;
pub const KEY_VOICECOMMAND: u16 = 582;

pub const BTN_LEFT: u16 = 272;
pub const BTN_RIGHT: u16 = 273;
pub const BTN_MIDDLE: u16 = 274;
pub const BTN_SIDE: u16 = 275;
pub const BTN_EXTRA: u16 = 276;
pub const BTN_FORWARD: u16 = 277;
pub const BTN_BACK: u16 = 278;
pub const BTN_TASK: u16 = 279;

pub const BUS_USB: u16 = 3;
pub const UINPUT_MAX_NAME_SIZE: usize = 80;

/// The bytes of a bitmap of `KEY_MAX + 1` bits, as `EVIOCGKEY` and `EVIOCGBIT(EV_KEY)` fill it.
pub const KEY_BITS_LEN: usize = (KEY_MAX as usize + 8) / 8;

/// The size of `struct input_event`: 24 bytes on 64-bit, 16 on 32-bit without 64-bit time.
pub const EVENT_SIZE: usize = size_of::<libc::input_event>();

/// The size of the legacy `struct uinput_user_dev` that keyd writes to create its devices.
pub const UINPUT_USER_DEV_SIZE: usize = size_of::<libc::uinput_user_dev>();

/// An input event without its time, which keyd neither reads nor writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Event {
    pub ty: u16,
    pub code: u16,
    pub value: i32,
}

impl Event {
    /// Reads an event from the bytes of a `struct input_event`, whose last 8 bytes are type, code and value on
    /// every ABI.
    #[must_use]
    pub fn from_bytes(b: &[u8; EVENT_SIZE]) -> Self {
        let [.., t0, t1, c0, c1, v0, v1, v2, v3] = *b;
        Self {
            ty: u16::from_ne_bytes([t0, t1]),
            code: u16::from_ne_bytes([c0, c1]),
            value: i32::from_ne_bytes([v0, v1, v2, v3]),
        }
    }

    /// The bytes of a `struct input_event` with a zero time, which the kernel fills in.
    #[must_use]
    pub fn to_bytes(self) -> [u8; EVENT_SIZE] {
        let mut b = [0; EVENT_SIZE];
        let (_, tail) = b.split_at_mut(EVENT_SIZE - 8);
        let (t, rest) = tail.split_at_mut(2);
        let (c, v) = rest.split_at_mut(2);
        t.copy_from_slice(&self.ty.to_ne_bytes());
        c.copy_from_slice(&self.code.to_ne_bytes());
        v.copy_from_slice(&self.value.to_ne_bytes());
        b
    }

    pub const SYN: Self = Self {
        ty: EV_SYN,
        code: SYN_REPORT,
        value: 0,
    };
}

/// Whether bit `n` of a little-endian bitmap of bytes is set (false past its end).
#[must_use]
pub fn test_bit(bits: &[u8], n: usize) -> bool {
    bits.get(n / 8).is_some_and(|b| b >> (n % 8) & 1 != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_round_trip() {
        let e = Event {
            ty: EV_KEY,
            code: 30,
            value: -2,
        };
        assert_eq!(Event::from_bytes(&e.to_bytes()), e);
        assert!(e.to_bytes()[..EVENT_SIZE - 8].iter().all(|&b| b == 0));
    }
}
