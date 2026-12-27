//! Deployments of an app on a worker, through a scripted fleet, with one of
//! the worker's answers at a time failing or answering something else.

use std::sync::atomic::{AtomicUsize, Ordering};

use rakitra_ipc::helper::HelperResponse;
use rakitra_link::{DiskOutcome, DiskRequest, Outcome};

use super::*;
use crate::deploy::plan::{plan_compose, plan_source, services_to_wire};
use crate::fleet::{Fleet, Outgoing, Task};

const FAR: i64 = 1 << 50;

/// How the chosen answer goes wrong.
#[derive(Clone, Copy, Debug)]
enum Fault {
    Refused,
    Other,
}

/// What the worker answers when all is well.
#[derive(Clone, Default)]
struct Plans {
    plan: Option<rakitra_link::WirePlan>,
    services: Option<rakitra_core::Services<rakitra_link::WireImageSource>>,
}

fn answer(call: Outgoing, plans: &Plans, fault: Option<Fault>) {
    match call.task.clone() {
        Task::Disk(request) => {
            let outcome = match fault {
                Some(Fault::Refused) => DiskOutcome::Failed {
                    reason: "no".to_owned(),
                },
                Some(Fault::Other) => DiskOutcome::Busy,
                None => match request {
                    DiskRequest::Units => DiskOutcome::Units { units: Vec::new() },
                    DiskRequest::Status { .. } => DiskOutcome::Status {
                        state: "active".to_owned(),
                        sub_state: "running".to_owned(),
                        main_pid: Some(1),
                        restarts: 0,
                    },
                    DiskRequest::PlanImage { .. } => DiskOutcome::Dockerfile {
                        path: "Dockerfile".parse().unwrap(),
                    },
                    DiskRequest::PlanCompose { .. } => match plans.services.clone() {
                        Some(services) => DiskOutcome::Services { services },
                        None => DiskOutcome::Done,
                    },
                    DiskRequest::Plan { .. } => match plans.plan.clone() {
                        Some(plan) => DiskOutcome::Planned { plan },
                        None => DiskOutcome::Done,
                    },
                    _ => DiskOutcome::Done,
                },
            };
            call.finish_disk(outcome);
        }
        Task::Helper(request) => {
            let response = match fault {
                Some(Fault::Refused) => HelperResponse::Failed {
                    reason: HelperFailure::Io,
                },
                Some(Fault::Other) => HelperResponse::Pong,
                None => match request {
                    HelperRequest::PullImage { .. } | HelperRequest::BuildImage { .. } => {
                        HelperResponse::Image {
                            digest: format!("sha256:{}", "a".repeat(64)).parse().unwrap(),
                        }
                    }
                    _ => HelperResponse::Done,
                },
            };
            call.finish(Outcome::Answered { response });
        }
        Task::Proxy(_) => drop(call),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Node,
    Binary,
    Rollback,
    Image,
    Compose,
}

/// Deploys an app of `kind` that lives on the worker `edge-1`, the worker's
/// answer number `bad` going wrong. Returns whether that answer was asked
/// for, and the deployment's state.
async fn deploy_on_worker(kind: Kind, bad: usize, fault: Fault) -> (bool, DeploymentState) {
    let mut f = fixture().await;
    let actor = owner();
    let db = f.db();
    let server = db
        .add_server(&actor, &"edge-1".parse().unwrap(), ServerRole::Worker)
        .await
        .unwrap();
    db.set_join_token(&actor, server.id, [1; 32], FAR)
        .await
        .unwrap();
    let key = rakitra_crypto::WorkerSecretKey::generate()
        .unwrap()
        .public()
        .unwrap();
    db.redeem_join_token(&actor, [1; 32], &"0".repeat(32), FAR - 1, *key.as_bytes())
        .await
        .unwrap();
    let container = |compose: bool| {
        rakitra_core::AppRuntime::Container(rakitra_core::Container {
            engine: rakitra_core::ContainerEngine::Podman,
            image: (!compose).then(|| NGINX.parse().unwrap()),
            compose,
            port: "80".parse().unwrap(),
            options: rakitra_core::ContainerOptions::default(),
        })
    };
    let new = NewApp {
        environment_id: f.app.environment_id,
        server_id: server.id,
        name: "edge".parse().unwrap(),
        memory: Some("128M".parse().unwrap()),
        cpu: None,
        runtime: match kind {
            Kind::Image => container(false),
            Kind::Compose => container(true),
            _ => rakitra_core::AppRuntime::Native,
        },
    };
    f.app = db.create_app(&actor, &new).await.unwrap();
    f.give_env(&f.app, "TOKEN").await;

    let mut plans = Plans::default();
    let deployment = match kind {
        Kind::Node => f.node_upload().await,
        Kind::Binary => f.binary_upload().await,
        Kind::Rollback => {
            let old = f.live_release(f.app.id).await;
            let _newer = f.live_release(f.app.id).await;
            f.rollback(old.id).await
        }
        Kind::Image => f.image_deployment(&f.app, None).await,
        Kind::Compose => f.compose_deployment(&f.app, VOLUME).await,
    };
    let layout = &f.deployer.layout;
    match kind {
        Kind::Node | Kind::Binary => {
            let planned = plan_source(
                layout,
                f.deployer.toolchains.as_ref(),
                &f.app.name,
                deployment.id,
            )
            .await
            .ok();
            plans.plan = planned.map(|planned| planned.to_wire());
        }
        Kind::Compose => {
            let services = plan_compose(layout, &f.app.name, deployment.id).await;
            plans.services = Some(services_to_wire(&services.ok().unwrap()).unwrap());
        }
        Kind::Rollback | Kind::Image => {}
    }

    let fleet = Fleet::new();
    let (_registration, mut incoming) = fleet.register(&"edge-1".parse().unwrap());
    let asked = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&asked);
    let worker = tokio::spawn(async move {
        while let Some(call) = incoming.recv().await {
            let number = count.fetch_add(1, Ordering::SeqCst);
            answer(call, &plans, (number == bad).then_some(fault));
        }
    });
    f.deployer = f.deployer.with_fleet(Some(fleet));

    f.deployer.drain().await;
    f.deployer.recover().await;
    f.deployer.clean_up().await;

    let state = f.stored(&deployment).await.state;
    worker.abort();
    (asked.load(Ordering::SeqCst) > bad, state)
}

/// Every answer of the worker goes wrong once: the deployment always ends
/// live or failed.
async fn walk(kind: Kind) {
    for fault in [Fault::Refused, Fault::Other] {
        let mut walked = false;
        for bad in 0..80 {
            let (reached, state) = deploy_on_worker(kind, bad, fault).await;

            assert!(
                matches!(state, DeploymentState::Live | DeploymentState::Failed),
                "{kind:?} {fault:?} {bad}: {state:?}"
            );
            if !reached {
                assert_eq!(state, DeploymentState::Live, "{kind:?}");
                walked = true;
                break;
            }
        }
        assert!(walked, "{kind:?}: more than 80 answers");
    }
}

#[tokio::test]
async fn a_node_app_on_a_worker_survives_any_answer() {
    walk(Kind::Node).await;
}

#[tokio::test]
async fn a_binary_on_a_worker_survives_any_answer() {
    walk(Kind::Binary).await;
}

#[tokio::test]
async fn a_rollback_on_a_worker_survives_any_answer() {
    walk(Kind::Rollback).await;
}

#[tokio::test]
async fn an_image_on_a_worker_survives_any_answer() {
    walk(Kind::Image).await;
}

#[tokio::test]
async fn a_compose_app_on_a_worker_survives_any_answer() {
    walk(Kind::Compose).await;
}
