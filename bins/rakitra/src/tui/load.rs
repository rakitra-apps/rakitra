//! Asks rakitrad for what the page shows.

use std::time::Instant;

use rakitra_api::{
    APP_CONNECTIONS_PATH, APP_DEPLOYMENTS_PATH, APP_DOMAINS_PATH, APP_ENV_PATH, APP_LOGS_PATH,
    APP_RELEASES_PATH, APP_USAGE_PATH, APPS_PATH, AppListings, AppNetworkInfo, AppUsageInfo,
    BuildLogChunk, DEPLOYMENT_BUILD_LOG_PATH, Deployments, Domains, EnvVars, Logs, PANEL_PATH,
    PanelStatus, Releases,
};
use rakitra_api::{
    BACKUP_SCHEDULE_PATH, BACKUPS_PATH, Backups, DATABASE_BACKUPS_PATH, DATABASES_PATH,
    DatabaseBackups, Databases, OwnBackupSchedule,
};
use rakitra_client::{Client, Error};

use super::access;
use super::app::{self, LOG_LINES};
use super::apps;
use super::databases;
use super::screen::{AccountTab, Content, Page, Tab, Tone};
use super::server::{self, Engine, Kind, ServerRef};
use super::settings;
use super::state::State;
use crate::call::path;
use crate::engines::SLOW_ANSWER;
use rakitra_api::{
    ACCOUNT_PASSKEYS_PATH, ACCOUNT_TOKENS_PATH, ApiTokens, Environments, Grants,
    PROJECT_ENVIRONMENTS_PATH, PROJECT_GRANTS_PATH, PROJECTS_PATH, Passkeys, Projects, USERS_PATH,
    Users,
};
use rakitra_api::{
    ContainerLogs, InventoryList, ManagementInfo, SERVER_CONFIGS_PATH, SERVER_INVENTORY_PATH,
    SERVER_MANAGEMENT_PATH, SERVER_SECRETS_PATH, SERVER_SERVICES_PATH, SERVERS_PATH,
    ServerItemList, Servers, ServiceList,
};

/// The most things of one kind a page lists.
const MOST_LISTED: usize = 2000;

/// Everything `kind` of `server` holds. A page that does not move on ends
/// the list.
async fn listed(
    client: &mut Client,
    server: &ServerRef,
    kind: Kind,
    engine: Engine,
) -> Result<Content, Error> {
    if let Some(inventory) = kind.inventory() {
        let path = path(SERVER_INVENTORY_PATH, &server.id)?;
        let source = kind.engine(engine).unwrap_or(engine).name();
        let mut offset = 0;
        let mut items = Vec::new();
        loop {
            let query = format!("{path}?source={source}&kind={inventory}&offset={offset}");
            let page: InventoryList = client.get(&query).await?;
            items.extend(page.items);
            match page.next {
                Some(next) if next > offset && items.len() < MOST_LISTED => offset = next,
                _ => break,
            }
        }
        return Ok(server::inventory(kind, &items));
    }
    if kind == Kind::Services {
        let path = path(SERVER_SERVICES_PATH, &server.id)?;
        let mut offset = 0;
        let mut services = Vec::new();
        loop {
            let page: ServiceList = client.get(&format!("{path}?offset={offset}")).await?;
            services.extend(page.services);
            match page.next {
                Some(next) if next > offset && services.len() < MOST_LISTED => offset = next,
                _ => break,
            }
        }
        return Ok(server::services(&services));
    }
    let template = if kind == Kind::Configs {
        SERVER_CONFIGS_PATH
    } else {
        SERVER_SECRETS_PATH
    };
    let found: ServerItemList = client.get(&path(template, &server.id)?).await?;
    Ok(server::items(kind, &found.items))
}

