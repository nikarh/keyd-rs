//! Differential tests: random configs and key streams through keyd's own C code (`reference/harness.c`, built
//! with sanitizers) and through keyd-rs, which must print exactly the same: the parsed config, every warning, every
//! key and layer change, every pause, command and timeout.
//!
//! `DIFF_CASES` sets the number of cases (default 400), `DIFF_SEED` the first seed. A failing case is written to
//! `target/differential/` with the commands to replay it.

use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

use keyd::config::{Config, Descriptor, Diagnostics, LayerType};
use keyd::keyboard::{Keyboard, LayerChange, Output};
use keyd::log::format_warning;
use keyd::macros::MacroEntry;

const DATA_DIR: &str = "/nonexistent-keyd-data";

// ---------------------------------------------------------------------------------------------------------------
// The Rust side of the harness.

fn put_bytes(out: &mut String, s: &[u8]) {
    for &c in s {
        if c > 0x20 && c < 0x7f && c != b'\\' {
            out.push(char::from(c));
        } else {
            let _ = write!(out, "\\x{c:02x}");
        }
    }
}

fn descriptor(d: Descriptor) -> String {
    match d {
        Descriptor::Unbound => "-".into(),
        Descriptor::KeySequence { code, mods } => format!("ks {code} {mods}"),
        Descriptor::OneShot { layer } => format!("oneshot {layer}"),
        Descriptor::OneShotM { layer, macro_ } => format!("oneshotm {layer} {macro_}"),
        Descriptor::OneShotK { layer, desc } => format!("oneshotk {layer} {desc}"),
        Descriptor::LayerM { layer, macro_ } => format!("layerm {layer} {macro_}"),
        Descriptor::Swap { layer } => format!("swap {layer}"),
        Descriptor::SwapM { layer, macro_ } => format!("swapm {layer} {macro_}"),
        Descriptor::Layer { layer } => format!("layer {layer}"),
        Descriptor::Layout { layer } => format!("layout {layer}"),
        Descriptor::Clear => "clear".into(),
        Descriptor::ClearM { macro_ } => format!("clearm {macro_}"),
        Descriptor::Overload { layer, desc } => format!("overload {layer} {desc}"),
        Descriptor::OverloadTimeout {
            layer,
            desc,
            timeout,
        } => format!("overloadt {layer} {desc} {timeout}"),
        Descriptor::OverloadTimeoutTap {
            layer,
            desc,
            timeout,
        } => {
            format!("overloadt2 {layer} {desc} {timeout}")
        }
        Descriptor::OverloadIdleTimeout {
            desc1,
            desc2,
            timeout,
        } => {
            format!("overloadi {desc1} {desc2} {timeout}")
        }
        Descriptor::Toggle { layer } => format!("toggle {layer}"),
        Descriptor::ToggleM { layer, macro_ } => format!("togglem {layer} {macro_}"),
        Descriptor::Repeat => "repeat".into(),
        Descriptor::Macro { macro_ } => format!("macro {macro_}"),
        Descriptor::Macro2 {
            timeout,
            repeat,
            macro_,
        } => format!("macro2 {timeout} {repeat} {macro_}"),
        Descriptor::Command { idx } => format!("command {idx}"),
        Descriptor::Timeout {
            desc1,
            timeout,
            desc2,
        } => format!("timeout {desc1} {timeout} {desc2}"),
        Descriptor::ScrollOn { sensitivity } => format!("scrollon {sensitivity}"),
        Descriptor::ScrollOff => "scrolloff".into(),
        Descriptor::ScrollToggle { sensitivity } => format!("scrollt {sensitivity}"),
        Descriptor::Scroll { sensitivity } => format!("scroll {sensitivity}"),
    }
}

fn macro_entry(e: MacroEntry) -> String {
    match e {
        MacroEntry::KeySequence { code, mods } => {
            format!("0:{}", u16::from(mods) << 8 | u16::from(code))
        }
        MacroEntry::Hold(code) => format!("1:{code}"),
        MacroEntry::Release => "2:0".into(),
        MacroEntry::Unicode(idx) => format!("3:{idx}"),
        MacroEntry::Timeout(ms) => format!("4:{ms}"),
    }
}

