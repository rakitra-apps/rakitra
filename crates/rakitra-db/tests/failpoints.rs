//! The error paths no real failure can be provoked for, reached through the
//! failpoints (docs/dev/testing.md#fault-injection). Failpoints are global
//! to the process, so these tests have this binary to themselves and each
//! holds `failpoint::serial()`.

#![cfg(feature = "failpoints")]

use rakitra_core::failpoint;
use rakitra_db::{Database, DbError};
use support::{
    assert_io, assert_random, assert_sqlite, block_on, keyring, open_failing, set_git_token,
    with_app, with_git_source,
};

#[cfg(test)]
mod support {
    use std::error::Error as _;
    use std::future::Future;

    use rakitra_core::failpoint;
    use rakitra_db::{Database, DbError};

    /// Runs `test` to completion on a runtime of its own, so the caller can
    /// hold `failpoint::serial()` around it without holding it across an
    /// await.
    pub(crate) fn block_on<F: Future>(test: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(test)
    }

    /// Opens a fresh database with the failpoint `name` armed and returns the
    /// error, with the directory it was opened in.
    pub(crate) fn open_failing(name: &'static str) -> (DbError, rakitra_testkit::PrivateDir) {
        let parent = rakitra_testkit::private_dir().unwrap();
        let _armed = failpoint::arm(name);
        let error = Database::open(&parent.path().join("data")).unwrap_err();
        (error, parent)
    }

    /// The injected I/O error, under `action` on `path` in `parent`.
    pub(crate) fn assert_io(error: &DbError, action: &str, path: &std::path::Path) {
        assert_eq!(
            error.to_string(),
            format!("{action} {}", path.display()),
            "{error:?}"
        );
        assert_eq!(
            error.source().map(ToString::to_string).as_deref(),
            Some("injected failure")
        );
    }

    /// The injected SQLite error.
    pub(crate) fn assert_sqlite(error: &DbError) {
        assert!(
            matches!(error, DbError::Sqlite(rusqlite::Error::InvalidQuery)),
            "{error:?}"
        );
    }

    /// A database with one app, and a keyring of key 1.
    pub(crate) async fn with_app(
        parent: &rakitra_testkit::PrivateDir,
    ) -> (Database, rakitra_core::AppId, rakitra_crypto::Keyring) {
        let database = Database::open(&parent.path().join("data")).unwrap();
        let actor = rakitra_db::Actor::new("owner", "socket").unwrap();
        let server = database
            .add_server(
                &actor,
                &"main".parse().unwrap(),
                rakitra_db::ServerRole::Main,
            )
            .await
            .unwrap();
        let project = database
            .create_project(&actor, &"shop".parse().unwrap())
            .await
            .unwrap();
        let environment = database
            .create_environment(&actor, project.id, &"production".parse().unwrap())
            .await
            .unwrap();
        let new = rakitra_db::NewApp {
            environment_id: environment.id,
            server_id: server.id,
            name: "web".parse().unwrap(),
            memory: None,
            cpu: None,
            runtime: rakitra_core::AppRuntime::Native,
        };
        let app = database.create_app(&actor, &new).await.unwrap();
        (database, app.id, keyring(&[1]))
    }

    pub(crate) fn keyring(ids: &[u8]) -> rakitra_crypto::Keyring {
        rakitra_crypto::Keyring::new(ids.iter().map(|&n| {
            let id = rakitra_crypto::KeyId::new(u32::from(n)).unwrap();
            rakitra_crypto::MasterKey::from_bytes(id, &[n; 32]).unwrap()
        }))
        .unwrap()
    }

    pub(crate) fn assert_random(error: &DbError) {
        assert!(
            matches!(
                error,
                DbError::Crypto(rakitra_crypto::CryptoError::Random(_))
            ),
            "{error:?}"
        );
    }

