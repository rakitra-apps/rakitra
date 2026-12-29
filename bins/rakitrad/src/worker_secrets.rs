//! The secrets a worker receives (step 7.4, ADR 0029): the env vars of the
//! apps placed on it, and no others, each opened with the master key and
//! sealed again to the worker's public key.
//!
//! Nothing here sends them yet; the channel carries them from step 7.5. The
//! plain values live only inside [`seal_for_worker`], in `SecretString`s
//! that are wiped when it returns.

use rakitra_core::{AppId, EnvVarName};
use rakitra_crypto::{CryptoError, Keyring, WorkerPublicKey, secret_context};
use rakitra_db::{Database, DbError, Server};

/// One env var, sealed to a worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkerSecret {
    pub(crate) app: AppId,
    pub(crate) name: EnvVarName,
    /// A sealed box ([`WorkerPublicKey::seal`]); only the worker opens it.
    pub(crate) sealed: Vec<u8>,
}

/// Why a worker's secrets could not be made.
#[derive(Debug)]
pub(crate) enum SealError {
    /// The worker has no key to seal to: it has not joined, or joined
    /// before keys existed. Nothing is sent to it.
    NoKey,
    /// The key stored for the worker is not a usable public key.
    BadKey(CryptoError),
    /// A value could not be sealed.
    Seal(CryptoError),
    /// Reading the database failed.
    Database(DbError),
}

impl std::fmt::Display for SealError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NoKey => "the worker has no key to seal secrets to",
            Self::BadKey(_) => "the key stored for the worker is not usable",
            Self::Seal(_) => "a secret could not be sealed for the worker",
            Self::Database(_) => "reading the secrets failed",
        })
    }
}

impl std::error::Error for SealError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::NoKey => None,
            Self::BadKey(e) | Self::Seal(e) => Some(e),
            Self::Database(e) => Some(e),
        }
    }
}

impl From<DbError> for SealError {
    fn from(error: DbError) -> Self {
        Self::Database(error)
    }
}

