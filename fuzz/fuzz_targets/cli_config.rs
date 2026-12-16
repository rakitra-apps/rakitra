//! Parses arbitrary bytes as the CLI's config file (ADR 0016). A config
//! that parses is written back to bytes that parse to the same config:
//! the same remotes, addresses, tokens and default.

#![no_main]

use libfuzzer_sys::fuzz_target;
use rakitra::config::Config;

fuzz_target!(|bytes: &[u8]| {
    let Ok(config) = Config::parse(bytes) else {
        return;
    };
    let written = config.to_bytes();
    let again = Config::parse(&written).expect("a written config parses");
    assert_eq!(again.to_bytes(), written);
    assert_eq!(again.current(), config.current());
    let remotes = config.remotes();
    assert_eq!(again.remotes().len(), remotes.len());
    for (name, remote) in remotes {
        let kept = again.remote(name.as_str()).expect("a remote is kept");
        assert_eq!(kept.address, remote.address);
        assert_eq!(
            kept.token.as_ref().map(|token| token.expose()),
            remote.token.as_ref().map(|token| token.expose())
        );
    }
});
