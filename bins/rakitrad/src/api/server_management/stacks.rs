//! Stacks: the services of a Compose file, created as containers of one
//! network where each is reached by its name (ADR 0050). Every container is
//! checked as any other, and a stack that cannot be made whole is taken back.

use axum::Extension;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::Response;
use rakitra_api::{
    CreatedStack, ErrorBody, ErrorCode, ErrorDetail, NewContainerEnv, NewContainerPort,
    NewContainerVolume, NewServerContainer, NewServerStack, Secret,
};
use rakitra_build::{StackRestart, StackService};
use rakitra_core::ServiceName;
use rakitra_db::{Actor, ContainerItemsRecord, Server};
use rakitra_ipc::helper::{HelperRequest, HelperResponse, IMAGE_ANSWER_TIMEOUT};
use rakitra_ipc::{ActionTarget, ContainerAction, ContainerSpec, Engine, ResourceName};
use tracing::error;

use super::{
    App, answer, ask, ask_within, ceiling, container_spec, engine_word, failure, item_writes,
    record_of, server,
};
use crate::access::{Peer, ops};

/// The container of one service, or `None` when it cannot be one.
fn container_of(
    engine: &str,
    stack: &ServiceName,
    service: StackService,
) -> Option<(Engine, ContainerSpec)> {
    let name = service.service.name.as_str().to_owned();
    let restart = match service.restart {
        StackRestart::No => "no",
        StackRestart::OnFailure => "on_failure",
        StackRestart::UnlessStopped => "unless_stopped",
        StackRestart::Always => "always",
    };
    let new = NewServerContainer {
        engine: engine.to_owned(),
        name: format!("{stack}-{name}"),
        image: service.service.image.to_string(),
        args: service
            .service
            .command
            .iter()
            .map(|arg| arg.as_str().to_owned())
            .collect(),
        env: service
            .service
            .env
            .into_iter()
            .map(|var| {
                Some(NewContainerEnv {
                    name: var.name.as_str().to_owned(),
                    value: Secret::new(var.value?.as_str().to_owned()),
                })
            })
            .collect::<Option<_>>()?,
        ports: service
            .ports
            .iter()
            .map(|port| NewContainerPort {
                address: port.address.map(|address| address.to_string()),
                host: port.host,
                container: port.container,
                protocol: port.udp.then(|| "udp".to_owned()),
            })
            .collect(),
        volumes: service
            .service
            .volumes
            .iter()
            .map(|mount| NewContainerVolume {
                source: format!("{stack}_{}", mount.volume),
                target: mount.path.to_string(),
                read_only: mount.read_only,
            })
            .collect(),
        secrets: service.secrets,
        configs: service.configs,
        network: Some(stack.to_string()),
        pod: None,
        restart: Some(restart.to_owned()),
        memory_mib: None,
        privileged: false,
        capabilities: Vec::new(),
        host_network: false,
    };
    let (engine, mut spec) = container_spec(new)?;
    spec.alias = Some(name.parse().ok()?);
    spec.check().ok()?;
    Some((engine, spec))
}

async fn done(app: &App, server: &Server, request: HelperRequest) -> Result<(), ErrorCode> {
    match ask_within(app, server, request, IMAGE_ANSWER_TIMEOUT).await? {
        HelperResponse::Done | HelperResponse::Created { .. } => Ok(()),
        _ => Err(ErrorCode::Internal),
    }
}

/// Creates one container of the stack.
async fn make(
    app: &App,
    server: &Server,
    engine: Engine,
    spec: ContainerSpec,
    on_panel: bool,
) -> Result<(), ErrorCode> {
    for request in item_writes(app, server, engine, &spec.name, &spec.items).await? {
        match ask(app, server, request).await? {
            HelperResponse::Done => {}
            _ => return Err(ErrorCode::Internal),
        }
    }
    let record = record_of(server, engine, &spec);
    let request = HelperRequest::CreateContainer {
        engine,
        spec: Box::new(spec),
        ceiling: ceiling(on_panel),
    };
    match ask_within(app, server, request, IMAGE_ANSWER_TIMEOUT).await? {
        HelperResponse::Created { id } => {
            let record = ContainerItemsRecord {
                container_id: id,
                ..record
            };
            // Without the record its files are not put back after a reboot.
            if let Err(cause) = app.database.record_container_items(record).await {
                error!(error = %cause, "recording what a container uses failed");
            }
            Ok(())
        }
        _ => Err(ErrorCode::Internal),
    }
}

/// Removes what was made of a stack that could not be made whole. Volumes
/// stay, as they may hold data.
async fn take_back(
    app: &App,
    server: &Server,
    engine: Engine,
    (network, made): (&ResourceName, &[ResourceName]),
    on_panel: bool,
) {
    for name in made.iter().rev() {
        for action in [ContainerAction::Stop, ContainerAction::Remove] {
            let request = HelperRequest::ContainerAction {
                engine,
                target: ActionTarget::Container,
                name: name.clone(),
                action,
                ceiling: ceiling(on_panel),
            };
            if let Err(code) = done(app, server, request).await {
                error!(?code, container = %name, "taking back a stack failed");
            }
        }
        if let Err(cause) = app
            .database
            .forget_container_items(server.id, engine_word(engine), name.as_str())
            .await
        {
            error!(error = %cause, "forgetting what a container used failed");
        }
    }
    let request = HelperRequest::RemoveNetwork {
        engine,
        name: network.clone(),
    };
    if let Err(code) = done(app, server, request).await {
        error!(?code, "removing the network of a stack failed");
    }
}