/// Every env var of every app placed on `server`, sealed to its key.
///
/// # Errors
///
/// [`SealError::NoKey`] when the worker has no key, [`SealError::BadKey`],
/// [`SealError::Seal`] and [`SealError::Database`]. A value that cannot be
/// sealed stops the whole call: a worker never gets part of a set.
pub(crate) async fn seal_for_worker(
    database: &Database,
    keyring: &Keyring,
    server: &Server,
) -> Result<Vec<WorkerSecret>, SealError> {
    let bytes = database
        .worker_box_key(server.id)
        .await?
        .ok_or(SealError::NoKey)?;
    let key = WorkerPublicKey::from_bytes(&bytes).map_err(SealError::BadKey)?;
    let mut secrets = Vec::new();
    for (app, name, value) in database.server_env_values(keyring, server.id).await? {
        // The worker opens a value under the app's name, not its id.
        let Some(found) = database.app(app).await? else {
            continue;
        };
        let context = secret_context(server.name.as_str(), found.name.as_str(), name.as_str());
        let sealed = key.seal(&value, &context).map_err(SealError::Seal)?;
        secrets.push(WorkerSecret { app, name, sealed });
    }
    Ok(secrets)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use rakitra_core::ServerName;
    use rakitra_crypto::{KeyId, MasterKey, WorkerSecretKey};
    use rakitra_db::{Actor, NewApp, ServerRole};
    use secrecy::{ExposeSecret, SecretString};

    use super::*;

    fn actor() -> Actor {
        Actor::new("owner", "socket").unwrap()
    }

    fn secret(text: &str) -> SecretString {
        SecretString::from(text.to_owned())
    }

    struct World {
        _dir: tempfile::TempDir,
        database: Database,
        keyring: Keyring,
        worker: Server,
        other: Server,
        environment: rakitra_core::EnvironmentId,
    }

    async fn world() -> World {
        let dir = tempfile::tempdir().unwrap();
        let database = Database::open(&dir.path().join("data")).unwrap();
        let keyring =
            Keyring::new([MasterKey::from_bytes(KeyId::new(1).unwrap(), &[7; 32]).unwrap()])
                .unwrap();
        let add = |name: &'static str| {
            let database = database.clone();
            async move {
                let name: ServerName = name.parse().unwrap();
                database
                    .add_server(&actor(), &name, ServerRole::Worker)
                    .await
                    .unwrap()
            }
        };
        let (worker, other) = (add("edge-1").await, add("edge-2").await);
        let project = database
            .create_project(&actor(), &"shop".parse().unwrap())
            .await
            .unwrap();
        let environment = database
            .create_environment(&actor(), project.id, &"production".parse().unwrap())
            .await
            .unwrap()
            .id;
        World {
            _dir: dir,
            database,
            keyring,
            worker,
            other,
            environment,
        }
    }

    async fn app(w: &World, server: &Server, name: &str, vars: &[(&str, &str)]) -> AppId {
        let new = NewApp {
            environment_id: w.environment,
            server_id: server.id,
            name: name.parse().unwrap(),
            memory: None,
            cpu: None,
            runtime: rakitra_core::AppRuntime::Native,
        };
        let app = w.database.create_app(&actor(), &new).await.unwrap();
        for (var, value) in vars {
            w.database
                .set_env_var(
                    &actor(),
                    &w.keyring,
                    app.id,
                    &var.parse().unwrap(),
                    &secret(value),
                )
                .await
                .unwrap();
        }
        app.id
    }

    /// Joins `server` with the key `key`.
    async fn join(w: &World, server: &Server, key: &WorkerSecretKey) {
        let hash = rakitra_pki::JoinToken::generate().unwrap().hash();
        let now = i64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis(),
        )
        .unwrap();
        w.database
            .set_join_token(&actor(), server.id, hash, now.saturating_add(60_000))
            .await
            .unwrap();
        w.database
            .redeem_join_token(
                &actor(),
                hash,
                &format!(
                    "{:032x}",
                    server
                        .id
                        .to_string()
                        .len()
                        .saturating_add(usize::from(server.name.as_str() == "edge-2"))
                ),
                now.saturating_add(3_600_000),
                *key.public().unwrap().as_bytes(),
            )
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_worker_gets_the_secrets_of_its_own_apps_and_opens_them() {
        rakitra_testkit::log::init();
        let w = world().await;
        let key = WorkerSecretKey::generate().unwrap();
        join(&w, &w.worker, &key).await;
        let mine = app(
            &w,
            &w.worker,
            "web",
            &[("DATABASE_URL", "postgres://a"), ("TOKEN", "t")],
        )
        .await;
        app(&w, &w.other, "api", &[("OTHER_SECRET", "nope")]).await;

        let secrets = seal_for_worker(&w.database, &w.keyring, &w.worker)
            .await
            .unwrap();

        let names: Vec<_> = secrets.iter().map(|s| s.name.to_string()).collect();
        assert_eq!(names, ["DATABASE_URL", "TOKEN"]);
        let first = &secrets[0];
        assert_eq!(first.app, mine);
        let context = secret_context("edge-1", "web", "DATABASE_URL");
        assert_eq!(
            key.open(&first.sealed, &context).unwrap().expose_secret(),
            "postgres://a"
        );
        let elsewhere = secret_context("edge-1", "web", "TOKEN");
        assert!(key.open(&first.sealed, &elsewhere).is_err());
        assert!(
            !secrets
                .iter()
                .any(|s| s.sealed.windows(4).any(|w| w == b"nope"))
        );
    }

    #[tokio::test]
    async fn another_workers_key_does_not_open_them() {
        rakitra_testkit::log::init();
        let w = world().await;
        let (mine, theirs) = (
            WorkerSecretKey::generate().unwrap(),
            WorkerSecretKey::generate().unwrap(),
        );
        join(&w, &w.worker, &mine).await;
        join(&w, &w.other, &theirs).await;
        app(&w, &w.worker, "web", &[("A", "v")]).await;

        let secrets = seal_for_worker(&w.database, &w.keyring, &w.worker)
            .await
            .unwrap();

        let context = secret_context("edge-1", "web", "A");
        assert!(theirs.open(&secrets[0].sealed, &context).is_err());
        assert!(mine.open(&secrets[0].sealed, &context).is_ok());
    }

    #[tokio::test]
    async fn a_worker_without_a_key_gets_nothing() {
        rakitra_testkit::log::init();
        let w = world().await;
        app(&w, &w.worker, "web", &[("A", "v")]).await;

        let refused = seal_for_worker(&w.database, &w.keyring, &w.worker).await;

        assert!(matches!(refused, Err(SealError::NoKey)), "{refused:?}");
    }

    #[tokio::test]
    async fn a_worker_without_apps_gets_an_empty_set() {
        rakitra_testkit::log::init();
        let w = world().await;
        join(&w, &w.worker, &WorkerSecretKey::generate().unwrap()).await;

        let secrets = seal_for_worker(&w.database, &w.keyring, &w.worker)
            .await
            .unwrap();

        assert!(secrets.is_empty(), "{secrets:?}");
    }

    #[tokio::test]
    async fn removing_the_worker_removes_its_key() {
        rakitra_testkit::log::init();
        let w = world().await;
        join(&w, &w.worker, &WorkerSecretKey::generate().unwrap()).await;

        w.database
            .remove_server(&actor(), w.worker.id)
            .await
            .unwrap();

        assert_eq!(w.database.worker_box_key(w.worker.id).await.unwrap(), None);
    }

    #[test]
    fn every_failure_says_what_went_wrong_and_what_caused_it() {
        rakitra_testkit::log::init();
        let causes = [
            (SealError::NoKey, "no key", false),
            (
                SealError::BadKey(CryptoError::KeyLength),
                "not usable",
                true,
            ),
            (SealError::Seal(CryptoError::KeyLength), "sealed", true),
            (
                SealError::from(DbError::Corrupt { what: "key" }),
                "reading",
                true,
            ),
        ];
        for (error, text, has_source) in causes {
            assert!(error.to_string().contains(text), "{error}");
            assert_eq!(std::error::Error::source(&error).is_some(), has_source);
        }
    }
}
