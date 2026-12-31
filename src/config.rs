//! keyd's configuration format (`config.c`), parsed exactly as keyd parses it: the same sections, bindings,
//! actions, limits, error messages and warnings, the same quirks (see the comments), and the same results for
//! every input keyd accepts. Where keyd crashes, reads or writes out of bounds, or aborts, this rejects the input
//! with an error or a warning instead.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use crate::ini;
use crate::keys::{
    KEYD_LEFTALT, KEYD_LEFTCTRL, KEYD_LEFTMETA, KEYD_LEFTSHIFT, KEYD_RIGHTALT, key_name,
    lookup_keycode, parse_key_sequence, parse_modset,
};
use crate::macros::Macro;
use crate::strutil::{SmallStr, Strtok, atoi, cstr, str_escape, utf8_strlen};

pub const MAX_LAYER_NAME_LEN: usize = 64;
pub const MAX_LAYERS: usize = 32;
pub const MAX_EXP_LEN: usize = 512;
pub const MAX_DESCRIPTORS: usize = 1024;
pub const MAX_MACROS: usize = 256;
pub const MAX_COMMANDS: usize = 64;
pub const MAX_CHORDS: usize = 64;
pub const MAX_CHORD_KEYS: usize = 8;
pub const MAX_CONSTITUENTS: usize = 8;
pub const MAX_IDS: usize = 64;
/// keyd's `char aliases[256][32]`.
pub const MAX_ALIAS_LEN: usize = 31;
/// keyd's `char cmd[256]`.
pub const MAX_COMMAND_LEN: usize = 256;

pub const MAX_LINES: usize = 4096;
pub const MAX_FILE_SIZE: usize = 65536;
pub const MAX_INCLUDES: usize = 128;
/// keyd reads a line into a `char[4096]`.
const MAX_LINE_LEN: usize = 4095;
const PATH_MAX: usize = 4096;

pub const ID_EXCLUDED: u8 = 1;
pub const ID_MOUSE: u8 = 2;
pub const ID_KEYBOARD: u8 = 4;
pub const ID_TRACKPAD: u8 = 8;
pub const ID_KEY: u8 = 16;

/// What a key does (keyd's `struct descriptor`, an "action" in its documentation). Layer indices are indices
/// into [`Config::layers`], descriptor and macro indices into [`Config::descriptors`] and [`Config::macros`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Descriptor {
    /// No binding (keyd's op 0): the key falls through to the layers below, or to itself.
    #[default]
    Unbound,
    KeySequence {
        code: u8,
        mods: u8,
    },
    OneShot {
        layer: u8,
    },
    OneShotM {
        layer: u8,
        macro_: u16,
    },
    OneShotK {
        layer: u8,
        desc: u16,
    },
    LayerM {
        layer: u8,
        macro_: u16,
    },
    Swap {
        layer: u8,
    },
    SwapM {
        layer: u8,
        macro_: u16,
    },
    Layer {
        layer: u8,
    },
    Layout {
        layer: u8,
    },
    Clear,
    ClearM {
        macro_: u16,
    },
    Overload {
        layer: u8,
        desc: u16,
    },
    OverloadTimeout {
        layer: u8,
        desc: u16,
        timeout: u16,
    },
    OverloadTimeoutTap {
        layer: u8,
        desc: u16,
        timeout: u16,
    },
    OverloadIdleTimeout {
        desc1: u16,
        desc2: u16,
        timeout: u16,
    },
    Toggle {
        layer: u8,
    },
    ToggleM {
        layer: u8,
        macro_: u16,
    },
    Repeat,
    Macro {
        macro_: u16,
    },
    Macro2 {
        timeout: u16,
        repeat: u16,
        macro_: u16,
    },
    Command {
        idx: u16,
    },
    Timeout {
        desc1: u16,
        timeout: u16,
        desc2: u16,
    },
    ScrollOn {
        sensitivity: i16,
    },
    ScrollOff,
    ScrollToggle {
        sensitivity: i16,
    },
    Scroll {
        sensitivity: i16,
    },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LayerType {
    #[default]
    Normal,
    Layout,
    Composite,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Chord {
    pub keys: [u8; MAX_CHORD_KEYS],
    pub sz: usize,
    pub d: Descriptor,
}

impl Chord {
    #[must_use]
    pub fn keys(&self) -> &[u8] {
        self.keys.get(..self.sz).unwrap_or(&self.keys)
    }
}

/// A layer: a keymap, optional modifiers applied to keys it doesn't map, and chords. As in keyd, a slot is reused
/// as it is when a layer fails to be created, and only the fields the creation sets are reset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layer {
    pub name: SmallStr<{ MAX_LAYER_NAME_LEN + 1 }>,
    pub kind: LayerType,
    pub mods: u8,
    pub keymap: [Descriptor; 256],
    pub chords: [Chord; MAX_CHORDS],
    pub nr_chords: usize,
    pub constituents: [u8; MAX_CONSTITUENTS],
    pub nr_constituents: usize,
}

impl Default for Layer {
    fn default() -> Self {
        Self {
            name: SmallStr::default(),
            kind: LayerType::Normal,
            mods: 0,
            keymap: [Descriptor::Unbound; 256],
            chords: [Chord::default(); MAX_CHORDS],
            nr_chords: 0,
            constituents: [0; MAX_CONSTITUENTS],
            nr_constituents: 0,
        }
    }
}

impl Layer {
    #[must_use]
    pub fn chords(&self) -> &[Chord] {
        self.chords.get(..self.nr_chords).unwrap_or(&self.chords)
    }

    #[must_use]
    pub fn constituents(&self) -> &[u8] {
        self.constituents
            .get(..self.nr_constituents)
            .unwrap_or(&self.constituents)
    }
}

/// The shell command of a `command()` action, unescaped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Command {
    pub cmd: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceId {
    pub id: SmallStr<64>,
    pub flags: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub path: PathBuf,
    pub layers: Box<[Layer; MAX_LAYERS]>,
    pub nr_layers: usize,

    /// The descriptors that actions take as arguments.
    pub descriptors: Vec<Descriptor>,
    pub macros: Vec<Macro>,
    pub commands: Vec<Command>,
    pub aliases: Box<[SmallStr<{ MAX_ALIAS_LEN + 1 }>; 256]>,

    pub wildcard: bool,
    pub ids: Vec<DeviceId>,

    pub macro_timeout: i64,
    pub macro_sequence_timeout: i64,
    pub macro_repeat_timeout: i64,
    pub oneshot_timeout: i64,
    pub overload_tap_timeout: i64,
    pub chord_interkey_timeout: i64,
    pub chord_hold_timeout: i64,

    pub layer_indicator: u8,
    pub disable_modifier_guard: u8,
    /// Not in keyd: after another program has closed a device that it had grabbed, how long to wait before each try to
    /// grab it, in ms.
    pub grab_retry_delays: Vec<u32>,
    pub default_layout: SmallStr<{ MAX_LAYER_NAME_LEN }>,
}

