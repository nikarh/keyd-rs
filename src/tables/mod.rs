//! keyd's key name and unicode tables, generated from upstream's C sources by `reference/gen-tables.sh`.

#![allow(clippy::unreadable_literal)]

pub mod evdev;
pub mod keys;
pub mod unicode;

/// The names of a key code: its name, an alternative name and the name of its shifted symbol.
#[derive(Debug, Clone, Copy)]
pub struct KeyName {
    pub name: Option<&'static [u8]>,
    pub alt_name: Option<&'static [u8]>,
    pub shifted_name: Option<&'static [u8]>,
}
