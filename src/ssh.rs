//! Forwards a local port through the system's ssh, so `~/.ssh/config`, the agent and ProxyCommand keep working.

use std::{
    env,
    fs::{self, File},
    net::{Ipv4Addr, TcpListener},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex, MutexGuard, Once, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, bail};

use crate::platform;

/// How long ssh may take to reach the server.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Includes the time a person needs to approve the key in an agent such as 1Password.
const OPEN_TIMEOUT: Duration = Duration::from_secs(60);
const STOP_TIMEOUT: Duration = Duration::from_millis(500);
const CHECK_INTERVAL: Duration = Duration::from_millis(20);
const PORT_ATTEMPTS: usize = 5;
/// As ssh itself.
const MAX_INCLUDE_DEPTH: usize = 16;

/// Where an app started from the Finder does not look, although ProxyCommand tools are installed there.
#[cfg(unix)]
const EXTRA_PROGRAM_FOLDERS: &str = "/opt/homebrew/bin:/usr/local/bin";

/// Quitting a macOS app ends the process without dropping its values, so an exit handler stops these.
///
/// shortcut: ssh outlives a crash of the app, upgrade to a supervising process when that leaves tunnels behind.
static RUNNING: Mutex<Vec<Arc<Mutex<Child>>>> = Mutex::new(Vec::new());

/// Two functions of the system's C library, too few for a dependency.
pub(crate) mod libc {
    use std::ffi::c_int;

    #[cfg(unix)]
    pub const SIGTERM: c_int = 15;

    unsafe extern "C" {
        pub fn atexit(handler: extern "C" fn()) -> c_int;
        #[cfg(unix)]
        pub fn kill(process_id: c_int, signal: c_int) -> c_int;
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Route<'a> {
    /// What one would type after `ssh`: a name from the ssh config, `user@host` or `ssh://user@host:port`.
    pub destination: &'a str,
    /// The database server, as the ssh server sees it.
    pub host: &'a str,
    pub port: u16,
    /// Replaces `~/.ssh/config`.
    pub config_file: Option<&'a Path>,
}

/// Open until it is dropped or the app quits.
pub struct Tunnel {
    ssh: Arc<Mutex<Child>>,
    local_port: u16,
    errors: File,
}

impl Tunnel {
    /// Blocks until ssh has logged in and listens on the local port, so never call it on the window's thread.
    pub fn open(route: &Route) -> Result<Self> {
        check_destination(route.destination)?;
        for _ in 1..PORT_ATTEMPTS {
            let local_port = free_port()?;
            match Self::open_on(local_port, route) {
                Err(error) if is_port_taken(&error.to_string(), local_port) => continue,
                result => return result,
            }
        }
        Self::open_on(free_port()?, route)
    }

    fn open_on(local_port: u16, route: &Route) -> Result<Self> {
        let output = passing_file()?;
        let errors = passing_file()?;
        let ssh = ssh_command(local_port, route)
            .stdin(Stdio::null())
            .stdout(output.try_clone()?)
            .stderr(errors.try_clone()?)
            .spawn()
            .context(said!("Could not start ssh"))?;
        let tunnel = Self { ssh: stop_at_exit(ssh), local_port, errors };

        let deadline = Instant::now() + OPEN_TIMEOUT;
        while output.metadata()?.len() == 0 {
            if !tunnel.is_alive() {
                bail!(said!("ssh could not open the tunnel: %{reason}", reason = tunnel.reason()));
            }
            if Instant::now() > deadline {
                bail!(said!("ssh took too long to open the tunnel: %{reason}", reason = tunnel.reason()));
            }
            thread::sleep(CHECK_INTERVAL);
        }
        Ok(tunnel)
    }

    /// The port on 127.0.0.1 that leads to the database server.
    pub fn local_port(&self) -> u16 {
        self.local_port
    }

    /// False once ssh has stopped, which it also does when the server stops answering. Only a new tunnel helps.
    pub fn is_alive(&self) -> bool {
        matches!(lock(&self.ssh).try_wait(), Ok(None))
    }

    /// Everything ssh has said so far, or None. After a failed connection through an open tunnel, this tells whether the
    /// ssh server could reach the database server.
    pub fn messages(&self) -> Option<String> {
        let length = self.errors.metadata().map_or(0, |metadata| metadata.len());
        let mut text = vec![0; length as usize];
        match platform::read_from_start(&self.errors, &mut text) {
            Ok(()) if text.is_empty() => None,
            Ok(()) => Some(String::from_utf8_lossy(&text).trim().to_owned()),
            Err(error) => Some(tr!("the messages of ssh could not be read: %{error}", error)),
        }
    }