    /// Gives `app` a Git source at git.example.com.
    pub(crate) async fn with_git_source(database: &rakitra_db::Database, app: rakitra_core::AppId) {
        let actor = rakitra_db::Actor::new("owner", "socket").unwrap();
        database
            .set_git_source(
                &actor,
                app,
                &"https://git.example.com/shop/web.git".parse().unwrap(),
                &"main".parse().unwrap(),
            )
            .await
            .unwrap();
    }

    /// Sets the token of `app`'s Git source, as `with_git_source` made it.
    pub(crate) async fn set_git_token(
        database: &rakitra_db::Database,
        ring: &rakitra_crypto::Keyring,
        app: rakitra_core::AppId,
    ) -> Result<(), rakitra_db::DbError> {
        let actor = rakitra_db::Actor::new("owner", "socket").unwrap();
        database
            .set_git_token(
                &actor,
                ring,
                app,
                &"https://git.example.com/shop/web.git".parse().unwrap(),
                &"x-access-token".parse().unwrap(),
                &"ghp_secret".parse().unwrap(),
            )
            .await
    }
}

#[test]
fn an_unreadable_proc_entry_stops_the_open() {
    let _serial = failpoint::serial();
    let (error, _parent) = open_failing("db.files.proc");

    assert_io(&error, "reading", std::path::Path::new("/proc/self"));
}

#[test]
fn unreadable_directory_and_file_entries_stop_the_open() {
    let _serial = failpoint::serial();
    let (error, parent) = open_failing("db.files.dir");
    assert_io(&error, "reading", &parent.path().join("data"));

    let (error, parent) = open_failing("db.files.file");
    assert_io(&error, "reading", &parent.path().join("data/rakitra.db"));
}

#[test]
fn an_unreadable_or_unlockable_lock_file_stops_the_open() {
    let _serial = failpoint::serial();
    block_on(async {
        // A new lock file, then one an earlier open left behind.
        let (error, parent) = open_failing("db.files.lock_metadata");
        assert_io(&error, "reading", &parent.path().join("data/rakitra.lock"));
        let parent = rakitra_testkit::private_dir().unwrap();
        let dir = parent.path().join("data");
        Database::open(&dir).unwrap().close().await.unwrap();
        {
            let _armed = failpoint::arm("db.files.lock_metadata");
            let error = Database::open(&dir).unwrap_err();
            assert_io(&error, "reading", &dir.join("rakitra.lock"));
        }

        let (error, parent) = open_failing("db.files.lock");
        assert_io(&error, "locking", &parent.path().join("data/rakitra.lock"));
    });
}

#[test]
fn a_connection_that_cannot_be_opened_or_set_up_stops_the_open() {
    let _serial = failpoint::serial();
    for name in [
        "db.writer.open",
        "db.writer.setup",
        "db.writer.wal",
        "db.reader.open",
        "db.reader.setup",
    ] {
        let (error, _parent) = open_failing(name);
        assert_sqlite(&error);
    }
}

#[test]
fn a_migration_that_cannot_start_or_commit_stops_the_open() {
    let _serial = failpoint::serial();
    let (error, _parent) = open_failing("db.migrate.version");
    assert_sqlite(&error);

    for name in ["db.migrate.begin", "db.migrate.commit"] {
        let (error, _parent) = open_failing(name);
        assert!(
            matches!(
                &error,
                DbError::Migration {
                    version: 1,
                    source: rusqlite::Error::InvalidQuery
                }
            ),
            "{name}: {error:?}"
        );
    }
}

#[test]
fn a_writer_thread_that_cannot_start_stops_the_open() {
    let _serial = failpoint::serial();
    let (error, parent) = open_failing("db.writer.thread");

    assert_io(
        &error,
        "starting the writer thread for",
        &parent.path().join("data/rakitra.db"),
    );
}

#[test]
fn a_close_that_fails_is_reported_and_still_releases_the_lock() {
    let _serial = failpoint::serial();
    block_on(async {
        let parent = rakitra_testkit::private_dir().unwrap();
        let dir = parent.path().join("data");
        let database = Database::open(&dir).unwrap();

        let closed = {
            let _armed = failpoint::arm("db.close");
            database.close().await
        };

        assert_sqlite(&closed.unwrap_err());
        // The directory's lock went with the writer, so it opens again.
        Database::open(&dir).unwrap().close().await.unwrap();
    });
}