fn dump_config(out: &mut String, c: &Config) {
    let _ = writeln!(out, "layers {}", c.nr_layers);
    for (i, l) in c.layers().iter().enumerate() {
        let _ = write!(out, "layer {i} ");
        put_bytes(out, l.name.as_bytes());
        let kind = match l.kind {
            LayerType::Normal => "normal",
            LayerType::Layout => "layout",
            LayerType::Composite => "composite",
        };
        let _ = writeln!(out, " {kind} {}", l.mods);

        for (code, d) in l.keymap.iter().enumerate() {
            if *d != Descriptor::Unbound {
                let _ = writeln!(out, "  key {code} {}", descriptor(*d));
            }
        }

        for ch in l.chords() {
            out.push_str("  chord");
            for k in ch.keys() {
                let _ = write!(out, " {k}");
            }
            let _ = writeln!(out, " = {}", descriptor(ch.d));
        }

        if l.kind == LayerType::Composite {
            out.push_str("  constituents");
            for c in l.constituents() {
                let _ = write!(out, " {c}");
            }
            out.push('\n');
        }
    }

    let _ = writeln!(out, "descriptors {}", c.descriptors.len());
    for (i, d) in c.descriptors.iter().enumerate() {
        let _ = writeln!(out, "  {i} {}", descriptor(*d));
    }

    let _ = writeln!(out, "macros {}", c.macros.len());
    for (i, m) in c.macros.iter().enumerate() {
        let _ = write!(out, "  {i}");
        for e in &m.entries {
            let _ = write!(out, " {}", macro_entry(*e));
        }
        out.push('\n');
    }

    let _ = writeln!(out, "commands {}", c.commands.len());
    for (i, cmd) in c.commands.iter().enumerate() {
        let _ = write!(out, "  {i} ");
        put_bytes(out, &cmd.cmd);
        out.push('\n');
    }

    let _ = writeln!(out, "ids {} wildcard {}", c.ids.len(), u8::from(c.wildcard));
    for id in &c.ids {
        let _ = write!(out, "  {} ", id.flags);
        put_bytes(out, id.id.as_bytes());
        out.push('\n');
    }

    for (i, a) in c.aliases.iter().enumerate() {
        if !a.as_bytes().is_empty() {
            let _ = write!(out, "alias {i} ");
            put_bytes(out, a.as_bytes());
            out.push('\n');
        }
    }

    let _ = write!(
        out,
        "globals {} {} {} {} {} {} {} {} {} ",
        c.macro_timeout,
        c.macro_sequence_timeout,
        c.macro_repeat_timeout,
        c.oneshot_timeout,
        c.overload_tap_timeout,
        c.chord_interkey_timeout,
        c.chord_hold_timeout,
        c.layer_indicator,
        c.disable_modifier_guard
    );
    put_bytes(out, c.default_layout.as_bytes());
    out.push('\n');
}

struct Printer<'a>(&'a mut String);

impl Output for Printer<'_> {
    fn send_key(&mut self, code: u8, pressed: bool) {
        let _ = writeln!(self.0, "k {code} {}", u8::from(pressed));
    }
    fn sleep_us(&mut self, us: u64) {
        let _ = writeln!(self.0, "sleep {us}");
    }
    fn layer_changed(&mut self, c: LayerChange<'_>) {
        self.0.push_str("l ");
        put_bytes(self.0, c.name);
        let _ = writeln!(self.0, " {}", u8::from(c.active));
    }
    fn run_command(&mut self, _: &[u8]) {
        self.0.push_str("command\n");
    }
}

#[derive(Default)]
struct RustHarness {
    config: Option<Config>,
    kbd: Option<Keyboard>,
    out: String,
}

