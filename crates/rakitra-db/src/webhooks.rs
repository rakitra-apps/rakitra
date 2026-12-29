//! The webhook of each app's Git source (migration 0012, ADR 0014): a
//! secret sealed with its own key, and the deliveries it took in the last
//! 7 days.
//!
//! A push that passes the webhook's check is recorded and queued in one
//! transaction: a delivery seen before queues nothing, a Git deployment
//! that still waits takes the push (it fetches the branch when it starts),
//! and a full queue records nothing, so the Git host's retry can try again.

use rakitra_auth::WebhookSecret;
use rakitra_core::{
    AppId, AuditEventId, DeploymentId, GitBranch, WebhookDelivery, WebhookProvider,
};
use rakitra_crypto::{KeyId, Keyring, sealed_key_id};
use rusqlite::params;
use secrecy::ExposeSecret as _;

use crate::database::now_unix_ms;
use crate::deploys::{Deployment, DeploymentKind, DeploymentState, MAX_QUEUED_DEPLOYMENTS};
use crate::env::Rekeyed;
use crate::git::find_git_source;
use crate::model::Actor;
use crate::repository::{change, find, one};
use crate::sealed::{MAX_REKEY_BATCHES, PerOwner, REKEY_BATCH, stored_key_id};
use crate::workload::{self, parse, target};
use crate::{Database, DbError, sql};

const _: () = assert!(rakitra_auth::WEBHOOK_SECRET_LEN == rakitra_crypto::WEBHOOK_SECRET_LEN);

/// How long a delivery is remembered: 7 days, in milliseconds.
pub const WEBHOOK_DELIVERY_KEPT_MS: i64 = 7 * 24 * 60 * 60 * 1000;

/// Deliveries one purge transaction removes at most.
pub(crate) const PURGE_BATCH: i64 = 5000;

/// Purge transactions one call runs at most.
pub(crate) const MAX_PURGE_BATCHES: usize = 1000;

/// Webhook secrets, for key rotation.
static GIT_WEBHOOKS: PerOwner<AppId> = PerOwner {
    key_id: "git webhook key id",
    key_counts: sql::GIT_WEBHOOK_KEY_COUNTS,
    key_samples: sql::GIT_WEBHOOK_KEY_SAMPLES,
    stale: sql::GIT_WEBHOOK_STALE,
    rekey: sql::REKEY_GIT_WEBHOOK,
    action: "git_source.webhook.rekey",
    plural: "webhook secrets",
    opens: |keyring, app, sealed| keyring.open_webhook_secret(app, sealed).is_ok(),
    reseal: |keyring, app, sealed| {
        let secret = keyring.open_webhook_secret(app, sealed).ok()?;
        Some(keyring.seal_webhook_secret(app, secret.expose_secret()))
    },
};

/// What a push did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebhookPush {
    /// The delivery was taken before: nothing changed.
    Duplicate,
    /// A Git deployment of the app was already waiting and takes the push.
    Coalesced(DeploymentId),
    /// A Git deployment was queued for the push.
    Queued(Deployment),
}

/// The columns of [`sql::GIT_WEBHOOK`].
type GitWebhookRow = (String, i64, Vec<u8>);

