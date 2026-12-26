//! The containers of Docker Desktop, OrbStack, Colima or Podman, which all answer like Docker.

use std::{
    collections::BTreeSet,
    env, fs,
    net::IpAddr,
    path::{Path, PathBuf},
};

use serde::Deserialize;
use tokio::{task::JoinSet, time::timeout};

use super::{ANSWER_TIMEOUT, Found, port_for_driver};
use crate::{db::Engine, products::Product};

/// The only request. The details of one container would hold its passwords.
const LIST_URL: &str = "http://localhost/containers/json";

/// What is read of a container. Its command and other labels can hold passwords, so they are left out.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Container {
    names: Option<Vec<String>>,
    image: String,
    ports: Option<Vec<Port>>,
    labels: Option<Labels>,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Port {
    #[serde(rename = "IP", default, deserialize_with = "address")]
    address: Option<IpAddr>,
    #[serde(rename = "PrivatePort")]
    inner: u16,
    #[serde(rename = "PublicPort")]
    published: Option<u16>,
}

#[derive(Debug, Deserialize)]
struct Labels {
    #[serde(rename = "com.docker.compose.project")]
    project: Option<String>,
}

/// Docker writes an empty text for a port that is not published.
fn address<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<IpAddr>, D::Error> {
    Ok(Option::<String>::deserialize(deserializer)?.and_then(|text| text.parse().ok()))
}

impl Port {
    /// None when this Mac cannot reach it on its own addresses.
    fn on_this_mac(self) -> Option<u16> {
        let is_reachable =
            self.address.is_none_or(|address| address.is_loopback() || address.is_unspecified());
        self.published.filter(|port| is_reachable && *port != 0)
    }
}

impl Container {
    pub fn published_ports(&self) -> impl Iterator<Item = u16> {
        self.ports.iter().flatten().filter_map(|port| port.published)
    }

    /// None when it is something else, or has no port on this Mac.
    pub fn database(&self) -> Option<Found> {
        let ports: Vec<Port> =
            self.ports.iter().flatten().copied().filter(|port| port.on_this_mac().is_some()).collect();
        let (repository, tag) = split_image(&self.image);
        let named = Product::of_image(repository);
        let product = named.or_else(|| ports.iter().find_map(|port| Product::of_usual_port(port.inner)))?;
        let port = port_for_driver(product, &ports, |port| port.inner)?.on_this_mac()?;
        let name = self.names.iter().flatten().next().map(|name| name.trim_start_matches('/').to_owned());
        Some(Found {
            name: name.unwrap_or_else(|| product.label().to_owned()),
            product,
            is_guess: named.is_none(),
            version: named.and_then(|product| version(product, tag?)),
            port,
            project: self.labels.as_ref().and_then(|labels| labels.project.clone()),
            is_tunnel: false,
        })
    }
}

/// Splits `registry:5000/library/postgres:17@sha256:…` into `registry:5000/library/postgres` and `17`.
fn split_image(image: &str) -> (&str, Option<&str>) {
    let image = image.split_once('@').map_or(image, |(name, _)| name);
    let name_start = image.rfind('/').map_or(0, |slash| slash + 1);
    match image[name_start..].find(':') {
        Some(colon) => (&image[..name_start + colon], Some(&image[name_start + colon + 1..])),
        None => (image, None),
    }
}

/// Such as `17.11` in `17.11-alpine`, and `17` in `0.8.0-pg17`, where the first number belongs to an extension.
fn version(product: &Product, tag: &str) -> Option<String> {
    let begins_with_digit = |text: &str| text.starts_with(|character: char| character.is_ascii_digit());
    let parts = tag.split('-');
    let server =
        parts.clone().filter_map(|part| part.strip_prefix("pg")).find(|part| begins_with_digit(part));
    let names_the_server = product == Product::of_engine(Engine::Postgres);
    let version = match server {
        Some(server) if names_the_server => Some(server),
        _ => parts.map(|part| part.trim_start_matches('v')).find(|part| begins_with_digit(part)),
    };
    version.map(str::to_owned)
}

pub async fn list() -> Vec<Container> {
    let mut answers = JoinSet::new();
    for socket in sockets() {
        answers.spawn(timeout(ANSWER_TIMEOUT, ask(socket)));
    }
    let answers = answers.join_all().await;
    answers.into_iter().flatten().filter_map(Result::ok).flatten().collect()
}

pub(super) async fn ask(socket: PathBuf) -> anyhow::Result<Vec<Container>> {
    let client = reqwest::Client::builder();
    #[cfg(unix)]
    let client = client.unix_socket(socket);
    #[cfg(windows)]
    let client = client.windows_named_pipe(socket);
    let client = client.build()?;
    Ok(client.get(LIST_URL).send().await?.error_for_status()?.json().await?)
}

/// Every engine that could be there, by its named pipe.
#[cfg(windows)]
fn sockets() -> BTreeSet<PathBuf> {
    const PIPES: &str = r"\\.\pipe\";
    let usual =
        ["docker_engine", "podman-machine-default"].map(|name| PathBuf::from(format!("{PIPES}{name}")));
    let home = env::home_dir().unwrap_or_default();
    let named = env::var("DOCKER_HOST").ok().or_else(|| host_of_context(&home.join(".docker")));
    // Another kind of address leads to another computer.
    let named = named.map(|host| host.replace('/', r"\"));
    let named = named.and_then(|host| host.strip_prefix(r"npipe:\\").map(PathBuf::from));
    let named = named.filter(|pipe| pipe.to_string_lossy().starts_with(PIPES));
    named.into_iter().chain(usual).collect()
}

/// Every engine that seems to be there. Two may run side by side.
#[cfg(unix)]
fn sockets() -> BTreeSet<PathBuf> {
    let home = env::home_dir().unwrap_or_default();
    let usual = [
        PathBuf::from("/var/run/docker.sock"),
        home.join(".orbstack/run/docker.sock"),
        home.join(".docker/run/docker.sock"),
        home.join(".colima/default/docker.sock"),
        home.join(".local/share/containers/podman/machine/podman.sock"),
        env::temp_dir().join("podman/podman-machine-default-api.sock"),
    ];
    let named = env::var("DOCKER_HOST").ok().or_else(|| host_of_context(&home.join(".docker")));
    // Another kind of address leads to another computer.
    let named = named.and_then(|host| host.strip_prefix("unix://").map(PathBuf::from));
    named.into_iter().chain(usual).filter_map(|socket| fs::canonicalize(socket).ok()).collect()
}

/// The address of the context that the `docker` program uses.
pub(super) fn host_of_context(folder: &Path) -> Option<String> {
    let read =
        |file: PathBuf| -> Option<serde_json::Value> { serde_json::from_slice(&fs::read(file).ok()?).ok() };
    let current = match env::var("DOCKER_CONTEXT") {
        Ok(name) => name,
        Err(_) => read(folder.join("config.json"))?["currentContext"].as_str()?.to_owned(),
    };
    let contexts = fs::read_dir(folder.join("contexts/meta")).ok()?;
    let context = contexts
        .flatten()
        .filter_map(|context| read(context.path().join("meta.json")))
        .find(|context| context["Name"] == current.as_str())?;
    Some(context["Endpoints"]["docker"]["Host"].as_str()?.to_owned())
}
