//! Uploads that are still being received (migration 0009, ADR 0011
//! amendment 3.5a).
//!
//! An upload is queued before its archive is read, so that recovery never
//! removes the source it writes, and is marked as still being received, so
//! that the deploy engine does not take it before its source is complete.
//! It is then either received, and waits like any other deployment, or
//! fails while still queued. A start fails every upload left being
//! received by the process before it.

use rakitra_core::{AppId, DeploymentId};
use rusqlite::params;

use crate::database::now_unix_ms;
use crate::deploys::{deployment, deployment_target, find_deployment};
use crate::model::Actor;
use crate::repository::{change, rows};
use crate::{
    Database, DbError, Deployment, DeploymentFailure, DeploymentKind, DeploymentState, sql,
};

/// Whether `id` is an upload still being received.
fn is_receiving(conn: &rusqlite::Connection, id: DeploymentId) -> Result<bool, DbError> {
    let found = rows(
        conn,
        sql::IS_RECEIVING_UPLOAD,
        [id.to_string()],
        |(found,): (bool,)| Ok(found),
    )?;
    Ok(found == [true])
}

/// The error for a deployment that is not an upload being received.
const fn not_receiving() -> DbError {
    DbError::Invalid {
        what: "deployment",
        rule: "only an upload being received",
    }
}

impl Database {
    /// Queues an upload of `app_id` whose archive is about to be received:
    /// the deploy engine leaves it until [`Database::upload_received`].
    ///
    /// # Errors
    ///
    /// As [`Database::queue_deployment`].
    pub async fn queue_upload(&self, actor: &Actor, app_id: AppId) -> Result<Deployment, DbError> {
        self.queue(actor, app_id, DeploymentKind::Upload, None, true)
            .await
    }

    /// Marks an upload's source as complete: it waits in the queue like
    /// any other deployment from now on. Not audited: the upload was when
    /// it was queued.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown deployment,
    /// [`DbError::Invalid`] for one that is not an upload being received,
    /// and the errors of writing.
    pub async fn upload_received(&self, id: DeploymentId) -> Result<(), DbError> {
        self.write(move |conn| {
            let tx = conn.transaction()?;
            find_deployment(&tx, id)?;
            if !is_receiving(&tx, id)? {
                return Err(not_receiving());
            }
            tx.execute(sql::DELETE_RECEIVING_UPLOAD, [id.to_string()])?;
            tx.commit()?;
            Ok(())
        })
        .await
    }

    /// Fails an upload whose source never came complete, with `failure`.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown deployment,
    /// [`DbError::Invalid`] for one that is not an upload being received,
    /// and the errors of writing.
    pub async fn fail_upload(
        &self,
        actor: &Actor,
        id: DeploymentId,
        failure: DeploymentFailure,
    ) -> Result<Deployment, DbError> {
        let (actor, now) = (actor.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "deployment.fail", now, |tx| {
                let found = find_deployment(tx, id)?;
                if !is_receiving(tx, id)? {
                    return Err(not_receiving());
                }
                fail_receiving(tx, found, failure, now)
            })
        })
        .await
    }

    /// Fails, as interrupted, every upload still being received: at start,
    /// before the API opens, these are the uploads the process before cut
    /// short. Each is audited on its own.
    ///
    /// # Errors
    ///
    /// The errors of reading and writing; uploads failed before the error
    /// stay failed.
    pub async fn fail_unreceived_uploads(&self, actor: &Actor) -> Result<Vec<Deployment>, DbError> {
        let receiving = self
            .read(|conn| rows(conn, sql::RECEIVING_UPLOADS, params![], deployment))
            .await?;
        let mut failed = Vec::with_capacity(receiving.len());
        for upload in receiving {
            failed.push(
                self.fail_upload(actor, upload.id, DeploymentFailure::Interrupted)
                    .await?,
            );
        }
        Ok(failed)
    }
}

/// Fails `found`, an upload being received, in `tx`: its mark goes, then
/// it ends. The audit target.
fn fail_receiving(
    tx: &rusqlite::Connection,
    mut found: Deployment,
    failure: DeploymentFailure,
    now: i64,
) -> Result<(Deployment, String), DbError> {
    let id = found.id.to_string();
    tx.execute(sql::DELETE_RECEIVING_UPLOAD, [&id])?;
    let failed = DeploymentState::Failed.as_str();
    tx.execute(
        sql::FINISH_DEPLOYMENT,
        params![id, failed, failure.as_str(), now],
    )?;
    found.state = DeploymentState::Failed;
    found.failure = Some(failure);
    found.finished_at_unix_ms = Some(now);
    let target = format!("{}: {}", deployment_target(tx, &found)?, failure.as_str());
    Ok((found, target))
}
