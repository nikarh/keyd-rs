//! Input devices (keyd's `device.c`): opening `/dev/input/event*`, what they can do, their ids, and the events
//! read from them, converted to keyd's.

use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::path::{Path, PathBuf};

use rustix::fs::{Mode, OFlags};

use crate::input::{
    ABS_X, ABS_Y, EV_ABS, EV_KEY, EV_LED, EV_REL, EV_SYN, Event, KEY_0, KEY_1, KEY_BITS_LEN,
    KEY_BRIGHTNESSUP, KEY_E, KEY_MICMUTE, KEY_Q, KEY_R, KEY_T, KEY_TOUCHPAD_OFF,
    KEY_TOUCHPAD_TOGGLE, KEY_VOLUMEUP, KEY_W, KEY_Y, REL_HWHEEL, REL_WHEEL, REL_X, REL_Y, test_bit,
};
use crate::sys;
use crate::tables::evdev::EVDEV_HIGH_CODES;

pub const CAP_MOUSE: u8 = 0x1;
pub const CAP_MOUSE_ABS: u8 = 0x2;
pub const CAP_KEYBOARD: u8 = 0x4;
/// Can emit keys, but is not necessarily a keyboard.
pub const CAP_KEY: u8 = 0x8;

/// keyd's vendor id, which marks its own virtual devices.
pub const VIRTUAL_VENDOR: u16 = 0x0FAC;

const NAME_LEN: usize = 64;
const PATH_LEN: usize = 256;

/// An event of a device, as keyd sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceEvent {
    /// `pressed` is the low byte of the event's value: nonzero for a press.
    Key {
        code: u8,
        pressed: u8,
    },
    Led {
        code: u8,
        value: u8,
    },
    MouseMove {
        x: i32,
        y: i32,
    },
    /// Positions scaled to a range of 1024.
    MouseMoveAbs {
        x: i32,
        y: i32,
    },
    MouseScroll {
        x: i32,
        y: i32,
    },
}

/// keyd's code for an evdev key code: the same below 256, a few above through keyd's table, none for the rest.
#[must_use]
pub fn map_key_code(code: u16) -> Option<u8> {
    match u8::try_from(code) {
        Ok(c) => Some(c),
        Err(_) => EVDEV_HIGH_CODES
            .get(usize::from(code - 256))
            .copied()
            .filter(|&c| c != 0),
    }
}

/// The state that turns a device's input events into keyd's (keyd's `device_read_event`).
#[derive(Debug, Clone, Copy, Default)]
pub struct Converter {
    pub minx: u32,
    pub maxx: u32,
    pub miny: u32,
    pub maxy: u32,
    pending_rel_x: u32,
    pending_rel_y: u32,
}

impl Converter {
    /// A converter for a device with these axis ranges.
    #[must_use]
    pub fn new(minx: u32, maxx: u32, miny: u32, maxy: u32) -> Self {
        Self {
            minx,
            maxx,
            miny,
            maxy,
            ..Self::default()
        }
    }
}

impl Converter {
    /// keyd scales positions by the axis range computed in unsigned 32 bits, then divides in 64.
    fn scale(value: i32, min: u32, max: u32) -> Option<i32> {
        let range = max.wrapping_sub(min);
        #[allow(clippy::cast_possible_truncation)] // keyd stores the result in an int32_t.
        (range != 0).then(|| (i64::from(value) * 1024 / i64::from(range)) as i32)
    }

