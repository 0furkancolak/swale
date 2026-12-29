//! Finds the databases that run on this Mac, as docs/DISCOVERY.md says. It reads two lists, the containers of the
//! Docker engine and the listening ports, and never speaks to a database. Only `login` does, after a click.

mod client_files;
mod containers;
pub mod login;
mod programs;
mod started_with;

use std::{collections::HashSet, time::Duration};

use tokio::time::timeout;

pub use containers::ContainerAddress;

use crate::{
    connection_url::{self, ConnectionUrl},
    connections::{Connection, Environment, is_on_this_computer},
    products::Product,
};

/// Whoever does not answer by then is left out. Docker under load needs a second, and no page waits for this.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(2);
const HOST: &str = "localhost";
/// Ports of database servers for other languages than the one our driver speaks, or for a page of their own.
const OTHER_PORTS: [u16; 8] = [6334, 8001, 8080, 9000, 9004, 9005, 9009, 33060];

/// A database that seems to run on this Mac.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub name: String,
    pub product: &'static Product,
    /// Only the port says what it is.
    pub is_guess: bool,
    pub version: Option<String>,
    pub port: u16,
    /// The Docker Compose project that its container belongs to.
    pub project: Option<String>,
    /// The database itself is somewhere else.
    pub is_tunnel: bool,
    /// None for a program.
    pub container: Option<ContainerAddress>,
}

impl Found {
    /// Such as "PostgreSQL 17.11" or "Probably PostgreSQL".
    pub fn product_label(&self) -> String {
        let label = self.product.label();
        match &self.version {
            _ if self.is_guess => tr!("Probably %{label}", label),
            Some(version) => format!("{label} {version}"),
            None => label.to_owned(),
        }
    }

    pub fn address(&self) -> String {
        format!("{HOST}:{}", self.port)
    }

    pub fn url(&self) -> ConnectionUrl {
        ConnectionUrl {
            host: HOST.to_owned(),
            port: Some(self.port),
            user: self.product.usual_user().to_owned(),
            ..ConnectionUrl::new(self.product)
        }
    }

    /// The saved connection to the same place, whatever it calls this Mac.
    pub fn saved_in<'saved>(&self, connections: &'saved [Connection]) -> Option<&'saved Connection> {
        connections.iter().find(|connection| {
            let url = connection_url::parse(&connection.url).map(|pasted| pasted.url);
            let port = url.map(|url| url.port.unwrap_or(url.product.default_port()));
            let is_here = connection.ssh_server.is_empty() && is_on_this_computer(&connection.url);
            port == Some(self.port) && is_here
        })
    }
}

/// How a connection through a tunnel is marked. Its address says this Mac, though the database is elsewhere, so
/// only a name that looks like production says something.
pub fn environment_behind_tunnel(name: &str, url: &str) -> Option<Environment> {
    Environment::suggest(name, url).filter(|environment| *environment == Environment::Production)
}

/// Whether the database behind this port of this Mac surely runs here. Must run inside a tokio runtime.
pub async fn runs_here(port: u16) -> bool {
    let ports = tokio::task::spawn_blocking(programs::listening).await;
    ports.is_ok_and(|ports| programs::is_no_tunnel(&ports, port))
}

/// Those of one Compose project stand together. Must run inside a tokio runtime.
pub async fn find() -> Vec<Found> {
    #[cfg(any(test, all(feature = "driver", debug_assertions)))]
    if let Some(found) = PRETENDED.get() {
        return found.clone();
    }
    let ports = tokio::task::spawn_blocking(programs::listening);
    let (containers, ports) = tokio::join!(containers::list(), timeout(ANSWER_TIMEOUT, ports));
    let ports = ports.ok().and_then(Result::ok).unwrap_or_default();
    merge(containers, ports)
}

fn merge(containers: Vec<containers::Container>, ports: Vec<programs::Listener>) -> Vec<Found> {
    // A program such as ssh forwards them for some engines.
    let published: HashSet<u16> =
        containers.iter().flat_map(containers::Container::published_ports).collect();
    let mut found: Vec<Found> = containers.iter().filter_map(containers::Container::database).collect();
    let others: Vec<_> = ports.into_iter().filter(|port| !published.contains(&port.port)).collect();
    found.extend(programs::databases(&others));
    found.sort_by(|one, other| {
        (&one.project, &one.name, one.port).cmp(&(&other.project, &other.name, other.port))
    });
    // Two engines can list the same container.
    let mut seen = HashSet::new();
    found.retain(|found| seen.insert(found.port));
    found
}

/// The port to connect to, out of those that one server has. None when that is not clear.
fn port_for_driver<Port: Copy>(
    product: &Product,
    ports: &[Port],
    inner_port: impl Fn(&Port) -> u16,
) -> Option<Port> {
    if let Some(usual) = ports.iter().find(|port| inner_port(port) == product.default_port()) {
        return Some(*usual);
    }
    let mut possible = ports.iter().filter(|port| !OTHER_PORTS.contains(&inner_port(port)));
    let only = possible.next()?;
    possible.all(|port| inner_port(port) == inner_port(only)).then_some(*only)
}

#[cfg(any(test, all(feature = "driver", debug_assertions)))]
static PRETENDED: std::sync::OnceLock<Vec<Found>> = std::sync::OnceLock::new();

/// Finds these from now on, so a test does not depend on what runs on the Mac. Not part of a release build.
#[cfg(any(test, all(feature = "driver", debug_assertions)))]
pub fn always_find(found: Vec<Found>) {
    _ = PRETENDED.set(found);
}

#[cfg(test)]
mod tests;
