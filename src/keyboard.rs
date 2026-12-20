//! keyd's keyboard state machine (`keyboard.c`): from key events in to key events out, through layers, overloads,
//! oneshots, chords, timeouts and macros.
//!
//! This is a line-by-line port of keyd 2.6.0 with the Arch package's fixes, and must stay one: every decision,
//! including the odd ones, is keyd's, and the differential tests compare it with keyd's own code on random
//! configs and inputs. Nothing here allocates or blocks: output goes to an [`Output`], which also receives the
//! pauses of macros, and time comes in with the events.

use std::cell::Cell;

use crate::config::{Chord, Config, Descriptor, Diagnostics, LayerType, MAX_LAYERS};
use crate::keys::{
    KEYD_CHORD_1, KEYD_CHORD_MAX, KEYD_EXTERNAL_MOUSE_BUTTON, KEYD_LEFTALT, KEYD_LEFTCTRL,
    KEYD_LEFTMETA, KEYD_NOOP, KEYD_RIGHTALT, MOD_SHIFT, MODIFIERS,
};
use crate::macros::{MacroEntry, MacroSink};

pub const CACHE_SIZE: usize = 16;
const QUEUE_SIZE: usize = 32;
const MAX_TIMEOUTS: usize = 128;
const NR_ACTIVE_CHORDS: usize = (KEYD_CHORD_MAX - KEYD_CHORD_1 + 1) as usize;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KeyEvent {
    /// 0 for a timeout.
    pub code: u8,
    pub pressed: bool,
    /// Milliseconds on a monotonic clock.
    pub timestamp: i64,
}

/// A layer that became active or inactive.
#[derive(Debug, Clone, Copy)]
pub struct LayerChange<'a> {
    pub name: &'a [u8],
    pub kind: LayerType,
    pub active: bool,
    /// With `layer_indicator` set: whether any layer other than a layout is now active.
    pub indicator: Option<bool>,
}

/// Where a keyboard's output goes.
pub trait Output {
    fn send_key(&mut self, code: u8, pressed: bool);
    /// A pause between the keys of a macro.
    fn sleep_us(&mut self, us: u64);
    fn layer_changed(&mut self, change: LayerChange<'_>);
    /// The shell command of a `command()` action.
    fn run_command(&mut self, cmd: &[u8]);
}

thread_local! {
    /// keyd's layer activation clock: one counter for the whole process (a `static` in keyd), so only relative
    /// order matters, except that a layer activated first ties with a layout set at start (activation time 1).
    static CLOCK: Cell<i64> = const { Cell::new(1) };
}

// The layer masks are u32.
const _: () = assert!(MAX_LAYERS <= 32);

/// The indices of the bits set in `m`, lowest first.
fn bits(mut m: u32) -> impl Iterator<Item = usize> {
    std::iter::from_fn(move || {
        (m != 0).then(|| {
            let i = m.trailing_zeros();
            m &= m - 1;
            i as usize
        })
    })
}

fn get_time() -> i64 {
    CLOCK.with(|c| {
        let t = c.get();
        c.set(t + 1);
        t
    })
}

#[derive(Debug, Clone, Copy, Default)]
struct CacheEntry {
    code: u8,
    d: Descriptor,
    dl: usize,
    layer: usize,
}

#[derive(Debug, Clone, Copy, Default)]
struct ActiveChord {
    active: bool,
    chord: Chord,
    layer: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChordState {
    Resolving,
    Inactive,
    PendingDisambiguation,
    PendingHoldTimeout,
}

#[derive(Debug, Clone, Copy)]
struct ChordCtx {
    queue: [KeyEvent; QUEUE_SIZE],
    queue_sz: usize,
    /// The matching chord: its layer and its index there (keyd keeps a pointer into the config).
    matched: Option<(usize, usize)>,
    match_layer: usize,
    last_code_time: i64,
    state: ChordState,
}

#[derive(Debug, Clone, Copy, Default)]
struct PendingTimeout {
    code: u8,
    dl: usize,
    spontaneous: bool,
    expiration: i64,
    activation_time: i64,
    action1: Descriptor,
    action2: Descriptor,
}

#[derive(Debug, Clone, Copy)]
struct PendingOverload {
    code: u8,
    dl: usize,
    expiration: i64,
    resolve_on_interrupt: bool,
    queue: [KeyEvent; QUEUE_SIZE],
    queue_sz: usize,
    action1: Descriptor,
    action2: Descriptor,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct LayerState {
    pub activation_time: i64,
    pub active: u8,
    pub toggled: bool,
    pub oneshot_depth: u8,
}

/// The experimental mouse-to-scroll mode (`scroll()`, `scrollon()`, ...), driven by the daemon's mouse events.
#[derive(Debug, Clone, Copy, Default)]
pub struct Scroll {
    pub x: i32,
    pub y: i32,
    /// Mouse units per scroll unit (higher is slower).
    pub sensitivity: i32,
    pub active: bool,
}

/// The keys a keyboard has pressed on its output, and the last one it pressed.
#[derive(Debug, Clone)]
struct Keys {
    state: [bool; 256],
    last_pressed_output_code: u8,
}

impl Keys {
    fn send<O: Output>(&mut self, out: &mut O, code: u8, pressed: bool) {
        if code == KEYD_NOOP || code == KEYD_EXTERNAL_MOUSE_BUTTON {
            return;
        }

        if pressed {
            self.last_pressed_output_code = code;
        }

        let s = &mut self.state[usize::from(code)];
        if *s != pressed {
            *s = pressed;
            out.send_key(code, pressed);
        }
    }
}

struct Sink<'a, O> {
    keys: &'a mut Keys,
    out: &'a mut O,
}

impl<O: Output> MacroSink for Sink<'_, O> {
    fn key(&mut self, code: u8, pressed: bool) {
        self.keys.send(self.out, code, pressed);
    }

