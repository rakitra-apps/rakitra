//! Runs the `rakitra-vm` binary itself: only what needs no VM.

#[cfg(test)]
mod cli {
    use std::process::Command;

    const TOOL: &str = env!("CARGO_BIN_EXE_rakitra-vm");

    #[test]
    fn list_prints_the_pinned_images_and_exits_0() {
        let output = Command::new(TOOL).arg("list").output().unwrap();
        assert_eq!(output.status.code(), Some(0));
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert_eq!(stdout.lines().count(), 5, "{stdout}");
        assert!(stdout.starts_with("debian-12 "), "{stdout}");
    }

    #[test]
    fn a_missing_subcommand_exits_2() {
        let output = Command::new(TOOL).output().unwrap();
        assert_eq!(output.status.code(), Some(2));
    }
}