/// Where a warning comes from: a file and a line number counted from 0 (printed from 1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Location {
    pub file: Rc<Path>,
    pub line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Warning {
    pub location: Option<Location>,
    pub message: String,
    /// Whether the message has color markup (`b{...}`) to apply.
    pub markup: bool,
}

/// Collects warnings and knows where the text being parsed comes from (keyd's `current_file` and `current_line`).
#[derive(Debug, Default)]
pub struct Diagnostics {
    pub warnings: Vec<Warning>,
    pub location: Option<Location>,
}

impl Diagnostics {
    pub fn warn(&mut self, message: impl Into<String>) {
        self.warnings.push(Warning {
            location: self.location.clone(),
            message: message.into(),
            markup: false,
        });
    }

    /// A warning with color markup in it.
    pub fn warn_markup(&mut self, message: impl Into<String>) {
        self.warnings.push(Warning {
            location: self.location.clone(),
            message: message.into(),
            markup: true,
        });
    }
}

/// The result of parsing a config file.
#[derive(Debug)]
pub struct Parsed {
    /// `None` when the file (or an include) could not be read, or exceeds keyd's limits.
    pub config: Option<Config>,
    pub warnings: Vec<Warning>,
    /// How many of the warnings come from parsing the text, which is what fails `keyd check` (keyd doesn't count
    /// the warnings about includes, printed while reading the file).
    pub parse_warnings: usize,
}

#[derive(Clone, Copy)]
enum Arg {
    Macro,
    Layer,
    Layout,
    Timeout,
    Sensitivity,
    KeySequenceDescriptor,
    Descriptor,
}

#[derive(Clone, Copy)]
enum Op {
    Swap,
    Clear,
    OneShot,
    Toggle,
    ClearM,
    SwapM,
    ToggleM,
    LayerM,
    OneShotM,
    OneShotK,
    Layer,
    Overload,
    OverloadTimeout,
    OverloadTimeoutTap,
    OverloadIdleTimeout,
    Timeout,
    Macro2,
    Layout,
    Repeat,
    ScrollOn,
    ScrollOff,
    ScrollToggle,
    Scroll,
}

struct Action {
    name: &'static [u8],
    preferred_name: Option<&'static str>,
    op: Op,
    args: &'static [Arg],
}

const fn action(name: &'static [u8], op: Op, args: &'static [Arg]) -> Action {
    Action {
        name,
        preferred_name: None,
        op,
        args,
    }
}

const fn deprecated(
    name: &'static [u8],
    preferred: &'static str,
    op: Op,
    args: &'static [Arg],
) -> Action {
    Action {
        name,
        preferred_name: Some(preferred),
        op,
        args,
    }
}

/// keyd's action table, in its order.
static ACTIONS: [Action; 27] = [
    action(b"swap", Op::Swap, &[Arg::Layer]),
    action(b"clear", Op::Clear, &[]),
    action(b"oneshot", Op::OneShot, &[Arg::Layer]),
    action(b"toggle", Op::Toggle, &[Arg::Layer]),
    action(b"clearm", Op::ClearM, &[Arg::Macro]),
    action(b"swapm", Op::SwapM, &[Arg::Layer, Arg::Macro]),
    action(b"togglem", Op::ToggleM, &[Arg::Layer, Arg::Macro]),
    action(b"layerm", Op::LayerM, &[Arg::Layer, Arg::Macro]),
    action(b"oneshotm", Op::OneShotM, &[Arg::Layer, Arg::Macro]),
    action(
        b"oneshotk",
        Op::OneShotK,
        &[Arg::Layer, Arg::KeySequenceDescriptor],
    ),
    action(b"layer", Op::Layer, &[Arg::Layer]),
    action(b"overload", Op::Overload, &[Arg::Layer, Arg::Descriptor]),
    action(
        b"overloadt",
        Op::OverloadTimeout,
        &[Arg::Layer, Arg::Descriptor, Arg::Timeout],
    ),
    action(
        b"overloadt2",
        Op::OverloadTimeoutTap,
        &[Arg::Layer, Arg::Descriptor, Arg::Timeout],
    ),
    action(
        b"overloadi",
        Op::OverloadIdleTimeout,
        &[Arg::Descriptor, Arg::Descriptor, Arg::Timeout],
    ),
    action(
        b"timeout",
        Op::Timeout,
        &[Arg::Descriptor, Arg::Timeout, Arg::Descriptor],
    ),
    action(
        b"macro2",
        Op::Macro2,
        &[Arg::Timeout, Arg::Timeout, Arg::Macro],
    ),
    action(b"setlayout", Op::Layout, &[Arg::Layout]),
    action(b"repeat", Op::Repeat, &[]),
    action(b"scrollon", Op::ScrollOn, &[Arg::Sensitivity]),
    action(b"scrolloff", Op::ScrollOff, &[]),
    action(b"scrollt", Op::ScrollToggle, &[Arg::Sensitivity]),
    action(b"scroll", Op::Scroll, &[Arg::Sensitivity]),
    deprecated(
        b"overload2",
        "overloadt",
        Op::OverloadTimeout,
        &[Arg::Layer, Arg::Descriptor, Arg::Timeout],
    ),
    deprecated(
        b"overload3",
        "overloadt2",
        Op::OverloadTimeoutTap,
        &[Arg::Layer, Arg::Descriptor, Arg::Timeout],
    ),
    deprecated(
        b"toggle2",
        "togglem",
        Op::ToggleM,
        &[Arg::Layer, Arg::Macro],
    ),
    deprecated(b"swap2", "swapm", Op::SwapM, &[Arg::Layer, Arg::Macro]),
];

/// The value an argument parsed to: keyd's `union descriptor_arg`.
#[derive(Clone, Copy, Default)]
struct ArgVal(u16);

const DEFAULT_CONFIG: &[u8] = b"[aliases]
leftshift = shift
rightshift = shift
leftalt = alt
rightalt = altgr
leftmeta = meta
rightmeta = meta
leftcontrol = control
rightcontrol = control
[main:layout]
shift = layer(shift)
alt = layer(alt)
altgr = layer(altgr)
meta = layer(meta)
control = layer(control)
[control:C]
[shift:S]
[meta:M]
[alt:A]
[altgr:G]
";

fn lossy(s: &[u8]) -> String {
    String::from_utf8_lossy(s).into_owned()
}