    fn reason(&self) -> String {
        self.messages().unwrap_or_else(|| tr!("ssh did not say why"))
    }
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        lock(&RUNNING).retain(|ssh| !Arc::ptr_eq(ssh, &self.ssh));
        stop(&self.ssh);
    }
}

/// The names in `~/.ssh/config`, which can be typed after `ssh`.
pub fn known_hosts_of_config() -> Vec<String> {
    let folder = env::home_dir().unwrap_or_default().join(".ssh");
    let mut hosts = Vec::new();
    read_hosts(&folder.join("config"), &folder, 0, &mut hosts);
    hosts
}

/// shortcut: an Include with a pattern is only followed when it ends with "/*", upgrade when a host is missed.
fn read_hosts(file: &Path, ssh_folder: &Path, depth: usize, hosts: &mut Vec<String>) {
    let Ok(text) = fs::read_to_string(file) else { return };
    for line in text.lines() {
        let line = line.trim();
        let Some((key, values)) =
            line.split_once(|character: char| character.is_whitespace() || character == '=')
        else {
            continue;
        };
        let values =
            values.split_whitespace().map(|value| value.trim_matches('"')).filter(|value| *value != "=");
        if key.eq_ignore_ascii_case("host") {
            for name in values.take_while(|value| !value.starts_with('#')) {
                let is_pattern = name.contains(['*', '?', '!']);
                if !is_pattern && check_destination(name).is_ok() && !hosts.iter().any(|known| known == name)
                {
                    hosts.push(name.to_owned());
                }
            }
        } else if key.eq_ignore_ascii_case("include") && depth < MAX_INCLUDE_DEPTH {
            for value in values {
                let path = match value.strip_prefix("~/") {
                    Some(rest) => env::home_dir().unwrap_or_default().join(rest),
                    // An absolute path replaces the folder.
                    None => ssh_folder.join(value),
                };
                for included in included_files(&path) {
                    read_hosts(&included, ssh_folder, depth + 1, hosts);
                }
            }
        }
    }
}

fn included_files(path: &Path) -> Vec<PathBuf> {
    if path.file_name().is_none_or(|name| name != "*") {
        return vec![path.to_owned()];
    }
    let entries = path.parent().and_then(|folder| fs::read_dir(folder).ok());
    let mut files: Vec<PathBuf> = entries.into_iter().flatten().flatten().map(|entry| entry.path()).collect();
    files.sort();
    files
}

/// ssh reads a destination that starts with a dash as an option, and some options run commands.
fn check_destination(destination: &str) -> Result<()> {
    if destination.is_empty() {
        bail!(said!("The SSH server is missing"));
    }
    if destination.starts_with('-') {
        bail!(said!("The SSH server cannot start with a dash"));
    }
    if destination.contains(|character: char| character.is_whitespace() || character.is_control()) {
        bail!(said!("The SSH server cannot contain spaces"));
    }
    Ok(())
}

/// Another program can take the port before ssh does, so `open` tries again then.
fn free_port() -> Result<u16> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).context(said!("No local port is free"))?;
    Ok(listener.local_addr()?.port())
}

fn is_port_taken(messages: &str, local_port: u16) -> bool {
    messages.contains(&format!("cannot listen to port: {local_port}"))
}

fn ssh_command(local_port: u16, route: &Route) -> Command {
    let is_bare_ipv6 = route.host.contains(':') && !route.host.starts_with('[');
    let host = if is_bare_ipv6 { format!("[{}]", route.host) } else { route.host.to_owned() };

    let mut command = Command::new("ssh");
    if let Some(config_file) = route.config_file {
        command.arg("-F").arg(config_file);
    }
    let options = [
        // There is no terminal to ask a question in.
        "BatchMode=yes",
        "ExitOnForwardFailure=yes",
        &format!("ConnectTimeout={}", CONNECT_TIMEOUT.as_secs()),
        // Notices within 45 seconds that the network is gone, for example after sleep.
        "ServerAliveInterval=15",
        "ServerAliveCountMax=3",
        // A shared connection would keep the port open after this ssh has stopped.
        "ControlMaster=no",
        "ControlPath=none",
        // Runs after the login, once ssh itself listens on the port. Trying the port instead could reach another
        // program that took it, and would leave a broken connection in the database server's log.
        "PermitLocalCommand=yes",
        "LocalCommand=echo ready",
    ];
    for option in options {
        command.arg("-o").arg(option);
    }
    command.arg("-N").arg("-L").arg(format!("127.0.0.1:{local_port}:{host}:{}", route.port));
    command.arg("--").arg(route.destination);

    #[cfg(unix)]
    {
        let folders = env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin:/usr/sbin:/sbin".into());
        command.env("PATH", format!("{folders}:{EXTRA_PROGRAM_FOLDERS}"));
    }
    #[cfg(windows)]
    {
        // Otherwise a black window opens beside Swale.
        std::os::windows::process::CommandExt::creation_flags(&mut command, platform::CREATE_NO_WINDOW);
    }
    command
}