    #[must_use]
    #[allow(
        clippy::cast_sign_loss,
        clippy::cast_possible_wrap,
        clippy::cast_possible_truncation
    )]
    pub fn convert(&mut self, ev: Event) -> Option<DeviceEvent> {
        match ev.ty {
            EV_REL => match ev.code {
                REL_WHEEL => Some(DeviceEvent::MouseScroll { x: 0, y: ev.value }),
                REL_HWHEEL => Some(DeviceEvent::MouseScroll { x: ev.value, y: 0 }),
                // Movement is sent once per report, for programs particular about grouping.
                REL_X => {
                    self.pending_rel_x = self.pending_rel_x.wrapping_add(ev.value as u32);
                    None
                }
                REL_Y => {
                    self.pending_rel_y = self.pending_rel_y.wrapping_add(ev.value as u32);
                    None
                }
                _ => None,
            },
            // Any EV_SYN, as in keyd.
            EV_SYN => {
                if self.pending_rel_x == 0 && self.pending_rel_y == 0 {
                    return None;
                }
                let e = DeviceEvent::MouseMove {
                    x: self.pending_rel_x as i32,
                    y: self.pending_rel_y as i32,
                };
                self.pending_rel_x = 0;
                self.pending_rel_y = 0;
                Some(e)
            }
            EV_ABS => match ev.code {
                ABS_X => Self::scale(ev.value, self.minx, self.maxx)
                    .map(|x| DeviceEvent::MouseMoveAbs { x, y: 0 }),
                ABS_Y => Self::scale(ev.value, self.miny, self.maxy)
                    .map(|y| DeviceEvent::MouseMoveAbs { x: 0, y }),
                _ => None,
            },
            EV_KEY => {
                // Repeats are ignored.
                if ev.value == 2 {
                    return None;
                }
                let code = map_key_code(ev.code)?;
                Some(DeviceEvent::Key {
                    code,
                    pressed: ev.value as u8,
                })
            }
            EV_LED => Some(DeviceEvent::Led {
                code: ev.code as u8,
                value: ev.value as u8,
            }),
            _ => None,
        }
    }

    /// Forgets movement not yet reported, as when events of the device were filtered.
    pub fn reset(&mut self) {
        self.pending_rel_x = 0;
        self.pending_rel_y = 0;
    }
}

/// keyd's device id hash: djb2 over the number of keys (big-endian), the first bytes of the absolute and relative
/// axis bitmaps, and the name as C `char`s (signed on x86, unsigned on ARM).
#[must_use]
pub fn generate_uid(num_keys: u32, absmask: u8, relmask: u8, name: &[u8]) -> u32 {
    let mut hash: u32 = 5183;
    for b in num_keys.to_be_bytes().into_iter().chain([absmask, relmask]) {
        hash = hash.wrapping_mul(33).wrapping_add(u32::from(b));
    }
    for &c in name.iter().take_while(|&&c| c != 0) {
        #[allow(clippy::cast_possible_wrap, clippy::cast_sign_loss)]
        let c = i32::from(c as std::ffi::c_char) as u32;
        hash = hash.wrapping_mul(33).wrapping_add(c);
    }
    hash
}

/// keyd's `resolve_device_capabilities`: the capabilities, number of keys and first bytes of the relative and
/// absolute axis bitmaps of a device.
fn capabilities(fd: impl AsFd) -> io::Result<(u8, u32, u8, u8)> {
    const MEDIA_KEYS: [u16; 5] = [
        KEY_BRIGHTNESSUP,
        KEY_VOLUMEUP,
        KEY_TOUCHPAD_TOGGLE,
        KEY_TOUCHPAD_OFF,
        KEY_MICMUTE,
    ];
    const KEYBOARD_KEYS: [u16; 16] = [
        KEY_1, 3, 4, 5, 6, 7, 8, 9, 10, KEY_0, KEY_Q, KEY_W, KEY_E, KEY_R, KEY_T, KEY_Y,
    ];

    let fd = fd.as_fd();
    let mut keymask = [0u8; KEY_BITS_LEN];
    let mut absmask = [0u8; 1];
    let mut relmask = [0u8; 1];
    sys::ioctl_read_bytes(fd, sys::eviocgbit(1, KEY_BITS_LEN), &mut keymask)?;
    sys::ioctl_read_bytes(fd, sys::eviocgbit(3, 1), &mut absmask)?;
    sys::ioctl_read_bytes(fd, sys::eviocgbit(2, 1), &mut relmask)?;
    let (absmask, relmask) = (absmask[0], relmask[0]);

    let num_keys: u32 = keymask.iter().map(|b| b.count_ones()).sum();
    let mut caps = 0;

    if relmask != 0 || absmask != 0 {
        caps |= CAP_MOUSE;
    }
    if absmask != 0 {
        caps |= CAP_MOUSE_ABS;
    }

    // Laptops put some hotkeys on a device of their own: one with media keys counts as a keyboard.
    let media = MEDIA_KEYS
        .iter()
        .filter(|&&k| test_bit(&keymask, k.into()))
        .count();
    let keyboard = KEYBOARD_KEYS
        .iter()
        .filter(|&&k| test_bit(&keymask, k.into()))
        .count();

    if num_keys != 0 {
        caps |= CAP_KEY;
    }
    if keyboard == KEYBOARD_KEYS.len() || media != 0 {
        caps |= CAP_KEYBOARD;
    }

    Ok((caps, num_keys, relmask, absmask))
}