/// Splits `name(arg1, arg2, ...)` (keyd's `parse_fn`). Arguments are split at top-level commas, skipping escaped
/// characters; spaces after `(` and after each comma are dropped, but not before a comma or `)`; empty arguments
/// are skipped; anything after the closing `)` is ignored. At most 5 arguments (keyd aborts beyond that).
fn parse_fn(s: &[u8]) -> Option<(&[u8], Vec<&[u8]>)> {
    let paren = s.iter().position(|&c| c == b'(')?;
    let name = s.get(..paren)?;
    let mut c = paren + 1;
    let skip_spaces = |mut c: usize| {
        while s.get(c) == Some(&b' ') {
            c += 1;
        }
        c
    };

    c = skip_spaces(c);
    let mut args = Vec::new();
    let mut arg = c;

    loop {
        let mut plvl = 0i32;

        loop {
            match s.get(c) {
                None => return None,
                Some(b'\\') if s.get(c + 1).is_some() => {
                    c += 2;
                    continue;
                }
                Some(b'(') => plvl += 1,
                Some(b')') => {
                    plvl -= 1;
                    if plvl == -1 {
                        break;
                    }
                }
                Some(b',') if plvl == 0 => break,
                Some(_) => {}
            }
            c += 1;
        }

        if arg != c {
            if args.len() >= 5 {
                return None;
            }
            args.push(s.get(arg..c)?);
        }

        if s.get(c) == Some(&b')') {
            return Some((name, args));
        }

        c = skip_spaces(c + 1);
        arg = c;
    }
}

enum MacroExpr {
    Parsed(Macro),
    /// Not a macro expression (keyd's -1: the caller tries the other forms).
    NotMacro,
    /// A macro expression that failed to parse (keyd's 1).
    Failed(String),
}

/// Parses `macro(...)`, or a single character that isn't a key name (keyd's `parse_macro_expression`).
fn parse_macro_expression(s: &[u8]) -> MacroExpr {
    if s.len() >= 1024 {
        return MacroExpr::NotMacro;
    }

    let body;
    let expr = if s.starts_with(b"macro(") && s.ends_with(b")") {
        body = str_escape(s.get(6..s.len() - 1).unwrap_or_default());
        &body[..]
    } else if parse_key_sequence(s).is_none() && utf8_strlen(s) != 1 {
        return MacroExpr::NotMacro;
    } else {
        s
    };

    match Macro::parse(expr) {
        Ok(m) => MacroExpr::Parsed(m),
        Err(e) => MacroExpr::Failed(e),
    }
}

/// Parses `command(...)`: `None` if `s` isn't one.
fn parse_command(s: &[u8]) -> Option<Result<Command, String>> {
    if s.is_empty() || !s.starts_with(b"command(") || !s.ends_with(b")") {
        return None;
    }

    if s.len() > MAX_COMMAND_LEN {
        return Some(Err(format!(
            "max command length ({MAX_COMMAND_LEN}) exceeded\n"
        )));
    }

    Some(Ok(Command {
        cmd: str_escape(s.get(8..s.len() - 1).unwrap_or_default()),
    }))
}

/// `snprintf(buf, n, ...)` of byte strings: the concatenation, cut to `n - 1` bytes.
fn concat_truncated(parts: &[&[u8]], n: usize) -> Vec<u8> {
    let mut out: Vec<u8> = parts.concat();
    out.truncate(n - 1);
    out
}

/// The parent directory of a path as glibc's `dirname`: `.` for a bare file name.
fn dirname(path: &Path) -> PathBuf {
    match path.parent() {
        Some(p) if p.as_os_str().is_empty() => PathBuf::from("."),
        Some(p) => p.to_path_buf(),
        None if path.has_root() => PathBuf::from("/"),
        None => PathBuf::from("."),
    }
}

/// Whether `path` exists and its canonical path starts with the canonical path of `parent`. As keyd, this compares
/// bytes, not path components.
fn exists_and_is_relative(parent: &Path, path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;

    let (Ok(p1), Ok(p2)) = (parent.canonicalize(), path.canonicalize()) else {
        return false;
    };

    p2.as_os_str()
        .as_bytes()
        .starts_with(p1.as_os_str().as_bytes())
}

/// Resolves an include: relative to the including file's directory if it exists there (and stays inside it),
/// else relative to the data directory (`/usr/share/keyd`, which holds the layouts).
fn resolve_include_path(config_path: &Path, include: &[u8], data_dir: &Path) -> Option<PathBuf> {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStrExt;

    let config_dir = dirname(config_path);
    if config_dir.as_os_str().len() + include.len() + 2 >= PATH_MAX {
        return None;
    }

    let mut resolved = config_dir.clone().into_os_string();
    resolved.push("/");
    resolved.push(std::ffi::OsStr::from_bytes(include));
    let resolved = PathBuf::from(resolved);
    if exists_and_is_relative(&config_dir, &resolved) {
        return Some(resolved);
    }

    let mut resolved: OsString = data_dir.as_os_str().to_owned();
    resolved.push("/");
    resolved.push(std::ffi::OsStr::from_bytes(include));
    let resolved = PathBuf::from(resolved);
    exists_and_is_relative(data_dir, &resolved).then_some(resolved)
}

/// The lines of a file as keyd's `read_line` reads them: split at `\n`, cut at a NUL, and at most 4095 bytes (the
/// rest of a longer line is dropped; keyd aborts on one).
fn read_lines(path: &Path) -> std::io::Result<Vec<Vec<u8>>> {
    let data = std::fs::read(path)?;
    let mut lines: Vec<Vec<u8>> = data
        .split(|&c| c == b'\n')
        .map(|l| {
            let l = cstr(l);
            l.get(..l.len().min(MAX_LINE_LEN)).unwrap_or(l).to_vec()
        })
        .collect();

    // The text after the last newline is a line only if it isn't empty.
    if data.is_empty() || data.ends_with(b"\n") {
        lines.pop();
    }

    Ok(lines)
}

struct Source {
    text: Vec<u8>,
    /// The file and line of each line of `text`.
    lines: Vec<Location>,
}

/// Reads a config file, expanding `include <file>` lines (keyd's `read_config_file`). Included files are not
/// expanded further.
fn read_config_file(path: &Path, data_dir: &Path, diag: &mut Diagnostics) -> Option<Source> {
    use std::os::unix::ffi::OsStrExt;

    let file: Rc<Path> = Rc::from(path);
    let lines = read_lines(path).ok()?;
    let mut src = Source {
        text: Vec::new(),
        lines: Vec::new(),
    };
    let mut includes = 0;

    let append = |src: &mut Source, line: &[u8], loc: Location| {
        if src.lines.len() >= MAX_LINES || src.text.len() + line.len() + 2 >= MAX_FILE_SIZE {
            return false;
        }
        src.text.extend_from_slice(line);
        src.text.push(b'\n');
        src.lines.push(loc);
        true
    };

    for (n, line) in lines.iter().enumerate() {
        diag.location = Some(Location {
            file: file.clone(),
            line: n,
        });

        if let Some(include) = line.strip_prefix(b"include ") {
            if includes >= MAX_INCLUDES {
                diag.warn("too many includes");
                return None;
            }

            let Some(include_path) = resolve_include_path(path, include, data_dir) else {
                diag.warn(format!("failed to resolve include path {}", lossy(include)));
                continue;
            };

            let Ok(included) = read_lines(&include_path) else {
                diag.warn(format!(
                    "failed to open {}",
                    lossy(include_path.as_os_str().as_bytes())
                ));
                continue;
            };

            includes += 1;
            let include_file: Rc<Path> = Rc::from(include_path.as_path());
            for (m, l) in included.iter().enumerate() {
                if !append(
                    &mut src,
                    l,
                    Location {
                        file: include_file.clone(),
                        line: m,
                    },
                ) {
                    diag.warn("config is too large, or has too many lines or includes");
                    return None;
                }
            }
        } else if !append(
            &mut src,
            line,
            Location {
                file: file.clone(),
                line: n,
            },
        ) {
            diag.warn("config is too large, or has too many lines or includes");
            return None;
        }
    }

    Some(src)
}

