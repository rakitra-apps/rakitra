//! Parses arbitrary text as a remote's address and as a remote's name
//! (ADR 0016). An address that parses is shown in a form that parses to
//! the same address; the host that goes to `ssh` comes after `--` and
//! never starts with `-`, and no argument holds a byte that a shell or
//! `ssh` would read as more than one word. A name that parses is shown
//! as it was given.

#![no_main]

use libfuzzer_sys::fuzz_target;
use rakitra::remote::{Address, RemoteName};

fuzz_target!(|bytes: &[u8]| {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return;
    };
    if let Ok(name) = text.parse::<RemoteName>() {
        assert_eq!(name.as_str(), text);
        assert!(!name.is_local() || text == "local");
    }
    let Ok(address) = text.parse::<Address>() else {
        return;
    };
    let shown = address.to_string();
    let again: Address = shown.parse().expect("a shown address parses");
    assert_eq!(again, address);
    assert_eq!(again.to_string(), shown);
    let Address::Ssh(ssh) = address else {
        return;
    };
    let args = ssh.ssh_args();
    let dashes = args.iter().position(|arg| arg == "--").expect("-- is there");
    let rest: Vec<_> = args[dashes + 1..]
        .iter()
        .map(|arg| arg.to_str().expect("arguments are UTF-8"))
        .collect();
    let [host, "rakitra", "bridge"] = rest[..] else {
        panic!("after -- come the host and `rakitra bridge`: {rest:?}");
    };
    assert!(!host.starts_with('-'), "{host}");
    for arg in &args {
        let arg = arg.to_str().expect("arguments are UTF-8");
        assert!(!arg.is_empty());
        assert!(
            arg.bytes().all(|byte| byte.is_ascii_graphic()),
            "{arg:?}"
        );
    }
    if let Some(name) = ssh.default_name() {
        assert!(!name.is_local());
    }
});