#[test]
fn an_audit_row_that_does_not_decode_fails_the_page() {
    let _serial = failpoint::serial();
    block_on(async {
        let parent = rakitra_testkit::private_dir().unwrap();
        let database = Database::open(&parent.path().join("data")).unwrap();
        let event =
            rakitra_db::NewAuditEvent::new("owner", "settings.update", None, "socket").unwrap();
        database.append_audit(event).await.unwrap();

        let page = {
            let _armed = failpoint::arm("db.audit.row");
            database.audit_events(0, 10).await
        };

        assert_sqlite(&page.unwrap_err());
        assert_eq!(database.audit_events(0, 10).await.unwrap().len(), 1);
        database.close().await.unwrap();
    });
}

#[test]
fn an_env_var_that_cannot_be_sealed_is_not_stored() {
    let _serial = failpoint::serial();
    block_on(async {
        let parent = rakitra_testkit::private_dir().unwrap();
        let (database, app, ring) = with_app(&parent).await;
        let actor = rakitra_db::Actor::new("owner", "socket").unwrap();
        let name = "TOKEN".parse().unwrap();
        let value = secrecy::SecretString::from("v".to_owned());
        let events = database.audit_events(0, 100).await.unwrap().len();

        let error = {
            let _armed = failpoint::arm("crypto.random");
            database
                .set_env_var(&actor, &ring, app, &name, &value)
                .await
                .unwrap_err()
        };

        assert_random(&error);
        assert_eq!(database.env_vars(app).await.unwrap(), []);
        assert_eq!(database.audit_events(0, 100).await.unwrap().len(), events);
    });
}

#[test]
fn a_rotation_that_cannot_reseal_changes_nothing() {
    let _serial = failpoint::serial();
    block_on(async {
        let parent = rakitra_testkit::private_dir().unwrap();
        let (database, app, ring) = with_app(&parent).await;
        let actor = rakitra_db::Actor::new("owner", "socket").unwrap();
        let name = "TOKEN".parse().unwrap();
        let value = secrecy::SecretString::from("v".to_owned());
        database
            .set_env_var(&actor, &ring, app, &name, &value)
            .await
            .unwrap();
        let rotated = keyring(&[1, 2]);

        let error = {
            let _armed = failpoint::arm("crypto.random");
            database.rekey_env(&rotated).await.unwrap_err()
        };

        assert_random(&error);
        let one = rakitra_crypto::KeyId::new(1).unwrap();
        assert_eq!(database.env_key_counts().await.unwrap(), [(one, 1)]);
    });
}

#[test]
fn a_git_token_that_cannot_be_sealed_is_not_stored() {
    let _serial = failpoint::serial();
    block_on(async {
        let parent = rakitra_testkit::private_dir().unwrap();
        let (database, app, ring) = with_app(&parent).await;
        with_git_source(&database, app).await;
        let events = database.audit_events(0, 100).await.unwrap().len();

        let error = {
            let _armed = failpoint::arm("crypto.random");
            set_git_token(&database, &ring, app).await.unwrap_err()
        };

        assert_random(&error);
        assert_eq!(database.git_token_key_counts().await.unwrap(), []);
        assert_eq!(database.audit_events(0, 100).await.unwrap().len(), events);
    });
}

#[test]
fn a_git_token_rotation_that_cannot_reseal_changes_nothing() {
    let _serial = failpoint::serial();
    block_on(async {
        let parent = rakitra_testkit::private_dir().unwrap();
        let (database, app, ring) = with_app(&parent).await;
        with_git_source(&database, app).await;
        set_git_token(&database, &ring, app).await.unwrap();
        let rotated = keyring(&[1, 2]);

        let error = {
            let _armed = failpoint::arm("crypto.random");
            database.rekey_git_tokens(&rotated).await.unwrap_err()
        };

        assert_random(&error);
        let one = rakitra_crypto::KeyId::new(1).unwrap();
        assert_eq!(database.git_token_key_counts().await.unwrap(), [(one, 1)]);
    });
}

