//! The C string functions keyd's parsers are built on, with their exact semantics: `atoi`, `strtok`, `isspace`,
//! and keyd's own `utf8_read_char`, `is_timeval` and `str_escape`.

/// The part of `s` before its first NUL, as C sees a string.
#[must_use]
pub fn cstr(s: &[u8]) -> &[u8] {
    s.iter()
        .position(|&c| c == 0)
        .map_or(s, |n| s.get(..n).unwrap_or(s))
}

/// `isspace` in the C locale (keyd never calls `setlocale`).
#[must_use]
pub const fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r')
}

/// glibc's `atoi`: `(int)strtol(s, NULL, 10)`. Leading whitespace, an optional sign, then digits; a value out of
/// range saturates to the bounds of `long` before the conversion to `int` keeps its low 32 bits.
#[must_use]
#[allow(clippy::cast_possible_truncation, clippy::many_single_char_names)]
pub fn atoi(s: &[u8]) -> i32 {
    let s = cstr(s);
    let mut i = s.iter().take_while(|&&c| is_space(c)).count();
    let neg = match s.get(i) {
        Some(b'-') => {
            i += 1;
            true
        }
        Some(b'+') => {
            i += 1;
            false
        }
        _ => false,
    };

    let mut v: i64 = 0;
    let mut overflow = false;
    for &c in s
        .get(i..)
        .unwrap_or_default()
        .iter()
        .take_while(|c| c.is_ascii_digit())
    {
        let d = i64::from(c - b'0');
        // Accumulate as a negative number, like strtol, so that i64::MIN is reachable.
        match v.checked_mul(10).and_then(|v| v.checked_sub(d)) {
            Some(n) => v = n,
            None => overflow = true,
        }
    }

    let v = if overflow {
        if neg { i64::MIN } else { i64::MAX }
    } else if neg {
        v
    } else {
        v.checked_neg().unwrap_or(i64::MAX)
    };

    v as i32
}

/// C's `strtok`: tokens of `s` separated by runs of any of the bytes of `delim`, empty tokens skipped.
#[derive(Debug, Clone)]
pub struct Strtok<'a> {
    rest: &'a [u8],
    delim: &'a [u8],
}

impl<'a> Strtok<'a> {
    #[must_use]
    pub fn new(s: &'a [u8], delim: &'a [u8]) -> Self {
        Self {
            rest: cstr(s),
            delim,
        }
    }

    /// What follows the last token returned, without its first delimiter (what `strtok_r`'s save pointer holds).
    #[must_use]
    pub const fn remainder(&self) -> &'a [u8] {
        self.rest
    }
}

impl<'a> Iterator for Strtok<'a> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<&'a [u8]> {
        let start = self.rest.iter().position(|c| !self.delim.contains(c))?;
        let s = self.rest.get(start..).unwrap_or_default();
        let end = s
            .iter()
            .position(|c| self.delim.contains(c))
            .unwrap_or(s.len());
        let (tok, rest) = s.split_at(end);
        self.rest = rest.get(1..).unwrap_or_default();
        Some(tok)
    }
}

const fn is_cont(c: u8) -> bool {
    c & 0xc0 == 0x80
}

/// Reads one UTF-8 character from the start of `s`: its size in bytes and its codepoint, or `None` at the end of the
/// string (empty, or NUL). An invalid or truncated sequence consumes one byte and reads as U+FFFD (keyd reads past
/// the end of the string there, or aborts; the Arch package's patch made it this).
#[must_use]
pub fn utf8_read_char(s: &[u8]) -> Option<(usize, u32)> {
    let b = |i: usize| s.get(i).copied().unwrap_or(0);
    let c0 = b(0);

    if c0 == 0 {
        return None;
    }

    let (c1, c2, c3) = (b(1), b(2), b(3));
    let cont = |c: u8| u32::from(c & 0x3f);

    Some(if c0 >= 0xf0 && is_cont(c1) && is_cont(c2) && is_cont(c3) {
        (
            4,
            u32::from(c0 & 0x07) << 18 | cont(c1) << 12 | cont(c2) << 6 | cont(c3),
        )
    } else if (0xe0..0xf0).contains(&c0) && is_cont(c1) && is_cont(c2) {
        (3, u32::from(c0 & 0x0f) << 12 | cont(c1) << 6 | cont(c2))
    } else if (0xc0..0xe0).contains(&c0) && is_cont(c1) {
        (2, u32::from(c0 & 0x1f) << 6 | cont(c1))
    } else if c0 < 0x80 {
        (1, u32::from(c0))
    } else {
        (1, 0xfffd)
    })
}

/// The number of characters `utf8_read_char` reads from `s`.
#[must_use]
pub fn utf8_strlen(s: &[u8]) -> usize {
    let mut s = s;
    let mut n = 0;

    while let Some((sz, _)) = utf8_read_char(s) {
        n += 1;
        s = s.get(sz..).unwrap_or_default();
    }

    n
}

/// Whether `s` is a time value: digits followed by `ms`, then the end of the string or a newline.
#[must_use]
pub fn is_timeval(s: &[u8]) -> bool {
    let s = cstr(s);
    let digits = s.iter().take_while(|c| c.is_ascii_digit()).count();

    digits > 0
        && matches!(
            s.get(digits..),
            Some([b'm', b's'] | [b'm', b's', b'\n', ..])
        )
}