/// The events a device file receives (`EV_SYN` always does).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    All,
    /// For keyd's own devices: the LEDs that programs set on them.
    LedOnly,
    /// For devices that are watched but not remapped: keys, for the panic sequence.
    Keys,
    /// For mice that are watched but not remapped: buttons and wheels end what the keyboard waits for.
    KeysAndWheels,
}

#[derive(Debug)]
pub struct Device {
    pub fd: OwnedFd,
    pub path: PathBuf,
    /// The device number, which identifies the device whatever path it was opened at.
    pub rdev: u64,
    /// `vendor:product:hash`, as keyd makes it.
    pub id: [u8; 18],
    /// The name as `EVIOCGNAME` filled keyd's 64 bytes: without a NUL for a name of 64 bytes or more.
    name: [u8; NAME_LEN],
    pub capabilities: u8,
    pub is_virtual: bool,
    pub conv: Converter,
}

impl Device {
    /// Opens an event device (keyd's `device_init`). `Ok(None)` for a device that is neither a keyboard nor a
    /// mouse, or whose name can't be read.
    pub fn open(path: &Path) -> io::Result<Option<Self>> {
        let fd = rustix::fs::open(
            path,
            OFlags::RDWR | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        let rdev = rustix::fs::fstat(&fd)?.st_rdev;

        let Ok((caps, num_keys, relmask, absmask)) = capabilities(&fd) else {
            return Ok(None);
        };

        let mut name = [0u8; NAME_LEN];
        if sys::ioctl_read_bytes(&fd, sys::eviocgname(NAME_LEN), &mut name).is_err() {
            return Ok(None);
        }

        let mut conv = Converter::default();
        if caps & CAP_MOUSE_ABS != 0 {
            let (Ok(x), Ok(y)) = (sys::input_absinfo(&fd, 0), sys::input_absinfo(&fd, 1)) else {
                return Ok(None);
            };
            #[allow(clippy::cast_sign_loss)] // keyd keeps them in uint32_t.
            {
                (conv.minx, conv.maxx) = (x.minimum as u32, x.maximum as u32);
                (conv.miny, conv.maxy) = (y.minimum as u32, y.maximum as u32);
            }
        }

        if caps == 0 {
            return Ok(None);
        }

        let Ok(info) = sys::input_id(&fd) else {
            return Ok(None);
        };

        // keyd hashes the name as a C string: one of 64 bytes or more has no NUL and runs on into the path,
        // which follows it in keyd's struct (cut to 255 bytes).
        let path_bytes = std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str());
        let mut hashed = [0u8; NAME_LEN + PATH_LEN];
        let (n, p) = hashed.split_at_mut(NAME_LEN);
        n.copy_from_slice(&name);
        for (d, s) in p.iter_mut().zip(path_bytes.iter().take(PATH_LEN - 1)) {
            *d = *s;
        }
        let uid = generate_uid(num_keys, absmask, relmask, &hashed);

        let mut id = [0u8; 18];
        let s = format!("{:04x}:{:04x}:{uid:08x}", info.vendor, info.product);
        id.copy_from_slice(s.as_bytes());

        Ok(Some(Self {
            fd,
            path: path.to_path_buf(),
            rdev,
            id,
            name,
            capabilities: caps,
            is_virtual: info.vendor == VIRTUAL_VENDOR,
            conv,
        }))
    }

    /// The name, up to its NUL.
    #[must_use]
    pub fn name(&self) -> &[u8] {
        crate::strutil::cstr(&self.name)
    }

    /// The id as text.
    #[must_use]
    pub fn id(&self) -> &str {
        std::str::from_utf8(&self.id).unwrap_or_default()
    }

