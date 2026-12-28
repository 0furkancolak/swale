//! The programs of this computer that listen on a port.

use std::collections::{BTreeMap, BTreeSet};
#[cfg(any(target_os = "macos", test))]
use std::net::IpAddr;
#[cfg(target_os = "macos")]
use std::process::Command;
#[cfg(unix)]
use std::{fs, path::Path};

use super::{Found, port_for_driver};
use crate::products::Product;

/// Begin the names of the programs that pass a port on to a database somewhere else.
/// shortcut: any other forwarding program counts as a server here, add its name when someone uses it.
const TUNNELS: [&str; 9] = [
    "ssh",
    "cloudflared",
    "kubectl",
    "cloud-sql-proxy",
    "cloud_sql_proxy",
    "session-manager",
    "autossh",
    "putty",
    "plink",
];
/// Begin the names of the container engines. Their containers are found by themselves.
const CONTAINER_ENGINES: [&str; 6] = ["OrbStack", "com.docker", "docker", "limactl", "gvproxy", "vpnkit"];
/// PostgreSQL leaves a file here for every port it listens on.
#[cfg(unix)]
const POSTGRES_SOCKETS: &str = if cfg!(target_os = "macos") { "/tmp" } else { "/var/run/postgresql" };

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listener {
    pub program: String,
    pub process: u32,
    pub port: u16,
}

/// Empty when the list cannot be read. This blocks.
/// shortcut: Linux names only the programs of this user, so a database with a user of its own is left out, except
/// PostgreSQL. Upgrade when someone misses one.
#[cfg(not(target_os = "macos"))]
pub fn listening() -> Vec<Listener> {
    let list = listeners::get_all().unwrap_or_default().into_iter();
    // One that also answers other computers answers this one too.
    let is_reachable = |listener: &listeners::Listener| {
        let address = listener.socket.ip();
        address.is_loopback() || address.is_unspecified()
    };
    let list =
        list.filter(|listener| listener.state == listeners::SocketState::Listen && is_reachable(listener));
    let named = list.map(|listener| {
        // Windows does not care how a name is written, such as `PUTTY.EXE`.
        let program = listener.process.name.to_lowercase();
        Listener {
            program: program.trim_end_matches(".exe").to_owned(),
            process: listener.process.pid,
            port: listener.socket.port(),
        }
    });
    #[cfg_attr(windows, expect(unused_mut))]
    let mut listeners: Vec<Listener> = named.collect();
    #[cfg(unix)]
    add_postgres(&mut listeners);
    listeners
}

/// A PostgreSQL of the distribution runs as a user of its own, and only its sockets tell of it.
#[cfg(all(unix, not(target_os = "macos")))]
fn add_postgres(listeners: &mut Vec<Listener>) {
    for port in ports_of_postgres_sockets(Path::new(POSTGRES_SOCKETS)) {
        if !listeners.iter().any(|listener| listener.port == port) {
            // The number of its process is not known, and two servers may not count as one.
            listeners.push(Listener { program: "postgres".to_owned(), process: u32::from(port), port });
        }
    }
}

/// Empty when the list cannot be read. This blocks.
#[cfg(target_os = "macos")]
pub fn listening() -> Vec<Listener> {
    // Unlike lsof it also names the programs of other users, such as a PostgreSQL with a user of its own.
    let list = Command::new("/usr/sbin/netstat").args(["-anv", "-p", "tcp"]).output();
    let list = list.map(|output| String::from_utf8_lossy(&output.stdout).into_owned()).unwrap_or_default();
    let postgres_ports = ports_of_postgres_sockets(Path::new(POSTGRES_SOCKETS));
    let mut listeners = read_list(&list);
    for listener in &mut listeners {
        // A file that was left behind says nothing about a tunnel on that port.
        if postgres_ports.contains(&listener.port) && !passes_on(&listener.program) {
            "postgres".clone_into(&mut listener.program);
        }
    }
    listeners
}

/// Only what listens on an address of this Mac for itself.
#[cfg(any(target_os = "macos", test))]
pub(super) fn read_list(list: &str) -> Vec<Listener> {
    let listeners = list.lines().filter_map(|line| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let [_, _, _, local_address, _, "LISTEN", _, _, _, _, program @ ..] = &fields[..] else {
            return None;
        };
        let (address, port) = local_address.rsplit_once('.')?;
        let is_loopback = || address.parse::<IpAddr>().is_ok_and(|address| address.is_loopback());
        if address != "*" && !is_loopback() {
            return None;
        }
        // Its name may have spaces, and the number of the process follows a colon.
        let end = program.iter().position(|part| process_number(part).is_some())?;
        let program_and_process = program[..=end].join(" ");
        let (program, process) = program_and_process.rsplit_once(':')?;
        Some(Listener {
            program: program.to_owned(),
            process: process.parse().ok()?,
            port: port.parse().ok()?,
        })
    });
    listeners.collect()
}

#[cfg(any(target_os = "macos", test))]
fn process_number(part: &str) -> Option<u32> {
    part.rsplit_once(':')?.1.parse().ok()
}

#[cfg(unix)]
fn ports_of_postgres_sockets(folder: &Path) -> BTreeSet<u16> {
    let files = fs::read_dir(folder).into_iter().flatten().flatten();
    files.filter_map(|file| file.file_name().to_str()?.strip_prefix(".s.PGSQL.")?.parse().ok()).collect()
}

pub fn databases(listeners: &[Listener]) -> Vec<Found> {
    let mut servers: BTreeMap<(&str, u32), BTreeSet<u16>> = BTreeMap::new();
    for listener in listeners {
        servers.entry((&listener.program, listener.process)).or_default().insert(listener.port);
    }
    servers.into_iter().flat_map(|((program, _), ports)| databases_of(program, &ports)).collect()
}

fn databases_of(program: &str, ports: &BTreeSet<u16>) -> Vec<Found> {
    if begins_with(program, &CONTAINER_ENGINES) {
        return Vec::new();
    }
    if let Some(product) = Product::of_program(program) {
        let ports: Vec<u16> = ports.iter().copied().collect();
        let port = port_for_driver(product, &ports, |port| *port);
        return port.map(|port| found(product, port)).into_iter().collect();
    }
    let is_tunnel = begins_with(program, &TUNNELS);
    let guess = |port: &u16| {
        Some(Found { is_guess: true, is_tunnel, ..found(Product::of_usual_port(*port)?, *port) })
    };
    ports.iter().filter_map(guess).collect()
}

fn begins_with(program: &str, names: &[&str]) -> bool {
    names.iter().any(|name| program.starts_with(name))
}

/// Whether a database on this port is surely not somewhere else. No when nobody is known to listen there.
pub fn is_no_tunnel(listeners: &[Listener], port: u16) -> bool {
    let mut on_port = listeners.iter().filter(|listener| listener.port == port).peekable();
    on_port.peek().is_some() && on_port.all(|listener| !begins_with(&listener.program, &TUNNELS))
}

#[cfg(target_os = "macos")]
fn passes_on(program: &str) -> bool {
    begins_with(program, &TUNNELS) || begins_with(program, &CONTAINER_ENGINES)
}

fn found(product: &'static Product, port: u16) -> Found {
    Found {
        name: product.label().to_owned(),
        product,
        is_guess: false,
        version: None,
        port,
        project: None,
        is_tunnel: false,
        container: None,
    }
}
