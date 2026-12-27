//! Containers that read secrets or configs (ADR 0052). Their files are in
//! memory, so rakitrad writes them again before a start, and after a reboot
//! writes them and starts the containers that should run.

use std::time::Duration;

use rakitra_api::ErrorCode;
use rakitra_db::{Actor, ContainerItemsRecord, Server};
use rakitra_ipc::helper::{HelperRequest, HelperResponse};
use rakitra_ipc::{ActionTarget, ContainerAction, ContainerItem, Engine, ResourceName};
use tracing::{error, warn};

use super::{App, ask, ceiling, engine_word, item_writes};

/// How often the files are looked at.
const EVERY: Duration = Duration::from_secs(60);

fn engine_of(word: &str) -> Option<Engine> {
    match word {
        "docker" => Some(Engine::Docker),
        "podman" => Some(Engine::Podman),
        _ => None,
    }
}

/// The name of a recorded container and what it uses, as the helper takes
/// them. `None` for a row changed outside Rakitra.
fn parsed(record: &ContainerItemsRecord) -> Option<(Engine, ResourceName, Vec<ContainerItem>)> {
    let items = record
        .items
        .iter()
        .map(|(kind, name)| ContainerItem {
            kind: *kind,
            name: name.clone(),
        })
        .collect();
    Some((
        engine_of(&record.engine)?,
        record.container.parse().ok()?,
        items,
    ))
}

/// Writes the files of `record` again.
async fn rewrite(
    app: &App,
    server: &Server,
    record: &ContainerItemsRecord,
) -> Result<(), ErrorCode> {
    let (engine, container, items) = parsed(record).ok_or(ErrorCode::Internal)?;
    for request in item_writes(app, server, engine, &container, &items).await? {
        match ask(app, server, request).await? {
            HelperResponse::Done => {}
            _ => return Err(ErrorCode::Internal),
        }
    }
    Ok(())
}

/// The recorded containers an action on `name` reaches.
async fn reached(
    app: &App,
    server: &Server,
    (engine, target, name): (Engine, ActionTarget, &ResourceName),
) -> Result<Vec<ContainerItemsRecord>, ErrorCode> {
    let records = app.database.container_items().await.map_err(|cause| {
        error!(error = %cause, "reading what containers use failed");
        ErrorCode::Unavailable
    })?;
    Ok(records
        .into_iter()
        .filter(|record| record.server == server.id && record.engine == engine_word(engine))
        .filter(|record| match target {
            ActionTarget::Container => record.is_named(name.as_str()),
            ActionTarget::Pod => record.pod.as_deref() == Some(name.as_str()),
        })
        .collect())
}

/// Writes the files again before a start or restart, and gives back the
/// records the action reaches.
pub(super) async fn before_action(
    app: &App,
    server: &Server,
    what: (Engine, ActionTarget, &ResourceName),
    action: ContainerAction,
) -> Result<Vec<ContainerItemsRecord>, ErrorCode> {
    let records = reached(app, server, what).await?;
    if matches!(action, ContainerAction::Start | ContainerAction::Restart) {
        for record in &records {
            rewrite(app, server, record).await?;
        }
    }
    Ok(records)
}

/// Notes what an action that was done means for later starts.
pub(super) async fn after_action(
    app: &App,
    records: &[ContainerItemsRecord],
    action: ContainerAction,
) {
    for record in records {
        let (server, engine, container) = (record.server, &record.engine, &record.container);
        let noted = match action {
            ContainerAction::Remove => {
                app.database
                    .forget_container_items(server, engine, container)
                    .await
            }
            _ => {
                let stopped = action == ContainerAction::Stop;
                app.database
                    .set_container_stopped(server, engine, container, stopped)
                    .await
            }
        };
        if let Err(cause) = noted {
            error!(error = %cause, "recording what a container uses failed");
        }
    }
}

/// Puts back the files of one container when they are gone.
async fn put_back(app: &App, record: &ContainerItemsRecord) -> Result<(), ErrorCode> {
    let server = app
        .database
        .server(record.server)
        .await
        .map_err(|_| ErrorCode::Unavailable)?
        .ok_or(ErrorCode::Unavailable)?;
    let (engine, container, items) = parsed(record).ok_or(ErrorCode::Internal)?;
    let asked = HelperRequest::ContainerItems {
        engine,
        container: container.clone(),
        items,
    };
    match ask(app, &server, asked).await {
        Ok(HelperResponse::ItemsPresent { all: true }) => return Ok(()),
        Ok(HelperResponse::ItemsPresent { all: false }) => {}
        Ok(_) => return Err(ErrorCode::Internal),
        // The container is gone.
        Err(ErrorCode::NotFound) => {
            return app
                .database
                .forget_container_items(record.server, &record.engine, &record.container)
                .await
                .map_err(|_| ErrorCode::Unavailable);
        }
        Err(code) => return Err(code),
    }
    rewrite(app, &server, record).await?;
    if !record.restarts || record.stopped {
        return Ok(());
    }
    let request = HelperRequest::ContainerAction {
        engine,
        target: ActionTarget::Container,
        name: container,
        action: ContainerAction::Start,
        ceiling: ceiling(false),
    };
    let started = ask(app, &server, request).await;
    let outcome = if started.is_ok() { "done" } else { "failed" };
    let target = format!(
        "{} {} {} {outcome}",
        server.name, record.engine, record.container
    );
    if let Ok(actor) = Actor::new("rakitrad", "timer")
        && let Err(cause) = app
            .database
            .record_host_change(&actor, "server.container.start", &target)
            .await
    {
        error!(error = %cause, "recording a container action failed");
    }
    started.map(|_| ())
}

/// Looks every minute, for as long as rakitrad runs.
pub(crate) async fn keep_containers(app: App) {
    loop {
        match app.database.container_items().await {
            Ok(records) => {
                for record in records {
                    if let Err(code) = put_back(&app, &record).await {
                        warn!(
                            container = %record.container,
                            ?code,
                            "a container's secrets and configs could not be put back"
                        );
                    }
                }
            }
            Err(cause) => error!(error = %cause, "reading what containers use failed"),
        }
        tokio::time::sleep(EVERY).await;
    }
}