impl Config {
    fn empty() -> Self {
        let layers: Box<[Layer]> = (0..MAX_LAYERS).map(|_| Layer::default()).collect();
        let aliases: Box<[SmallStr<{ MAX_ALIAS_LEN + 1 }>]> =
            vec![SmallStr::default(); 256].into_boxed_slice();

        Self {
            path: PathBuf::new(),
            layers: layers.try_into().unwrap_or_else(|_| unreachable!()),
            nr_layers: 0,
            descriptors: Vec::new(),
            macros: Vec::new(),
            commands: Vec::new(),
            aliases: aliases.try_into().unwrap_or_else(|_| unreachable!()),
            wildcard: false,
            ids: Vec::new(),
            macro_timeout: 0,
            macro_sequence_timeout: 0,
            macro_repeat_timeout: 0,
            oneshot_timeout: 0,
            overload_tap_timeout: 0,
            chord_interkey_timeout: 0,
            chord_hold_timeout: 0,
            layer_indicator: 0,
            disable_modifier_guard: 0,
            grab_retry_delays: Vec::new(),
            default_layout: SmallStr::default(),
        }
    }

    /// A config with keyd's defaults: the modifier layers and the main layout (keyd's `config_init`).
    #[must_use]
    pub fn new() -> Self {
        let mut config = Self::empty();
        let mut diag = Diagnostics::default();
        config.parse_text(DEFAULT_CONFIG, None, &mut diag);
        debug_assert!(diag.warnings.is_empty(), "{:?}", diag.warnings);

        config.chord_interkey_timeout = 50;
        config.chord_hold_timeout = 0;
        config.oneshot_timeout = 0;
        config.macro_timeout = 600;
        config.macro_repeat_timeout = 50;
        // Linux reports the close just before it drops the grab.
        config.grab_retry_delays = vec![10, 50];
        config
    }

    /// Parses the config file at `path` (keyd's `config_parse`). Includes that aren't next to it are looked up in
    /// `data_dir`.
    #[must_use]
    pub fn parse_file(path: &Path, data_dir: &Path) -> Parsed {
        let mut diag = Diagnostics::default();
        let Some(src) = read_config_file(path, data_dir, &mut diag) else {
            return Parsed {
                config: None,
                warnings: diag.warnings,
                parse_warnings: 0,
            };
        };

        let mut config = Self::new();
        config.path = path.to_path_buf();
        let read_warnings = diag.warnings.len();
        config.parse_text(&src.text, Some(&src.lines), &mut diag);
        let parse_warnings = diag.warnings.len() - read_warnings;
        Parsed {
            config: Some(config),
            warnings: diag.warnings,
            parse_warnings,
        }
    }

    /// Parses config text into this config (keyd's `do_parse`).
    pub fn parse_text(&mut self, text: &[u8], srcmap: Option<&[Location]>, diag: &mut Diagnostics) {
        diag.location = None;

        let sections = match ini::parse(text, None) {
            Ok(s) => s,
            Err(ini::Error::NoSection) => {
                diag.warn("Invalid config file (missing [ids] section)");
                return;
            }
            Err(ini::Error::TooManySections) => {
                diag.warn(format!(
                    "too many sections (the maximum is {})",
                    ini::MAX_SECTIONS
                ));
                return;
            }
            Err(ini::Error::TooManyEntries) => {
                diag.warn(format!(
                    "too many entries in a section (the maximum is {})",
                    ini::MAX_SECTION_ENTRIES
                ));
                return;
            }
        };

        // First pass: create the layers from the section headers.
        for section in &sections {
            match &section.name[..] {
                b"ids" => self.parse_id_section(section, diag),
                b"aliases" => self.parse_alias_section(section, diag),
                b"global" => self.parse_global_section(section, diag),
                name => {
                    if let Err(e) = self.add_layer(name, diag) {
                        diag.warn(e);
                    }
                }
            }
        }

        // Second pass: fill the layers.
        for section in &sections {
            if matches!(&section.name[..], b"ids" | b"aliases" | b"global") {
                continue;
            }

            let Some(layer_name) = Strtok::new(&section.name, b":").next() else {
                continue;
            };

            for ent in &section.entries {
                diag.location = Some(match srcmap {
                    Some(map) => map.get(ent.lnum - 1).cloned().unwrap_or_else(|| Location {
                        file: Rc::from(Path::new("")),
                        line: ent.lnum - 1,
                    }),
                    None => Location {
                        file: Rc::from(Path::new("")),
                        line: ent.lnum - 1,
                    },
                });

                let Some(val) = &ent.val else {
                    diag.warn("invalid binding");
                    continue;
                };

                let entry =
                    concat_truncated(&[layer_name, b".", &ent.key, b" = ", val], MAX_EXP_LEN);
                if let Err(e) = self.add_entry(&entry, diag) {
                    diag.warn(e);
                }
            }
        }
    }

    fn parse_global_section(&mut self, section: &ini::Section, diag: &mut Diagnostics) {
        for ent in &section.entries {
            let Some(val) = &ent.val else {
                // keyd dereferences the missing value.
                diag.warn(format!("{} requires a value", lossy(&ent.key)));
                continue;
            };
            let v = atoi(val);

            match &ent.key[..] {
                b"macro_timeout" => self.macro_timeout = i64::from(v),
                b"macro_sequence_timeout" => self.macro_sequence_timeout = i64::from(v),
                b"disable_modifier_guard" => self.disable_modifier_guard = v.to_le_bytes()[0],
                b"oneshot_timeout" => self.oneshot_timeout = i64::from(v),
                b"chord_hold_timeout" => self.chord_hold_timeout = i64::from(v),
                b"chord_timeout" => self.chord_interkey_timeout = i64::from(v),
                b"default_layout" => self.default_layout = SmallStr::truncated(val),
                b"macro_repeat_timeout" => self.macro_repeat_timeout = i64::from(v),
                b"layer_indicator" => self.layer_indicator = v.to_le_bytes()[0],
                b"overload_tap_timeout" => self.overload_tap_timeout = i64::from(v),
                b"grab_retry_delays" => match parse_delays(val) {
                    Some(delays) => self.grab_retry_delays = delays,
                    None => diag.warn(format!(
                        "{} is not a valid grab_retry_delays: expected milliseconds separated by commas",
                        lossy(val)
                    )),
                },
                key => diag.warn(format!("{} is not a valid global option", lossy(key))),
            }
        }
    }

