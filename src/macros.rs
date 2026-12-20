//! keyd's macros (`macro.c`): `C-t hello enter`, `leftcontrol+n`, `100ms`, unicode characters.

use crate::keys::{
    KEYCODE_TABLE, MOD_SHIFT, MODIFIERS, parse_key_sequence, unicode_lookup_index, unicode_sequence,
};
use crate::strutil::{Strtok, atoi, is_timeval, utf8_read_char};

pub const MAX_MACRO_SIZE: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MacroEntry {
    /// A key with modifiers, tapped.
    KeySequence { code: u8, mods: u8 },
    /// A key pressed until the next [`MacroEntry::Release`].
    Hold(u8),
    /// Releases the keys held since the last release, in the order they were pressed.
    Release,
    /// The index of a codepoint in keyd's unicode table.
    Unicode(u16),
    /// A pause, in milliseconds.
    Timeout(u16),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Macro {
    pub entries: Vec<MacroEntry>,
}

/// Where a macro's keys and pauses go.
pub trait MacroSink {
    fn key(&mut self, code: u8, pressed: bool);
    fn sleep_us(&mut self, us: u64);
}

/// The data keyd stores in a 16-bit entry: a time value's `atoi` truncated to 16 bits.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn timeval(s: &[u8]) -> u16 {
    atoi(s) as u16
}

impl Macro {
    /// Parses a macro expression (the inside of `macro(...)`, already unescaped). Tokens are separated by spaces:
    /// a key sequence, keys joined by `+` (held together, with optional pauses), a pause (`10ms`), or text whose
    /// characters are typed one by one (ASCII through their keys, others through the unicode table; characters
    /// that are neither are skipped, as are the codepoint at index 0 of the unicode table, as in keyd).
    pub fn parse(s: &[u8]) -> Result<Self, String> {
        let mut entries = Vec::new();
        let mut add = |e: MacroEntry| {
            if entries.len() >= MAX_MACRO_SIZE {
                return Err(format!("maximum macro size ({MAX_MACRO_SIZE}) exceeded"));
            }
            entries.push(e);
            Ok(())
        };

        for tok in Strtok::new(s, b" ") {
            if let Some((code, mods)) = parse_key_sequence(tok) {
                add(MacroEntry::KeySequence { code, mods })?;
            } else if tok.contains(&b'+') {
                for key in Strtok::new(tok, b"+") {
                    if is_timeval(key) {
                        add(MacroEntry::Timeout(timeval(key)))?;
                    } else if let Some((code, _)) = parse_key_sequence(key) {
                        add(MacroEntry::Hold(code))?;
                    } else {
                        return Err(format!(
                            "{} is not a valid key",
                            String::from_utf8_lossy(key)
                        ));
                    }
                }
                add(MacroEntry::Release)?;
            } else if is_timeval(tok) {
                add(MacroEntry::Timeout(timeval(tok)))?;
            } else {
                let mut t = tok;
                while let Some((sz, cp)) = utf8_read_char(t) {
                    let first = t.first().copied().unwrap_or(0);
                    if sz == 1 && cp < 128 {
                        for (code, ent) in (0..=255u8).zip(KEYCODE_TABLE.iter()) {
                            if ent.name == Some(&[first][..]) {
                                add(MacroEntry::KeySequence { code, mods: 0 })?;
                                break;
                            }
                            if ent.shifted_name == Some(&[first][..]) {
                                add(MacroEntry::KeySequence {
                                    code,
                                    mods: MOD_SHIFT,
                                })?;
                                break;
                            }
                        }
                    } else if let Some(idx) = unicode_lookup_index(cp).filter(|&i| i > 0) {
                        add(MacroEntry::Unicode(idx))?;
                    }
                    t = t.get(sz..).unwrap_or_default();
                }
            }
        }

        Ok(Self { entries })
    }

