//! Keeps each server's connection rules as the database says they are
//! (ADR 0049).

use rakitra_core::ServerId;
use rakitra_db::{ConnectionTarget, ServerNetwork};
use rakitra_ipc::network::{Network, NetworkApp, NetworkConnection, NetworkTarget};
use tracing::warn;

use super::{Deployer, log_failure};

/// What the helper is sent for a server's rules.
fn wire(found: ServerNetwork) -> anyhow::Result<Network> {
    let ServerNetwork { apps, live } = found;
    let apps = apps
        .into_iter()
        .map(|networked| NetworkApp {
            engine: networked
                .app
                .runtime
                .container()
                .map(|container| container.engine),
            app: networked.app.name,
            strict: networked.strict,
            ports: networked.ports,
            connections: networked
                .connections
                .into_iter()
                .map(|connection| NetworkConnection {
                    name: connection.name,
                    port: connection.port,
                    target: match connection.target {
                        ConnectionTarget::App { id, name } => NetworkTarget::App {
                            app: name,
                            port: live.get(&id).copied(),
                        },
                        ConnectionTarget::Address(address) => NetworkTarget::Address { address },
                    },
                })
                .collect(),
        })
        .collect::<Vec<_>>();
    Ok(Network::try_from(apps)?)
}

impl Deployer {
    /// Sends the server `id` its rules, unless it has them already. One
    /// send at a time, each read from the database once it is its turn, so
    /// an older state never lands after a newer one.
    pub(super) async fn sync_network(&self, id: ServerId) -> anyhow::Result<()> {
        let _turn = self.network_turn.acquire().await?;
        let network = wire(self.database.server_network(id).await?)?;
        let unchanged = self
            .networks_sent
            .lock()
            .is_ok_and(|sent| sent.get(&id) == Some(&network));
        if unchanged {
            return Ok(());
        }
        let seat = self.seat_on(id).await?;
        seat.apply_connections(network.clone()).await?;
        if let Ok(mut sent) = self.networks_sent.lock() {
            sent.insert(id, network);
        }
        Ok(())
    }

    /// Sends every server its rules again, changed or not. The helper also
    /// makes rules from the units it finds, so removing one can change them
    /// (ADR 0049).
    pub(super) fn resend_networks(&self) {
        if let Ok(mut sent) = self.networks_sent.lock() {
            sent.clear();
        }
        self.network_wake.notify_one();
    }

    /// Brings every server's rules up to date; whether all of them are.
    async fn sync_networks(&self) -> bool {
        let servers = match self.database.servers().await {
            Ok(servers) => servers,
            Err(error) => {
                warn!(%error, "reading the servers for their connections failed");
                return false;
            }
        };
        let mut all = true;
        for server in servers {
            all &= log_failure(
                &format!("applying the connections on {}", server.name),
                self.sync_network(server.id).await,
            );
        }
        all
    }

    /// Syncs at the start and whenever told the rules changed, for ever.
    pub(super) async fn keep_networks(&self) {
        loop {
            if self.sync_networks().await {
                self.network_wake.notified().await;
            } else {
                tokio::select! {
                    () = self.network_wake.notified() => {}
                    () = tokio::time::sleep(self.retry) => {}
                }
            }
        }
    }
}