    fn parse_id_section(&mut self, section: &ini::Section, diag: &mut Diagnostics) {
        for ent in &section.entries {
            let s = &ent.key[..];

            let (id, flags) = if s == b"*" {
                self.wildcard = true;
                continue;
            } else if self.ids.len() >= MAX_IDS {
                diag.warn(format!("too many device ids, ignoring {}", lossy(s)));
                continue;
            } else if let Some(id) = s.strip_prefix(b"m:") {
                (id, ID_MOUSE)
            } else if let Some(id) = s.strip_prefix(b"k:") {
                (id, ID_KEYBOARD | ID_KEY)
            } else if let Some(id) = s.strip_prefix(b"-") {
                (id, ID_EXCLUDED)
            } else if s.len() < 63 {
                (s, ID_KEYBOARD | ID_KEY | ID_MOUSE)
            } else {
                diag.warn(format!("{} is not a valid device id", lossy(s)));
                continue;
            };

            self.ids.push(DeviceId {
                id: SmallStr::truncated(id),
                flags,
            });
        }
    }

    fn parse_alias_section(&mut self, section: &ini::Section, diag: &mut Diagnostics) {
        for ent in &section.entries {
            let Some(name) = &ent.val else {
                // keyd dereferences the missing value.
                diag.warn(format!(
                    "failed to define alias {}: no name",
                    lossy(&ent.key)
                ));
                continue;
            };

            let code = lookup_keycode(&ent.key);
            if code == 0 {
                diag.warn(format!(
                    "failed to define alias {}, {} is not a valid keycode",
                    lossy(name),
                    lossy(&ent.key)
                ));
                continue;
            }

            if name.len() > MAX_ALIAS_LEN {
                diag.warn(format!(
                    "{} exceeds the maximum alias length ({MAX_ALIAS_LEN})",
                    lossy(name)
                ));
                continue;
            }

            let alias_code = lookup_keycode(name);
            if alias_code != 0 {
                // keyd writes to the slot of the main layer even before it exists (in its own default config).
                self.layers[0].keymap[usize::from(code)] = Descriptor::KeySequence {
                    code: alias_code,
                    mods: 0,
                };
            }

            self.aliases[usize::from(code)] = SmallStr::truncated(name);
        }
    }

    /// The index of the layer named `name`.
    #[must_use]
    pub fn layer_index(&self, name: &[u8]) -> Option<usize> {
        self.layers().iter().position(|l| l.name.as_bytes() == name)
    }

    #[must_use]
    pub fn layers(&self) -> &[Layer] {
        self.layers
            .get(..self.nr_layers)
            .unwrap_or(&self.layers[..])
    }

    /// Creates the layer of a section header `name[:type]` unless it exists (keyd's `config_add_layer`).
    fn add_layer(&mut self, s: &[u8], diag: &mut Diagnostics) -> Result<(), String> {
        if s.len() > MAX_LAYER_NAME_LEN {
            return Err(format!(
                "{} exceeds maximum section length ({MAX_LAYER_NAME_LEN}) (ignoring)",
                lossy(s)
            ));
        }

        let Some(name) = Strtok::new(s, b":").next() else {
            return Err(format!("invalid section name \"{}\"", lossy(s)));
        };

        if self.layer_index(name).is_some() {
            return Ok(());
        }

        if self.nr_layers >= MAX_LAYERS {
            return Err(format!("max layers ({MAX_LAYERS}) exceeded"));
        }

        self.new_layer(s, diag)?;
        self.nr_layers += 1;
        Ok(())
    }

    /// Fills the next layer slot from a section header (keyd's `new_layer`).
    fn new_layer(&mut self, s: &[u8], diag: &mut Diagnostics) -> Result<(), String> {
        let mut tok = Strtok::new(s, b":");
        let name = tok.next().unwrap_or_default();
        let kind = tok.next();
        let slot = self.nr_layers;

        let mut constituents = [0u8; MAX_CONSTITUENTS];
        let mut nr_constituents = 0;
        let mut composite_error = None;

        if name.contains(&b'+') {
            if kind.is_some() {
                composite_error = Some("composite layers cannot have a type.".to_string());
            } else {
                for layer_name in Strtok::new(name, b"+") {
                    let Some(idx) = self.layer_index(layer_name) else {
                        composite_error =
                            Some(format!("{} is not a valid layer", lossy(layer_name)));
                        break;
                    };

                    let Some(c) = constituents.get_mut(nr_constituents) else {
                        composite_error = Some(format!(
                            "max composite layers ({MAX_CONSTITUENTS}) exceeded"
                        ));
                        break;
                    };
                    *c = u8::try_from(idx).unwrap_or(u8::MAX);
                    nr_constituents += 1;
                }
            }
        }

        let layer = &mut self.layers[slot];
        layer.name = SmallStr::truncated(name);
        layer.nr_chords = 0;

        if name.contains(&b'+') {
            layer.kind = LayerType::Composite;
            layer.constituents = constituents;
            layer.nr_constituents = nr_constituents;
            return composite_error.map_or(Ok(()), Err);
        }

        if kind == Some(b"layout") {
            layer.kind = LayerType::Layout;
        } else if let Some(mods) = kind.and_then(parse_modset) {
            layer.kind = LayerType::Normal;
            layer.mods = mods;
        } else {
            if let Some(kind) = kind {
                diag.warn(format!(
                    "\"{}\" is not a valid layer type, ignoring",
                    lossy(kind)
                ));
            }
            layer.kind = LayerType::Normal;
            layer.mods = 0;
        }

        Ok(())
    }

    /// Adds a binding `[<layer>.]<key> = <action>` (keyd's `config_add_entry`, also what `keyd bind` runs).
    pub fn add_entry(&mut self, exp: &[u8], diag: &mut Diagnostics) -> Result<(), String> {
        let exp = cstr(exp);
        if exp.len() >= MAX_EXP_LEN {
            return Err(format!(
                "{} exceeds maximum expression length ({MAX_EXP_LEN})",
                lossy(exp)
            ));
        }

        let mut layer_name: &[u8] = b"main";
        let mut s = exp;

        let dot = s.iter().position(|&c| c == b'.');
        let paren = s.iter().position(|&c| c == b'(');
        if let Some(dot) = dot
            && dot != 0
            && paren.is_none_or(|p| dot < p)
        {
            layer_name = s.get(..dot).unwrap_or_default();
            s = s.get(dot + 1..).unwrap_or_default();
        }

        let (key, desc) = ini::parse_kvp(s);
        let Some(idx) = self.layer_index(layer_name) else {
            return Err(format!("{} is not a valid layer", lossy(layer_name)));
        };

        let d = self.parse_descriptor(desc.unwrap_or_default(), diag)?;
        self.set_layer_entry(idx, key, d)
    }