/// The page of a server: its management level, then what it holds, or why
/// that cannot be listed.
async fn held(
    client: &mut Client,
    server: &ServerRef,
    kind: Kind,
    engine: Engine,
) -> Result<Content, Error> {
    let management: ManagementInfo = client
        .get(&path(SERVER_MANAGEMENT_PATH, &server.id)?)
        .await?;
    let mut content = match listed(client, server, kind, engine).await {
        Ok(content) => content,
        Err(Error::Api { status, detail }) if status != 401 => Content {
            lines: vec![(detail.message, Tone::Bad)],
            header: &["NAME"],
            rows: Vec::new(),
        },
        Err(error) => return Err(error),
    };
    let level = server::level_word(management.level);
    content
        .lines
        .insert(0, (format!("Management: {level}"), Tone::Muted));
    Ok(content)
}

/// The databases, or the backups of one of them or of all of them.
async fn stored(client: &mut Client, page: Page) -> Result<Content, Error> {
    Ok(match page {
        Page::Backups(Some(database)) => {
            let found: DatabaseBackups = client
                .get(&path(DATABASE_BACKUPS_PATH, &database.id)?)
                .await?;
            databases::backups(&found.backups, found.schedule, found.restore.as_ref())
        }
        Page::Backups(None) => {
            let found: Backups = client.get(BACKUPS_PATH).await?;
            let own: OwnBackupSchedule = client.get(BACKUP_SCHEDULE_PATH).await?;
            databases::backups(&found.backups, own.schedule, None)
        }
        _ => {
            let found: Databases = client.get(DATABASES_PATH).await?;
            databases::databases(&found.databases)
        }
    })
}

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
        Page::App(shown, Tab::Domains) => {
            let found: Domains = client.get(&path(APP_DOMAINS_PATH, &shown.id)?).await?;
            settings::domains(&found.domains)
        }
        Page::App(shown, Tab::Env) => {
            let found: EnvVars = client.get(&path(APP_ENV_PATH, &shown.id)?).await?;
            settings::vars(&found.env_vars)
        }
        Page::App(shown, Tab::Connections) => {
            let found: AppNetworkInfo = client.get(&path(APP_CONNECTIONS_PATH, &shown.id)?).await?;
            state.strict = Some(found.strict);
            settings::connections(&found)
        }
        Page::Panel => {
            let status: PanelStatus = client.get(PANEL_PATH).await?;
            let content = settings::panel(&status);
            state.panel = Some(status);
            content
        }
        page @ (Page::Databases | Page::Backups(_)) => stored(client, page).await?,
        Page::Users => {
            let found: Users = client.get(USERS_PATH).await?;
            access::users(&found)
        }
        Page::Members(project) => {
            let found: Environments = client
                .get(&path(PROJECT_ENVIRONMENTS_PATH, &project.id)?)
                .await?;
            state.places = found
                .environments
                .into_iter()
                .map(|environment| (environment.name, environment.id))
                .collect();
            let grants: Grants = client.get(&path(PROJECT_GRANTS_PATH, &project.id)?).await?;
            access::members(&grants, &state.places)
        }
        Page::Account(AccountTab::Tokens) => {
            let projects: Projects = client.get(PROJECTS_PATH).await?;
            state.places = projects
                .projects
                .into_iter()
                .map(|project| (project.name, project.id))
                .collect();
            let found: ApiTokens = client.get(ACCOUNT_TOKENS_PATH).await?;
            access::tokens(&found, &state.places)
        }
        Page::Account(AccountTab::Passkeys) => {
            let found: Passkeys = client.get(ACCOUNT_PASSKEYS_PATH).await?;
            access::passkeys(&found)
        }
        Page::Servers => {
            let found: Servers = client.get(SERVERS_PATH).await?;
            server::servers(&found.servers)
        }
        Page::Server(shown, kind, engine) => {
            // Whatever asks a server, or its worker, may take long.
            client.set_answer_timeout(SLOW_ANSWER);
            held(client, &shown, kind, engine).await?
        }
        Page::ServerLog(_, _, path) => {
            client.set_answer_timeout(SLOW_ANSWER);
            let logs: ContainerLogs = client.get(&format!("{path}?lines={LOG_LINES}")).await?;
            server::logs(&logs)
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
    let seen = state.stats.entry(listing.id).or_default();
    seen.read(usage);
    seen.deployed(newest.deployments.first());
    if state.page == Page::Apps {
        let content = apps::content(&state.apps, &state.stats);
        state.show(content);
    }
    Ok(())
}