impl RustHarness {
    fn run(&mut self, cmd: &str) -> i64 {
        let mut timeout = 0;

        if let Some(path) = cmd.strip_prefix("config ") {
            let parsed = Config::parse_file(Path::new(path), Path::new(DATA_DIR));
            for w in &parsed.warnings {
                self.out.push_str(&format_warning(w, false));
            }
            match parsed.config {
                None => self.out.push_str("parse -1\n"),
                Some(c) => {
                    let _ = writeln!(self.out, "parse {}", parsed.parse_warnings);
                    dump_config(&mut self.out, &c);
                    self.config = Some(c);
                }
            }
        } else if cmd == "kbd" {
            let (kbd, warning) = Keyboard::new(self.config.clone().unwrap_or_default());
            if let Some(w) = warning {
                self.out.push_str(&w);
            }
            self.kbd = Some(kbd);
        } else if let Some(ev) = cmd.strip_prefix("ev ") {
            let v: Vec<i64> = ev.split(' ').map(|s| s.parse().unwrap()).collect();
            let kbd = self.kbd.as_mut().unwrap();
            timeout = kbd.process(
                &mut Printer(&mut self.out),
                u8::try_from(v[0]).unwrap(),
                v[1] != 0,
                v[2],
            );
            let _ = writeln!(self.out, "t {timeout}");
        } else if let Some(exp) = cmd.strip_prefix("eval ") {
            let mut diag = Diagnostics::default();
            let ret = self.kbd.as_mut().unwrap().eval(exp.as_bytes(), &mut diag);
            for w in &diag.warnings {
                self.out.push_str(&format_warning(w, false));
            }
            match ret {
                Ok(()) => self.out.push_str("eval 0 \n"),
                Err(e) => {
                    let _ = writeln!(self.out, "eval -1 {e}");
                }
            }
        } else {
            panic!("unknown command {cmd}");
        }

        self.out.push_str(".\n");
        timeout
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Random cases.

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // splitmix64
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % (n as u64)).unwrap()
    }

    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

/// The keys the configs bind and the streams press: a small set, so that they meet.
const KEYS: &[&str] = &[
    "a",
    "b",
    "c",
    "d",
    "j",
    "k",
    "s",
    "x",
    "1",
    "2",
    "esc",
    "space",
    "capslock",
    "leftshift",
    "leftcontrol",
    "leftalt",
    "rightalt",
    "leftmeta",
    "enter",
    "tab",
    ";",
    "-",
    "=",
    "[",
    "f13",
    "leftmouse",
    "scrollup",
];

const SHIFTED: &[&str] = &["A", "!", "{", ":", "_", "+", "Q"];
const MODS: &[&str] = &["", "", "", "C-", "S-", "M-", "A-", "G-", "C-S-", "M-A-"];
const TIMES: &[&str] = &[
    "0", "1", "5", "10", "50", "100", "200", "300", "1000", "70000", "-5", "x", " 7", "65535",
];
const GLOBALS: &[&str] = &[
    "macro_timeout",
    "macro_sequence_timeout",
    "disable_modifier_guard",
    "oneshot_timeout",
    "chord_hold_timeout",
    "chord_timeout",
    "default_layout",
    "macro_repeat_timeout",
    "layer_indicator",
    "overload_tap_timeout",
    "bogus_option",
];

struct Gen<'a> {
    rng: &'a mut Rng,
    layers: Vec<String>,
    layouts: Vec<String>,
}