/// Nothing of it is left behind, however the app ends.
fn passing_file() -> Result<File> {
    static CREATED: AtomicUsize = AtomicUsize::new(0);
    let number = CREATED.fetch_add(1, Ordering::Relaxed);
    let path = env::temp_dir().join(format!("swale-ssh-{}-{number}", std::process::id()));
    platform::passing_file(&path).with_context(|| said!("Could not create %{path}", path = path.display()))
}

fn stop_at_exit(ssh: Child) -> Arc<Mutex<Child>> {
    static HANDLER: Once = Once::new();
    HANDLER.call_once(|| {
        // SAFETY: the handler is a plain function that lives as long as the process and does not panic.
        unsafe { libc::atexit(stop_all) };
    });
    let ssh = Arc::new(Mutex::new(ssh));
    lock(&RUNNING).push(ssh.clone());
    ssh
}

extern "C" fn stop_all() {
    for ssh in lock(&RUNNING).iter() {
        stop(ssh);
    }
}

/// Asks first, because ssh stops its ProxyCommand only then.
fn stop(ssh: &Mutex<Child>) {
    let mut ssh = lock(ssh);
    if !matches!(ssh.try_wait(), Ok(None)) {
        return;
    }
    // SAFETY: the process was not waited for yet, so its id cannot belong to another one.
    #[cfg(unix)]
    unsafe {
        libc::kill(ssh.id() as i32, libc::SIGTERM)
    };
    // Windows cannot ask. A ProxyCommand ends when it finds nobody at the other end.
    #[cfg(windows)]
    let _ = ssh.kill();
    let deadline = Instant::now() + STOP_TIMEOUT;
    while matches!(ssh.try_wait(), Ok(None)) {
        if Instant::now() > deadline {
            // An error means that it has just stopped by itself.
            _ = ssh.kill();
            _ = ssh.wait();
            return;
        }
        thread::sleep(CHECK_INTERVAL);
    }
}

/// A panic elsewhere must not keep ssh running.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_the_hosts_of_the_config_and_what_it_includes() {
        let folder = env::temp_dir().join(format!("swale-ssh-config-{}", std::process::id()));
        fs::create_dir_all(folder.join("more")).unwrap();
        let config = "Host shop shop-2 # main\n  HostName 10.0.0.1\nInclude more/*\nHost *.example !x *\n";
        fs::write(folder.join("config"), config).unwrap();
        // It includes itself through the other file, which must end.
        fs::write(folder.join("more/one"), "host = \"inner\"\nHost shop -oProxyCommand=x\nInclude config\n")
            .unwrap();
        let mut hosts = Vec::new();
        read_hosts(&folder.join("config"), &folder, 0, &mut hosts);
        fs::remove_dir_all(&folder).unwrap();
        assert_eq!(hosts, ["shop", "shop-2", "inner"]);
    }

    #[test]
    fn a_destination_cannot_be_an_option() {
        assert!(check_destination("-oProxyCommand=open /Applications").is_err());
        assert!(check_destination("me@db.example -v").is_err());
        assert!(check_destination("").is_err());
        assert!(check_destination("me@db.example").is_ok());
        assert!(check_destination("ssh://me@db.example:2222").is_ok());
    }

    #[test]
    fn an_ipv6_host_gets_brackets_once() {
        for host in ["::1", "[::1]"] {
            let route = Route { destination: "bastion", host, port: 5432, config_file: None };
            let command = ssh_command(4000, &route);
            assert!(
                command.get_args().any(|argument| argument == "127.0.0.1:4000:[::1]:5432"),
                "{command:?}"
            );
        }
    }
}