/// A webhook secret of all 7s.
fn webhook_secret() -> rakitra_auth::WebhookSecret {
    rakitra_auth::WebhookSecret::new(secrecy::SecretBox::new(Box::new([7; 32])))
}

#[test]
fn a_webhook_secret_that_cannot_be_sealed_is_not_stored() {
    let _serial = failpoint::serial();
    block_on(async {
        let parent = rakitra_testkit::private_dir().unwrap();
        let (database, app, ring) = with_app(&parent).await;
        with_git_source(&database, app).await;
        let events = database.audit_events(0, 100).await.unwrap().len();
        let actor = rakitra_db::Actor::new("owner", "socket").unwrap();

        let error = {
            let _armed = failpoint::arm("crypto.random");
            database
                .set_git_webhook(&actor, &ring, app, &webhook_secret())
                .await
                .unwrap_err()
        };

        assert_random(&error);
        assert_eq!(database.git_webhook_key_counts().await.unwrap(), []);
        assert_eq!(database.audit_events(0, 100).await.unwrap().len(), events);
    });
}

#[test]
fn a_webhook_rotation_that_cannot_reseal_changes_nothing() {
    let _serial = failpoint::serial();
    block_on(async {
        let parent = rakitra_testkit::private_dir().unwrap();
        let (database, app, ring) = with_app(&parent).await;
        with_git_source(&database, app).await;
        let actor = rakitra_db::Actor::new("owner", "socket").unwrap();
        database
            .set_git_webhook(&actor, &ring, app, &webhook_secret())
            .await
            .unwrap();
        let rotated = keyring(&[1, 2]);

        let error = {
            let _armed = failpoint::arm("crypto.random");
            database.rekey_git_webhooks(&rotated).await.unwrap_err()
        };

        assert_random(&error);
        let one = rakitra_crypto::KeyId::new(1).unwrap();
        assert_eq!(database.git_webhook_key_counts().await.unwrap(), [(one, 1)]);
    });
}

/// A certificate to store, whose chain and private key are placeholders.
fn new_certificate() -> rakitra_db::NewCertificate {
    rakitra_db::NewCertificate {
        id: rakitra_core::CertificateId::generate(),
        chain: "chain".to_owned(),
        key: zeroize::Zeroizing::new("key".to_owned()),
        not_before_unix_ms: 1,
        not_after_unix_ms: 2,
    }
}

#[test]
fn a_private_key_that_cannot_be_sealed_again_or_at_all_changes_nothing() {
    let _serial = failpoint::serial();
    block_on(async {
        let parent = rakitra_testkit::private_dir().unwrap();
        let (database, app, ring) = with_app(&parent).await;
        let actor = rakitra_db::Actor::new("owner", "socket").unwrap();
        let host = "example.com".parse().unwrap();
        let domain = database.add_domain(&actor, app, &host).await.unwrap().id;

        let error = {
            let _armed = failpoint::arm("crypto.random");
            database
                .set_certificate(&actor, &ring, domain, &new_certificate())
                .await
                .unwrap_err()
        };
        assert_random(&error);
        assert_eq!(database.certificates().await.unwrap(), []);

        database
            .set_certificate(&actor, &ring, domain, &new_certificate())
            .await
            .unwrap();
        let events = database.audit_events(0, 100).await.unwrap().len();
        let error = {
            let _armed = failpoint::arm("crypto.random");
            let rotated = keyring(&[1, 2]);
            database.rekey_certificates(&rotated).await.unwrap_err()
        };
        assert_random(&error);
        let one = rakitra_crypto::KeyId::new(1).unwrap();
        assert_eq!(database.certificate_key_counts().await.unwrap(), [(one, 1)]);
        assert_eq!(database.audit_events(0, 100).await.unwrap().len(), events);
    });
}