impl Gen<'_> {
    fn key(&mut self) -> String {
        if self.rng.chance(3) {
            return (*self.rng.pick(&["nokey", "f99", "", "C", "aa"])).into();
        }
        (*self.rng.pick(KEYS)).into()
    }

    fn keyseq(&mut self) -> String {
        if self.rng.chance(10) {
            return (*self.rng.pick(SHIFTED)).into();
        }
        format!("{}{}", self.rng.pick(MODS), self.rng.pick(KEYS))
    }

    fn layer(&mut self) -> String {
        if self.rng.chance(5) {
            return (*self.rng.pick(&["main", "nolayer", "", "lay0+lay1"])).into();
        }
        if self.rng.chance(15) {
            return (*self.rng.pick(&["shift", "control", "alt", "meta", "altgr"])).into();
        }
        self.rng.pick(&self.layers).clone()
    }

    fn time(&mut self) -> String {
        (*self.rng.pick(TIMES)).into()
    }

    fn macro_body(&mut self) -> String {
        let n = 1 + self.rng.below(5);
        let mut toks = Vec::new();
        for _ in 0..n {
            toks.push(match self.rng.below(9) {
                0 | 1 => self.keyseq(),
                2 => format!("{}+{}", self.rng.pick(KEYS), self.rng.pick(KEYS)),
                3 => format!(
                    "{}+{}ms+{}",
                    self.rng.pick(KEYS),
                    self.rng.below(20),
                    self.rng.pick(KEYS)
                ),
                4 => format!("{}ms", self.rng.below(30)),
                5 => (*self.rng.pick(&[
                    "hello",
                    "Hi!",
                    "a\\nb",
                    "x\\)y",
                    "tab\\t",
                    "😄",
                    "é",
                    "ab\u{00a0}c",
                ]))
                .into(),
                6 => (*self.rng.pick(&["nokey+a", "a+", "+", "1x", "\u{80}"])).into(),
                7 => "C-a".into(),
                _ => self.rng.pick(KEYS).to_string(),
            });
        }
        toks.join(" ")
    }

    fn macro_(&mut self) -> String {
        match self.rng.below(10) {
            0 => self.keyseq(),
            1 => "😄".into(),
            2 => "macro(".into(),
            3 => "notamacro".into(),
            _ => format!("macro({})", self.macro_body()),
        }
    }

    #[allow(clippy::too_many_lines)]
    fn action(&mut self, depth: usize) -> String {
        let leaf = depth >= 2 || self.rng.chance(35);
        if leaf {
            return match self.rng.below(12) {
                0..=5 => self.keyseq(),
                6 => format!("layer({})", self.layer()),
                7 => format!("oneshot({})", self.layer()),
                8 => format!("toggle({})", self.layer()),
                9 => format!("macro({})", self.macro_body()),
                10 => (*self.rng.pick(&[
                    "clear()",
                    "repeat()",
                    "noop",
                    "scrolloff()",
                    "",
                    "garbage",
                    "f(",
                    "a b",
                ]))
                .into(),
                _ => format!("swap({})", self.layer()),
            };
        }

        let d = depth + 1;
        match self.rng.below(30) {
            0 => format!("overload({}, {})", self.layer(), self.action(d)),
            1 => format!(
                "overloadt({}, {}, {})",
                self.layer(),
                self.action(d),
                self.time()
            ),
            2 => format!(
                "overloadt2({}, {}, {})",
                self.layer(),
                self.action(d),
                self.time()
            ),
            3 => format!(
                "overloadi({}, {}, {})",
                self.action(d),
                self.action(d),
                self.time()
            ),
            4 => format!(
                "timeout({}, {}, {})",
                self.action(d),
                self.time(),
                self.action(d)
            ),
            5 => format!(
                "lettermod({}, {}, {}, {})",
                self.layer(),
                self.rng.pick(KEYS),
                self.time(),
                self.time()
            ),
            6 => format!(
                "macro2({}, {}, {})",
                self.time(),
                self.time(),
                self.macro_()
            ),
            7 => format!("layerm({}, {})", self.layer(), self.macro_()),
            8 => format!("oneshotm({}, {})", self.layer(), self.macro_()),
            9 => format!("togglem({}, {})", self.layer(), self.macro_()),
            10 => format!("swapm({}, {})", self.layer(), self.macro_()),
            11 => format!("clearm({})", self.macro_()),
            12 => format!("oneshotk({}, {})", self.layer(), self.action(d)),
            13 => {
                let l = if self.layouts.is_empty() || self.rng.chance(20) {
                    (*self.rng.pick(&["main", "nolayout", "lay0"])).to_string()
                } else {
                    self.rng.pick(&self.layouts).clone()
                };
                format!("setlayout({l})")
            }
            14 => format!("command(echo {} \\) x)", self.rng.below(100)),
            15 => format!(
                "{}({})",
                self.rng.pick(&["scrollon", "scrollt", "scroll"]),
                self.time()
            ),
            16 => format!(
                "overload2({}, {}, {})",
                self.layer(),
                self.action(d),
                self.time()
            ),
            17 => format!("toggle2({}, {})", self.layer(), self.macro_()),
            18 => format!("layer({}, {})", self.layer(), self.layer()),
            19 => format!("overload({})", self.layer()),
            20 => format!("swap({},a,b,c,d,e,f)", self.layer()),
            21 => format!(
                "timeout({},{},{})",
                self.action(d),
                self.time(),
                self.action(d)
            ),
            22 => format!("overload( {} , {})", self.layer(), self.action(d)),
            23 => format!("macro({})trailing", self.macro_body()),
            _ => self.action(d),
        }
    }

    fn binding_key(&mut self) -> String {
        match self.rng.below(12) {
            0 => format!("{}+{}", self.rng.pick(KEYS), self.rng.pick(KEYS)),
            1 => format!(
                "{}+{}+{}",
                self.rng.pick(KEYS),
                self.rng.pick(KEYS),
                self.rng.pick(KEYS)
            ),
            2 => (*self
                .rng
                .pick(&["myalias", "shift", "control", "=", ".", "+"]))
            .into(),
            _ => self.key(),
        }
    }

    fn config(&mut self) -> (String, Vec<String>) {
        let nlayers = self.rng.below(5);
        self.layers = (0..nlayers.max(1)).map(|i| format!("lay{i}")).collect();
        self.layouts = Vec::new();

        let mut text = String::new();
        if self.rng.chance(3) {
            text.push_str("stray = line\n");
        }

        text.push_str("[ids]\n");
        if self.rng.chance(85) {
            text.push_str("*\n");
        }
        for _ in 0..self.rng.below(4) {
            let id = *self
                .rng
                .pick(&["k:0001:0001", "m:046d", "-0fac", "2fac:2ade", "x", ""]);
            let _ = writeln!(text, "{id}");
        }

        if self.rng.chance(50) {
            text.push_str("[global]\n");
            for _ in 0..self.rng.below(4) {
                let opt = *self.rng.pick(GLOBALS);
                let val = match opt {
                    "default_layout" => "lay0".to_string(),
                    // For a negative value keyd sleeps (2^32 - n) µs between the keys of a macro, freezing for
                    // over an hour; keyd-rs takes it as 0 (see README.md).
                    "macro_sequence_timeout" => loop {
                        let t = self.time();
                        if !t.starts_with('-') {
                            break t;
                        }
                    },
                    _ => self.time(),
                };
                let _ = writeln!(text, "{opt} = {val}");
            }
        }

        if self.rng.chance(30) {
            text.push_str("[aliases]\n");
            for _ in 0..=self.rng.below(3) {
                let k = self.rng.pick(KEYS).to_string();
                let v = *self.rng.pick(&[
                    "myalias",
                    "b",
                    "esc",
                    "x",
                    "an_alias_name_that_is_way_too_long_x",
                ]);
                let _ = writeln!(text, "{k} = {v}");
            }
        }

        let mut sections = vec!["main".to_string()];
        for i in 0..nlayers {
            let kind = *self
                .rng
                .pick(&["", "", ":C", ":S", ":M-A", ":layout", ":bogus", ":C:x"]);
            if kind == ":layout" {
                self.layouts.push(format!("lay{i}"));
            }
            sections.push(format!("lay{i}{kind}"));
        }
        if nlayers >= 2 && self.rng.chance(40) {
            sections.push("lay0+lay1".into());
        }
        if self.rng.chance(5) {
            sections.push((*self.rng.pick(&["", ":", "main", "x+nolayer", "a.b"])).into());
        }

        for s in &sections {
            let _ = writeln!(text, "[{s}]");
            for _ in 0..self.rng.below(7) {
                match self.rng.below(25) {
                    0 => text.push_str("# comment\n"),
                    1 => {
                        let _ = writeln!(text, "{}", self.key());
                    }
                    _ => {
                        let k = self.binding_key();
                        let a = self.action(0);
                        let _ = writeln!(text, "{k} = {a}");
                    }
                }
            }
        }

        let mut evals = Vec::new();
        for _ in 0..self.rng.below(3) {
            evals.push(match self.rng.below(5) {
                0 => "reset".into(),
                1 => format!("{}.{} = {}", self.layer(), self.key(), self.action(0)),
                _ => format!("{} = {}", self.binding_key(), self.action(0)),
            });
        }

        (text, evals)
    }
}

