//! Runs against a container with sshd and PostgreSQL that the test starts on 127.0.0.1:52222 with a key made for it:
//! `SWALE_TEST_SSH=1 cargo test --features driver --test ssh`

use std::{
    env, fs,
    io::Read as _,
    net::TcpStream,
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant},
};

use swale::ssh::{Route, Tunnel};

const CONTAINER: &str = "swale-test-sshd";
const SSHD_PORT: u16 = 52222;
const CONFIG_FOR_CHILD: &str = "SWALE_TEST_SSH_CHILD_CONFIG";

struct Sshd {
    folder: PathBuf,
}

impl Sshd {
    fn start() -> Self {
        let folder = env::temp_dir().join(format!("swale-ssh-test-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let sshd = Self { folder };
        let key = sshd.path("key");
        run(Command::new("ssh-keygen").args(["-q", "-t", "ed25519", "-N", "", "-f"]).arg(&key));
        let public_key = fs::read_to_string(sshd.path("key.pub")).unwrap();
        let setup =
            "apk add --no-cache openssh-server >/dev/null && ssh-keygen -A && mkdir -m 700 /root/.ssh &&
            echo \"$PUBLIC_KEY\" > /root/.ssh/authorized_keys && touch /ready &&
            /usr/sbin/sshd -o AllowTcpForwarding=yes && exec docker-entrypoint.sh postgres";
        run(docker()
            .args(["run", "--rm", "--detach", "--memory", "512m", "--name", CONTAINER])
            .args(["--env", "POSTGRES_PASSWORD=test"])
            .args(["--publish", &format!("127.0.0.1:{SSHD_PORT}:22")])
            .args(["--env", &format!("PUBLIC_KEY={}", public_key.trim())])
            .args(["postgres:17-alpine", "sh", "-c", setup]));
        wait_until("sshd", || {
            let is_set_up = docker().args(["exec", CONTAINER, "test", "-e", "/ready"]).output();
            is_set_up.unwrap().status.success() && greeting(SSHD_PORT).is_some()
        });
        let host_key = run(docker().args(["exec", CONTAINER, "cat", "/etc/ssh/ssh_host_ed25519_key.pub"]));
        fs::write(sshd.path("known_hosts"), format!("[127.0.0.1]:{SSHD_PORT} {host_key}")).unwrap();
        sshd.write_config("config", "known_hosts", "");
        sshd
    }

    fn path(&self, name: &str) -> PathBuf {
        self.folder.join(name)
    }

    fn write_config(&self, name: &str, known_hosts: &str, extra: &str) -> PathBuf {
        let (key, known_hosts) = (self.path("key"), self.path(known_hosts));
        let config = format!(
            "Host bastion\n HostName 127.0.0.1\n Port {SSHD_PORT}\n User root\n IdentityFile {}\n IdentitiesOnly yes\n \
             IdentityAgent none\n UserKnownHostsFile {}\n{extra}",
            key.display(),
            known_hosts.display(),
        );
        fs::write(self.path(name), config).unwrap();
        self.path(name)
    }
}

impl Drop for Sshd {
    fn drop(&mut self) {
        _ = docker().args(["stop", "--time", "1", CONTAINER]).output();
        _ = fs::remove_dir_all(&self.folder);
    }
}

/// Docker does not always answer.
fn docker() -> Command {
    let mut command = Command::new("/usr/bin/timeout");
    command.args(["60", "docker"]);
    command
}

fn run(command: &mut Command) -> String {
    let output = command.output().unwrap();
    assert!(output.status.success(), "{command:?}: {}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8(output.stdout).unwrap()
}

fn wait_until(what: &str, is_done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !is_done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(50));
    }
}

/// The first bytes of an SSH server. The tunnel leads back to the sshd in the container, which saves a second
/// server.
fn greeting(port: u16) -> Option<String> {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    let mut bytes = [0; 7];
    stream.read_exact(&mut bytes).ok()?;
    String::from_utf8(bytes.into()).ok()
}

fn route<'a>(config: &'a Path) -> Route<'a> {
    Route { destination: "bastion", host: "127.0.0.1", port: 22, config_file: Some(config) }
}

fn open_error(route: &Route) -> String {
    Tunnel::open(route).err().expect("the tunnel opened").to_string()
}

fn is_listening(port: u16) -> bool {
    TcpStream::connect(("127.0.0.1", port)).is_ok()
}

/// One test, because every part needs the same container and port.
#[test]
fn tunnels_through_a_real_server() {
    if env::var_os("SWALE_TEST_SSH").is_none() {
        eprintln!("skipped: SWALE_TEST_SSH is not set");
        return;
    }
    let sshd = Sshd::start();
    let config = sshd.path("config");

    let tunnel = Tunnel::open(&route(&config)).unwrap();
    assert_eq!(greeting(tunnel.local_port()).as_deref(), Some("SSH-2.0"));
    assert!(tunnel.is_alive());
    let port = tunnel.local_port();
    drop(tunnel);
    assert!(!is_listening(port), "ssh outlived the tunnel");

    // Nothing listens on port 1 in the container.
    let to_nowhere = Tunnel::open(&Route { port: 1, ..route(&config) }).unwrap();
    assert_eq!(greeting(to_nowhere.local_port()), None);
    let messages = to_nowhere.messages().unwrap();
    assert!(messages.contains("Connection refused"), "{messages}");
    drop(to_nowhere);

    #[cfg(feature = "driver")]
    connects_to_a_database_that_only_the_ssh_server_reaches(&config);

    let stranger = sshd.write_config("stranger", "empty_known_hosts", "");
    let error = open_error(&route(&stranger));
    assert!(error.contains("Host key verification failed"), "{error}");

    fs::rename(sshd.path("key"), sshd.path("moved_key")).unwrap();
    let error = open_error(&route(&config));
    assert!(error.contains("Permission denied"), "{error}");
    fs::rename(sshd.path("moved_key"), sshd.path("key")).unwrap();

    takes_another_port_when_the_first_is_lost(&sshd);
    quitting_normally_stops_ssh(&config);

    let tunnel = Tunnel::open(&route(&config)).unwrap();
    run(docker().args(["stop", "--time", "1", CONTAINER]));
    wait_until("the tunnel to notice", || !tunnel.is_alive());
}