    fn sleep_us(&mut self, us: u64) {
        self.out.sleep_us(us);
    }
}

/// A keyboard: the state of one config, shared by all the devices it matches.
#[derive(Debug, Clone)]
pub struct Keyboard {
    original: Box<Config>,
    pub config: Box<Config>,

    /// The descriptor each pressed key resolved to, so that its release does the matching thing even after the
    /// layers changed.
    cache: [CacheEntry; CACHE_SIZE],
    keys: Keys,
    last_pressed_code: u8,
    oneshot_latch: bool,
    inhibit_modifier_guard: bool,

    active_macro: Option<u16>,
    active_macro_layer: usize,

    macro_timeout: i64,
    oneshot_timeout: i64,
    macro_repeat_interval: i64,
    overload_start_time: i64,
    last_simple_key_time: i64,

    timeouts: [i64; MAX_TIMEOUTS],
    nr_timeouts: usize,

    active_chords: [ActiveChord; NR_ACTIVE_CHORDS],
    chord: ChordCtx,
    pending_timeout: PendingTimeout,
    pending_overload: PendingOverload,

    layer_state: [LayerState; MAX_LAYERS],
    /// The layers whose `layer_state` is active, and those with a oneshot depth, as bits: kept in step by
    /// `sync_layer`, so that the scans of every event visit only those.
    active_layers: u32,
    oneshot_layers: u32,
    /// From the config (`config_changed`): its composite layers, and the layers with chords.
    composite_layers: u32,
    chord_layers: u32,
    /// A bit for each layer of the config.
    config_layers: u32,
    last_repeatable_action: Descriptor,
    pub scroll: Scroll,
}

impl Keyboard {
    /// A keyboard for `config` (keyd's `new_keyboard`). Logs a warning if the default layout doesn't exist.
    #[must_use]
    pub fn new(config: Config) -> (Self, Option<String>) {
        let original = Box::new(config);
        let mut kbd = Self {
            config: original.clone(),
            original,
            cache: [CacheEntry::default(); CACHE_SIZE],
            keys: Keys {
                state: [false; 256],
                last_pressed_output_code: 0,
            },
            last_pressed_code: 0,
            oneshot_latch: false,
            inhibit_modifier_guard: false,
            active_macro: None,
            active_macro_layer: 0,
            macro_timeout: 0,
            oneshot_timeout: 0,
            macro_repeat_interval: 0,
            overload_start_time: 0,
            last_simple_key_time: 0,
            timeouts: [0; MAX_TIMEOUTS],
            nr_timeouts: 0,
            active_chords: [ActiveChord::default(); NR_ACTIVE_CHORDS],
            chord: ChordCtx {
                queue: [KeyEvent::default(); QUEUE_SIZE],
                queue_sz: 0,
                matched: None,
                match_layer: 0,
                last_code_time: 0,
                state: ChordState::Inactive,
            },
            pending_timeout: PendingTimeout::default(),
            pending_overload: PendingOverload {
                code: 0,
                dl: 0,
                expiration: 0,
                resolve_on_interrupt: false,
                queue: [KeyEvent::default(); QUEUE_SIZE],
                queue_sz: 0,
                action1: Descriptor::Unbound,
                action2: Descriptor::Unbound,
            },
            layer_state: [LayerState::default(); MAX_LAYERS],
            active_layers: 0,
            oneshot_layers: 0,
            composite_layers: 0,
            chord_layers: 0,
            config_layers: 0,
            last_repeatable_action: Descriptor::Unbound,
            scroll: Scroll::default(),
        };

        kbd.config_changed();
        kbd.layer_state[0].active = 1;
        kbd.layer_state[0].activation_time = 0;
        kbd.sync_layer(0);

        let mut warning = None;
        if !kbd.config.default_layout.as_bytes().is_empty() {
            let wanted = kbd.config.default_layout;
            match kbd
                .config
                .layers()
                .iter()
                .position(|l| l.kind == LayerType::Layout && l.name.as_bytes() == wanted.as_bytes())
            {
                Some(i) => {
                    kbd.layer_state[i].active = 1;
                    kbd.layer_state[i].activation_time = 1;
                    kbd.sync_layer(i);
                }
                None => {
                    warning = Some(format!(
                        "\tWARNING: could not find default layout {}.\n",
                        String::from_utf8_lossy(wanted.as_bytes())
                    ));
                }
            }
        }

        (kbd, warning)
    }

    /// Whether layer `i` is active.
    #[must_use]
    pub fn layer_active(&self, i: usize) -> bool {
        self.layer_state.get(i).is_some_and(|s| s.active != 0)
    }

    /// Applies a binding to this keyboard, or `reset` to go back to its config (keyd's `kbd_eval`).
    pub fn eval(&mut self, exp: &[u8], diag: &mut Diagnostics) -> Result<(), String> {
        let r = if exp == b"reset" {
            self.config.clone_from(&self.original);
            Ok(())
        } else {
            self.config.add_entry(exp, diag)
        };
        self.config_changed();
        r
    }

    /// The masks that come from the config.
    fn config_changed(&mut self) {
        self.config_layers = match self.config.layers().len() {
            n if n >= 32 => u32::MAX,
            n => (1 << n) - 1,
        };
        self.composite_layers = 0;
        self.chord_layers = 0;
        for (i, l) in self.config.layers().iter().enumerate() {
            if l.kind == LayerType::Composite {
                self.composite_layers |= 1 << i;
            }
            if l.nr_chords != 0 {
                self.chord_layers |= 1 << i;
            }
        }
    }

    /// Brings `active_layers` and `oneshot_layers` in step with `layer_state[i]`, after a change to it.
    fn sync_layer(&mut self, i: usize) {
        let bit = 1u32 << i;
        let s = &self.layer_state[i];
        self.active_layers = if s.active != 0 {
            self.active_layers | bit
        } else {
            self.active_layers & !bit
        };
        self.oneshot_layers = if s.oneshot_depth != 0 {
            self.oneshot_layers | bit
        } else {
            self.oneshot_layers & !bit
        };
    }