impl Database {
    /// Sets the webhook secret of an app's Git source, in place of the one
    /// it had, sealed with the keyring's active key.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown app or one without a Git
    /// source, [`DbError::Crypto`] when the secret cannot be sealed, and
    /// the errors of writing.
    pub async fn set_git_webhook(
        &self,
        actor: &Actor,
        keyring: &Keyring,
        app_id: AppId,
        secret: &WebhookSecret,
    ) -> Result<(), DbError> {
        let sealed = keyring.seal_webhook_secret(app_id, secret.expose_secret())?;
        let key_id = i64::from(keyring.active().get());
        let (actor, now) = (actor.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "git_source.webhook_set", now, |tx| {
                let key = app_id.to_string();
                let app = find(tx, sql::APP, [&key], workload::app, "app")?;
                if find_git_source(tx, &key)?.is_none() {
                    return Err(DbError::NotFound { what: "git source" });
                }
                tx.execute(sql::SET_GIT_WEBHOOK, params![key, sealed, key_id, now])?;
                Ok(((), target(app.name.as_str(), &app.id)))
            })
        })
        .await
    }

    /// Deletes the webhook of an app's Git source. The deliveries it took
    /// stay until they are 7 days old.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown app or one without a webhook,
    /// and the errors of writing.
    pub async fn delete_git_webhook(&self, actor: &Actor, app_id: AppId) -> Result<(), DbError> {
        let (actor, now) = (actor.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "git_source.webhook_delete", now, |tx| {
                let key = app_id.to_string();
                let app = find(tx, sql::APP, [&key], workload::app, "app")?;
                if tx.execute(sql::DELETE_GIT_WEBHOOK, [&key])? == 0 {
                    return Err(DbError::NotFound {
                        what: "git webhook",
                    });
                }
                Ok(((), target(app.name.as_str(), &app.id)))
            })
        })
        .await
    }

    /// The branch of an app's Git source and its webhook secret opened
    /// with `keyring`, or `None` for an unknown app or one without a
    /// webhook: a caller that checks a delivery tells neither apart.
    ///
    /// # Errors
    ///
    /// [`DbError::Crypto`] for a secret that does not open (its key
    /// missing or wrong, or its bytes changed), [`DbError::Corrupt`] for a
    /// row that does not decode, and the errors of reading.
    pub async fn git_webhook(
        &self,
        keyring: &Keyring,
        app_id: AppId,
    ) -> Result<Option<(GitBranch, WebhookSecret)>, DbError> {
        let key = app_id.to_string();
        let found = self
            .read(move |conn| {
                one(
                    conn,
                    sql::GIT_WEBHOOK,
                    [&key],
                    |(branch, key_id, sealed): GitWebhookRow| {
                        let branch: GitBranch = parse(&branch, "git source branch")?;
                        let key_id = stored_key_id(key_id, "git webhook key id")?;
                        if sealed_key_id(&sealed).ok() != Some(key_id) {
                            return Err(DbError::Corrupt {
                                what: "git webhook",
                            });
                        }
                        Ok((branch, sealed))
                    },
                )
            })
            .await?;
        let Some((branch, sealed)) = found else {
            return Ok(None);
        };
        let secret = keyring.open_webhook_secret(app_id, &sealed)?;
        Ok(Some((branch, WebhookSecret::new(secret))))
    }

    /// Records a push `delivery` from `provider` to an app's webhook and,
    /// unless it was taken before, has a Git deployment do it: the last
    /// deployment waiting, when it is a Git one, or a new one with a
    /// `deployment.create` event of `actor`. A push taken by a waiting
    /// deployment writes a `deployment.coalesce` event naming it. A Git
    /// deployment with a rollback or upload queued after it never takes a
    /// push, which would then run before them and be undone.
    ///
    /// `actor` is the webhook's (`webhook` from `github` or `gitlab`):
    /// one in sudo mode is refused, as nothing here checks its session.
    ///
    /// # Errors
    ///
    /// [`DbError::Invalid`] for an actor in sudo mode;
    /// [`DbError::NotFound`] for an unknown app, or one without a Git
    /// source (`"git source"`) or webhook (`"git webhook"`), which may
    /// have gone since the delivery was checked; [`DbError::Full`] when
    /// 10 deployments already wait, recording nothing; and the errors of
    /// writing.
    pub async fn record_webhook_push(
        &self,
        actor: &Actor,
        app_id: AppId,
        provider: WebhookProvider,
        delivery: &WebhookDelivery,
    ) -> Result<WebhookPush, DbError> {
        if actor.sudo.is_some() {
            return Err(DbError::Invalid {
                what: "actor",
                rule: "a webhook acts without a session",
            });
        }
        let (actor, delivery) = (actor.clone(), delivery.clone());
        let queued = Deployment {
            id: DeploymentId::generate(),
            app_id,
            release_id: None,
            kind: DeploymentKind::Git,
            image: None,
            state: DeploymentState::Queued,
            failure: None,
            actor: actor.name.clone(),
            created_at_unix_ms: now_unix_ms(),
            finished_at_unix_ms: None,
        };
        self.write(move |conn| {
            let now = queued.created_at_unix_ms;
            let tx = conn.transaction()?;
            let app = app_id.to_string();
            let owner = find(&tx, sql::APP, [&app], workload::app, "app")?;
            if find_git_source(&tx, &app)?.is_none() {
                return Err(DbError::NotFound { what: "git source" });
            }
            let hooked: bool = tx.query_row(sql::GIT_WEBHOOK_EXISTS, [&app], |row| row.get(0))?;
            if !hooked {
                return Err(DbError::NotFound {
                    what: "git webhook",
                });
            }
            let row = params![app, provider.as_str(), delivery.as_str(), now];
            if tx.execute(sql::INSERT_WEBHOOK_DELIVERY, row)? == 0 {
                return Ok(WebhookPush::Duplicate);
            }
            let waiting = one(
                &tx,
                sql::LAST_QUEUED_GIT_DEPLOYMENT,
                [&app],
                |(id,): (String,)| parse::<DeploymentId>(&id, "deployment id"),
            )?;
            let (done, action, about) = if let Some(waiting) = waiting {
                (
                    WebhookPush::Coalesced(waiting),
                    "deployment.coalesce",
                    waiting,
                )
            } else {
                let count: i64 = tx.query_row(sql::QUEUED_COUNT, [&app], |row| row.get(0))?;
                if usize::try_from(count).unwrap_or(usize::MAX) >= MAX_QUEUED_DEPLOYMENTS {
                    return Err(DbError::Full {
                        what: "app",
                        of: "queued deployments",
                        max: MAX_QUEUED_DEPLOYMENTS,
                    });
                }
                let id = queued.id.to_string();
                let no_image = None::<String>;
                let row = params![id, app, None::<String>, "git", queued.actor, now, no_image];
                tx.execute(sql::INSERT_DEPLOYMENT, row)?;
                let about = queued.id;
                (WebhookPush::Queued(queued), "deployment.create", about)
            };
            let event = params![
                AuditEventId::generate().to_string(),
                now,
                actor.name,
                action,
                target(owner.name.as_str(), &about),
                actor.source
            ];
            tx.execute(sql::APPEND_AUDIT, event)?;
            tx.commit()?;
            Ok(done)
        })
        .await
    }

    /// Forgets the deliveries received more than 7 days ago, 5000 a
    /// transaction, at most 1000 transactions a call; returns how many.
    ///
    /// # Errors
    ///
    /// The errors of writing. Batches already done stay done.
    pub async fn purge_webhook_deliveries(&self) -> Result<u64, DbError> {
        let (removed, _) = self
            .purge_webhook_deliveries_in(PURGE_BATCH, MAX_PURGE_BATCHES)
            .await?;
        Ok(removed)
    }

    /// [`Self::purge_webhook_deliveries`] with batches of `batch` rows, at
    /// most `max_batches` of them. Returns the deliveries removed and the
    /// batches run, the last one included even when it removed nothing.
    pub(crate) async fn purge_webhook_deliveries_in(
        &self,
        batch: i64,
        max_batches: usize,
    ) -> Result<(u64, usize), DbError> {
        let before = now_unix_ms().saturating_sub(WEBHOOK_DELIVERY_KEPT_MS);
        let mut total: u64 = 0;
        let mut batches: usize = 0;
        while batches < max_batches {
            let removed = self
                .write(move |conn| {
                    Ok(conn.execute(sql::PURGE_WEBHOOK_DELIVERIES, params![before, batch])?)
                })
                .await?;
            batches = batches.saturating_add(1);
            total = total.saturating_add(u64::try_from(removed).unwrap_or(u64::MAX));
            if i64::try_from(removed).unwrap_or(i64::MAX) < batch {
                break;
            }
        }
        Ok((total, batches))
    }

    /// Records `delivery` from `provider` to an app's webhook as received
    /// at `at_unix_ms`, queueing nothing, for tests of code that purges
    /// deliveries. Only with the `testing` feature, which a release build
    /// never has.
    ///
    /// # Errors
    ///
    /// The errors of writing, an unknown app among them.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub async fn record_webhook_delivery_at(
        &self,
        app_id: AppId,
        provider: WebhookProvider,
        delivery: &WebhookDelivery,
        at_unix_ms: i64,
    ) -> Result<(), DbError> {
        let row = (app_id.to_string(), provider.as_str(), delivery.clone());
        self.write(move |conn| {
            let (app, provider, delivery) = &row;
            conn.execute(
                sql::INSERT_WEBHOOK_DELIVERY,
                params![app, provider, delivery.as_str(), at_unix_ms],
            )?;
            Ok(())
        })
        .await
    }

    /// How many webhook secrets each key seals, lowest key id first.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a key id that does not decode, and the
    /// errors of reading.
    pub async fn git_webhook_key_counts(&self) -> Result<Vec<(KeyId, u64)>, DbError> {
        self.per_owner_key_counts(&GIT_WEBHOOKS).await
    }

    /// The keys, lowest id first, that open none of up to three webhook
    /// secrets sealed with them, as [`Self::env_keys_that_fail`] does for
    /// env vars.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a key id out of range, and the errors of
    /// reading. A row whose app id does not decode counts as one that does
    /// not open.
    pub async fn git_webhook_keys_that_fail(
        &self,
        keyring: &Keyring,
    ) -> Result<Vec<KeyId>, DbError> {
        self.per_owner_keys_that_fail(&GIT_WEBHOOKS, keyring).await
    }

    /// Re-seals with the keyring's active key every webhook secret sealed
    /// with another key, in batches of 100, each one transaction with a
    /// `git_source.webhook.rekey` event (actor `rakitrad`, source
    /// `rotation`). A secret that does not open is left as it is and
    /// counted in [`Rekeyed::unopened`]; one set again meanwhile is not
    /// overwritten.
    ///
    /// # Errors
    ///
    /// [`DbError::Crypto`] when a secret cannot be sealed again, and the
    /// errors of reading and writing; batches already done stay done.
    pub async fn rekey_git_webhooks(&self, keyring: &Keyring) -> Result<Rekeyed, DbError> {
        self.rekey_git_webhooks_in(keyring, REKEY_BATCH, MAX_REKEY_BATCHES)
            .await
    }

    /// [`Self::rekey_git_webhooks`] with batches of `batch` rows, at most
    /// `max_batches` of them.
    pub(crate) async fn rekey_git_webhooks_in(
        &self,
        keyring: &Keyring,
        batch: i64,
        max_batches: usize,
    ) -> Result<Rekeyed, DbError> {
        self.rekey_per_owner(&GIT_WEBHOOKS, keyring, batch, max_batches)
            .await
    }
}
