//! Decodes arbitrary bytes as a unit spec and renders the unit the root
//! helper would write (ADR 0010). Whatever decodes must render to a unit
//! whose lines are all the helper's own: the spec cannot add a line or a
//! directive, and `ExecStart=` reads back, word by word, as the program
//! and arguments that were asked for.

#![no_main]

use libfuzzer_sys::fuzz_target;
use rakitra_helper::fuzzing::{program_path, render_unit};
use rakitra_ipc::helper::UnitSpec;

/// Reads `ExecStart=`'s value as systemd does after expansion: words in
/// double quotes, one space apart, `\\` and `\"` escaped, `%%` and `$$`
/// doubled.
fn read_words(value: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut chars = value.chars().peekable();
    loop {
        assert_eq!(chars.next(), Some('"'), "a word must open with a quote: {value}");
        let mut word = String::new();
        loop {
            match chars.next().expect("a word must close") {
                '"' => break,
                '\\' => {
                    let escaped = chars.next().expect("an escape must have a character");
                    assert!(matches!(escaped, '\\' | '"'), "stray escape in {value}");
                    word.push(escaped);
                }
                c @ ('%' | '$') => {
                    assert_eq!(chars.next(), Some(c), "single {c} in {value}");
                    word.push(c);
                }
                c => {
                    assert!(!c.is_control(), "control character in {value}");
                    word.push(c);
                }
            }
        }
        words.push(word);
        match chars.next() {
            None => return words,
            Some(' ') => {}
            Some(other) => panic!("{other:?} between words in {value}"),
        }
    }
}

fuzz_target!(|data: &[u8]| {
    let Ok(spec) = serde_json::from_slice::<UnitSpec>(data) else {
        return;
    };
    let text = render_unit(&spec);

    // The same spec without arguments or limits renders the fixed lines;
    // the real one differs only by the limit lines it asked for.
    let mut bare = spec.clone();
    bare.args = Vec::new().try_into().expect("no arguments are allowed");
    bare.memory = None;
    bare.cpu = None;
    let limits = usize::from(spec.memory.is_some()) + usize::from(spec.cpu.is_some());
    assert_eq!(
        text.lines().count(),
        render_unit(&bare).lines().count() + limits
    );

    let user = format!("User=rk-{}", spec.app);
    for (key, expected) in [("User=", user.as_str()), ("ExecStart=", "")] {
        let found: Vec<_> = text.lines().filter(|line| line.starts_with(key)).collect();
        assert_eq!(found.len(), 1, "{key} in {text}");
        if !expected.is_empty() {
            assert_eq!(found[0], expected);
        }
    }

    let exec = text
        .lines()
        .find_map(|line| line.strip_prefix("ExecStart="))
        .expect("one ExecStart line");
    let mut expected = vec![program_path(&spec)];
    expected.extend(spec.args.as_slice().iter().map(|arg| arg.as_str().to_owned()));
    assert_eq!(read_words(exec), expected);
});
