//! Parses arbitrary bytes as the CLI's config file (ADR 0016). A config
//! that parses is written back to bytes that parse to the same config, and
//! names no remote but `local`.

#![no_main]

use libfuzzer_sys::fuzz_target;
use rakitra::config::{Config, LOCAL};

fuzz_target!(|bytes: &[u8]| {
    let Ok(config) = Config::parse(bytes) else {
        return;
    };
    let written = config.to_bytes();
    let again = Config::parse(&written).expect("a written config parses");
    assert_eq!(again.to_bytes(), written);
    assert_eq!(
        again.token(LOCAL).map(|token| token.expose()),
        config.token(LOCAL).map(|token| token.expose())
    );
});