/// Whether a string has a key token that ends in a modifier prefix (`C-`), on which keyd 2.6.0 reads past the end
/// of the string: its result depends on memory, so it can't be compared.
fn reads_past_end(s: &str) -> bool {
    s.split(|c: char| c.is_whitespace() || "+,()=".contains(c))
        .any(|t| {
            let b = t.as_bytes();
            b.len() >= 2 && b[b.len() - 1] == b'-' && b"CMASG".contains(&b[b.len() - 2]) && {
                let mut i = 0;
                while i + 1 < b.len() && b[i + 1] == b'-' && b"CMASG".contains(&b[i]) {
                    i += 2;
                }
                i == b.len()
            }
        })
}

struct Case {
    config: String,
    commands: Vec<String>,
    rust: String,
}

fn make_case(seed: u64, dir: &Path) -> Case {
    let mut rng = Rng(seed);
    let (config, evals) = loop {
        let mut g = Gen {
            rng: &mut rng,
            layers: Vec::new(),
            layouts: Vec::new(),
        };
        let (c, e) = g.config();
        if !reads_past_end(&c) && !e.iter().any(|e| reads_past_end(e)) {
            break (c, e);
        }
    };

    let path = dir.join(format!("case-{seed}.conf"));
    std::fs::write(&path, &config).unwrap();

    let mut h = RustHarness::default();
    let mut commands = Vec::new();
    let mut run = |h: &mut RustHarness, cmd: String| {
        let t = h.run(&cmd);
        commands.push(cmd);
        t
    };

    run(&mut h, format!("config {}", path.display()));
    run(&mut h, "kbd".into());

    let keys: Vec<u8> = KEYS
        .iter()
        .filter_map(|k| keyd::keys::parse_key_sequence(k.as_bytes()))
        .map(|(c, _)| c)
        .collect();
    let mut pressed: Vec<u8> = Vec::new();
    let mut time: i64 = 1000;
    let mut deadline: Option<i64> = None;
    let mut evals = evals.into_iter();

    for _ in 0..rng.below(60) {
        time += match rng.below(10) {
            0..=2 => 0,
            3..=5 => i64::try_from(rng.below(20)).unwrap(),
            6..=8 => i64::try_from(rng.below(400)).unwrap(),
            _ => i64::try_from(rng.below(3000)).unwrap(),
        };

        // Timeouts due before the next event, as the daemon's event loop delivers them.
        while let Some(d) = deadline.filter(|&d| d <= time) {
            let t = run(&mut h, format!("ev 0 0 {d}"));
            deadline = (t > 0).then_some(d + t);
        }

        if rng.chance(4)
            && let Some(e) = evals.next()
        {
            run(&mut h, format!("eval {e}"));
            continue;
        }

        let (code, down) = if !pressed.is_empty() && rng.chance(50) {
            let i = rng.below(pressed.len());
            (pressed.swap_remove(i), false)
        } else if rng.chance(5) {
            (*rng.pick(&keys), rng.chance(50))
        } else {
            let c = *rng.pick(&keys);
            pressed.push(c);
            (c, true)
        };

        let t = run(&mut h, format!("ev {code} {} {time}", u8::from(down)));
        deadline = (t > 0).then_some(time + t);
    }

    // Let what's pending expire.
    for _ in 0..10 {
        let Some(d) = deadline else { break };
        let t = run(&mut h, format!("ev 0 0 {d}"));
        deadline = (t > 0).then_some(d + t);
    }

    Case {
        config,
        commands,
        rust: h.out,
    }
}