    fn set_layer_entry(&mut self, idx: usize, key: &[u8], d: Descriptor) -> Result<(), String> {
        if key.contains(&b'+') {
            let mut keys = [0u8; MAX_CHORD_KEYS];
            let mut n = 0;

            for tok in Strtok::new(key, b"+") {
                let code = lookup_keycode(tok);
                if code == 0 {
                    return Err(format!("{} is not a valid key", lossy(tok)));
                }

                let Some(k) = keys.get_mut(n) else {
                    return Err(format!("chords cannot contain more than {n} keys"));
                };
                *k = code;
                n += 1;
            }

            // keyd takes a key of only `+` as a chord of no keys: it never fires, and it replaces the first chord.
            let layer = &mut self.layers[idx];
            let wanted = keys.get(..n).unwrap_or_default();
            let nr_chords = layer.nr_chords;

            // An existing chord with all of these keys (and maybe more) is replaced, as in keyd.
            if let Some(chord) = layer
                .chords
                .get_mut(..nr_chords)
                .unwrap_or_default()
                .iter_mut()
                .find(|c| wanted.iter().all(|k| c.keys().contains(k)))
            {
                chord.d = d;
                return Ok(());
            }

            let Some(chord) = layer.chords.get_mut(nr_chords) else {
                return Err(format!("max chords exceeded({nr_chords})"));
            };
            *chord = Chord { keys, sz: n, d };
            layer.nr_chords += 1;
            return Ok(());
        }

        let mut found = false;
        for (alias, slot) in self.aliases.iter().zip(self.layers[idx].keymap.iter_mut()) {
            if alias.as_bytes() == key {
                *slot = d;
                found = true;
            }
        }

        if !found {
            let code = lookup_keycode(key);
            if code == 0 {
                return Err(format!("{} is not a valid key or alias", lossy(key)));
            }
            self.layers[idx].keymap[usize::from(code)] = d;
        }

        Ok(())
    }

    fn push_descriptor(&mut self, d: Descriptor) -> Result<u16, String> {
        if self.descriptors.len() >= MAX_DESCRIPTORS {
            return Err("maximum descriptors exceeded".to_string());
        }
        self.descriptors.push(d);
        Ok(u16::try_from(self.descriptors.len() - 1).unwrap_or(u16::MAX))
    }

    fn push_macro(&mut self, m: Macro) -> Result<u16, String> {
        if self.macros.len() >= MAX_MACROS {
            return Err(format!("max macros ({MAX_MACROS}), exceeded"));
        }
        self.macros.push(m);
        Ok(u16::try_from(self.macros.len() - 1).unwrap_or(u16::MAX))
    }

    /// Parses an action (keyd's `parse_descriptor`): a key sequence, `command(...)`, a macro, or a function.
    #[allow(clippy::too_many_lines)] // One function in keyd, kept as one to compare.
    fn parse_descriptor(&mut self, s: &[u8], diag: &mut Diagnostics) -> Result<Descriptor, String> {
        if s.is_empty() {
            return Ok(Descriptor::Unbound);
        }

        if let Some((code, mods)) = parse_key_sequence(s) {
            let layer: Option<&[u8]> = match code {
                KEYD_LEFTSHIFT => Some(b"shift"),
                KEYD_LEFTCTRL => Some(b"control"),
                KEYD_LEFTMETA => Some(b"meta"),
                KEYD_LEFTALT => Some(b"alt"),
                KEYD_RIGHTALT => Some(b"altgr"),
                _ => None,
            };

            if let Some(layer) = layer {
                diag.warn_markup(format!(
                    "You should use b{{layer({})}} instead of assigning to b{{{}}} directly.",
                    lossy(layer),
                    lossy(key_name(code))
                ));
                // The modifier layers always exist: keyd creates them before any user config.
                let idx = self
                    .layer_index(layer)
                    .ok_or_else(|| format!("{} is not a valid layer", lossy(layer)))?;
                return Ok(Descriptor::Layer {
                    layer: u8::try_from(idx).unwrap_or(u8::MAX),
                });
            }

            return Ok(Descriptor::KeySequence { code, mods });
        }

        if let Some(cmd) = parse_command(s) {
            let cmd = cmd?;
            if self.commands.len() >= MAX_COMMANDS {
                return Err(format!("max commands ({MAX_COMMANDS}), exceeded"));
            }
            self.commands.push(cmd);
            return Ok(Descriptor::Command {
                idx: u16::try_from(self.commands.len() - 1).unwrap_or(u16::MAX),
            });
        }

        match parse_macro_expression(s) {
            MacroExpr::Parsed(m) => {
                return Ok(Descriptor::Macro {
                    macro_: self.push_macro(m)?,
                });
            }
            MacroExpr::Failed(e) => return Err(e),
            MacroExpr::NotMacro => {}
        }

        let Some((mut name, mut args)) = parse_fn(s) else {
            return Err("invalid key or action".to_string());
        };

        let lettermod;
        if name == b"lettermod" {
            let [a0, a1, a2, a3] = args[..] else {
                return Err(format!("{} requires 4 arguments", lossy(name)));
            };

            lettermod = concat_truncated(
                &[
                    b"overloadi(",
                    a1,
                    b", overloadt2(",
                    a0,
                    b", ",
                    a1,
                    b", ",
                    a3,
                    b"), ",
                    a2,
                    b")",
                ],
                1024,
            );
            let Some(parsed) = parse_fn(&lettermod) else {
                return Err(format!("failed to parse {}", lossy(&lettermod)));
            };
            (name, args) = parsed;
        }

        let Some(action) = ACTIONS.iter().find(|a| a.name == name) else {
            return Err("invalid key or action".to_string());
        };

        if let Some(preferred) = action.preferred_name {
            diag.warn(format!(
                "{} is deprecated (renamed to {preferred}).",
                lossy(action.name)
            ));
        }

        let n = action.args.len();
        if args.len() != n {
            return Err(format!(
                "{} requires {n} {}",
                lossy(action.name),
                if n == 1 { "argument" } else { "arguments" }
            ));
        }

        // keyd parses the arguments from the last to the first.
        let mut vals = [ArgVal::default(); 3];
        for j in (0..n).rev() {
            let argstr = args[j];
            vals[j] = ArgVal(self.parse_arg(action.args[j], argstr, diag)?);
        }

        let layer = |i: usize| vals[i].0.to_le_bytes()[0];
        let idx = |i: usize| vals[i].0;
        #[allow(clippy::cast_possible_wrap)]
        let sensitivity = |i: usize| vals[i].0 as i16;

        Ok(match action.op {
            Op::Swap => Descriptor::Swap { layer: layer(0) },
            Op::Clear => Descriptor::Clear,
            Op::OneShot => Descriptor::OneShot { layer: layer(0) },
            Op::Toggle => Descriptor::Toggle { layer: layer(0) },
            Op::ClearM => Descriptor::ClearM { macro_: idx(0) },
            Op::SwapM => Descriptor::SwapM {
                layer: layer(0),
                macro_: idx(1),
            },
            Op::ToggleM => Descriptor::ToggleM {
                layer: layer(0),
                macro_: idx(1),
            },
            Op::LayerM => Descriptor::LayerM {
                layer: layer(0),
                macro_: idx(1),
            },
            Op::OneShotM => Descriptor::OneShotM {
                layer: layer(0),
                macro_: idx(1),
            },
            Op::OneShotK => Descriptor::OneShotK {
                layer: layer(0),
                desc: idx(1),
            },
            Op::Layer => Descriptor::Layer { layer: layer(0) },
            Op::Overload => Descriptor::Overload {
                layer: layer(0),
                desc: idx(1),
            },
            Op::OverloadTimeout => Descriptor::OverloadTimeout {
                layer: layer(0),
                desc: idx(1),
                timeout: idx(2),
            },
            Op::OverloadTimeoutTap => Descriptor::OverloadTimeoutTap {
                layer: layer(0),
                desc: idx(1),
                timeout: idx(2),
            },
            Op::OverloadIdleTimeout => Descriptor::OverloadIdleTimeout {
                desc1: idx(0),
                desc2: idx(1),
                timeout: idx(2),
            },
            Op::Timeout => Descriptor::Timeout {
                desc1: idx(0),
                timeout: idx(1),
                desc2: idx(2),
            },
            Op::Macro2 => Descriptor::Macro2 {
                timeout: idx(0),
                repeat: idx(1),
                macro_: idx(2),
            },
            Op::Layout => Descriptor::Layout { layer: layer(0) },
            Op::Repeat => Descriptor::Repeat,
            Op::ScrollOn => Descriptor::ScrollOn {
                sensitivity: sensitivity(0),
            },
            Op::ScrollOff => Descriptor::ScrollOff,
            Op::ScrollToggle => Descriptor::ScrollToggle {
                sensitivity: sensitivity(0),
            },
            Op::Scroll => Descriptor::Scroll {
                sensitivity: sensitivity(0),
            },
        })
    }