/// Makes the network and then each container, in order.
async fn make_all(
    app: &App,
    server: &Server,
    engine: Engine,
    (network, specs): (&ResourceName, Vec<ContainerSpec>),
    on_panel: bool,
) -> Result<Vec<String>, ErrorCode> {
    let request = HelperRequest::CreateNetwork {
        engine,
        name: network.clone(),
        internal: false,
    };
    done(app, server, request).await?;
    let mut made = Vec::with_capacity(specs.len());
    for spec in specs {
        let name = spec.name.clone();
        if let Err(code) = make(app, server, engine, spec, on_panel).await {
            take_back(app, server, engine, (network, &made), on_panel).await;
            return Err(code);
        }
        made.push(name);
    }
    Ok(made.iter().map(ToString::to_string).collect())
}

async fn record(app: &App, actor: &Actor, target: &str) {
    if let Err(cause) = app
        .database
        .record_host_change(actor, "server.stack.create", target)
        .await
    {
        error!(error = %cause, "recording a creation failed");
    }
}

/// `POST /v1/servers/{id}/stacks`.
pub(in crate::api) async fn create_stack(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    request: Request,
) -> Response {
    let caller = caller!(app, peer, request.method(), request.headers());
    let permit = permit!(caller, app, ops::ManageResources);
    let uri = request.uri().clone();
    let server = match server(&app, &uri).await {
        Ok(server) => server,
        Err(code) => return failure(code),
    };
    let new = body!(request, NewServerStack);
    let Ok(stack) = new.name.parse::<ServiceName>() else {
        return failure(ErrorCode::BadRequest);
    };
    // The names Rakitra keeps for what it made for its apps.
    if stack.as_str().starts_with("rakitra") {
        return failure(ErrorCode::BadRequest);
    }
    let services = match rakitra_build::stack(&new.compose.expose()) {
        Ok(services) => services,
        // The message names the line and the rule, never the file's words.
        Err(why) => {
            let body = ErrorBody {
                error: ErrorDetail {
                    code: ErrorCode::BadRequest,
                    message: why.to_string(),
                },
            };
            return answer(StatusCode::BAD_REQUEST, &body);
        }
    };
    let Some(containers) = services
        .into_iter()
        .map(|service| container_of(&new.engine, &stack, service))
        .collect::<Option<Vec<_>>>()
    else {
        return failure(ErrorCode::BadRequest);
    };
    let Some(engine) = containers.first().map(|(engine, _)| *engine) else {
        return failure(ErrorCode::BadRequest);
    };
    let Ok(network) = stack.as_str().parse::<ResourceName>() else {
        return failure(ErrorCode::BadRequest);
    };
    let specs = containers.into_iter().map(|(_, spec)| spec).collect();
    let on_panel = caller.on_panel_socket();
    let made = make_all(&app, &server, engine, (&network, specs), on_panel).await;
    let outcome = match &made {
        Ok(_) => "done",
        Err(ErrorCode::Conflict | ErrorCode::NotFound) => "refused",
        Err(_) => "failed",
    };
    let target = format!("{} {} {stack} {outcome}", server.name, engine_word(engine));
    record(&app, permit.actor(), &target).await;
    match made {
        Ok(containers) => answer(
            StatusCode::CREATED,
            &CreatedStack {
                network: stack.to_string(),
                containers,
            },
        ),
        Err(code) => failure(code),
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn made(yaml: &str) -> Option<ContainerSpec> {
        let stack: ServiceName = "shop".parse().unwrap();
        let service = rakitra_build::stack(yaml).unwrap().remove(0);
        container_of("docker", &stack, service).map(|(_, spec)| spec)
    }

    #[test]
    fn a_service_becomes_a_container_of_the_stack() {
        let spec = made(
            "services:\n  db:\n    image: docker.io/library/postgres:17\n    \
             volumes: [data:/var/lib/postgresql/data]\nvolumes:\n  data:\n",
        )
        .unwrap();
        assert_eq!(spec.name.as_str(), "shop-db");
        assert_eq!(spec.alias.unwrap().as_str(), "db");
        assert_eq!(spec.network.unwrap().as_str(), "shop");
        assert_eq!(spec.volumes[0].source.as_str(), "shop_data");
    }

    #[test]
    fn an_unknown_engine_makes_no_container() {
        let yaml = "services:\n  web:\n    image: docker.io/library/nginx:1.27\n";
        let service = rakitra_build::stack(yaml).unwrap().remove(0);
        let stack: ServiceName = "shop".parse().unwrap();
        assert!(container_of("lxc", &stack, service).is_none());
    }
}