fn harness() -> PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let out = Command::new(root.join("reference/build-harness.sh"))
        .output()
        .expect("run build-harness.sh");
    assert!(
        out.status.success(),
        "build-harness.sh failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    PathBuf::from(String::from_utf8(out.stdout).unwrap().trim())
}

fn run_c(harness: &Path, commands: &[String], empty_conf: &Path) -> Option<String> {
    let mut child = Command::new(harness)
        .env("HARNESS_EMPTY_CONF", empty_conf)
        .env("ASAN_OPTIONS", "detect_leaks=0")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    let mut input = commands.join("\n");
    input.push('\n');
    // Fed from another thread: the harness writes while it reads, and both pipes can fill up.
    let mut stdin = child.stdin.take().unwrap();
    let writer = std::thread::spawn(move || {
        // A harness that died early closes the pipe: its exit status tells.
        let _ = stdin.write_all(input.as_bytes());
    });
    let out = child.wait_with_output().unwrap();
    writer.join().unwrap();

    // keyd's own code crashed, aborted or hit undefined behaviour: nothing to compare with.
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

fn first_difference(a: &str, b: &str) -> String {
    let (la, lb): (Vec<_>, Vec<_>) = (a.lines().collect(), b.lines().collect());
    let i = la
        .iter()
        .zip(&lb)
        .position(|(x, y)| x != y)
        .unwrap_or(la.len().min(lb.len()));
    let from = i.saturating_sub(8);
    format!(
        "first difference at line {}:\n--- keyd\n{}\n--- keyd-rs\n{}",
        i + 1,
        la[from..la.len().min(i + 4)].join("\n"),
        lb[from..lb.len().min(i + 4)].join("\n"),
    )
}

#[test]
fn differential() {
    let cases: u64 = std::env::var("DIFF_CASES").map_or(400, |s| s.parse().unwrap());
    let first: u64 = std::env::var("DIFF_SEED").map_or(1, |s| s.parse().unwrap());
    let harness = harness();
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("differential");
    std::fs::create_dir_all(&dir).unwrap();
    let empty_conf = dir.join("empty.conf");
    std::fs::write(&empty_conf, "[ids]\n*\n").unwrap();

    let next = AtomicUsize::new(0);
    let skipped = AtomicUsize::new(0);
    let failures = std::sync::Mutex::new(Vec::new());
    let threads = std::thread::available_parallelism()
        .map_or(4, std::num::NonZero::get)
        .min(16);

    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed) as u64;
                    if i >= cases {
                        break;
                    }
                    let seed = first + i;
                    let case = make_case(seed, &dir);

                    let Some(c) = run_c(&harness, &case.commands, &empty_conf) else {
                        skipped.fetch_add(1, Ordering::Relaxed);
                        continue;
                    };

                    if c != case.rust {
                        let report = dir.join(format!("failure-{seed}.txt"));
                        std::fs::write(
                            &report,
                            format!(
                                "# config\n{}\n# commands\n{}\n\n# {}",
                                case.config,
                                case.commands.join("\n"),
                                first_difference(&c, &case.rust)
                            ),
                        )
                        .unwrap();
                        failures.lock().unwrap().push((
                            seed,
                            first_difference(&c, &case.rust),
                            report,
                        ));
                    }
                }
            });
        }
    });

    let failures = failures.into_inner().unwrap();
    let skipped = skipped.into_inner();
    let mut msg = String::new();
    for (seed, diff, report) in failures.iter().take(3) {
        let _ = writeln!(msg, "seed {seed} ({}):\n{diff}\n", report.display());
    }
    assert!(
        failures.is_empty(),
        "{} of {cases} cases differ\n{msg}",
        failures.len()
    );
    // A case is skipped when keyd's own code fails: too many means the generator mostly tests nothing.
    assert!(
        skipped * 10 <= usize::try_from(cases).unwrap(),
        "{skipped} of {cases} cases crashed keyd"
    );
}

