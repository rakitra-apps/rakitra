//! Parses arbitrary text as a setting key. A key that parses is 1 to 128
//! bytes of a-z, 0-9, '.', '_' and '-', starting with a letter.

#![no_main]

use libfuzzer_sys::fuzz_target;
use rakitra_db::{MAX_SETTING_KEY_LEN, SettingKey};

fuzz_target!(|text: &str| {
    let Ok(key) = text.parse::<SettingKey>() else {
        return;
    };
    assert_eq!(key.as_str(), text);
    assert!(!text.is_empty() && text.len() <= MAX_SETTING_KEY_LEN);
    assert!(text.starts_with(|c: char| c.is_ascii_lowercase()));
    assert!(
        text.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
    );
});