    /// The bits of the layers of the config.
    #[inline]
    fn layer_bits(&self) -> u32 {
        self.config_layers
    }

    fn descriptor(&self, idx: u16) -> Descriptor {
        // An index can outlive a `bind` that a `reset` undid: keyd then reads a cleared slot.
        self.config
            .descriptors
            .get(usize::from(idx))
            .copied()
            .unwrap_or_default()
    }

    fn cache_set(&mut self, code: u8, ent: Option<CacheEntry>) -> bool {
        let mut slot = None;

        for (i, c) in self.cache.iter().enumerate() {
            if c.code == code {
                slot = Some(i);
                break;
            } else if c.code == 0 {
                slot = Some(i);
            }
        }

        let Some(slot) = slot else {
            return false;
        };

        let c = &mut self.cache[slot];
        match ent {
            None => c.code = 0,
            Some(ent) => {
                *c = ent;
                c.code = code;
            }
        }

        true
    }

    fn cache_get(&mut self, code: u8) -> Option<&mut CacheEntry> {
        self.cache.iter_mut().find(|c| c.code == code)
    }

    fn reset_keystate<O: Output>(&mut self, out: &mut O) {
        for (code, s) in (0..=255u8).zip(self.keys.state.iter_mut()) {
            if *s {
                out.send_key(code, false);
                *s = false;
            }
        }
    }

    fn send_key<O: Output>(&mut self, out: &mut O, code: u8, pressed: bool) {
        self.keys.send(out, code, pressed);
    }

    /// Releases a modifier. Meta and alt alone mean something to some programs (the GNOME overview, the Firefox
    /// menu), so a tap of one is broken up with a control press.
    fn clear_mod<O: Output>(&mut self, out: &mut O, code: u8) {
        let guard = self.keys.last_pressed_output_code == code
            && (code == KEYD_LEFTMETA || code == KEYD_LEFTALT || code == KEYD_RIGHTALT)
            && !self.inhibit_modifier_guard
            && self.config.disable_modifier_guard == 0;

        if guard && !self.keys.state[usize::from(KEYD_LEFTCTRL)] {
            self.send_key(out, KEYD_LEFTCTRL, true);
            self.send_key(out, code, false);
            self.send_key(out, KEYD_LEFTCTRL, false);
        } else {
            self.send_key(out, code, false);
        }
    }

    fn set_mods<O: Output>(&mut self, out: &mut O, mods: u8) {
        for m in MODIFIERS {
            let pressed = self.keys.state[usize::from(m.key)];
            if m.mask & mods != 0 {
                if !pressed {
                    self.send_key(out, m.key, true);
                }
            } else if pressed {
                self.clear_mod(out, m.key);
            }
        }
    }

    /// Presses the modifiers of the active layers (except `excluded` and, for a composite, its constituents) and
    /// `mods`, and releases the others. Returns the resulting modifiers.
    fn update_mods<O: Output>(&mut self, out: &mut O, excluded: Option<usize>, mut mods: u8) -> u8 {
        let excluded_layer = excluded.and_then(|i| self.config.layers.get(i));

        for i in bits(self.active_layers & self.layer_bits()) {
            let layer = &self.config.layers[i];
            let is_excluded = excluded_layer.is_some_and(|ex| {
                excluded == Some(i)
                    || (ex.kind == LayerType::Composite
                        && ex.constituents().iter().any(|&c| usize::from(c) == i))
            });

            if !is_excluded {
                mods |= layer.mods;
            }
        }

        self.set_mods(out, mods);
        mods
    }

    fn execute_macro<O: Output>(&mut self, out: &mut O, dl: usize, idx: u16) -> i64 {
        let m = self.config.macros.get(usize::from(idx));
        let single = match m.map(|m| &m.entries[..]) {
            Some(&[MacroEntry::KeySequence { code, mods }]) => Some((code, mods)),
            _ => None,
        };

        let mut time = 0;

        // Minimize redundant modifier strokes for simple key sequences.
        if let Some((code, mods)) = single {
            self.update_mods(out, Some(dl), mods);
            self.send_key(out, code, true);
            self.send_key(out, code, false);
        } else {
            self.update_mods(out, Some(dl), 0);
            // keyd sleeps (2^32 - n) µs for a negative value, freezing for over an hour: take it as 0.
            let timeout = u64::try_from(self.config.macro_sequence_timeout).unwrap_or(0);
            let Self { config, keys, .. } = self;
            if let Some(m) = config.macros.get(usize::from(idx)) {
                time = m.execute(&mut Sink { keys, out }, timeout);
            }
        }

        self.update_mods(out, None, 0);
        time
    }

    fn lookup_descriptor(&self, code: u8) -> (Descriptor, usize) {
        if (KEYD_CHORD_1..=KEYD_CHORD_MAX).contains(&code) {
            let ac = &self.active_chords[usize::from(code - KEYD_CHORD_1)];
            return (ac.chord.d, ac.layer);
        }

        let mut d = Descriptor::Unbound;
        let mut dl = 0;
        let mut maxts = 0;

        for i in bits(self.active_layers & self.layer_bits()) {
            let state = &self.layer_state[i];
            let k = self.config.layers[i].keymap[usize::from(code)];

            if k != Descriptor::Unbound && state.activation_time >= maxts {
                maxts = state.activation_time;
                d = k;
                dl = i;
            }
        }

        // Composite layers whose constituents are all active take precedence.
        let mut max = 0;
        for i in bits(self.composite_layers & self.layer_bits()) {
            let layer = &self.config.layers[i];
            let matches = layer
                .constituents()
                .iter()
                .all(|&c| self.layer_active(usize::from(c)));
            let k = layer.keymap[usize::from(code)];

            if matches && k != Descriptor::Unbound && layer.nr_constituents > max {
                d = k;
                dl = i;
                max = layer.nr_constituents;
            }
        }

        if d == Descriptor::Unbound {
            return (Descriptor::KeySequence { code, mods: 0 }, 0);
        }

        (d, dl)
    }