/// PostgreSQL has no port outside of the container.
#[cfg(feature = "driver")]
fn connects_to_a_database_that_only_the_ssh_server_reaches(config: &Path) {
    use swale::{
        connections::Connection,
        secrets::{Credentials, Secret},
    };
    // SAFETY: the only other test of this process does nothing.
    unsafe { env::set_var("SWALE_SSH_CONFIG", config) };
    let credentials = Credentials { password: Some(Secret::new("test".into())), options: Vec::new() };
    let to = |url: &str| Connection::new("Shop".into(), url.into()).through("bastion".into());
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let shop = to("postgres://postgres@localhost/postgres");
        let deadline = Instant::now() + Duration::from_secs(60);
        let server = loop {
            match shop.open_with("", &credentials).await {
                Ok(server) => break server,
                Err(error) => assert!(Instant::now() < deadline, "{error:#}"),
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        };
        let other = shop.open_with("template1", &credentials).await.unwrap();
        assert_eq!(server.current_database().await.unwrap(), "postgres");
        assert_eq!(other.current_database().await.unwrap(), "template1");
        assert_eq!(count_ssh(config), 1, "two databases of one server share the tunnel");

        drop(server);
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert_eq!(other.current_database().await.unwrap(), "template1");
        drop(other);
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert_eq!(count_ssh(config), 0, "ssh outlived the last server");

        let nowhere = to("postgres://postgres@localhost:1/postgres");
        let error = nowhere.open_with("", &credentials).await.err().unwrap().to_string();
        assert!(error.contains("Connection refused"), "{error}");
        // PostgreSQL asks for encryption through the tunnel too, and this server has none.
        let encrypted = to("postgres://postgres@localhost/postgres?sslmode=require");
        let error = encrypted.open_with("", &credentials).await.err().unwrap().to_string();
        assert!(error.contains("does not support TLS"), "{error}");
        let encrypted = to("mysql://root@localhost/shop?ssl-mode=REQUIRED");
        let error = encrypted.open_with("", &credentials).await.err().unwrap().to_string();
        assert!(error.contains("Require TLS"), "{error}");
    });
}

/// Those with the config file of this test.
#[cfg(feature = "driver")]
fn count_ssh(config: &Path) -> usize {
    let processes = run(Command::new("ps").args(["-axo", "command"]));
    let ours = format!("ssh -F {}", config.display());
    processes.lines().filter(|line| line.starts_with(&ours)).count()
}

/// The ProxyCommand of the first attempt occupies the port that ssh was told to listen on.
fn takes_another_port_when_the_first_is_lost(sshd: &Sshd) {
    let script = sshd.path("proxy.sh");
    let thief = sshd.path("thief");
    fs::write(
        &script,
        format!(
            "if [ ! -e '{thief}' ]; then
                port=$(ps -o args= -p $PPID | sed -E 's/.*-L 127.0.0.1:([0-9]+):.*/\\1/')
                nc -l 127.0.0.1 $port </dev/null >/dev/null 2>&1 &
                echo \"$! $port\" > '{thief}'
                sleep 0.5
            fi
            exec nc 127.0.0.1 {SSHD_PORT}",
            thief = thief.display(),
        ),
    )
    .unwrap();
    let extra = format!(" ProxyCommand exec sh {}\n", script.display());
    let config = sshd.write_config("proxied", "known_hosts", &extra);
    let tunnel = Tunnel::open(&route(&config)).unwrap();

    let thief = fs::read_to_string(thief).unwrap();
    let (thief_process, lost_port) = thief.trim().split_once(' ').unwrap();
    let is_still_taken = Command::new("kill").arg(thief_process).status().unwrap().success();
    assert!(is_still_taken, "nothing occupied port {lost_port}");
    assert_ne!(tunnel.local_port().to_string(), lost_port);
    assert_eq!(greeting(tunnel.local_port()).as_deref(), Some("SSH-2.0"));
}

fn quitting_normally_stops_ssh(config: &Path) {
    let output = run(Command::new(env::current_exe().unwrap())
        .args(["--exact", "child_that_quits_with_an_open_tunnel", "--nocapture"])
        .env(CONFIG_FOR_CHILD, config));
    let port =
        output.lines().find_map(|line| line.split_once("tunnel on ")).expect("no port in the output").1;
    assert!(!is_listening(port.trim().parse().unwrap()), "ssh outlived the app");
}

/// Does nothing unless `quitting_normally_stops_ssh` starts it.
#[test]
fn child_that_quits_with_an_open_tunnel() {
    let Some(config) = env::var_os(CONFIG_FOR_CHILD) else { return };
    let tunnel = Tunnel::open(&route(Path::new(&config))).unwrap();
    assert!(is_listening(tunnel.local_port()));
    println!("\ntunnel on {}", tunnel.local_port());
    // Skips every drop, as quitting a macOS app does.
    std::process::exit(0);
}
