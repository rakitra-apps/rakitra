//! Reading memory figures from `/proc/<pid>/status`.

use rakitra_budget::status::{StatusError, kib};

const STATUS: &str = "Name:\trakitra-helper\nVmPeak:\t    4321 kB\nVmHWM:\t    1140 kB\nVmRSS:\t    1072 kB\nRssAnon:\t     168 kB\n";

fn missing(field: &str) -> Result<u64, StatusError> {
    Err(StatusError {
        field: field.to_owned(),
    })
}

#[test]
fn fields_are_read_in_kib() {
    assert_eq!(kib(STATUS, "VmRSS"), Ok(1072));
    assert_eq!(kib(STATUS, "VmHWM"), Ok(1140));
    assert_eq!(kib("VmRSS: 0 kB", "VmRSS"), Ok(0));
}

#[test]
fn own_process_has_a_resident_set() {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();

    assert!(kib(&status, "VmRSS").unwrap() > 0);
    assert!(kib(&status, "VmHWM").unwrap() >= kib(&status, "VmRSS").unwrap());
}

#[test]
fn missing_field_is_an_error_naming_it() {
    let error = kib(STATUS, "VmSwap").unwrap_err();

    assert_eq!(
        error.to_string(),
        "/proc status has no readable VmSwap in kB"
    );
    assert_eq!(kib("", "VmRSS"), missing("VmRSS"));
}

#[test]
fn field_name_must_match_whole() {
    // "VmRSS" is not "VmRSSx", and "RssAnon" does not end a longer name.
    assert_eq!(kib("VmRSSx:\t 5 kB", "VmRSS"), missing("VmRSS"));
    assert_eq!(kib("XVmRSS:\t 5 kB", "VmRSS"), missing("VmRSS"));
}

#[test]
fn values_that_are_not_whole_kb_are_errors() {
    for value in [
        "12 MB",
        "12",
        "-12 kB",
        "1.5 kB",
        " kB",
        "12 kB extra",
        "18446744073709551616 kB",
    ] {
        assert_eq!(
            kib(&format!("VmRSS:\t{value}"), "VmRSS"),
            missing("VmRSS"),
            "{value}"
        );
    }
}
