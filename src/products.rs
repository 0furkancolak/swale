//! The databases people know by name. Several speak the language of another one and share its driver.

use gpui_kit::SharedString;
use url::Url;

use crate::{assets::engine_logo, db::Engine};

#[derive(Debug, PartialEq, Eq)]
pub struct Product {
    label: &'static str,
    engine: Engine,
    logo: Option<&'static str>,
    default_port: u16,
    scheme: &'static str,
    /// How the names of its hosts end where a company runs it.
    hosts: &'static [&'static str],
    /// How the names of its container images end.
    images: &'static [&'static str],
    /// How the names of its server programs begin.
    programs: &'static [&'static str],
    /// Who logs in when nobody set up another user.
    usual_user: &'static str,
}

impl Product {
    const fn of(engine: Engine) -> Self {
        Self {
            label: engine.label(),
            engine,
            logo: None,
            default_port: engine.default_port(),
            scheme: engine.scheme(),
            hosts: &[],
            images: &[],
            programs: &[],
            usual_user: "",
        }
    }

    /// The one that an engine is named after.
    pub fn of_engine(engine: Engine) -> &'static Self {
        PRODUCTS.iter().find(|product| product.engine == engine).unwrap_or(&PRODUCTS[0])
    }

    pub fn of_url(url: &Url) -> Option<&'static Self> {
        let scheme = if url.scheme() == "valkeys" { "valkey" } else { url.scheme() };
        if let Some(named) = PRODUCTS.iter().find(|product| product.scheme == scheme)
            && named.has_own_scheme()
        {
            return Some(named);
        }
        let engine = Engine::of_url(url)?;
        let host = url.host_str().unwrap_or_default();
        let hosted = PRODUCTS.iter().find(|product| product.engine == engine && product.runs_at(host));
        Some(hosted.unwrap_or(Self::of_engine(engine)))
    }

    pub fn label(&self) -> &'static str {
        self.label
    }

    pub fn engine(&self) -> Engine {
        self.engine
    }

    pub fn default_port(&self) -> u16 {
        self.default_port
    }

    /// Begins its URLs, which keeps the name when it is not the engine's own.
    pub fn scheme(&self) -> &'static str {
        self.scheme
    }

    /// The asset path of its logo. None when Swale has none.
    pub fn logo(&self) -> Option<SharedString> {
        self.logo.and_then(engine_logo)
    }

    pub fn runs_at(&self, host: &str) -> bool {
        self.hosts.iter().any(|ending| host.to_ascii_lowercase().ends_with(ending))
    }

    pub fn usual_user(&self) -> &'static str {
        self.usual_user
    }

    /// None for an image that is not a known database, such as one that a company made for itself.
    pub fn of_image(repository: &str) -> Option<&'static Self> {
        let is_named = |name: &&str| {
            repository.strip_suffix(*name).is_some_and(|before| before.is_empty() || before.ends_with('/'))
        };
        PRODUCTS.iter().find(|product| product.images.iter().any(is_named))
    }

    /// macOS cuts long names of programs.
    pub fn of_program(program: &str) -> Option<&'static Self> {
        PRODUCTS.iter().find(|product| product.programs.iter().any(|name| program.starts_with(name)))
    }

    pub fn of_usual_port(port: u16) -> Option<&'static Self> {
        PRODUCTS.iter().find(|product| product.default_port == port)
    }

    fn has_own_scheme(&self) -> bool {
        self.scheme != self.engine.scheme()
    }
}

