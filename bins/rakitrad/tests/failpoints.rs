//! rakitrad's start-up and shut-down failures that no real fault can be
//! provoked for, through the failpoints (docs/dev/testing.md#fault-injection).
//! Failpoints are global to the process: these tests have this binary to
//! themselves and each holds `failpoint::serial()`.

#![cfg(feature = "failpoints")]

use std::process::ExitCode;

use rakitra_core::failpoint;
use support::run_failing;

#[cfg(test)]
mod support {
    use std::ffi::OsString;
    use std::os::unix::fs::PermissionsExt;
    use std::process::ExitCode;

    use rakitra_core::failpoint;

    /// Runs rakitrad in this process with fresh directories, the failpoint
    /// `name` armed, and returns its exit code and log.
    pub(crate) fn run_failing(name: &'static str, socket_mode: u32) -> (ExitCode, String) {
        let parent = rakitra_testkit::private_dir().unwrap();
        let socket = parent.path().join("rakitrad");
        std::fs::create_dir(&socket).unwrap();
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(socket_mode)).unwrap();
        let keys = parent.path().join("keys");
        std::fs::create_dir(&keys).unwrap();
        std::fs::set_permissions(&keys, std::fs::Permissions::from_mode(0o700)).unwrap();
        let key = keys.join("master-1.key");
        std::fs::write(&key, [1_u8; 32]).unwrap();
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
        let args = [
            format!("--data-dir={}", parent.path().join("data").display()),
            format!("--socket-dir={}", socket.display()),
            format!("--key-dir={}", keys.display()),
        ];
        let log = rakitra_testkit::log::capture();
        let _armed = failpoint::arm(name);
        let code = rakitrad::main_with_args(args.map(OsString::from));
        (code, log.text())
    }
}

#[test]
fn a_signal_handler_that_cannot_be_installed_stops_the_start() {
    let _serial = failpoint::serial();
    for (name, signal) in [
        ("rakitrad.sigterm", "SIGTERM"),
        ("rakitrad.sigint", "SIGINT"),
    ] {
        let (code, log) = run_failing(name, 0o700);

        assert_eq!(code, ExitCode::FAILURE, "{log}");
        assert!(
            log.contains(&format!(
                "rakitrad failed error=\"installing the {signal} handler: injected failure\""
            )),
            "{log}"
        );
    }
}

#[test]
fn an_unreadable_proc_entry_stops_the_start() {
    let _serial = failpoint::serial();
    let (code, log) = run_failing("rakitrad.proc", 0o700);

    assert_eq!(code, ExitCode::FAILURE, "{log}");
    assert!(
        log.contains("rakitrad failed error=\"reading /proc/self: injected failure\""),
        "{log}"
    );
}

#[test]
fn a_close_that_fails_after_a_failed_start_is_logged_and_the_first_error_kept() {
    let _serial = failpoint::serial();
    // A socket directory open to others makes serving fail; then closing
    // the database fails too.
    let (code, log) = run_failing("db.close", 0o755);

    assert_eq!(code, ExitCode::FAILURE, "{log}");
    assert!(
        log.contains(
            "closing the database also failed error=\"closing the database: sqlite failed: "
        ),
        "{log}"
    );
    assert!(
        log.contains("rakitrad failed error=")
            && log
                .contains("others may not use it and its group may not change it (2750, or 0700)"),
        "{log}"
    );
}

#[cfg(test)]
mod sign_in {
    //! Signing in when Argon2id, its queue or HMAC fail.

    use rakitra_auth::{NewPassword, PasswordHash, TotpSecret};
    use rakitra_core::failpoint;
    use rakitra_crypto::{KeyId, Keyring, MasterKey};
    use rakitra_db::{Actor, Database, Role};
    use rakitrad::login::{Attempt, SecondFactor, SignInError, sign_in};
    use rakitrad::throttle::Throttle;
    use secrecy::SecretString;

    fn secret(text: &str) -> SecretString {
        SecretString::from(text.to_owned())
    }

    #[test]
    fn argon2id_runs_for_every_sign_in_and_its_failures_are_reported() {
        let _serial = failpoint::serial();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(failing_sign_ins());
    }

    async fn failing_sign_ins() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("data")).unwrap();
        let actor = Actor::new("owner", "socket").unwrap();
        let password = secret("correct horse battery");
        let hash = PasswordHash::new(&NewPassword::new(&password).unwrap()).unwrap();
        let user = db
            .create_user(&actor, &"ops".parse().unwrap(), Role::Owner, &hash)
            .await
            .unwrap();
        let keys = Keyring::new([MasterKey::from_bytes(KeyId::new(1).unwrap(), &[1; 32]).unwrap()])
            .unwrap();
        let totp = TotpSecret::from_bytes(b"12345678901234567890").unwrap();
        db.set_totp(&actor, &keys, user.id, &totp, None, None)
            .await
            .unwrap();
        let attempt = |name: &'static str, second: Option<SecondFactor>| {
            let (db, keys, password) = (&db, &keys, &password);
            async move {
                let attempt = Attempt {
                    username: name,
                    password,
                    second,
                    now_unix_ms: 59_000,
                    source: "socket",
                    require_totp: false,
                    user_agent: None,
                };
                // A throttle of its own: these tries are not about it.
                sign_in(db, keys, &Throttle::new(59_000), attempt).await
            }
        };

        let hashing = failpoint::arm("auth.hash");
        // An unknown name hashes all the same: the failure shows it ran.
        let unknown = attempt("nobody", None).await;
        let known = attempt("ops", None).await;
        drop(hashing);
        let busy = {
            let _armed = failpoint::arm("auth.busy");
            attempt("nobody", None).await
        };
        let hmac = {
            let _armed = failpoint::arm("auth.hmac");
            attempt("ops", Some(SecondFactor::Totp(secret("287082")))).await
        };

        for result in [unknown, known, hmac] {
            assert!(
                matches!(result, Err(SignInError::Internal(_))),
                "{result:?}"
            );
        }
        assert!(matches!(busy, Err(SignInError::Busy)), "{busy:?}");
        db.close().await.unwrap();
    }
}