    #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
    fn parse_arg(
        &mut self,
        kind: Arg,
        argstr: &[u8],
        diag: &mut Diagnostics,
    ) -> Result<u16, String> {
        let layer_idx = |config: &Self| {
            config
                .layer_index(argstr)
                .map(|i| u16::try_from(i).unwrap_or(u16::MAX))
        };

        match kind {
            Arg::Layer => {
                if argstr == b"main" {
                    return Err("the main layer cannot be toggled".to_string());
                }
                match layer_idx(self) {
                    Some(i) if self.layers[usize::from(i)].kind != LayerType::Layout => Ok(i),
                    _ => Err(format!("{} is not a valid layer", lossy(argstr))),
                }
            }
            Arg::Layout => match layer_idx(self) {
                // main is a valid layout.
                Some(i) if i == 0 || self.layers[usize::from(i)].kind == LayerType::Layout => Ok(i),
                _ => Err(format!("{} is not a valid layout", lossy(argstr))),
            },
            Arg::KeySequenceDescriptor | Arg::Descriptor => {
                let desc = self.parse_descriptor(argstr, diag)?;
                if self.descriptors.len() >= MAX_DESCRIPTORS {
                    return Err("maximum descriptors exceeded".to_string());
                }
                if matches!(kind, Arg::KeySequenceDescriptor)
                    && !matches!(desc, Descriptor::KeySequence { .. })
                {
                    // keyd names the argument after parsing it, which cut a function call short at its `(`.
                    let shown = match desc {
                        Descriptor::Command { .. } | Descriptor::Macro { .. } => argstr,
                        _ => argstr.split(|&c| c == b'(').next().unwrap_or_default(),
                    };
                    return Err(format!("{} is not a valid keysequence", lossy(shown)));
                }
                self.push_descriptor(desc)
            }
            Arg::Sensitivity | Arg::Timeout => Ok(atoi(argstr) as u16),
            Arg::Macro => {
                if self.macros.len() >= MAX_MACROS {
                    return Err(format!("max macros ({MAX_MACROS}), exceeded"));
                }
                match parse_macro_expression(argstr) {
                    MacroExpr::Parsed(m) => self.push_macro(m),
                    MacroExpr::Failed(e) => Err(e),
                    // keyd leaves the error of the failed parse, "Invalid macro", or its size check.
                    MacroExpr::NotMacro if argstr.len() >= 1024 => {
                        Err("macro size exceeded maximum size (1024)\n".to_string())
                    }
                    MacroExpr::NotMacro => Err("Invalid macro".to_string()),
                }
            }
        }
    }

    /// How well a device matches this config (keyd's `config_check_match`): 2 for a listed id with a matching
    /// type, 1 for the wildcard, 0 for none or an excluded id. Ids match as prefixes of the device id.
    #[must_use]
    pub fn check_match(&self, id: &[u8], flags: u8) -> u8 {
        for ent in &self.ids {
            if id.starts_with(ent.id.as_bytes()) {
                if ent.flags & ID_EXCLUDED != 0 {
                    return 0;
                } else if ent.flags & flags != 0 {
                    return 2;
                }
            }
        }

        u8::from(self.wildcard)
    }
}

/// Milliseconds separated by commas; `none` is an empty list.
fn parse_delays(val: &[u8]) -> Option<Vec<u32>> {
    let val = std::str::from_utf8(val).ok()?.trim();
    if val == "none" {
        return Some(Vec::new());
    }
    val.split(',').map(|ms| ms.trim().parse().ok()).collect()
}

impl Default for Config {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::*;

    fn parse(text: &str) -> (Config, Vec<String>) {
        let mut c = Config::new();
        let mut d = Diagnostics::default();
        c.parse_text(text.as_bytes(), None, &mut d);
        (c, d.warnings.into_iter().map(|w| w.message).collect())
    }

    fn main_key(c: &Config, code: u8) -> Descriptor {
        c.layers[0].keymap[usize::from(code)]
    }

    #[test]
    fn grab_retry_delays() {
        let delays = |val: &str| {
            let (c, warnings) = parse(&format!("[global]\ngrab_retry_delays = {val}\n"));
            (c.grab_retry_delays, warnings.len())
        };
        assert_eq!(Config::new().grab_retry_delays, [10, 50]);
        assert_eq!(delays("20"), (vec![20], 0));
        assert_eq!(delays("5, 20,100"), (vec![5, 20, 100], 0));
        assert_eq!(delays("none"), (vec![], 0));
        // The default stays.
        for wrong in ["-1", "10,", "10 50", "soon", "99999999999"] {
            assert_eq!(delays(wrong), (vec![10, 50], 1), "{wrong}");
        }
    }

