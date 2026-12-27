//! Asks rakitrad for what the page shows.

use std::time::Instant;

use rakitra_api::{
    APP_DEPLOYMENTS_PATH, APP_LOGS_PATH, APP_RELEASES_PATH, APP_USAGE_PATH, APPS_PATH, AppListings,
    AppUsageInfo, BuildLogChunk, DEPLOYMENT_BUILD_LOG_PATH, Deployments, Logs, Releases,
};
use rakitra_client::{Client, Error};

use super::app::{self, LOG_LINES};
use super::apps;
use super::screen::{Page, Tab};
use super::state::State;
use crate::call::path;

pub(super) async fn load(client: &mut Client, state: &mut State) -> Result<(), Error> {
    state.loaded = Instant::now();
    let content = match state.page.clone() {
        Page::Apps => {
            let listings: AppListings = client.get(APPS_PATH).await?;
            state.apps = listings.apps;
            state.queue = state.apps.iter().cloned().collect();
            apps::content(&state.apps, &state.stats)
        }
        Page::App(shown, Tab::Logs) => {
            let path = path(APP_LOGS_PATH, &shown.id)?;
            let logs: Logs = client.get(&format!("{path}?lines={LOG_LINES}")).await?;
            app::logs(&logs.entries)
        }
        Page::App(shown, Tab::Deployments) => {
            let found: Deployments = client.get(&path(APP_DEPLOYMENTS_PATH, &shown.id)?).await?;
            app::deployments(&found.deployments)
        }
        Page::App(shown, Tab::Releases) => {
            let found: Releases = client.get(&path(APP_RELEASES_PATH, &shown.id)?).await?;
            app::releases(&found.releases)
        }
        Page::Build(_, deployment) => {
            let path = path(DEPLOYMENT_BUILD_LOG_PATH, &deployment)?;
            let chunk: BuildLogChunk = client
                .get(&format!("{path}?offset={}", state.build.next))
                .await?;
            state.build.add(&chunk);
            state.build.content()
        }
    };
    state.show(content);
    Ok(())
}

/// Asks what one app of the queue uses and how its last deployment went.
pub(super) async fn measure(client: &mut Client, state: &mut State) -> Result<(), Error> {
    let Some(listing) = state.queue.pop_front() else {
        return Ok(());
    };
    let usage: AppUsageInfo = client.get(&path(APP_USAGE_PATH, &listing.id)?).await?;
    let newest: Deployments = client
        .get(&format!(
            "{}?limit=1",
            path(APP_DEPLOYMENTS_PATH, &listing.id)?
        ))
        .await?;
    let stats = state.stats.entry(listing.id).or_default();
    stats.read(usage);
    stats.deployed(newest.deployments.first());
    if state.page == Page::Apps {
        let content = apps::content(&state.apps, &state.stats);
        state.show(content);
    }
    Ok(())
}
