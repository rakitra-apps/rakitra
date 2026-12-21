//! Reads arbitrary bytes as what is left of a request target after the
//! route of a static site (ADR 0020). A place that is read stays inside the
//! release: it is relative, has no empty, `.` or `..` name, no name that
//! starts with a dot (but `.well-known`), no NUL, control character or `\`,
//! and at most 1024 bytes before the index is added.

#![no_main]

use libfuzzer_sys::fuzz_target;
use rakitra_proxy::fuzzing::site_place;

fuzz_target!(|data: &[u8]| {
    let Ok(rest) = std::str::from_utf8(data) else {
        return;
    };
    let Some(place) = site_place(rest) else {
        return;
    };
    assert!(!place.starts_with('/'), "{place:?}");
    assert!(place.len() <= 1024 + "/index.html".len(), "{place:?}");
    assert!(
        !place.chars().any(|c| c.is_control() || c == '\\'),
        "{place:?}"
    );
    for name in place.split('/') {
        assert!(!name.is_empty(), "{place:?}");
        assert!(name != "." && name != "..", "{place:?}");
        assert!(!name.starts_with('.') || name == ".well-known", "{place:?}");
    }
});