    pub fn grab(&self, on: bool) -> io::Result<()> {
        sys::ioctl_int(&self.fd, sys::EVIOCGRAB, i32::from(on))
    }

    /// The keys held down now, by evdev code. Takes the key events still queued for this file out of the queue.
    pub fn key_state(&self, bits: &mut [u8; KEY_BITS_LEN]) -> io::Result<()> {
        sys::ioctl_read_bytes(&self.fd, sys::eviocgkey(KEY_BITS_LEN), bits).map(|_| ())
    }

    /// Which events reach this file (`EVIOCSMASK`, Linux 4.4), so that the daemon isn't woken for those it
    /// ignores. Fails on older kernels, where all events keep coming.
    pub fn set_filter(&mut self, filter: Filter) -> io::Result<()> {
        const fn bit(n: u16) -> libc::c_ulong {
            1 << n
        }

        let (types, rel): (libc::c_ulong, libc::c_ulong) = match filter {
            Filter::All => (libc::c_ulong::MAX, libc::c_ulong::MAX),
            Filter::LedOnly => (bit(EV_LED), 0),
            Filter::Keys => (bit(EV_KEY), 0),
            Filter::KeysAndWheels => (
                bit(EV_KEY) | bit(EV_REL),
                (1 << REL_WHEEL) | (1 << REL_HWHEEL),
            ),
        };

        sys::set_event_mask(&self.fd, EV_REL.into(), rel)?;
        sys::set_event_mask(&self.fd, 0, types)?;
        // Movement held back by a filter is gone.
        self.conv.reset();
        Ok(())
    }

    /// Sets a LED (keyd writes the event alone, without a report). A device that is gone fails, which is ignored.
    pub fn set_led(&self, code: u16, value: i32) {
        let ev = Event {
            ty: EV_LED,
            code,
            value,
        };
        let _ = rustix::io::write(&self.fd, &ev.to_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::{EV_MSC, SYN_DROPPED};

    #[test]
    fn uid() {
        // A name of 64 bytes runs on into the path.
        let mut a = [0u8; 80];
        a[..64].fill(b'x');
        a[64..70].copy_from_slice(b"/dev/i");
        let b = [b'x'; 64];
        assert_ne!(generate_uid(1, 0, 0, &a), generate_uid(1, 0, 0, &b));
        assert_eq!(
            generate_uid(0, 0, 0, b""),
            5183u32.wrapping_mul(33u32.pow(6))
        );
    }

    #[test]
    fn conversion() {
        let mut c = Converter {
            minx: 0,
            maxx: 2048,
            miny: 5,
            maxy: 5,
            ..Default::default()
        };
        let ev = |ty, code, value| Event { ty, code, value };

        assert_eq!(c.convert(ev(EV_REL, REL_X, 3)), None);
        assert_eq!(c.convert(ev(EV_REL, REL_X, -1)), None);
        assert_eq!(c.convert(ev(EV_MSC, 4, 1)), None);
        assert_eq!(
            c.convert(ev(EV_SYN, SYN_DROPPED, 0)),
            Some(DeviceEvent::MouseMove { x: 2, y: 0 })
        );
        assert_eq!(c.convert(ev(EV_SYN, 0, 0)), None);
        assert_eq!(
            c.convert(ev(EV_ABS, ABS_X, 1024)),
            Some(DeviceEvent::MouseMoveAbs { x: 512, y: 0 })
        );
        assert_eq!(c.convert(ev(EV_ABS, ABS_Y, 1024)), None);
        assert_eq!(c.convert(ev(EV_KEY, 30, 2)), None);
        assert_eq!(
            c.convert(ev(EV_KEY, 30, 257)),
            Some(DeviceEvent::Key {
                code: 30,
                pressed: 1
            })
        );
        assert_eq!(
            c.convert(ev(EV_KEY, 0x110, 1)),
            Some(DeviceEvent::Key {
                code: 249,
                pressed: 1
            })
        );
        assert_eq!(c.convert(ev(EV_KEY, 0x2ff, 1)), None);
        assert_eq!(
            c.convert(ev(EV_REL, REL_WHEEL, -2)),
            Some(DeviceEvent::MouseScroll { x: 0, y: -2 })
        );
    }
}
