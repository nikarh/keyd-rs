//! Runs keyd's own keyboard tests (`tests/upstream/*.t`) exactly as keyd's `test-io` does.

use std::path::Path;

use keyd::config::{Config, LayerType};
use keyd::keyboard::{KeyEvent, Keyboard, LayerChange, Output};
use keyd::keys::{
    KEYCODE_TABLE, KEYD_LEFTALT, KEYD_LEFTCTRL, KEYD_LEFTMETA, KEYD_LEFTSHIFT, key_name,
};
use keyd::strutil::{Strtok, atoi};

#[derive(Default)]
struct Recorder(Vec<(u8, bool)>);

impl Output for Recorder {
    fn send_key(&mut self, code: u8, pressed: bool) {
        self.0.push((code, pressed));
    }
    fn sleep_us(&mut self, _: u64) {}
    fn layer_changed(&mut self, _: LayerChange<'_>) {}
    fn run_command(&mut self, _: &[u8]) {}
}

fn lookup_code(name: &[u8]) -> u8 {
    match name {
        b"control" => KEYD_LEFTCTRL,
        b"shift" => KEYD_LEFTSHIFT,
        b"meta" => KEYD_LEFTMETA,
        b"alt" => KEYD_LEFTALT,
        _ => (0..=255u8)
            .zip(KEYCODE_TABLE.iter())
            .find(|(_, k)| k.name == Some(name))
            .map_or(0, |(c, _)| c),
    }
}

/// test-io's `parse_events`: the input events, then after a blank line the expected output.
fn parse_events(s: &[u8]) -> (Vec<KeyEvent>, Vec<(u8, bool)>) {
    let mut input = Vec::new();
    let mut output = Vec::new();
    let mut in_output = false;
    let mut time = 0i64;

    // Only lines that end with a newline count.
    let mut lines: Vec<&[u8]> = s.split(|&c| c == b'\n').collect();
    lines.pop();

    for line in lines {
        let len = line.len();
        if line.first() == Some(&b'#') {
            continue;
        }
        let line = &line[line.iter().take_while(|&&c| c == b' ').count()..];
        if line.is_empty() {
            in_output = true;
            continue;
        }

        if len >= 2 && line.ends_with(b"ms") {
            time += i64::from(atoi(line));
            continue;
        }

        let mut tok = Strtok::new(line, b" ");
        let (Some(k), Some(v)) = (tok.next(), tok.next()) else {
            panic!("invalid line")
        };
        assert!(v == b"up" || v == b"down", "invalid line");
        let code = lookup_code(k);
        assert_ne!(code, 0, "{} is not a valid key", String::from_utf8_lossy(k));

        if in_output {
            output.push((code, v == b"down"));
        } else {
            input.push(KeyEvent {
                code,
                pressed: v == b"down",
                timestamp: time,
            });
        }
    }

    (input, output)
}

fn show(events: &[(u8, bool)]) -> Vec<String> {
    events
        .iter()
        .map(|&(c, p)| {
            format!(
                "{} {}",
                String::from_utf8_lossy(key_name(c)),
                if p { "down" } else { "up" }
            )
        })
        .collect()
}

#[test]
fn upstream_tests() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/upstream");
    let parsed = Config::parse_file(&dir.join("test.conf"), Path::new(""));
    assert!(parsed.warnings.is_empty(), "{:?}", parsed.warnings);
    let config = parsed.config.expect("test.conf parses");
    assert!(
        config
            .layers()
            .iter()
            .any(|l| l.kind == LayerType::Composite)
    );

    let mut files: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "t"))
        .collect();
    files.sort();
    assert_eq!(files.len(), 94);

    let (mut kbd, warning) = Keyboard::new(config);
    assert!(warning.is_none());

    let mut failures = Vec::new();
    for f in &files {
        let (input, expected) = parse_events(&std::fs::read(f).unwrap());
        let mut out = Recorder::default();
        kbd.process_events(&mut out, &input);

        if out.0 != expected {
            failures.push(format!(
                "{}:\n  expected {:?}\n  got      {:?}",
                f.file_name().unwrap().to_string_lossy(),
                show(&expected),
                show(&out.0)
            ));
        }
    }

    assert!(
        failures.is_empty(),
        "{} failed:\n{}",
        failures.len(),
        failures.join("\n")
    );
}
