//! Key names, modifiers and key sequences (`C-S-a`), as keyd's `keys.c`.

pub use crate::tables::keys::*;
use crate::tables::unicode::{UNICODE_INDEX, UNICODE_TABLE};

pub const MOD_ALT_GR: u8 = 0x10;
pub const MOD_CTRL: u8 = 0x8;
pub const MOD_SHIFT: u8 = 0x4;
pub const MOD_SUPER: u8 = 0x2;
pub const MOD_ALT: u8 = 0x1;

/// A modifier mask and the key that produces it, in keyd's order (which is the order modifiers are pressed in).
#[derive(Debug, Clone, Copy)]
pub struct Modifier {
    pub mask: u8,
    pub key: u8,
}

pub const MODIFIERS: [Modifier; 5] = [
    Modifier {
        mask: MOD_ALT,
        key: KEYD_LEFTALT,
    },
    Modifier {
        mask: MOD_ALT_GR,
        key: KEYD_RIGHTALT,
    },
    Modifier {
        mask: MOD_SHIFT,
        key: KEYD_LEFTSHIFT,
    },
    Modifier {
        mask: MOD_SUPER,
        key: KEYD_LEFTMETA,
    },
    Modifier {
        mask: MOD_CTRL,
        key: KEYD_LEFTCTRL,
    },
];

/// The name of a key code, or `UNKNOWN` (keyd's `KEY_NAME`).
#[must_use]
pub fn key_name(code: u8) -> &'static [u8] {
    KEYCODE_TABLE[usize::from(code)].name.unwrap_or(b"UNKNOWN")
}

fn mod_of(c: u8) -> Option<u8> {
    match c {
        b'C' => Some(MOD_CTRL),
        b'M' => Some(MOD_SUPER),
        b'A' => Some(MOD_ALT),
        b'S' => Some(MOD_SHIFT),
        b'G' => Some(MOD_ALT_GR),
        _ => None,
    }
}

/// Parses a set of modifiers of the form `C-S` (a layer type). The empty string is the empty set.
#[must_use]
pub fn parse_modset(s: &[u8]) -> Option<u8> {
    let mut mods = 0;
    let mut s = s;

    while let Some(&c) = s.first() {
        mods |= mod_of(c)?;

        match s.get(1) {
            None => return Some(mods),
            Some(b'-') => s = s.get(2..).unwrap_or_default(),
            Some(_) => return None,
        }
    }

    Some(mods)
}

/// Parses a key with optional modifiers, `C-M-a` or `S-[` or `{`, into a key code and a modifier mask.
///
/// As keyd: the modifiers are any number of `X-` prefixes, a shifted name (`{`) adds shift, and the empty name after
/// the prefixes (`C-`) is the left control key, whose alternative name is empty in keyd's table.
#[must_use]
pub fn parse_key_sequence(s: &[u8]) -> Option<(u8, u8)> {
    if s.is_empty() {
        return None;
    }

    let mut mods = 0;
    let mut c = s;

    while let [m, b'-', rest @ ..] = c {
        mods |= mod_of(*m)?;
        c = rest;
    }

    for (code, ent) in (0..=255u8).zip(KEYCODE_TABLE.iter()) {
        if ent.name.is_some() {
            if ent.shifted_name == Some(c) {
                return Some((code, mods | MOD_SHIFT));
            } else if ent.name == Some(c) || ent.alt_name == Some(c) {
                return Some((code, mods));
            }
        }
    }

    None
}

/// The key code with the given name or alternative name, or 0 (`lookup_keycode` in keyd's `config.c`).
#[must_use]
pub fn lookup_keycode(name: &[u8]) -> u8 {
    for (code, ent) in (0..=255u8).zip(KEYCODE_TABLE.iter()) {
        if ent.name.is_some() && (ent.name == Some(name) || ent.alt_name == Some(name)) {
            return code;
        }
    }

    0
}

/// The index of a codepoint in keyd's unicode table (`unicode_lookup_index`).
#[must_use]
pub fn unicode_lookup_index(codepoint: u32) -> Option<u16> {
    UNICODE_INDEX
        .binary_search_by_key(&codepoint, |&(cp, _)| cp)
        .ok()
        .and_then(|i| UNICODE_INDEX.get(i))
        .map(|&(_, idx)| idx)
}