    fn layer_change<O: Output>(&self, out: &mut O, idx: usize, active: bool) {
        let layer = &self.config.layers[idx];
        let indicator = (self.config.layer_indicator != 0).then(|| {
            self.config
                .layers()
                .iter()
                .enumerate()
                .skip(1)
                .any(|(i, l)| l.kind != LayerType::Layout && self.layer_state[i].active != 0)
        });

        out.layer_changed(LayerChange {
            name: layer.name.as_bytes(),
            kind: layer.kind,
            active,
            indicator,
        });
    }

    fn deactivate_layer<O: Output>(&mut self, out: &mut O, idx: usize) {
        // keyd asserts the layer is active.
        let state = &mut self.layer_state[idx];
        state.active = state.active.saturating_sub(1);
        self.sync_layer(idx);
        self.layer_change(out, idx, false);
    }

    /// Every activation must be paired with a deactivation.
    fn activate_layer<O: Output>(&mut self, out: &mut O, code: u8, idx: usize) {
        let state = &mut self.layer_state[idx];
        state.activation_time = get_time();
        state.active = state.active.wrapping_add(1);
        self.sync_layer(idx);

        if let Some(ce) = self.cache_get(code) {
            ce.layer = idx;
        }

        self.layer_change(out, idx, true);
    }

    fn chord_event_match(chord: &Chord, events: &[KeyEvent]) -> u8 {
        let mut n = 0;
        let mut npressed = 0;

        for ev in events.iter().filter(|e| e.pressed) {
            npressed += 1;
            if !chord.keys().contains(&ev.code) {
                return 0;
            }
            n += 1;
        }

        match npressed {
            0 => 0,
            _ if n == chord.sz => 2,
            _ => 1,
        }
    }

    fn enqueue_chord_event(&mut self, code: u8, pressed: bool, time: i64) {
        if code == 0 {
            return;
        }

        if let Some(slot) = self.chord.queue.get_mut(self.chord.queue_sz) {
            *slot = KeyEvent {
                code,
                pressed,
                timestamp: time,
            };
            self.chord.queue_sz += 1;
        }
    }

    /// 0: no match, 1: a partial match, 2: an unambiguous match, 3: an ambiguous one. On a full match the chord
    /// is stored in `self.chord.matched`, which otherwise keeps its previous value, as in keyd.
    fn check_chord_match(&mut self) -> u8 {
        let mut full_match = false;
        let mut partial_match = false;
        let mut maxts = -1;
        let events = self
            .chord
            .queue
            .get(..self.chord.queue_sz)
            .unwrap_or_default();

        for idx in bits(self.active_layers & self.chord_layers & self.layer_bits()) {
            let state = &self.layer_state[idx];
            let layer = &self.config.layers[idx];
            for (i, chord) in layer.chords().iter().enumerate() {
                let ret = Self::chord_event_match(chord, events);

                if ret == 2 && maxts <= state.activation_time {
                    self.chord.match_layer = idx;
                    self.chord.matched = Some((idx, i));
                    full_match = true;
                    maxts = state.activation_time;
                } else if ret == 1 {
                    partial_match = true;
                }
            }
        }

        match (full_match, partial_match) {
            (true, true) => 3,
            (true, false) => 2,
            (false, true) => 1,
            (false, false) => 0,
        }
    }

    fn run_command<O: Output>(&self, out: &mut O, idx: u16) {
        if let Some(cmd) = self.config.commands.get(usize::from(idx)) {
            out.run_command(&cmd.cmd);
        }
    }

    fn clear_oneshot<O: Output>(&mut self, out: &mut O) {
        for i in bits(self.oneshot_layers & self.layer_bits()) {
            while self.layer_state[i].oneshot_depth != 0 {
                self.deactivate_layer(out, i);
                self.layer_state[i].oneshot_depth -= 1;
            }
            self.sync_layer(i);
        }

        self.oneshot_latch = false;
        self.oneshot_timeout = 0;
    }

    fn clear<O: Output>(&mut self, out: &mut O) {
        self.clear_oneshot(out);

        for i in 1..self.config.nr_layers {
            if self.config.layers[i].kind != LayerType::Layout && self.layer_state[i].toggled {
                self.layer_state[i].toggled = false;
                self.deactivate_layer(out, i);
            }
        }

        self.active_macro = None;
        self.reset_keystate(out);
    }

    fn setlayout<O: Output>(&mut self, out: &mut O, idx: usize) {
        self.clear(out);

        // Only one layout may be active at a time, besides main.
        for i in 1..self.config.nr_layers {
            if self.config.layers[i].kind == LayerType::Layout {
                self.layer_state[i].active = 0;
                self.sync_layer(i);
            }
        }

        // Setting the layout to main clears the other layouts.
        if idx != 0 {
            self.layer_state[idx].activation_time = 1;
            self.layer_state[idx].active = 1;
            self.sync_layer(idx);
        }

        self.layer_change(out, idx, true);
    }

    /// The deadlines the state is waiting for. Anything else in `timeouts` only wakes the keyboard for nothing.
    fn live_deadlines(&self) -> [Option<i64>; 5] {
        let c = &self.config;
        [
            (self.pending_overload.code != 0).then_some(self.pending_overload.expiration),
            (self.pending_timeout.code != 0).then_some(self.pending_timeout.expiration),
            (self.oneshot_timeout != 0).then_some(self.oneshot_timeout),
            self.active_macro.map(|_| self.macro_timeout),
            match self.chord.state {
                ChordState::PendingDisambiguation => {
                    Some(self.chord.last_code_time + c.chord_interkey_timeout)
                }
                ChordState::PendingHoldTimeout => {
                    Some(self.chord.last_code_time + c.chord_hold_timeout)
                }
                ChordState::Inactive | ChordState::Resolving => None,
            },
        ]
    }

