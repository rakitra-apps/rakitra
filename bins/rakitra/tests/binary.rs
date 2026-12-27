//! Runs the real `rakitra` binary.

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::fs::{DirBuilder, File, Permissions};
    use std::io::{Read as _, Write as _};
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
    use std::path::Path;
    use std::process::{Command, ExitStatus};
    use std::sync::mpsc::{self, RecvTimeoutError};
    use std::time::Duration;

    use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
    use rustix::termios::{Winsize, tcsetwinsize};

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

    #[test]
    fn logout_without_a_session_finds_the_config_under_home() {
        let home = rakitra_testkit::private_dir().unwrap();

        let output = Command::new(env!("CARGO_BIN_EXE_rakitra"))
            .arg("logout")
            .env("HOME", home.path())
            .env_remove("XDG_CONFIG_HOME")
            .output()
            .unwrap();

        assert_eq!(output.status.code(), Some(0), "{output:?}");
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            "Not signed in to local.\n"
        );
        assert!(!home.path().join(".config").exists());
    }

    #[test]
    fn login_without_a_terminal_needs_a_username() {
        let home = rakitra_testkit::private_dir().unwrap();

        // No --username and no terminal: refused before anything is read.
        let output = Command::new(env!("CARGO_BIN_EXE_rakitra"))
            .arg("login")
            .env("HOME", home.path())
            .env_remove("XDG_CONFIG_HOME")
            .stdin(std::process::Stdio::piped())
            .output()
            .unwrap();

        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            "rakitra: --username is required without a terminal\n"
        );
    }

    /// A directory holding a signed-out `rakitra` whose remote `prod` is
    /// reached through an `ssh` that answers every request with `answer`.
    fn behind_a_fake_ssh(status: &str, answer: &str) -> rakitra_testkit::PrivateDir {
        let home = rakitra_testkit::private_dir().unwrap();
        let head = [
            &format!("HTTP/1.1 {status}"),
            "content-type: application/json",
            &format!("content-length: {}", answer.len()),
            "",
            "",
        ]
        .join(r"\r\n");
        let script =
            format!("#!/bin/sh\nread -r line\nprintf '{head}%s' '{answer}'\nexec cat >/dev/null\n");
        std::fs::write(home.path().join("ssh"), script).unwrap();
        std::fs::set_permissions(home.path().join("ssh"), Permissions::from_mode(0o700)).unwrap();
        let config = home.path().join(".config/rakitra");
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&config)
            .unwrap();
        let file = config.join("config.json");
        std::fs::write(
            &file,
            r#"{"current":"prod","remotes":{"prod":{"address":"ssh://example.com","token":"rks1_0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"}}}"#,
        )
        .unwrap();
        std::fs::set_permissions(&file, Permissions::from_mode(0o600)).unwrap();
        home
    }

    /// Runs `rakitra tui` on a pseudo-terminal of its own, types `typed`
    /// once `seen` is on screen, and gives back how it ended and all it
    /// wrote.
    fn tui_on_a_terminal(home: &Path, seen: &str, typed: &[u8]) -> (ExitStatus, String) {
        let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
        grantpt(&master).unwrap();
        unlockpt(&master).unwrap();
        let name = ptsname(&master, Vec::new()).unwrap();
        let terminal = File::options()
            .read(true)
            .write(true)
            .open(OsStr::from_bytes(name.as_bytes()))
            .unwrap();
        let size = Winsize {
            ws_row: 24,
            ws_col: 100,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        tcsetwinsize(&terminal, size).unwrap();
        let path = format!("{}:/usr/bin:/bin", home.display());
        let mut command = Command::new(env!("CARGO_BIN_EXE_rakitra"));
        command
            .arg("tui")
            .env("HOME", home)
            .env("PATH", path)
            .env_remove("XDG_CONFIG_HOME")
            .stdin(terminal.try_clone().unwrap())
            .stdout(terminal.try_clone().unwrap())
            .stderr(terminal);
        let mut child = command.spawn().unwrap();
        // The command holds the terminal open until it is gone.
        drop(command);
        let mut reader = File::from(master.try_clone().unwrap());
        let (read, chunks) = mpsc::channel();
        std::thread::spawn(move || {
            let mut chunk = [0_u8; 4096];
            // Reading ends with an error once the program has gone.
            while let Ok(length @ 1..) = reader.read(&mut chunk) {
                if read.send(chunk[..length].to_vec()).is_err() {
                    break;
                }
            }
        });
        let mut written = Vec::new();
        let mut waiting = Some(typed);
        loop {
            match chunks.recv_timeout(Duration::from_secs(30)) {
                Ok(chunk) => written.extend(chunk),
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {
                    child.kill().unwrap();
                    panic!("{}", String::from_utf8_lossy(&written));
                }
            }
            if String::from_utf8_lossy(&written).contains(seen)
                && let Some(typed) = waiting.take()
            {
                File::from(master.try_clone().unwrap())
                    .write_all(typed)
                    .unwrap();
            }
        }
        let status = child.wait().unwrap();
        (status, String::from_utf8_lossy(&written).into_owned())
    }

    #[test]
    fn tui_takes_the_terminal_and_gives_it_back_when_the_person_quits() {
        let home = behind_a_fake_ssh("200 OK", r#"{"apps":[]}"#);

        let (status, written) = tui_on_a_terminal(home.path(), "Rakitra", b"q");

        assert!(status.success(), "{written}");
        // The alternate screen is entered and left, pasting set and unset.
        for sequence in ["?1049h", "?2004h", "?2004l", "?1049l"] {
            assert!(written.contains(sequence), "{sequence}: {written}");
        }
    }

    #[test]
    fn tui_that_is_refused_says_why_and_never_takes_the_screen() {
        let home = behind_a_fake_ssh(
            "403 Forbidden",
            r#"{"error":{"code":"forbidden","message":"not yours"}}"#,
        );

        let (status, written) = tui_on_a_terminal(home.path(), "not yours", b"");

        assert!(!status.success(), "{written}");
        assert!(!written.contains("?1049h"), "{written}");
    }
}
