//! Each app's Git source (migration 0010, ADR 0011 amendment 3.5c): the
//! repository and branch a `git` deployment fetches.
//!
//! Setting and deleting are stored with their audit event in one
//! transaction; the event names the app. The URL never holds credentials
//! (`GitUrl` refuses them), so it is safe to keep in plain text.

use rakitra_core::{AppId, GitBranch, GitUrl};
use rusqlite::{Connection, params};

use crate::database::now_unix_ms;
use crate::model::Actor;
use crate::repository::{change, find, one};
use crate::workload::{self, parse, target};
use crate::{Database, DbError, sql};

/// An app's Git source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitSource {
    /// The app it belongs to.
    pub app_id: AppId,
    /// The repository, `https` only, without credentials.
    pub url: GitUrl,
    /// The branch whose last commit is deployed.
    pub branch: GitBranch,
    /// When it was first set, in Unix milliseconds.
    pub created_at_unix_ms: i64,
    /// When it last changed, in Unix milliseconds.
    pub updated_at_unix_ms: i64,
}

/// The columns of `SELECT app_id, url, branch, created_at, updated_at FROM
/// git_sources`.
type GitSourceRow = (String, String, String, i64, i64);

/// Decodes a stored Git source.
fn git_source((app_id, url, branch, created, updated): GitSourceRow) -> Result<GitSource, DbError> {
    Ok(GitSource {
        app_id: parse(&app_id, "git source app id")?,
        url: parse(&url, "git source url")?,
        branch: parse(&branch, "git source branch")?,
        created_at_unix_ms: created,
        updated_at_unix_ms: updated,
    })
}

/// The Git source of the app `app`, if it has one.
pub(crate) fn find_git_source(conn: &Connection, app: &str) -> Result<Option<GitSource>, DbError> {
    one(conn, sql::GIT_SOURCE, [app], git_source)
}

impl Database {
    /// Sets an app's Git source, in place of the one it had.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown app, and the errors of writing.
    pub async fn set_git_source(
        &self,
        actor: &Actor,
        app_id: AppId,
        url: &GitUrl,
        branch: &GitBranch,
    ) -> Result<GitSource, DbError> {
        let (actor, now) = (actor.clone(), now_unix_ms());
        let (url, branch) = (url.clone(), branch.clone());
        self.write(move |conn| {
            change(conn, &actor, "git_source.set", now, |tx| {
                let key = app_id.to_string();
                let app = find(tx, sql::APP, [&key], workload::app, "app")?;
                let row = params![key, url.as_str(), branch.as_str(), now];
                let created: i64 = tx.query_row(sql::SET_GIT_SOURCE, row, |row| row.get(0))?;
                let set = GitSource {
                    app_id,
                    url,
                    branch,
                    created_at_unix_ms: created,
                    updated_at_unix_ms: now,
                };
                Ok((set, target(app.name.as_str(), &app.id)))
            })
        })
        .await
    }

    /// An app's Git source, if it has one.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown app, [`DbError::Corrupt`] for a
    /// row that does not decode, and the errors of reading.
    pub async fn git_source(&self, app_id: AppId) -> Result<Option<GitSource>, DbError> {
        let key = app_id.to_string();
        self.read(move |conn| {
            // Only reads; dropping it ends it.
            let snapshot = conn.unchecked_transaction()?;
            find(&snapshot, sql::APP, [&key], workload::app, "app")?;
            find_git_source(&snapshot, &key)
        })
        .await
    }

    /// Deletes an app's Git source.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown app or one without a Git
    /// source, and the errors of writing.
    pub async fn delete_git_source(&self, actor: &Actor, app_id: AppId) -> Result<(), DbError> {
        let (actor, now) = (actor.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "git_source.delete", now, |tx| {
                let key = app_id.to_string();
                let app = find(tx, sql::APP, [&key], workload::app, "app")?;
                if tx.execute(sql::DELETE_GIT_SOURCE, [&key])? == 0 {
                    return Err(DbError::NotFound { what: "git source" });
                }
                Ok(((), target(app.name.as_str(), &app.id)))
            })
        })
        .await
    }
}