    #[test]
    fn defaults() {
        let c = Config::new();
        let names: Vec<_> = c
            .layers()
            .iter()
            .map(|l| String::from_utf8_lossy(l.name.as_bytes()).into_owned())
            .collect();
        assert_eq!(names, ["main", "control", "shift", "meta", "alt", "altgr"]);
        assert_eq!(c.layers[0].kind, LayerType::Layout);
        assert_eq!(c.layers[1].mods, MOD_CTRL);
        // leftshift is aliased to shift, which is bound to layer(shift).
        assert_eq!(main_key(&c, KEYD_LEFTSHIFT), Descriptor::Layer { layer: 2 });
        assert_eq!(main_key(&c, KEYD_RIGHTALT), Descriptor::Layer { layer: 5 });
        assert_eq!(c.macro_timeout, 600);
    }

    #[test]
    fn bindings() {
        let (c, w) = parse(
            "[ids]\n*\n[main]\na = b\nb = C-x\nc = layer(nav)\nd = overload(nav, esc)\n[nav]\nh = left\n",
        );
        assert!(w.is_empty(), "{w:?}");
        assert!(c.wildcard);
        assert_eq!(
            main_key(&c, KEYD_A),
            Descriptor::KeySequence {
                code: KEYD_B,
                mods: 0
            }
        );
        assert_eq!(
            main_key(&c, KEYD_B),
            Descriptor::KeySequence {
                code: KEYD_X,
                mods: MOD_CTRL
            }
        );
        assert_eq!(main_key(&c, KEYD_C), Descriptor::Layer { layer: 6 });
        assert_eq!(
            main_key(&c, KEYD_D),
            Descriptor::Overload { layer: 6, desc: 0 }
        );
        assert_eq!(
            c.descriptors[0],
            Descriptor::KeySequence {
                code: KEYD_ESC,
                mods: 0
            }
        );
    }

    #[test]
    fn warnings() {
        let (_, w) = parse(
            "[ids]\n*\n[main]\na = nope\nb\nleftshift = leftshift\n[x:Q]\n[global]\nfoo = 1\n",
        );
        assert_eq!(
            w,
            [
                "\"Q\" is not a valid layer type, ignoring",
                "foo is not a valid global option",
                "invalid key or action",
                "invalid binding",
                "You should use b{layer(shift)} instead of assigning to b{leftshift} directly.",
            ]
        );
    }

    #[test]
    fn functions() {
        assert_eq!(
            parse_fn(b"f(a, b)").unwrap(),
            (&b"f"[..], vec![&b"a"[..], b"b"])
        );
        assert_eq!(parse_fn(b"f( a ,b)").unwrap().1, [&b"a "[..], b"b"]);
        assert_eq!(parse_fn(b"f(,a)").unwrap().1, [&b"a"[..]]);
        assert_eq!(
            parse_fn(b"f(g(a, b), c)x").unwrap().1,
            [&b"g(a, b)"[..], b"c"]
        );
        assert_eq!(parse_fn(b"f(a\\,b)").unwrap().1, [&b"a\\,b"[..]]);
        assert_eq!(parse_fn(b"f(a"), None);
        assert_eq!(parse_fn(b"f"), None);
        assert_eq!(parse_fn(b"f(1,2,3,4,5,6)"), None);
    }

    #[test]
    fn arguments_are_parsed_last_first() {
        // overload's descriptor is allocated before its layer fails.
        let (c, w) = parse("[ids]\n*\n[main]\na = overload(nope, b)\n");
        assert_eq!(w, ["nope is not a valid layer"]);
        assert_eq!(c.descriptors.len(), 1);
    }

    #[test]
    fn lettermod() {
        let (c, w) = parse("[ids]\n*\n[main]\na = lettermod(shift, a, 150, 200)\n");
        assert!(w.is_empty(), "{w:?}");
        // Arguments parse last to first: overloadt2's `a` is descriptor 0, overloadt2 is 1, overloadi's `a` is 2.
        assert_eq!(
            main_key(&c, KEYD_A),
            Descriptor::OverloadIdleTimeout {
                desc1: 2,
                desc2: 1,
                timeout: 150
            }
        );
        assert_eq!(
            c.descriptors[1],
            Descriptor::OverloadTimeoutTap {
                layer: 2,
                desc: 0,
                timeout: 200
            }
        );
    }

    #[test]
    fn chords() {
        let (c, w) = parse("[ids]\n*\n[main]\na+b = x\nj+k+l = y\nj+k = z\n");
        assert!(w.is_empty(), "{w:?}");
        let chords = c.layers[0].chords();
        assert_eq!(chords.len(), 2);
        // j+k replaced j+k+l's action: keyd matches existing chords by subset.
        assert_eq!(
            chords[1].d,
            Descriptor::KeySequence {
                code: KEYD_Z,
                mods: 0
            }
        );
        let (_, w) = parse("[ids]\n*\n[main]\na+b+c+d+e+f+g+h+i = x\n");
        assert_eq!(w, ["chords cannot contain more than 8 keys"]);
    }

    #[test]
    fn composite_layers() {
        let (c, w) = parse("[ids]\n*\n[a]\n[b]\n[a+b]\nx = y\n");
        assert!(w.is_empty(), "{w:?}");
        let l = &c.layers[8];
        assert_eq!(l.kind, LayerType::Composite);
        assert_eq!(l.constituents(), [6, 7]);
        let (_, w) = parse("[ids]\n*\n[l]\n[l+l+l+l+l+l+l+l+l]\n");
        assert_eq!(w, ["max composite layers (8) exceeded"]);
    }

    #[test]
    fn crashing_inputs_are_errors() {
        let (_, w) = parse(
            "[ids]\n*\n[]\n[:]\n[main]\na = swap(a,b,c,d,e,f)\n[global]\nmacro_timeout\n[aliases]\na\n",
        );
        assert_eq!(
            w,
            [
                "invalid section name \"\"",
                "invalid section name \":\"",
                "macro_timeout requires a value",
                "failed to define alias a: no name",
                "invalid key or action",
            ]
        );
    }

    #[test]
    fn ids_and_matching() {
        let (c, _) = parse("[ids]\nm:046d\nk:1234:5678\n-0001\n0002\n");
        assert_eq!(c.check_match(b"046d:c52b:deadbeef", ID_MOUSE), 2);
        assert_eq!(c.check_match(b"046d:c52b:deadbeef", ID_KEYBOARD), 0);
        assert_eq!(c.check_match(b"1234:5678:00000000", ID_KEY), 2);
        assert_eq!(c.check_match(b"0001:0001:00000000", ID_KEY), 0);
        assert_eq!(c.check_match(b"0002:0001:00000000", ID_MOUSE), 2);
    }
}
