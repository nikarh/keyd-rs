//! keyd's log output: plain lines on stdout with color markup (`r{...}`, `g{...}`, ...) that becomes ANSI colors
//! on a terminal, and debug messages when `KEYD_DEBUG` is set.

use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

use crate::config::Warning;

static LEVEL: AtomicI32 = AtomicI32::new(0);
static COLORS: AtomicBool = AtomicBool::new(false);

/// Sets the log level (`KEYD_DEBUG`: 1 for debug messages, 2 for more) and whether to print colors.
pub fn init(level: i32, colors: bool) {
    LEVEL.store(level, Ordering::Relaxed);
    COLORS.store(colors, Ordering::Relaxed);
}

#[must_use]
pub fn level() -> i32 {
    LEVEL.load(Ordering::Relaxed)
}

#[must_use]
pub fn colors() -> bool {
    COLORS.load(Ordering::Relaxed)
}

/// Applies keyd's color markup: `x{text}` with x one of `rgybmcw` colors `text`; markup is dropped without colors.
/// Markup doesn't nest: the first `}` after a color ends it.
#[must_use]
pub fn colorize(s: &str, colors: bool) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len() + 16);
    let mut inside = false;
    let mut i = 0;

    while let Some(&c) = b.get(i) {
        if b.get(i + 1) == Some(&b'{') {
            let color = match c {
                b'r' => Some(b'1'),
                b'g' => Some(b'2'),
                b'y' => Some(b'3'),
                b'b' => Some(b'4'),
                b'm' => Some(b'5'),
                b'c' => Some(b'6'),
                b'w' => Some(b'7'),
                _ => None,
            };

            if let Some(n) = color {
                if colors {
                    out.extend_from_slice(&[0x1b, b'[', b'3', n, b'm']);
                }
                inside = true;
                i += 2;
                continue;
            }
        }

        if c == b'}' && inside {
            if colors {
                out.extend_from_slice(b"\x1b[0m");
            }
            inside = false;
            i += 1;
            continue;
        }

        out.push(c);
        i += 1;
    }

    String::from_utf8(out).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

/// Writes a message to stdout in one write, with its markup applied.
pub fn log(markup: &str) {
    write_raw(colorize(markup, colors()).as_bytes());
}

/// Writes text to stdout as it is.
pub fn write_raw(s: &[u8]) {
    let mut out = std::io::stdout().lock();
    // Logging must not take the daemon down: a closed stdout loses the message.
    let _ = out.write_all(s);
    let _ = out.flush();
}

/// A debug message, printed when `KEYD_DEBUG` is at least the level given. The arguments are only evaluated
/// then: this costs nothing otherwise, on the hot path too.
#[macro_export]
macro_rules! debug {
    ($level:expr, $($arg:tt)*) => {
        if $crate::log::level() >= $level {
            $crate::log::log(&format!("r{{DEBUG:}} {}\n", format_args!($($arg)*)));
        }
    };
}

/// A config warning as keyd prints it: the location in its markup, the message as it is (keyd applies markup only
/// to its own format strings, of which one warning has some).
#[must_use]
pub fn format_warning(w: &Warning, colors: bool) -> String {
    let mut s = match &w.location {
        Some(loc) => colorize(
            &format!(
                "\ty{{WARNING:}} b{{{}}}:r{{{}}}: ",
                loc.file.display(),
                loc.line + 1
            ),
            colors,
        ),
        None => colorize("\ty{WARNING:} ", colors),
    };

    if w.markup {
        s.push_str(&colorize(&w.message, colors));
    } else {
        s.push_str(&w.message);
    }
    s.push('\n');
    s
}

/// Prints config warnings.
pub fn warnings(ws: &[Warning]) {
    for w in ws {
        write_raw(format_warning(w, colors()).as_bytes());
    }
}

/// Logs a fatal error to stderr and exits with keyd's status, 255.
pub fn die(msg: &str) -> ! {
    let mut err = std::io::stderr().lock();
    let _ = writeln!(
        err,
        "{}{}",
        colorize("r{FATAL ERROR:} ", colors()),
        colorize(msg, colors())
    );
    std::process::exit(255);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markup() {
        assert_eq!(
            colorize("y{WARNING:} plain b{x}y", false),
            "WARNING: plain xy"
        );
        assert_eq!(colorize("r{a}", true), "\x1b[31ma\x1b[0m");
        assert_eq!(colorize("q{a}", false), "q{a}");
        assert_eq!(colorize("a}b", false), "a}b");
        assert_eq!(colorize("r{a{b}c}", false), "a{bc}");
    }
}