/// Input events through keyd's `device_read_event()` and keyd-rs's converter, and device names through both
/// `generate_uid()`s.
#[test]
fn device_events_and_ids() {
    use keyd::evdev::{Converter, DeviceEvent, generate_uid};
    use keyd::input::Event;

    let harness = harness();
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("differential");
    std::fs::create_dir_all(&dir).unwrap();
    let empty_conf = dir.join("empty.conf");
    std::fs::write(&empty_conf, "[ids]\n*\n").unwrap();

    let mut rng = Rng(0x00de_b1ce);
    let mut commands = Vec::new();
    let mut rust = String::new();

    let range = |rng: &mut Rng| -> u32 {
        *rng.pick(&[
            0,
            1,
            5,
            255,
            1024,
            4096,
            65535,
            u32::MAX,
            0x8000_0000,
            0x7fff_ffff,
        ])
    };
    let value = |rng: &mut Rng| -> i32 {
        *rng.pick(&[
            0,
            1,
            2,
            3,
            -1,
            255,
            256,
            257,
            -256,
            1024,
            70000,
            i32::MAX,
            i32::MIN,
            -7,
        ])
    };

    for _ in 0..200 {
        let (minx, maxx, miny, maxy) = (
            range(&mut rng),
            range(&mut rng),
            range(&mut rng),
            range(&mut rng),
        );
        commands.push(format!("dev {minx} {maxx} {miny} {maxy}"));
        rust.push_str(".\n");
        let mut conv = Converter::new(minx, maxx, miny, maxy);

        for _ in 0..rng.below(40) {
            let ty = *rng.pick(&[0u16, 0, 1, 1, 1, 2, 2, 2, 3, 3, 4, 17, 20, 31]);
            let code = match rng.below(4) {
                0 => u16::try_from(rng.below(800)).unwrap(),
                1 => *rng.pick(&[
                    0u16, 1, 3, 6, 8, 0x110, 0x116, 0x117, 0x1d0, 0x2ff, 0x246, 0x174,
                ]),
                _ => u16::try_from(rng.below(16)).unwrap(),
            };
            let v = value(&mut rng);
            commands.push(format!("devev {ty} {code} {v}"));

            let line = match conv.convert(Event { ty, code, value: v }) {
                None => "none".to_string(),
                Some(DeviceEvent::Key { code, pressed }) => format!("key {code} {pressed}"),
                Some(DeviceEvent::Led { code, value }) => format!("led {code} {value}"),
                Some(DeviceEvent::MouseMove { x, y }) => format!("move {x} {y}"),
                Some(DeviceEvent::MouseMoveAbs { x, y }) => format!("abs {x} {y}"),
                Some(DeviceEvent::MouseScroll { x, y }) => format!("scroll {x} {y}"),
            };
            let _ = writeln!(rust, "{line}\n.");
        }
    }

    for _ in 0..2000 {
        let num_keys = u32::try_from(rng.next() >> 32).unwrap() >> rng.below(32);
        let (absmask, relmask) = (
            u8::try_from(rng.below(256)).unwrap(),
            u8::try_from(rng.below(256)).unwrap(),
        );
        let name: Vec<u8> = (0..rng.below(100))
            .map(|_| u8::try_from(1 + rng.below(255)).unwrap())
            .collect();
        let hex = name.iter().fold(String::new(), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        });
        let hex = if hex.is_empty() { "00".into() } else { hex };
        commands.push(format!("uid {num_keys} {absmask} {relmask} {hex}"));
        let _ = writeln!(
            rust,
            "uid {}\n.",
            generate_uid(num_keys, absmask, relmask, &name)
        );
    }

    for kind in ["key ", "led ", "move ", "abs ", "scroll ", "none"] {
        assert!(rust.contains(kind), "no {kind:?} event was generated");
    }

    let c = run_c(&harness, &commands, &empty_conf).expect("the harness runs");
    assert!(c == rust, "{}", first_difference(&c, &rust));
}
