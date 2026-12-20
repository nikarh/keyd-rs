//! keyd's virtual devices (`vkbd/uinput.c`): the keyboard that carries keyd's output, and the pointer that
//! carries mouse buttons, movement and scrolling.

use std::io;
use std::os::fd::OwnedFd;

use rustix::fs::{Mode, OFlags};

use crate::input::{
    ABS_X, ABS_Y, BTN_LEFT, BTN_TASK, BUS_USB, EV_ABS, EV_KEY, EV_LED, EV_REL, EV_REP, EV_SYN,
    KEY_VOICECOMMAND, KEY_ZOOM, LED_MISC, LED_NUML, REL_HWHEEL, REL_WHEEL, REL_X, REL_Y, REL_Z,
    UINPUT_MAX_NAME_SIZE, UINPUT_USER_DEV_SIZE,
};
use crate::sys::{
    self, UI_DEV_CREATE, UI_SET_ABSBIT, UI_SET_EVBIT, UI_SET_KEYBIT, UI_SET_LEDBIT, UI_SET_RELBIT,
};
use crate::tables::keys::KEYCODE_TABLE;

pub const KEYBOARD_NAME: &str = "keyd virtual keyboard";
pub const POINTER_NAME: &str = "keyd virtual pointer";
pub const VENDOR: u16 = 0x0FAC;
pub const KEYBOARD_PRODUCT: u16 = 0x0ADE;
pub const POINTER_PRODUCT: u16 = 0x1ADE;

/// The bytes of the legacy `struct uinput_user_dev` (bus USB), which keyd writes to create its devices, for
/// kernels without `UI_DEV_SETUP`.
#[must_use]
pub fn user_dev(
    name: &str,
    vendor: u16,
    product: u16,
    absmax: &[(u16, i32)],
) -> [u8; UINPUT_USER_DEV_SIZE] {
    let mut b = [0u8; UINPUT_USER_DEV_SIZE];
    let n = name.len().min(UINPUT_MAX_NAME_SIZE - 1);
    b[..n].copy_from_slice(&name.as_bytes()[..n]);

    let id = UINPUT_MAX_NAME_SIZE;
    b[id..id + 2].copy_from_slice(&BUS_USB.to_ne_bytes());
    b[id + 2..id + 4].copy_from_slice(&vendor.to_ne_bytes());
    b[id + 4..id + 6].copy_from_slice(&product.to_ne_bytes());

    // After the id (8 bytes) and ff_effects_max (4): absmax[ABS_CNT].
    let absmax_offset = id + 8 + 4;
    for &(axis, max) in absmax {
        let o = absmax_offset + 4 * usize::from(axis);
        b[o..o + 4].copy_from_slice(&max.to_ne_bytes());
    }
    b
}

fn open_uinput() -> io::Result<OwnedFd> {
    Ok(rustix::fs::open(
        "/dev/uinput",
        OFlags::WRONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?)
}

fn create(fd: &OwnedFd, dev: &[u8]) -> io::Result<()> {
    let n = rustix::io::write(fd, dev)?;
    if n != dev.len() {
        return Err(io::ErrorKind::WriteZero.into());
    }
    sys::ioctl_int(fd, UI_DEV_CREATE, 0)
}

fn set(
    fd: &OwnedFd,
    req: std::ffi::c_ulong,
    bits: impl IntoIterator<Item = u16>,
) -> io::Result<()> {
    bits.into_iter()
        .try_for_each(|b| sys::ioctl_int(fd, req, b.into()))
}

/// keyd's virtual keyboard and pointer.
pub struct VirtualDevices {
    pub keyboard: OwnedFd,
    pub pointer: OwnedFd,
}

impl VirtualDevices {
    pub fn create() -> io::Result<Self> {
        let keyboard = open_uinput()?;
        set(&keyboard, UI_SET_EVBIT, [EV_REP, EV_KEY, EV_LED, EV_SYN])?;
        set(
            &keyboard,
            UI_SET_KEYBIT,
            (0..=255u16).filter(|&c| KEYCODE_TABLE[usize::from(c)].name.is_some()),
        )?;
        set(&keyboard, UI_SET_LEDBIT, LED_NUML..=LED_MISC)?;
        // keyd sends `voicecommand` too, but without its bit set the kernel drops it.
        set(&keyboard, UI_SET_KEYBIT, [KEY_ZOOM, KEY_VOICECOMMAND])?;
        create(
            &keyboard,
            &user_dev(KEYBOARD_NAME, VENDOR, KEYBOARD_PRODUCT, &[]),
        )?;

        let pointer = open_uinput()?;
        set(&pointer, UI_SET_EVBIT, [EV_REL, EV_ABS, EV_KEY, EV_SYN])?;
        set(&pointer, UI_SET_ABSBIT, [ABS_X, ABS_Y])?;
        set(
            &pointer,
            UI_SET_RELBIT,
            [REL_X, REL_WHEEL, REL_HWHEEL, REL_Y, REL_Z],
        )?;
        set(&pointer, UI_SET_KEYBIT, BTN_LEFT..=BTN_TASK)?;
        create(
            &pointer,
            &user_dev(
                POINTER_NAME,
                VENDOR,
                POINTER_PRODUCT,
                &[(ABS_X, 1024), (ABS_Y, 1024)],
            ),
        )?;

        Ok(Self { keyboard, pointer })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_dev_layout() {
        let b = user_dev(
            POINTER_NAME,
            VENDOR,
            POINTER_PRODUCT,
            &[(ABS_X, 1024), (ABS_Y, 1024)],
        );
        let dev: libc::uinput_user_dev = {
            // The same bytes through libc's struct, field by field.
            let mut d = libc::uinput_user_dev {
                name: [0; UINPUT_MAX_NAME_SIZE],
                id: libc::input_id {
                    bustype: 0,
                    vendor: 0,
                    product: 0,
                    version: 0,
                },
                ff_effects_max: 0,
                absmax: [0; 64],
                absmin: [0; 64],
                absfuzz: [0; 64],
                absflat: [0; 64],
            };
            d.id = libc::input_id {
                bustype: BUS_USB,
                vendor: VENDOR,
                product: POINTER_PRODUCT,
                version: 0,
            };
            d.absmax[0] = 1024;
            d.absmax[1] = 1024;
            for (d, s) in d.name.iter_mut().zip(POINTER_NAME.bytes()) {
                *d = s.cast_signed();
            }
            d
        };
        let offset = std::mem::offset_of!(libc::uinput_user_dev, absmax);
        assert_eq!(offset, UINPUT_MAX_NAME_SIZE + 12);
        assert_eq!(&b[offset..offset + 8], &[0, 4, 0, 0, 0, 4, 0, 0]);
        assert_eq!(
            b[UINPUT_MAX_NAME_SIZE + 4..UINPUT_MAX_NAME_SIZE + 6],
            dev.id.product.to_ne_bytes()
        );
        assert_eq!(&b[..POINTER_NAME.len()], POINTER_NAME.as_bytes());
    }
}
