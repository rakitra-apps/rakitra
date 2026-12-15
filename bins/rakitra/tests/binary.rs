//! Runs the real `rakitra` binary.

#[cfg(test)]
mod tests {
    use std::process::Command;

    fn rakitra(args: &[&str]) -> std::process::Output {
        Command::new(env!("CARGO_BIN_EXE_rakitra"))
            .args(args)
            .output()
            .unwrap()
    }

    #[test]
    fn version_flag_prints_the_client_version() {
        let output = rakitra(&["--version"]);

        assert!(output.status.success());
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            format!("rakitra {}\n", env!("CARGO_PKG_VERSION"))
        );
        assert_eq!(String::from_utf8_lossy(&output.stderr), "");
    }

    #[test]
    fn an_unknown_subcommand_exits_with_two() {
        let output = rakitra(&["nope"]);

        assert_eq!(output.status.code(), Some(2));
        assert_eq!(String::from_utf8_lossy(&output.stdout), "");
        assert!(
            String::from_utf8(output.stderr)
                .unwrap()
                .starts_with("error: unrecognized subcommand 'nope'")
        );
    }

    #[test]
    fn a_usage_error_with_json_is_an_error_body_on_stderr() {
        let output = rakitra(&["--json", "nope"]);

        assert_eq!(output.status.code(), Some(2));
        let body: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(body["error"]["code"], "invalid_argument");
    }
}
