//! Connections that go through an SSH server. All databases of one server share one ssh, which stops with the last
//! of them.

use std::{
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    thread,
    time::Duration,
};

use anyhow::{Context as _, Result, anyhow};

use crate::{
    connection_url::{self, ConnectionUrl},
    connections::Connection,
    db::{Opening, Server},
    secrets::{self, Credentials, IsTunnelled, Secret},
    session_settings::Setting,
    ssh::{Route, Tunnel},
};

/// A server that is told nothing notes a broken connection in its log.
const TIME_TO_SAY_GOODBYE: Duration = Duration::from_secs(1);

#[derive(Clone, PartialEq, Eq)]
struct Destination {
    ssh_server: String,
    host: String,
    port: u16,
}

struct Use {
    /// The address of the `Server` in its `Arc`, which stays the same until it is dropped.
    server: usize,
    destination: Destination,
    tunnel: Arc<Tunnel>,
}

static IN_USE: Mutex<Vec<Use>> = Mutex::new(Vec::new());

/// Connects to `url` as the SSH server of the connection sees it. Must run inside a tokio runtime.
pub async fn connect(connection: &Connection, url: &str, credentials: &Credentials) -> Result<Arc<Server>> {
    let parsed = connection_url::parse(url).context(said!("This is not a valid connection URL"))?.url;
    // Says what does not work before ssh asks anyone for a key.
    parsed.through_local_port(0)?;
    let settings = connection.parse_session_settings()?;
    let destination = Destination {
        ssh_server: connection.ssh_server.clone(),
        port: parsed.port.unwrap_or(parsed.product.default_port()),
        host: parsed.host.clone(),
    };
    let wanted = destination.clone();
    let tunnel = tokio::task::spawn_blocking(move || shared_or_new(&wanted)).await??;

    let local = parsed.through_local_port(tunnel.local_port())?;
    let server =
        connect_to_local(&local, credentials, &settings).await.map_err(|error| match tunnel.messages() {
            // The driver only sees that the local port hangs up, and ssh knows why.
            Some(messages) => anyhow!("{error:#}. ssh says: {messages}"),
            None => error,
        })?;
    let server = Arc::new(server);
    in_use().push(Use { server: address_of(&server), destination, tunnel });
    Ok(server)
}

async fn connect_to_local(
    url: &ConnectionUrl,
    credentials: &Credentials,
    settings: &[Setting],
) -> Result<Server> {
    let url = secrets::url_for_driver(&url.to_url()?, credentials)?;
    let password = credentials.password.as_ref().map(Secret::expose);
    let opening = Opening { password, is_tunnelled: IsTunnelled::Yes, settings };
    Server::connect_with(url.expose(), &opening).await
}

fn shared_or_new(destination: &Destination) -> Result<Arc<Tunnel>> {
    let shared = in_use()
        .iter()
        .find(|used| used.destination == *destination && used.tunnel.is_alive())
        .map(|used| used.tunnel.clone());
    if let Some(tunnel) = shared {
        return Ok(tunnel);
    }
    #[cfg(all(feature = "driver", debug_assertions))]
    let config_file = std::env::var_os("SWALE_SSH_CONFIG").map(std::path::PathBuf::from);
    #[cfg(not(all(feature = "driver", debug_assertions)))]
    let config_file: Option<std::path::PathBuf> = None;
    let route = Route {
        destination: &destination.ssh_server,
        host: &destination.host,
        port: destination.port,
        config_file: config_file.as_deref(),
    };
    Ok(Arc::new(Tunnel::open(&route)?))
}

/// Whether ssh has stopped under this server. Drivers without a lasting connection do not notice.
pub fn is_broken(server: &Server) -> bool {
    in_use().iter().any(|used| used.server == address_of(server) && !used.tunnel.is_alive())
}

/// Called when a server is dropped. Stopping ssh takes a moment, and this can be the thread of the window.
pub fn leave(server: &Server) {
    let mut in_use = in_use();
    let Some(index) = in_use.iter().position(|used| used.server == address_of(server)) else { return };
    let used = in_use.swap_remove(index);
    thread::spawn(move || {
        thread::sleep(TIME_TO_SAY_GOODBYE);
        drop(used);
    });
}

fn address_of(server: &Server) -> usize {
    std::ptr::from_ref(server).addr()
}

fn in_use() -> MutexGuard<'static, Vec<Use>> {
    IN_USE.lock().unwrap_or_else(PoisonError::into_inner)
}