    fn schedule_timeout(&mut self, timeout: i64) {
        if self.nr_timeouts >= MAX_TIMEOUTS {
            // keyd aborts. A full table holds stale deadlines: keep only those the state still waits for.
            let live = self.live_deadlines();
            self.nr_timeouts = 0;
            for t in live.into_iter().flatten() {
                self.timeouts[self.nr_timeouts] = t;
                self.nr_timeouts += 1;
            }
        }

        self.timeouts[self.nr_timeouts] = timeout;
        self.nr_timeouts += 1;
    }

    fn calculate_main_loop_timeout(&mut self, time: i64) -> i64 {
        let mut timeout = 0;
        let mut n = 0;

        for i in 0..self.nr_timeouts {
            let t = self.timeouts[i];
            if t > time {
                if timeout == 0 || t < timeout {
                    timeout = t;
                }
                self.timeouts[n] = t;
                n += 1;
            }
        }

        self.nr_timeouts = n;
        if timeout != 0 { timeout - time } else { 0 }
    }

    #[allow(clippy::too_many_lines)]
    fn process_descriptor<O: Output>(
        &mut self,
        out: &mut O,
        code: u8,
        d: Descriptor,
        dl: usize,
        pressed: bool,
        time: i64,
    ) {
        if pressed {
            match d {
                Descriptor::LayerM { macro_, .. }
                | Descriptor::OneShotM { macro_, .. }
                | Descriptor::ToggleM { macro_, .. } => {
                    self.execute_macro(out, dl, macro_);
                }
                _ => {}
            }
        }

        match d {
            Descriptor::Unbound => {}
            Descriptor::KeySequence {
                code: new_code,
                mods,
            } => {
                if pressed {
                    // Lets variants of the same key follow each other, as [ and {.
                    if self.keys.state[usize::from(new_code)] {
                        self.send_key(out, new_code, false);
                    }

                    let active_mods = self.update_mods(out, Some(dl), mods);
                    self.last_repeatable_action = Descriptor::KeySequence {
                        code: new_code,
                        mods: active_mods,
                    };

                    self.send_key(out, new_code, true);
                    self.clear_oneshot(out);
                } else {
                    self.send_key(out, new_code, false);
                    self.update_mods(out, None, 0);
                }

                if mods == 0 || mods == MOD_SHIFT {
                    self.last_simple_key_time = time;
                }
            }
            Descriptor::Scroll { sensitivity } => {
                self.scroll.sensitivity = i32::from(sensitivity);
                self.scroll.active = pressed;
            }
            Descriptor::ScrollOn { sensitivity } => {
                self.scroll.sensitivity = i32::from(sensitivity);
                self.scroll.active = true;
            }
            Descriptor::ScrollOff => {
                if pressed {
                    self.scroll.active = false;
                }
            }
            Descriptor::ScrollToggle { sensitivity } => {
                self.scroll.sensitivity = i32::from(sensitivity);
                if pressed {
                    self.scroll.active = !self.scroll.active;
                }
            }
            Descriptor::OverloadIdleTimeout {
                desc1,
                desc2,
                timeout,
            } => {
                if pressed {
                    let action = if time - self.last_simple_key_time >= i64::from(timeout) {
                        self.descriptor(desc2)
                    } else {
                        self.descriptor(desc1)
                    };

                    self.process_descriptor(out, code, action, dl, true, time);
                    if let Some(c) = self.cache.iter_mut().find(|c| c.code == code) {
                        c.d = action;
                    }
                }
            }
            Descriptor::OverloadTimeoutTap {
                layer,
                desc,
                timeout,
            }
            | Descriptor::OverloadTimeout {
                layer,
                desc,
                timeout,
            } => {
                if pressed {
                    let action = self.descriptor(desc);
                    let po = &mut self.pending_overload;
                    po.code = code;
                    po.resolve_on_interrupt = matches!(d, Descriptor::OverloadTimeoutTap { .. });
                    po.dl = dl;
                    po.action1 = action;
                    po.action2 = Descriptor::Layer { layer };
                    po.expiration = time + i64::from(timeout);
                    let expiration = po.expiration;
                    self.schedule_timeout(expiration);
                }
            }
            Descriptor::Layout { layer } => {
                if pressed {
                    self.setlayout(out, usize::from(layer));
                }
            }
            Descriptor::LayerM { layer, .. } | Descriptor::Layer { layer } => {
                let idx = usize::from(layer);
                if pressed {
                    self.activate_layer(out, code, idx);
                } else {
                    self.deactivate_layer(out, idx);
                }

                if self.last_pressed_code == code {
                    self.inhibit_modifier_guard = true;
                    self.update_mods(out, None, 0);
                    self.inhibit_modifier_guard = false;
                } else {
                    self.update_mods(out, None, 0);
                }
            }
            Descriptor::ClearM { macro_ } => {
                if pressed {
                    self.clear(out);
                    self.execute_macro(out, dl, macro_);
                }
            }
            Descriptor::Repeat => {
                if pressed {
                    let action = self.last_repeatable_action;
                    self.process_descriptor(out, code, action, dl, true, time);

                    let action = self.last_repeatable_action;
                    for c in &mut self.cache {
                        if c.code == code {
                            c.d = action;
                        }
                    }
                }
            }
            Descriptor::Clear => {
                if pressed {
                    self.clear(out);
                }
            }
            Descriptor::Overload { layer, desc } => {
                let idx = usize::from(layer);
                let action = self.descriptor(desc);

                if pressed {
                    self.overload_start_time = time;
                    self.activate_layer(out, code, idx);
                    self.update_mods(out, None, 0);
                } else {
                    self.deactivate_layer(out, idx);
                    self.update_mods(out, None, 0);

                    let tap = self.config.overload_tap_timeout;
                    if self.last_pressed_code == code
                        && (tap == 0 || time - self.overload_start_time < tap)
                    {
                        if let Descriptor::Macro { macro_ } = action {
                            // A macro's release relies on the event logic: it can't be synthesized.
                            self.execute_macro(out, dl, macro_);
                        } else {
                            self.process_descriptor(out, code, action, dl, true, time);
                            self.process_descriptor(out, code, action, dl, false, time);
                        }
                    }
                }
            }
            Descriptor::OneShotM { layer, .. }
            | Descriptor::OneShotK { layer, .. }
            | Descriptor::OneShot { layer } => {
                let idx = usize::from(layer);
                let key = match d {
                    Descriptor::OneShotK { desc, .. } => Some(self.descriptor(desc)),
                    _ => None,
                };

                if pressed {
                    if let Some(k) = key {
                        self.process_descriptor(out, code, k, dl, true, time);
                    }

                    self.activate_layer(out, code, idx);
                    self.update_mods(out, Some(dl), 0);
                    self.oneshot_latch = true;
                } else {
                    if let Some(k) = key {
                        self.process_descriptor(out, code, k, dl, false, time);
                    }

                    if self.oneshot_latch {
                        self.layer_state[idx].oneshot_depth =
                            self.layer_state[idx].oneshot_depth.wrapping_add(1);
                        self.sync_layer(idx);
                        if self.config.oneshot_timeout != 0 {
                            self.oneshot_timeout = time + self.config.oneshot_timeout;
                            self.schedule_timeout(self.oneshot_timeout);
                        }
                    } else {
                        self.deactivate_layer(out, idx);
                        self.update_mods(out, None, 0);
                    }
                }
            }
            Descriptor::Macro2 { macro_, .. } | Descriptor::Macro { macro_ } => {
                if pressed {
                    let timeout = if let Descriptor::Macro2 {
                        timeout, repeat, ..
                    } = d
                    {
                        self.macro_repeat_interval = i64::from(repeat);
                        i64::from(timeout)
                    } else {
                        self.macro_repeat_interval = self.config.macro_repeat_timeout;
                        self.config.macro_timeout
                    };

                    self.clear_oneshot(out);

                    let execution_time = self.execute_macro(out, dl, macro_);
                    self.active_macro = Some(macro_);
                    self.active_macro_layer = dl;

                    self.macro_timeout = execution_time + time + timeout;
                    self.schedule_timeout(self.macro_timeout);

                    self.last_repeatable_action = d;
                }
            }
            Descriptor::ToggleM { layer, .. } | Descriptor::Toggle { layer } => {
                let idx = usize::from(layer);
                if pressed {
                    self.layer_state[idx].toggled = !self.layer_state[idx].toggled;

                    if self.layer_state[idx].toggled {
                        self.activate_layer(out, code, idx);
                    } else {
                        self.deactivate_layer(out, idx);
                    }

                    self.update_mods(out, None, 0);
                    self.clear_oneshot(out);
                }
            }
            Descriptor::Timeout {
                desc1,
                timeout,
                desc2,
            } => {
                if pressed {
                    let action1 = self.descriptor(desc1);
                    let action2 = self.descriptor(desc2);
                    let pt = &mut self.pending_timeout;
                    pt.code = code;
                    pt.dl = dl;
                    pt.action1 = action1;
                    pt.expiration = time + i64::from(timeout);
                    pt.action2 = action2;
                    pt.activation_time = time;
                    pt.spontaneous = false;
                    let expiration = pt.expiration;
                    self.schedule_timeout(expiration);
                } else if time == self.pending_timeout.activation_time {
                    self.pending_timeout.spontaneous = true;
                }
            }
            Descriptor::Command { idx } => {
                if pressed {
                    self.run_command(out, idx);
                    self.clear_oneshot(out);
                    self.update_mods(out, None, 0);
                }
            }
            Descriptor::Swap { layer } | Descriptor::SwapM { layer, .. } => {
                let idx = usize::from(layer);
                let macro_ = match d {
                    Descriptor::SwapM { macro_, .. } => Some(macro_),
                    _ => None,
                };

                if pressed {
                    if self.layer_state[dl].toggled {
                        self.deactivate_layer(out, dl);
                        self.layer_state[dl].toggled = false;

                        self.activate_layer(out, 0, idx);
                        self.layer_state[idx].toggled = true;
                        self.update_mods(out, None, 0);
                    } else if self.layer_state[dl].oneshot_depth != 0 {
                        self.deactivate_layer(out, dl);
                        self.layer_state[dl].oneshot_depth -= 1;
                        self.sync_layer(dl);

                        self.activate_layer(out, 0, idx);
                        self.layer_state[idx].oneshot_depth =
                            self.layer_state[idx].oneshot_depth.wrapping_add(1);
                        self.sync_layer(idx);
                        self.update_mods(out, None, 0);
                    } else {
                        let layers = &self.config.layers;
                        let ce = self.cache.iter().position(|c| {
                            c.code != 0
                                && c.layer == dl
                                && layers
                                    .get(c.layer)
                                    .is_some_and(|l| l.kind == LayerType::Normal)
                                && c.layer != 0
                        });

                        if let Some(i) = ce {
                            self.cache[i].d = Descriptor::Layer { layer };
                            let ce_code = self.cache[i].code;

                            self.deactivate_layer(out, dl);
                            self.activate_layer(out, ce_code, idx);
                            self.update_mods(out, None, 0);
                        }
                    }

                    if let Some(m) = macro_ {
                        self.execute_macro(out, dl, m);
                    }
                } else if let Some(m) = macro_
                    && let Some([MacroEntry::KeySequence { code, .. }]) = self
                        .config
                        .macros
                        .get(usize::from(m))
                        .map(|m| &m.entries[..])
                {
                    let code = *code;
                    self.send_key(out, code, false);
                    self.update_mods(out, None, 0);
                }
            }
        }

        if pressed {
            self.last_pressed_code = code;
        }
    }