/// keyd's `str_escape`: `\n`, `\t`, `\\`, `\(` and `\)` become the character, any other escaped character keeps its
/// backslash, and a trailing backslash ends the string.
#[must_use]
pub fn str_escape(s: &[u8]) -> Vec<u8> {
    let s = cstr(s);
    let mut out = Vec::with_capacity(s.len());
    let mut i = 0;

    while let Some(&c) = s.get(i) {
        if c == b'\\' {
            match s.get(i + 1) {
                Some(b'n') => out.push(b'\n'),
                Some(b't') => out.push(b'\t'),
                Some(&e @ (b'\\' | b')' | b'(')) => out.push(e),
                None => return out,
                Some(&e) => out.extend_from_slice(&[b'\\', e]),
            }
            i += 2;
        } else {
            out.push(c);
            i += 1;
        }
    }

    out
}

/// A string of at most `N - 1` bytes stored inline, as keyd's fixed `char[N]` buffers.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct SmallStr<const N: usize> {
    len: u8,
    buf: [u8; N],
}

impl<const N: usize> Default for SmallStr<N> {
    fn default() -> Self {
        Self {
            len: 0,
            buf: [0; N],
        }
    }
}

impl<const N: usize> SmallStr<N> {
    /// `s` cut at its first NUL and to `N - 1` bytes, as `snprintf(buf, N, "%s", s)`.
    #[must_use]
    pub fn truncated(s: &[u8]) -> Self {
        let s = cstr(s);
        let n = s.len().min(N.saturating_sub(1)).min(usize::from(u8::MAX));
        let mut buf = [0; N];
        if let (Some(dst), Some(src)) = (buf.get_mut(..n), s.get(..n)) {
            dst.copy_from_slice(src);
        }
        Self {
            len: u8::try_from(n).unwrap_or(u8::MAX),
            buf,
        }
    }

    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        self.buf.get(..usize::from(self.len)).unwrap_or_default()
    }
}

impl<const N: usize> std::fmt::Debug for SmallStr<N> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}", String::from_utf8_lossy(self.as_bytes()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atoi_matches_glibc() {
        assert_eq!(atoi(b"42"), 42);
        assert_eq!(atoi(b"  -42xyz"), -42);
        assert_eq!(atoi(b"+7"), 7);
        assert_eq!(atoi(b""), 0);
        assert_eq!(atoi(b"abc"), 0);
        assert_eq!(atoi(b"\t\n 12"), 12);
        assert_eq!(atoi(b"2147483648"), i32::MIN);
        assert_eq!(atoi(b"4294967297"), 1);
        assert_eq!(atoi(b"99999999999999999999"), -1);
        assert_eq!(atoi(b"-99999999999999999999"), 0);
        assert_eq!(atoi(b"-9223372036854775808"), 0);
    }

    #[test]
    fn strtok_skips_empty_tokens() {
        let t: Vec<_> = Strtok::new(b"::a:b::c", b":").collect();
        assert_eq!(t, [&b"a"[..], b"b", b"c"]);
        assert_eq!(Strtok::new(b"", b":").next(), None);
        assert_eq!(Strtok::new(b":::", b":").next(), None);
        let mut t = Strtok::new(b"a+b+", b"+");
        assert_eq!(t.next(), Some(&b"a"[..]));
        assert_eq!(t.remainder(), b"b+");
    }

    #[test]
    fn utf8() {
        assert_eq!(utf8_read_char(b"a"), Some((1, 97)));
        assert_eq!(utf8_read_char("é".as_bytes()), Some((2, 0xe9)));
        assert_eq!(utf8_read_char("😄".as_bytes()), Some((4, 0x1f604)));
        assert_eq!(utf8_read_char(b"\xe2"), Some((1, 0xfffd)));
        assert_eq!(utf8_read_char(b"\xe2\x82"), Some((1, 0xfffd)));
        assert_eq!(utf8_read_char(b"\x80"), Some((1, 0xfffd)));
        assert_eq!(utf8_read_char(b""), None);
        assert_eq!(utf8_read_char(b"\0a"), None);
        assert_eq!(utf8_strlen("a😄b".as_bytes()), 3);
    }

    #[test]
    fn timevals() {
        assert!(is_timeval(b"10ms"));
        assert!(is_timeval(b"0ms\n"));
        assert!(!is_timeval(b"ms"));
        assert!(!is_timeval(b"10m"));
        assert!(!is_timeval(b"10msx"));
        assert!(!is_timeval(b"x10ms"));
    }

    #[test]
    fn escapes() {
        assert_eq!(str_escape(br"a\nb"), b"a\nb");
        assert_eq!(str_escape(br"\(\)\\\t"), b"()\\\t");
        assert_eq!(str_escape(br"\x"), br"\x");
        assert_eq!(str_escape(b"ab\\"), b"ab");
    }

    #[test]
    fn small_str() {
        let s = SmallStr::<4>::truncated(b"abcdef");
        assert_eq!(s.as_bytes(), b"abc");
        assert_eq!(SmallStr::<4>::truncated(b"a\0b").as_bytes(), b"a");
    }
}