    /// Plays the macro into `sink`, pausing `timeout` microseconds after each entry (and between the modifiers and
    /// the key of a key sequence). Returns the time it takes in milliseconds, computed exactly as keyd does (in
    /// `long`, adding `timeout / 1e3` as a double after each entry).
    pub fn execute(&self, sink: &mut impl MacroSink, timeout: u64) -> i64 {
        let mut hold_start = None;
        let mut time: i64 = 0;

        for (i, ent) in self.entries.iter().enumerate() {
            match *ent {
                MacroEntry::Hold(code) => {
                    hold_start.get_or_insert(i);
                    sink.key(code, true);
                }
                MacroEntry::Release => {
                    if let Some(start) = hold_start.take() {
                        for held in self.entries.get(start..i).unwrap_or_default() {
                            sink.key(held.data_code(), false);
                        }
                    }
                }
                MacroEntry::Unicode(idx) => {
                    for code in unicode_sequence(idx) {
                        sink.key(code, true);
                        sink.key(code, false);
                    }
                }
                MacroEntry::KeySequence { code, mods } => {
                    for m in MODIFIERS {
                        if mods & m.mask != 0 {
                            sink.key(m.key, true);
                        }
                    }

                    if mods != 0 && timeout != 0 {
                        sink.sleep_us(timeout);
                    }

                    sink.key(code, true);
                    sink.key(code, false);

                    for m in MODIFIERS {
                        if mods & m.mask != 0 {
                            sink.key(m.key, false);
                        }
                    }
                }
                MacroEntry::Timeout(ms) => {
                    sink.sleep_us(u64::from(ms) * 1000);
                    time += i64::from(ms);
                }
            }

            if timeout != 0 {
                sink.sleep_us(timeout);
                time = add_ms_like_c(time, timeout);
            }
        }

        time
    }
}

/// `time += timeout / 1E3` with `time` a `long` and `timeout` a `size_t`: computed in double, truncated toward zero.
#[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
fn add_ms_like_c(time: i64, timeout_us: u64) -> i64 {
    (time as f64 + timeout_us as f64 / 1e3) as i64
}

impl MacroEntry {
    /// The low byte of keyd's 16-bit entry data, which a release sends for each entry since the first hold (keyd
    /// releases every entry in that range as a key code, pauses included).
    #[must_use]
    #[allow(clippy::cast_possible_truncation)]
    pub const fn data_code(self) -> u8 {
        match self {
            Self::KeySequence { code, .. } | Self::Hold(code) => code,
            Self::Release => 0,
            Self::Unicode(d) | Self::Timeout(d) => d as u8,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::*;

    #[derive(Default)]
    struct Rec(Vec<(u8, bool)>, u64);

    impl MacroSink for Rec {
        fn key(&mut self, code: u8, pressed: bool) {
            self.0.push((code, pressed));
        }
        fn sleep_us(&mut self, us: u64) {
            self.1 += us;
        }
    }

    #[test]
    fn parses() {
        let m = Macro::parse(b"C-t hi 10ms a+b").unwrap();
        assert_eq!(
            m.entries,
            [
                MacroEntry::KeySequence {
                    code: KEYD_T,
                    mods: MOD_CTRL
                },
                MacroEntry::KeySequence {
                    code: KEYD_H,
                    mods: 0
                },
                MacroEntry::KeySequence {
                    code: KEYD_I,
                    mods: 0
                },
                MacroEntry::Timeout(10),
                MacroEntry::Hold(KEYD_A),
                MacroEntry::Hold(KEYD_B),
                MacroEntry::Release,
            ]
        );
        assert_eq!(
            Macro::parse(b"a+nope").unwrap_err(),
            "nope is not a valid key"
        );
        assert_eq!(
            Macro::parse(b"Hi!").unwrap().entries[0],
            MacroEntry::KeySequence {
                code: KEYD_H,
                mods: MOD_SHIFT
            }
        );
        assert!(matches!(
            Macro::parse("😄".as_bytes()).unwrap().entries[0],
            MacroEntry::Unicode(_)
        ));
        let big = "a ".repeat(MAX_MACRO_SIZE + 1);
        assert!(Macro::parse(big.as_bytes()).is_err());
        assert_eq!(
            Macro::parse(b"70000ms").unwrap().entries,
            [MacroEntry::Timeout(4464)]
        );
    }

    #[test]
    fn executes() {
        let m = Macro::parse(b"C-a b+5ms+c").unwrap();
        let mut r = Rec::default();
        assert_eq!(m.execute(&mut r, 0), 5);
        assert_eq!(
            r.0,
            [
                (KEYD_LEFTCTRL, true),
                (KEYD_A, true),
                (KEYD_A, false),
                (KEYD_LEFTCTRL, false),
                (KEYD_B, true),
                (KEYD_C, true),
                (KEYD_B, false),
                (5, false),
                (KEYD_C, false),
            ]
        );
        assert_eq!(r.1, 5000);

        // 500 us after each entry: keyd adds 0.5 ms in double and truncates each time, so the time stays 0.
        let mut r = Rec::default();
        assert_eq!(Macro::parse(b"a b c").unwrap().execute(&mut r, 500), 0);
        assert_eq!(r.1, 1500);
        let mut r = Rec::default();
        assert_eq!(Macro::parse(b"a b c").unwrap().execute(&mut r, 1500), 3);
    }
}