    fn resolve_chord<O: Output>(&mut self, out: &mut O) -> bool {
        let mut queue_offset = 0;
        self.chord.state = ChordState::Resolving;

        if let Some((layer, idx)) = self.chord.matched {
            let chord = self
                .config
                .layers
                .get(layer)
                .and_then(|l| l.chords.get(idx))
                .copied()
                .unwrap_or_default();
            let mut code = 0;

            for (i, ac) in self.active_chords.iter_mut().enumerate() {
                if !ac.active {
                    ac.active = true;
                    ac.chord = chord;
                    ac.layer = self.chord.match_layer;
                    code = KEYD_CHORD_1 + u8::try_from(i).unwrap_or(0);
                    break;
                }
            }

            // All chord slots busy: replay the keys unchorded.
            if code != 0 {
                queue_offset = chord.sz;
                self.process_event(out, code, true, self.chord.last_code_time);
            }
        }

        let queue = self.chord.queue;
        let events = queue
            .get(queue_offset.min(self.chord.queue_sz)..self.chord.queue_sz)
            .unwrap_or_default();
        self.process_events(out, events);
        self.chord.state = ChordState::Inactive;
        true
    }

    fn abort_chord<O: Output>(&mut self, out: &mut O) -> bool {
        self.chord.matched = None;
        self.resolve_chord(out)
    }