/// The keys that type the codepoint at `idx` through keyd's `XCompose` file: cancel, then the index in base 36.
#[must_use]
pub fn unicode_sequence(idx: u16) -> [u8; 4] {
    const CHARS: [u8; 36] = [
        KEYD_0, KEYD_1, KEYD_2, KEYD_3, KEYD_4, KEYD_5, KEYD_6, KEYD_7, KEYD_8, KEYD_9, KEYD_A,
        KEYD_B, KEYD_C, KEYD_D, KEYD_E, KEYD_F, KEYD_G, KEYD_H, KEYD_I, KEYD_J, KEYD_K, KEYD_L,
        KEYD_M, KEYD_N, KEYD_O, KEYD_P, KEYD_Q, KEYD_R, KEYD_S, KEYD_T, KEYD_U, KEYD_V, KEYD_W,
        KEYD_X, KEYD_Y, KEYD_Z,
    ];
    let digit = |n: u16| CHARS[usize::from(n % 36)];

    [
        KEYD_CANCEL,
        digit(idx / (36 * 36)),
        digit(idx / 36),
        digit(idx),
    ]
}

/// The number of entries of the unicode table.
#[must_use]
pub const fn unicode_table_len() -> usize {
    UNICODE_TABLE.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_sequences() {
        assert_eq!(parse_key_sequence(b"a"), Some((KEYD_A, 0)));
        assert_eq!(parse_key_sequence(b"A"), Some((KEYD_A, MOD_SHIFT)));
        assert_eq!(
            parse_key_sequence(b"C-M-a"),
            Some((KEYD_A, MOD_CTRL | MOD_SUPER))
        );
        assert_eq!(
            parse_key_sequence(b"S-{"),
            Some((KEYD_LEFTBRACE, MOD_SHIFT))
        );
        assert_eq!(parse_key_sequence(b"-"), Some((KEYD_MINUS, 0)));
        assert_eq!(parse_key_sequence(b"C--"), Some((KEYD_MINUS, MOD_CTRL)));
        // The empty alternative name of leftcontrol.
        assert_eq!(parse_key_sequence(b"C-"), Some((KEYD_LEFTCTRL, MOD_CTRL)));
        assert_eq!(parse_key_sequence(b"X-a"), None);
        assert_eq!(parse_key_sequence(b""), None);
        assert_eq!(parse_key_sequence(b"nope"), None);
    }

    #[test]
    fn modsets() {
        assert_eq!(parse_modset(b""), Some(0));
        assert_eq!(parse_modset(b"C"), Some(MOD_CTRL));
        assert_eq!(parse_modset(b"C-S"), Some(MOD_CTRL | MOD_SHIFT));
        assert_eq!(parse_modset(b"C-"), Some(MOD_CTRL));
        assert_eq!(parse_modset(b"CS"), None);
        assert_eq!(parse_modset(b"x"), None);
    }

    #[test]
    fn unicode() {
        assert_eq!(unicode_lookup_index(128), Some(0));
        assert_eq!(unicode_lookup_index(65), None);
        let idx = unicode_lookup_index(0x1f604).unwrap();
        assert_eq!(UNICODE_TABLE[usize::from(idx)], 0x1f604);
        assert_eq!(unicode_sequence(0), [KEYD_CANCEL, KEYD_0, KEYD_0, KEYD_0]);
        assert_eq!(
            unicode_sequence(36 * 36 + 37),
            [KEYD_CANCEL, KEYD_1, KEYD_1, KEYD_1]
        );
    }

    #[test]
    fn unicode_index_matches_the_table() {
        let mut first = std::collections::HashMap::new();
        for (i, &cp) in UNICODE_TABLE.iter().enumerate() {
            first.entry(cp).or_insert(i);
        }
        assert_eq!(first.len(), UNICODE_INDEX.len());
        for (&cp, &i) in &first {
            assert_eq!(unicode_lookup_index(cp), Some(u16::try_from(i).unwrap()));
        }
    }
}