/// TiDB is not here, because its sessions cannot be made read-only.
/// In the order they are offered. The first one of every engine is the one it is named after.
pub static PRODUCTS: [Product; 20] = [
    Product {
        logo: Some("postgresql"),
        images: &["postgres", "postgresql", "postgis", "pgvector"],
        programs: &["postgres"],
        usual_user: "postgres",
        ..Product::of(Engine::Postgres)
    },
    Product {
        logo: Some("mysql"),
        images: &["mysql", "mysql-server", "percona", "percona-server"],
        programs: &["mysqld"],
        usual_user: "root",
        ..Product::of(Engine::MySql)
    },
    Product {
        label: "MariaDB",
        logo: Some("mariadb"),
        scheme: "mariadb",
        images: &["mariadb"],
        programs: &["mariadbd"],
        usual_user: "root",
        ..Product::of(Engine::MySql)
    },
    Product { logo: Some("sqlite"), ..Product::of(Engine::Sqlite) },
    Product {
        logo: Some("mongodb"),
        images: &["mongo", "mongodb", "mongodb-community-server", "mongodb-enterprise-server"],
        programs: &["mongod", "mongos"],
        ..Product::of(Engine::MongoDb)
    },
    Product {
        images: &["mssql/server", "azure-sql-edge"],
        usual_user: "sa",
        ..Product::of(Engine::SqlServer)
    },
    Product {
        logo: Some("redis"),
        images: &["redis", "redis-stack", "redis-stack-server"],
        programs: &["redis-server"],
        ..Product::of(Engine::Redis)
    },
    Product {
        label: "Valkey",
        scheme: "valkey",
        images: &["valkey"],
        programs: &["valkey-server"],
        ..Product::of(Engine::Redis)
    },
    Product {
        label: "Dragonfly",
        scheme: "dragonfly",
        images: &["dragonfly"],
        programs: &["dragonfly"],
        ..Product::of(Engine::Redis)
    },
    Product {
        logo: Some("clickhouse"),
        images: &["clickhouse", "clickhouse-server"],
        programs: &["clickhouse"],
        usual_user: "default",
        ..Product::of(Engine::ClickHouse)
    },
    Product {
        label: "CockroachDB",
        logo: Some("cockroachdb"),
        scheme: "cockroachdb",
        default_port: 26257,
        hosts: &[".cockroachlabs.cloud"],
        images: &["cockroach"],
        programs: &["cockroach"],
        usual_user: "root",
        ..Product::of(Engine::Postgres)
    },
    Product {
        label: "TimescaleDB",
        logo: Some("timescale"),
        scheme: "timescaledb",
        hosts: &[".timescale.com"],
        images: &["timescaledb", "timescaledb-ha"],
        usual_user: "postgres",
        ..Product::of(Engine::Postgres)
    },
    Product {
        label: "Supabase",
        logo: Some("supabase"),
        hosts: &[".supabase.co", ".supabase.com"],
        ..Product::of(Engine::Postgres)
    },
    Product { label: "Neon", logo: Some("neon"), hosts: &[".neon.tech"], ..Product::of(Engine::Postgres) },
    Product {
        label: "PlanetScale",
        logo: Some("planetscale"),
        hosts: &[".psdb.cloud"],
        ..Product::of(Engine::MySql)
    },
    Product {
        logo: Some("cassandra"),
        images: &["cassandra"],
        usual_user: "cassandra",
        ..Product::of(Engine::Cassandra)
    },
    Product {
        label: "ScyllaDB",
        logo: Some("scylladb"),
        scheme: "scylladb",
        images: &["scylla"],
        programs: &["scylla"],
        usual_user: "cassandra",
        ..Product::of(Engine::Cassandra)
    },
    Product {
        logo: Some("elasticsearch"),
        images: &["elasticsearch"],
        usual_user: "elastic",
        ..Product::of(Engine::Elasticsearch)
    },
    Product {
        label: "OpenSearch",
        logo: Some("opensearch"),
        scheme: "opensearch",
        images: &["opensearch"],
        usual_user: "admin",
        ..Product::of(Engine::Elasticsearch)
    },
    Product {
        logo: Some("qdrant"),
        images: &["qdrant"],
        programs: &["qdrant"],
        ..Product::of(Engine::Qdrant)
    },
];

/// The options of a URL that reach the driver, in lowercase. Swale decides on time limits, names and pools
/// itself, and asks for TLS and the login elsewhere.
pub fn used_options(engine: Engine) -> &'static [&'static str] {
    match engine {
        Engine::Postgres => &[
            "options",
            "sslnegotiation",
            "channel_binding",
            "target_session_attrs",
            "load_balance_hosts",
            "tcp_user_timeout",
            "keepalives",
            "keepalives_idle",
            "keepalives_interval",
            "keepalives_retries",
            "sslrootcert",
            "sslcert",
            "sslkey",
        ],
        Engine::MySql => &[
            "max_allowed_packet",
            "wait_timeout",
            "tcp_keepalive",
            "tcp_nodelay",
            "enable_cleartext_plugin",
            "ssl-ca",
            "sslidentity",
            "sslpassword",
        ],
        Engine::MongoDb => &[
            "authsource",
            "authmechanism",
            "authmechanismproperties",
            "replicaset",
            "directconnection",
            "loadbalanced",
            "readpreference",
            "readpreferencetags",
            "maxstalenessseconds",
            "readconcernlevel",
            "retryreads",
            "heartbeatfrequencyms",
            "localthresholdms",
            "maxpoolsize",
            "minpoolsize",
            "maxidletimems",
            "maxconnecting",
            "srvservicename",
            "srvmaxhosts",
            "tlscafile",
            "tlscertificatekeyfile",
        ],
        Engine::ClickHouse
        | Engine::Redis
        | Engine::Qdrant
        | Engine::Sqlite
        | Engine::SqlServer
        | Engine::Cassandra
        | Engine::Elasticsearch => &[],
    }
}