    /// The match states after a key joined the chord queue: wait for more keys, for the hold timeout, or resolve.
    fn chord_matched<O: Output>(&mut self, out: &mut O, time: i64, matched: u8) -> bool {
        let interkey_timeout = self.config.chord_interkey_timeout;
        let hold_timeout = self.config.chord_hold_timeout;

        match matched {
            1 | 3 => {
                self.chord.state = ChordState::PendingDisambiguation;
                self.chord.last_code_time = time;
                self.schedule_timeout(time + interkey_timeout);
                true
            }
            _ => {
                self.chord.last_code_time = time;

                if hold_timeout != 0 {
                    self.chord.state = ChordState::PendingHoldTimeout;
                    self.schedule_timeout(time + hold_timeout);
                    true
                } else {
                    self.resolve_chord(out)
                }
            }
        }
    }

    fn handle_chord<O: Output>(&mut self, out: &mut O, code: u8, pressed: bool, time: i64) -> bool {
        let interkey_timeout = self.config.chord_interkey_timeout;
        let hold_timeout = self.config.chord_hold_timeout;

        if code != 0 && !pressed {
            for i in 0..NR_ACTIVE_CHORDS {
                let ac = &mut self.active_chords[i];
                let chord_code = KEYD_CHORD_1 + u8::try_from(i).unwrap_or(0);

                if ac.active {
                    let mut nremaining = 0;
                    let mut found = false;

                    let sz = ac.chord.sz.min(ac.chord.keys.len());
                    for k in &mut ac.chord.keys[..sz] {
                        if *k == code {
                            *k = 0;
                            found = true;
                        }
                        if *k != 0 {
                            nremaining += 1;
                        }
                    }

                    if found {
                        if nremaining == 0 {
                            ac.active = false;
                            self.process_event(out, chord_code, false, time);
                        }
                        return true;
                    }
                }
            }
        }

        match self.chord.state {
            ChordState::Resolving => false,
            ChordState::Inactive => {
                self.chord.queue_sz = 0;
                self.chord.matched = None;

                self.enqueue_chord_event(code, pressed, time);
                match self.check_chord_match() {
                    0 => false,
                    m => self.chord_matched(out, time, m),
                }
            }
            ChordState::PendingDisambiguation => {
                if code == 0 {
                    if time - self.chord.last_code_time >= interkey_timeout {
                        if self.chord.matched.is_some() {
                            let timeleft = hold_timeout - interkey_timeout;
                            if timeleft > 0 {
                                self.schedule_timeout(time + timeleft);
                                self.chord.state = ChordState::PendingHoldTimeout;
                            } else {
                                return self.resolve_chord(out);
                            }
                        } else {
                            return self.abort_chord(out);
                        }
                        return true;
                    }
                    return false;
                }

                if self.chord.queue_sz == QUEUE_SIZE {
                    self.abort_chord(out);
                    return false;
                }

                self.enqueue_chord_event(code, pressed, time);

                if !pressed {
                    return self.abort_chord(out);
                }

                match self.check_chord_match() {
                    0 => self.abort_chord(out),
                    m => self.chord_matched(out, time, m),
                }
            }
            ChordState::PendingHoldTimeout => {
                if code == 0 {
                    if time - self.chord.last_code_time >= hold_timeout {
                        return self.resolve_chord(out);
                    }
                    return false;
                }

                if self.chord.queue_sz == QUEUE_SIZE {
                    self.resolve_chord(out);
                    return false;
                }

                self.enqueue_chord_event(code, pressed, time);

                if !pressed
                    && let Some((layer, idx)) = self.chord.matched
                    && let Some(chord) = self
                        .config
                        .layers
                        .get(layer)
                        .and_then(|l| l.chords.get(idx))
                    && chord.keys().contains(&code)
                {
                    return self.abort_chord(out);
                }

                true
            }
        }
    }

