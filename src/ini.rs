//! keyd's INI dialect (`ini.c`): `[section]` headers, `key = value` entries, `#` comments, whitespace trimmed.

use crate::strutil::is_space;

pub const MAX_SECTIONS: usize = 32;
pub const MAX_SECTION_ENTRIES: usize = 1024;
/// keyd keeps section names in a `char[256]`.
const MAX_SECTION_NAME: usize = 255;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub key: Vec<u8>,
    /// `None` when the line has no `=`.
    pub val: Option<Vec<u8>>,
    /// The line number in the parsed text, from 1.
    pub lnum: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub name: Vec<u8>,
    pub lnum: usize,
    pub entries: Vec<Entry>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// An entry came before the first section header.
    NoSection,
    /// More than [`MAX_SECTIONS`] sections.
    TooManySections,
    /// More than [`MAX_SECTION_ENTRIES`] entries in a section.
    TooManyEntries,
}

/// Splits `key = value`: the key ends at the first `=` (a leading `=` is part of the key, so `= = x` binds `=`), with
/// the whitespace before the `=` dropped, and the value starts after the spaces and tabs that follow it. Without a
/// `=` the whole string is the key.
#[must_use]
pub fn parse_kvp(s: &[u8]) -> (&[u8], Option<&[u8]>) {
    let mut c = usize::from(s.first() == Some(&b'='));
    let mut last_space = None;

    while let Some(&ch) = s.get(c) {
        match ch {
            b'=' => {
                let key = s.get(..last_space.unwrap_or(c)).unwrap_or_default();
                let rest = s.get(c + 1..).unwrap_or_default();
                let skip = rest
                    .iter()
                    .take_while(|&&b| b == b' ' || b == b'\t')
                    .count();
                return (key, Some(rest.get(skip..).unwrap_or_default()));
            }
            b' ' | b'\t' => {
                if last_space.is_none() {
                    last_space = Some(c);
                }
            }
            _ => last_space = None,
        }
        c += 1;
    }

    (s, None)
}

/// Parses `s`. Entries before the first header go to a section named `default_section`, or fail the parse without
/// one. A line is trimmed of whitespace; a section header is a line that starts with `[` and ends with `]`.
pub fn parse(s: &[u8], default_section: Option<&[u8]>) -> Result<Vec<Section>, Error> {
    let mut sections: Vec<Section> = Vec::new();

    for (ln, line) in (1..).zip(s.split(|&c| c == b'\n')) {
        let start = line.iter().take_while(|&&c| is_space(c)).count();
        let line = line.get(start..).unwrap_or_default();
        let end = line.len() - line.iter().rev().take_while(|&&c| is_space(c)).count();
        let line = line.get(..end).unwrap_or_default();

        match line {
            [] | [b'#', ..] => continue,
            [b'[', .., b']'] => {
                if sections.len() >= MAX_SECTIONS {
                    return Err(Error::TooManySections);
                }
                let name = line.get(1..line.len() - 1).unwrap_or_default();
                let name = name
                    .get(..name.len().min(MAX_SECTION_NAME))
                    .unwrap_or_default();
                sections.push(Section {
                    name: name.to_vec(),
                    lnum: ln,
                    entries: Vec::new(),
                });
                continue;
            }
            _ => {}
        }

        if sections.is_empty() {
            let Some(name) = default_section else {
                return Err(Error::NoSection);
            };
            sections.push(Section {
                name: name.to_vec(),
                lnum: 0,
                entries: Vec::new(),
            });
        }

        let Some(section) = sections.last_mut() else {
            return Err(Error::NoSection);
        };

        if section.entries.len() >= MAX_SECTION_ENTRIES {
            return Err(Error::TooManyEntries);
        }

        let (key, val) = parse_kvp(line);
        section.entries.push(Entry {
            key: key.to_vec(),
            val: val.map(<[u8]>::to_vec),
            lnum: ln,
        });
    }

    Ok(sections)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kvp() {
        assert_eq!(parse_kvp(b"a = b"), (&b"a"[..], Some(&b"b"[..])));
        assert_eq!(parse_kvp(b"a=b=c"), (&b"a"[..], Some(&b"b=c"[..])));
        assert_eq!(parse_kvp(b"= = x"), (&b"="[..], Some(&b"x"[..])));
        assert_eq!(parse_kvp(b"=x"), (&b"=x"[..], None));
        assert_eq!(parse_kvp(b"a b \t= \t c"), (&b"a b"[..], Some(&b"c"[..])));
        assert_eq!(parse_kvp(b"a"), (&b"a"[..], None));
        assert_eq!(parse_kvp(b"a ="), (&b"a"[..], Some(&b""[..])));
        assert_eq!(parse_kvp(b" = x"), (&b""[..], Some(&b"x"[..])));
    }

    #[test]
    fn sections() {
        let s = parse(b"# c\n[ids]\n *\n\n[main]\na = b\n  [x] \n[\n", None).unwrap();
        assert_eq!(s.len(), 3);
        assert_eq!(s[0].name, b"ids");
        assert_eq!(s[0].entries[0].key, b"*");
        assert_eq!(
            s[1].entries[0],
            Entry {
                key: b"a".to_vec(),
                val: Some(b"b".to_vec()),
                lnum: 6
            }
        );
        assert_eq!(s[2].name, b"x");
        // A lone `[` is an entry.
        assert_eq!(s[2].entries[0].key, b"[");
        assert_eq!(parse(b"a = b\n", None), Err(Error::NoSection));
        let d = parse(b"a = b\n", Some(b"main")).unwrap();
        assert_eq!(d[0].name, b"main");
        assert_eq!(parse(b"[]\n", None).unwrap()[0].name, b"");
    }

    #[test]
    fn limits() {
        let many: Vec<u8> = (0..=MAX_SECTIONS)
            .flat_map(|i| format!("[s{i}]\n").into_bytes())
            .collect();
        assert_eq!(parse(&many, None), Err(Error::TooManySections));
        let mut entries = b"[a]\n".to_vec();
        for _ in 0..=MAX_SECTION_ENTRIES {
            entries.extend_from_slice(b"a = b\n");
        }
        assert_eq!(parse(&entries, None), Err(Error::TooManyEntries));
        let long = [b"[".as_slice(), &[b'x'; 300], b"]"].concat();
        assert_eq!(parse(&long, None).unwrap()[0].name.len(), 255);
    }
}