    fn handle_pending_timeout<O: Output>(
        &mut self,
        out: &mut O,
        event_code: u8,
        pressed: bool,
        time: i64,
    ) {
        let pt = self.pending_timeout;

        if pt.code == 0 || (!pressed && pt.code == event_code && time == pt.activation_time) {
            return;
        }

        if pt.spontaneous {
            if time >= pt.expiration || event_code != 0 {
                let action = if time >= pt.expiration {
                    pt.action2
                } else {
                    pt.action1
                };
                self.pending_timeout.code = 0;

                self.process_descriptor(out, pt.code, action, pt.dl, true, time);
                self.process_descriptor(out, pt.code, action, pt.dl, false, time);
            }
        } else if time >= pt.expiration || (event_code != 0 && (pressed || event_code == pt.code)) {
            let action = if time >= pt.expiration {
                pt.action2
            } else {
                pt.action1
            };
            self.pending_timeout.code = 0;

            self.cache_set(
                pt.code,
                Some(CacheEntry {
                    code: pt.code,
                    d: action,
                    dl: pt.dl,
                    layer: 0,
                }),
            );
            self.process_descriptor(out, pt.code, action, pt.dl, true, time);
        }
    }

    fn handle_pending_overload<O: Output>(
        &mut self,
        out: &mut O,
        code: u8,
        pressed: bool,
        time: i64,
    ) -> bool {
        let po = &mut self.pending_overload;
        let mut full = false;

        if po.code == 0 {
            return false;
        }

        if code != 0 {
            if !pressed {
                let queued = po.queue.get(..po.queue_sz).unwrap_or_default();
                // Key ups of keys struck before the pending key go through.
                if !queued.iter().any(|e| e.code == code) && code != po.code {
                    return false;
                }
            }

            if let Some(slot) = po.queue.get_mut(po.queue_sz) {
                *slot = KeyEvent {
                    code,
                    pressed,
                    timestamp: time,
                };
                po.queue_sz += 1;
            }
            full = po.queue_sz == QUEUE_SIZE;
        }

        // A full queue resolves the key as held, like an expired timeout.
        let action = if full || time >= po.expiration {
            po.action2
        } else if code == po.code {
            po.action1
        } else if po.resolve_on_interrupt && !pressed {
            po.action2
        } else {
            Descriptor::Unbound
        };

        if action != Descriptor::Unbound {
            // A copy of the queue, for the pending keys the flushed events may start.
            let queue = po.queue;
            let queue_sz = po.queue_sz;
            let pcode = po.code;
            let dl = po.dl;

            po.code = 0;
            po.queue_sz = 0;

            self.cache_set(
                pcode,
                Some(CacheEntry {
                    code: 0,
                    d: action,
                    dl,
                    layer: 0,
                }),
            );
            self.process_descriptor(out, pcode, action, dl, true, time);

            self.process_events(out, queue.get(..queue_sz).unwrap_or_default());
        }

        true
    }

    /// Processes one event (a code of 0 is a timeout). Returns the time in milliseconds before which the keyboard
    /// wants to be called again (with a timeout if nothing else happens), or 0 for none.
    fn process_event<O: Output>(&mut self, out: &mut O, code: u8, pressed: bool, time: i64) -> i64 {
        'exit: {
            if self.handle_chord(out, code, pressed, time) {
                break 'exit;
            }

            self.handle_pending_timeout(out, code, pressed, time);

            if self.handle_pending_overload(out, code, pressed, time) {
                break 'exit;
            }

            if self.oneshot_timeout != 0 && time >= self.oneshot_timeout {
                self.clear_oneshot(out);
                self.update_mods(out, None, 0);
            }

            if let Some(m) = self.active_macro {
                if code != 0 {
                    self.active_macro = None;
                    self.update_mods(out, None, 0);
                } else if time >= self.macro_timeout {
                    let execution_time = self.execute_macro(out, self.active_macro_layer, m);
                    self.macro_timeout = execution_time + time + self.macro_repeat_interval;
                    self.schedule_timeout(self.macro_timeout);
                }
            }

            if code != 0 {
                let (d, dl) = if pressed {
                    // One scan for both: an entry for this code guards against successive presses of it (odd
                    // hardware, or devices that share a config); else the slot cache_set would take, the last
                    // free one.
                    let mut free = None;
                    for (i, c) in self.cache.iter().enumerate() {
                        if c.code == code {
                            break 'exit;
                        } else if c.code == 0 {
                            free = Some(i);
                        }
                    }

                    let (d, dl) = self.lookup_descriptor(code);
                    let Some(slot) = free else {
                        break 'exit;
                    };
                    self.cache[slot] = CacheEntry {
                        code,
                        d,
                        dl,
                        layer: 0,
                    };
                    (d, dl)
                } else {
                    let Some(ce) = self.cache.iter_mut().find(|c| c.code == code) else {
                        break 'exit;
                    };
                    ce.code = 0;
                    (ce.d, ce.dl)
                };

                self.process_descriptor(out, code, d, dl, pressed, time);
            }
        }

        self.calculate_main_loop_timeout(time)
    }

    /// Processes events in order, with the timeouts that fall between them (keyd's `kbd_process_events`). Returns
    /// the time in milliseconds after the last event before which the keyboard wants a timeout, or 0 for none.
    pub fn process_events<O: Output>(&mut self, out: &mut O, events: &[KeyEvent]) -> i64 {
        let mut i = 0;
        let mut timeout = 0;
        let mut timeout_ts = 0;

        while let Some(ev) = events.get(i) {
            if timeout > 0 && timeout_ts <= ev.timestamp {
                timeout = self.process_event(out, 0, false, timeout_ts);
                timeout_ts += timeout;
            } else {
                timeout = self.process_event(out, ev.code, ev.pressed, ev.timestamp);
                timeout_ts = ev.timestamp + timeout;
                i += 1;
            }
        }

        timeout
    }

    /// Processes one event: a key, or a timeout with a code of 0.
    pub fn process<O: Output>(&mut self, out: &mut O, code: u8, pressed: bool, time: i64) -> i64 {
        self.process_events(
            out,
            &[KeyEvent {
                code,
                pressed,
                timestamp: time,
            }],
        )
    }
}
