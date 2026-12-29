//! A connection URL as the separate values a form shows.

use std::{borrow::Cow, fmt, path::Path};

use anyhow::{Context as _, Result, anyhow, bail};
use url::Url;

use crate::{
    db::Engine,
    products::{Product, used_options},
    secrets::{Secret, is_secret_option},
};

const DNS_SCHEME: &str = "mongodb+srv";
/// Names the database that knows the login.
const LOGIN_DATABASE: &str = "authSource";
const USUAL_LOGIN_DATABASE: &str = "admin";

/// The names under which other programs ask for TLS, in lowercase.
const TLS_OPTIONS: [&str; 9] =
    ["sslmode", "ssl-mode", "ssl", "usessl", "require_ssl", "sslaccept", "tls", "secure", "encrypt"];
/// The names under which other programs write the login behind the question mark, in lowercase.
const USER_OPTIONS: [&str; 3] = ["user", "username", "uid"];
const PASSWORD_OPTIONS: [&str; 3] = ["password", "passwd", "pwd"];
const DATABASE_OPTIONS: [&str; 4] = ["database", "databasename", "dbname", "db"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectionUrl {
    pub product: &'static Product,
    pub host: String,
    /// None is the usual port.
    pub port: Option<u16>,
    pub user: String,
    /// The path for an engine that opens a file.
    pub database: String,
    pub requires_tls: bool,
    /// The host is a name under which DNS lists the servers, as MongoDB Atlas gives out.
    pub finds_servers_in_dns: bool,
    /// What else follows the question mark, without passwords and other secrets.
    pub other_options: Vec<(String, String)>,
}

/// A pasted URL. What is secret is apart, because it is never written to the connection list.
#[derive(PartialEq, Eq)]
pub struct PastedUrl {
    pub url: ConnectionUrl,
    pub password: Option<String>,
    pub secret_options: Vec<(String, Secret)>,
}

impl fmt::Debug for PastedUrl {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let password = self.password.as_ref().map(|_| "(hidden)");
        formatter
            .debug_struct("PastedUrl")
            .field("url", &self.url)
            .field("password", &password)
            .field("secret_options", &self.secret_options)
            .finish()
    }
}

impl ConnectionUrl {
    pub fn new(product: &'static Product) -> Self {
        Self {
            product,
            host: String::new(),
            port: None,
            user: String::new(),
            database: String::new(),
            requires_tls: false,
            finds_servers_in_dns: false,
            other_options: Vec::new(),
        }
    }

    /// None when the path is not text.
    pub fn of_file(path: &Path) -> Option<Self> {
        Some(Self { database: path.to_str()?.to_owned(), ..Self::new(Product::of_engine(Engine::Sqlite)) })
    }

    pub fn to_url(&self) -> Result<String> {
        if self.product.engine().is_file() {
            return self.file_url();
        }
        let scheme = match self.product.engine() {
            Engine::MongoDb if self.finds_servers_in_dns => DNS_SCHEME,
            Engine::Redis if self.requires_tls && self.product.scheme() == Engine::Redis.scheme() => "rediss",
            // Its host already tells who runs it, and other programs only know this scheme.
            engine if self.product.runs_at(&self.host) => engine.scheme(),
            _ => self.product.scheme(),
        };
        self.server_url(scheme, self.port, &self.other_options)
    }

    fn server_url(&self, scheme: &str, port: Option<u16>, options: &[(String, String)]) -> Result<String> {
        if self.host.trim().is_empty() {
            bail!(said!("The host is missing"));
        }
        let is_bare_ipv6 = self.host.contains(':') && !self.host.starts_with('[');
        let host = if is_bare_ipv6 { format!("[{}]", self.host) } else { self.host.clone() };

        let mut url = Url::parse(&format!("{scheme}://localhost"))?;
        url.set_host(Some(host.trim()))
            .with_context(|| said!("%{host} is not a valid host", host = self.host))?;
        let refused = |()| anyhow!(said!("The connection details do not form a valid URL"));
        // DNS also says the ports.
        url.set_port(port.filter(|_| scheme != DNS_SCHEME)).map_err(refused)?;
        url.set_username(&self.user).map_err(refused)?;
        if !self.database.is_empty() {
            url.path_segments_mut().map_err(refused)?.clear().push(&self.database);
        }
        let tls_option = match scheme {
            "rediss" => None,
            // This scheme encrypts unless it is told not to.
            DNS_SCHEME => Some(("tls", if self.requires_tls { "true" } else { "false" })),
            _ => self.requires_tls.then(|| tls_option(self.product.engine())),
        };
        let login_database = self.lacks_login_database().then_some((LOGIN_DATABASE, USUAL_LOGIN_DATABASE));
        let other_options = options.iter().map(|(name, value)| (name.as_str(), value.as_str()));
        let options: Vec<_> = other_options.chain(login_database).chain(tls_option).collect();
        if !options.is_empty() {
            url.query_pairs_mut().extend_pairs(options);
            // Not every driver reads a plus as a space.
            let query = url.query().unwrap_or_default().replace('+', "%20");
            url.set_query(Some(&query));
        }
        Ok(url.into())
    }

    /// The same connection through a port of this computer that leads to the server. Only
    /// `Server::connect_through_tunnel` knows that the host of PostgreSQL stays, for its certificate.
    ///
    /// shortcut: the other drivers check a certificate against the address they connect to, upgrade when a server
    /// behind an SSH server insists on TLS and refuses a login without it.
    pub fn through_local_port(&self, port: u16) -> Result<Self> {
        let engine = self.product.engine();
        if engine.is_file() {
            bail!(said!("A file needs no SSH server"));
        }
        if self.finds_servers_in_dns {
            bail!(said!("Servers that are looked up in DNS cannot be reached through an SSH server"));
        }
        if engine == Engine::Postgres {
            return Ok(Self { port: Some(port), ..self.clone() });
        }
        if self.requires_tls {
            bail!(said!(
                "Swale cannot check the certificate of %{product} through an SSH server. Turn off \"Require TLS\": the \
                 connection is encrypted up to the SSH server, and from there on only if the server offers it",
                product = self.product.label()
            ));
        }
        let mut local = Self { host: "127.0.0.1".into(), port: Some(port), ..self.clone() };
        if engine == Engine::MongoDb {
            // Otherwise it looks for the other servers under addresses that only exist behind the tunnel.
            local.other_options.retain(|(name, _)| !name.eq_ignore_ascii_case("directConnection"));
            local.other_options.push(("directConnection".into(), "true".into()));
        }
        Ok(local)
    }

    /// The server would look the login up in the database to open, which fails after switching to another one.
    fn lacks_login_database(&self) -> bool {
        let is_named = self.other_options.iter().any(|(name, _)| {
            name.eq_ignore_ascii_case(LOGIN_DATABASE) || name.eq_ignore_ascii_case("authMechanism")
        });
        self.product.engine() == Engine::MongoDb && !self.user.is_empty() && !is_named
    }

    fn file_url(&self) -> Result<String> {
        let path =
            path_in_url(self.database.trim()).context(said!("Choose a file, or type its whole path"))?;
        let mut url = Url::parse(&format!("{}:///", Engine::Sqlite.scheme()))?;
        url.set_path(&path.replace('%', "%25"));
        Ok(url.into())
    }

    /// The options that change nothing, because Swale or the driver does not know them.
    pub fn unused_options(&self) -> Vec<&str> {
        let names = self.other_options.iter().map(|(name, _)| name.as_str());
        names.filter(|name| !is_used(self.product.engine(), name)).collect()
    }

    /// Such as "ayse@db.example:6432/shop".
    pub fn summary(&self) -> String {
        if self.product.engine().is_file() {
            return self.database.clone();
        }
        let user = if self.user.is_empty() { String::new() } else { format!("{}@", self.user) };
        let port = self.port.map(|port| format!(":{port}")).unwrap_or_default();
        let database = if self.database.is_empty() { String::new() } else { format!("/{}", self.database) };
        format!("{user}{}{port}{database}", self.host)
    }

    /// Such as "shop on localhost".
    pub fn suggested_name(&self) -> String {
        if self.product.engine().is_file() {
            let name = Path::new(&self.database).file_name().unwrap_or_default();
            return name.to_string_lossy().into_owned();
        }
        if self.database.is_empty() {
            self.host.clone()
        } else {
            format!("{} on {}", self.database, self.host)
        }
    }
}

/// `C:\Users\me\shop.db` is `/C:/Users/me/shop.db` in a URL. None when it is not the whole path.
///
/// shortcut: a file on another computer needs a drive letter, upgrade when someone opens `\\server\share`.
fn path_in_url(path: &str) -> Option<String> {
    // How Windows itself writes a path that it looked up.
    let path = path.strip_prefix(r"\\?\").unwrap_or(path);
    if cfg!(windows) && begins_with_drive(path) {
        return Some(format!("/{}", path.replace('\\', "/")));
    }
    path.starts_with('/').then(|| path.to_owned())
}

fn path_from_url(path: String) -> String {
    match path.strip_prefix('/') {
        Some(inside) if cfg!(windows) && begins_with_drive(inside) => inside.replace('/', r"\"),
        _ => path,
    }
}

fn begins_with_drive(path: &str) -> bool {
    matches!(path.as_bytes(), [letter, b':', b'/' | b'\\', ..] if letter.is_ascii_alphabetic())
}

/// What a driver gets: the scheme of its engine, only the options it knows, and the password apart.
pub fn for_driver(url: &str, password: Option<&str>) -> Result<(Engine, String, Option<String>)> {
    let Some(pasted) = parse(url) else {
        bail!(unknown_scheme(url).unwrap_or_else(|| tr!("This is not a valid connection URL")));
    };
    let password = password.map(str::to_owned).or(pasted.password);
    let connection = pasted.url;
    let engine = connection.product.engine();
    if engine.is_file() {
        return Ok((engine, connection.to_url()?, password));
    }
    let secret_options =
        pasted.secret_options.iter().map(|(name, value)| (name.clone(), value.expose().to_owned()));
    let mut options: Vec<_> = connection.other_options.iter().cloned().chain(secret_options).collect();
    options.retain(|(name, _)| is_used(engine, name));
    let has_own_port = connection.product.default_port() != engine.default_port();
    let port = connection.port.or(has_own_port.then_some(connection.product.default_port()));
    let scheme = match engine {
        Engine::MongoDb if connection.finds_servers_in_dns => DNS_SCHEME,
        Engine::Redis if connection.requires_tls => "rediss",
        engine => engine.scheme(),
    };
    Ok((engine, connection.server_url(scheme, port, &options)?, password))
}

/// Reads what people copy: a URL, or a line of a settings file or a program with one in it.
/// None while the text is not the URL of a database Swale knows.
pub fn parse(text: &str) -> Option<PastedUrl> {
    let url = Url::parse(&with_one_host(&plain_url(text))).ok()?;
    let product = Product::of_url(&url)?;
    let database = if product.engine().is_file() {
        // Some programs write four slashes before a whole path.
        url.path().find(|character| character != '/').map_or("/", |start| &url.path()[start.max(1) - 1..])
    } else {
        url.path().trim_start_matches('/')
    };
    let finds_servers_in_dns = url.scheme() == DNS_SCHEME;
    let mut parsed = ConnectionUrl {
        host: url.host_str().unwrap_or_default().to_owned(),
        port: url.port(),
        user: percent_decode(url.username()),
        database: if product.engine().is_file() {
            path_from_url(percent_decode(database))
        } else {
            percent_decode(database)
        },
        requires_tls: finds_servers_in_dns || matches!(url.scheme(), "rediss" | "valkeys"),
        finds_servers_in_dns,
        ..ConnectionUrl::new(product)
    };
    let mut password = url.password().map(percent_decode);
    let mut secret_options = Vec::new();
    for (name, value) in url.query_pairs().into_owned() {
        let lowercase_name = name.to_ascii_lowercase();
        let is_one_of = |names: &[&str]| names.contains(&lowercase_name.as_str());
        if is_one_of(&TLS_OPTIONS) {
            parsed.requires_tls = demands_tls(&value);
        } else if is_one_of(&PASSWORD_OPTIONS) {
            password.get_or_insert(value);
        } else if is_one_of(&USER_OPTIONS) && parsed.user.is_empty() {
            parsed.user = value;
        } else if is_one_of(&DATABASE_OPTIONS) && parsed.database.is_empty() {
            parsed.database = value;
        } else if is_secret(&name, &value) {
            secret_options.push((name, Secret::new(value)));
        } else {
            parsed.other_options.push((name, value));
        }
    }
    if parsed.lacks_login_database() && !parsed.database.is_empty() {
        // What a URL without the option means.
        parsed.other_options.push((LOGIN_DATABASE.to_owned(), parsed.database.clone()));
    }
    Some(PastedUrl { url: parsed, password, secret_options })
}

/// Says which databases Swale knows when the text is the URL of something else.
pub fn unknown_scheme(text: &str) -> Option<String> {
    let url = plain_url(text);
    let (scheme, _) = url.split_once("://")?;
    if parse(text).is_some() || scheme.is_empty() || !scheme.chars().all(char::is_alphanumeric) {
        return None;
    }
    let known: Vec<&str> = Engine::ALL.map(Engine::label).to_vec();
    let is_known =
        Url::parse(&format!("{scheme}://localhost")).is_ok_and(|url| Product::of_url(&url).is_some());
    Some(if is_known {
        tr!("This is not a valid connection URL")
    } else {
        tr!("Swale does not know %{scheme}:// addresses. It opens %{known}", scheme, known = known.join(", "))
    })
}

/// Takes the URL out of `export DATABASE_URL="postgresql+asyncpg://..."` or `jdbc:postgresql://...`.
fn plain_url(text: &str) -> String {
    let text = text.trim();
    let text = text.strip_prefix("export ").unwrap_or(text);
    let is_name = |name: &str| {
        let name = name.trim();
        !name.is_empty()
            && name.chars().all(|character| character.is_ascii_alphanumeric() || character == '_')
    };
    let text = match text.split_once('=') {
        Some((name, value)) if is_name(name) => value,
        _ => text,
    };
    let is_around = |character: char| character.is_whitespace() || "\"'`;,".contains(character);
    let text = text.trim_matches(is_around);
    let text = text.strip_prefix("jdbc:").unwrap_or(text);
    let Some((scheme, rest)) = text.split_once(':') else { return text.to_owned() };
    let scheme = scheme.to_ascii_lowercase();
    let scheme = match scheme.split_once('+') {
        // The part behind the plus names a driver of another language.
        Some((engine, _)) if scheme != DNS_SCHEME => engine,
        _ => &scheme,
    };
    match rest.split_once(';') {
        // JDBC writes the options of SQL Server in its own way.
        Some((server, options)) if matches!(scheme, "sqlserver" | "mssql") => {
            let mut query = url::form_urlencoded::Serializer::new(String::new());
            query.extend_pairs(options.split(';').filter_map(|option| option.split_once('=')));
            format!("{scheme}:{server}?{}", query.finish())
        }
        _ => format!("{scheme}:{rest}"),
    }
}

/// MongoDB lists the members of a replica set with commas, and one is enough to find the others.
/// shortcut: that one has to be up, upgrade when people connect while members are down.
fn with_one_host(text: &str) -> Cow<'_, str> {
    let Some(rest) = text.strip_prefix("mongodb://") else { return text.into() };
    let (servers, path) = rest.split_at(rest.find(['/', '?']).unwrap_or(rest.len()));
    match servers.split_once(',') {
        Some((first, _)) => format!("mongodb://{first}{path}").into(),
        None => text.into(),
    }
}

/// How the driver of an engine is asked for TLS.
fn tls_option(engine: Engine) -> (&'static str, &'static str) {
    match engine {
        Engine::Postgres => ("sslmode", "require"),
        Engine::MySql => ("ssl-mode", "REQUIRED"),
        Engine::ClickHouse | Engine::Qdrant | Engine::Cassandra | Engine::Elasticsearch => ("secure", "true"),
        Engine::MongoDb | Engine::Redis | Engine::Sqlite => ("tls", "true"),
        Engine::SqlServer => ("encrypt", "true"),
    }
}

/// The verifying modes count too, because Swale verifies the certificate whenever TLS is required.
fn demands_tls(value: &str) -> bool {
    let value = value.to_ascii_lowercase();
    let is_demand = matches!(
        value.as_str(),
        "require"
            | "required"
            | "verify-ca"
            | "verify_ca"
            | "verify-full"
            | "verify_identity"
            | "true"
            | "1"
            | "on"
            | "yes"
            | "strict"
            | "mandatory"
    );
    is_demand || value.replace(' ', "").contains(r#""rejectunauthorized":true"#)
}

fn is_used(engine: Engine, option: &str) -> bool {
    used_options(engine).contains(&option.to_ascii_lowercase().as_str())
}

/// Some options have a harmless name and a whole login as their value.
pub fn is_secret(name: &str, value: &str) -> bool {
    let holds_login = value.contains("://") && value.contains('@');
    is_secret_option(name) || value.to_ascii_lowercase().contains("token:") || holds_login
}

fn percent_decode(encoded: &str) -> String {
    // A form value decodes "+" as a space, which the parts of a URL before the query do not.
    let form_value = format!("value={}", encoded.replace('+', "%2B").replace('&', "%26"));
    let decoded = url::form_urlencoded::parse(form_value.as_bytes()).next();
    decoded.map(|(_, value)| value).map(Cow::into_owned).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::products::PRODUCTS;

    #[test]
    fn a_pasted_url_fills_the_form_and_comes_back_without_its_password() {
        let text = " postgres://me%40work:p%40s+s&x@db.example:5433/my%20shop?sslmode=verify-full&options=a ";
        let pasted = parse(text).unwrap();
        assert_eq!(pasted.password.as_deref(), Some("p@s+s&x"));
        assert_eq!(pasted.url.user, "me@work");
        assert_eq!(pasted.url.database, "my shop");
        assert!(pasted.url.requires_tls);

        let written = pasted.url.to_url().unwrap();
        assert_eq!(written, "postgres://me%40work@db.example:5433/my%20shop?options=a&sslmode=require");
        assert_eq!(
            parse(&written).unwrap(),
            PastedUrl { url: pasted.url, password: None, secret_options: vec![] }
        );
    }

    #[test]
    fn a_tunnel_changes_only_the_way_to_the_server() {
        let local = |url: &str| parse(url).unwrap().url.through_local_port(50_000).unwrap().to_url().unwrap();
        assert_eq!(
            local("postgres://me@db.example/shop?sslmode=require"),
            "postgres://me@db.example:50000/shop?sslmode=require"
        );
        assert_eq!(local("mysql://me@db.example/shop"), "mysql://me@127.0.0.1:50000/shop");
        assert!(
            local("mongodb://me@a.example,b.example/shop?authSource=shop").contains("directConnection=true")
        );
        for url in ["mysql://db.example?ssl-mode=required", "mongodb+srv://db.example", "sqlite:///shop.db"] {
            assert!(parse(url).unwrap().url.through_local_port(50_000).is_err(), "{url}");
        }
    }

    #[test]
    fn every_product_keeps_its_name_and_tls_choice() {
        for product in PRODUCTS.iter().filter(|product| !product.engine().is_file()) {
            // A host of its own is all that tells such a product apart.
            let has_own_scheme = product.scheme() != product.engine().scheme();
            let expected = if has_own_scheme { product.label() } else { product.engine().label() };
            for requires_tls in [false, true] {
                let url = ConnectionUrl { host: "::1".into(), requires_tls, ..ConnectionUrl::new(product) };
                let read_back = parse(&url.to_url().unwrap()).unwrap().url;
                assert_eq!((read_back.product.label(), read_back.requires_tls), (expected, requires_tls));
                assert_eq!(read_back.host, "[::1]");
            }
        }
    }

    #[test]
    fn mongodb_urls_keep_what_the_form_does_not_show() {
        let atlas = parse("mongodb+srv://me:secret@shop.example.net/orders").unwrap();
        assert!(atlas.url.requires_tls && atlas.url.finds_servers_in_dns);
        let written = atlas.url.to_url().unwrap();
        assert_eq!(written, "mongodb+srv://me@shop.example.net/orders?authSource=orders&tls=true");
        assert_eq!(parse(&written).unwrap().url, atlas.url);
        let without_tls = ConnectionUrl { requires_tls: false, ..atlas.url };
        assert_eq!(parse(&without_tls.to_url().unwrap()).unwrap().url, without_tls);

        let mut typed = ConnectionUrl { user: "me".into(), ..parse("mongodb://localhost").unwrap().url };
        typed.database = "shop".into();
        assert_eq!(typed.to_url().unwrap(), "mongodb://me@localhost/shop?authSource=admin");

        let members = parse("mongodb://a.example:1,b.example:2/?replicaSet=rs").unwrap().url;
        assert_eq!(members.to_url().unwrap(), "mongodb://a.example:1?replicaSet=rs");
    }

    #[test]
    fn any_path_survives_the_url() {
        let path = "/Users/ayşe/50% off?#/shop.db";
        let url = ConnectionUrl::of_file(Path::new(path)).unwrap();
        assert_eq!(parse(&url.to_url().unwrap()).unwrap().url, url);
        assert_eq!((url.summary().as_str(), url.suggested_name().as_str()), (path, "shop.db"));
        assert!(ConnectionUrl::new(Product::of_engine(Engine::Sqlite)).to_url().is_err());
    }

    #[test]
    fn reads_what_people_copy() {
        for (text, product, url) in [
            (
                r#"export DATABASE_URL="postgresql://me@db.example/shop""#,
                "PostgreSQL",
                "postgres://me@db.example/shop",
            ),
            ("DB_URL = 'mysql+pymysql://me@db.example/shop';", "MySQL", "mysql://me@db.example/shop"),
            ("`postgresql+asyncpg://db.example:5433`", "PostgreSQL", "postgres://db.example:5433"),
            (
                "jdbc:postgresql://db.example/shop?user=me&ssl=true",
                "PostgreSQL",
                "postgres://me@db.example/shop?sslmode=require",
            ),
            (
                "jdbc:sqlserver://db.example:1444;databaseName=my shop;encrypt=true;user=me",
                "SQL Server",
                "sqlserver://me@db.example:1444/my%20shop?encrypt=true",
            ),
            ("jdbc:sqlite:/tmp/shop.db", "SQLite", "sqlite:///tmp/shop.db"),
            ("sqlite:////tmp/shop.db", "SQLite", "sqlite:///tmp/shop.db"),
            (
                "postgres://me@ep-a.eu.aws.neon.tech/shop?sslmode=require",
                "Neon",
                "postgres://me@ep-a.eu.aws.neon.tech/shop?sslmode=require",
            ),
            (
                "postgres://a.b.cockroachlabs.cloud:26257/shop",
                "CockroachDB",
                "postgres://a.b.cockroachlabs.cloud:26257/shop",
            ),
            ("valkeys://cache.example", "Valkey", "valkey://cache.example?tls=true"),
            (
                r#"mysql://a.psdb.cloud/shop?ssl={"rejectUnauthorized":true}"#,
                "PlanetScale",
                "mysql://a.psdb.cloud/shop?ssl-mode=REQUIRED",
            ),
        ] {
            let pasted = parse(text).unwrap_or_else(|| panic!("{text} was not understood"));
            assert_eq!((pasted.url.product.label(), pasted.url.to_url().unwrap().as_str()), (product, url));
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_file_of_windows_keeps_its_path() {
        for path in [r"C:\Users\me\my shop 100%#.db", r"\\?\C:\Users\me\my shop 100%#.db"] {
            let url = ConnectionUrl::of_file(Path::new(path)).unwrap().to_url().unwrap();
            assert_eq!(url, "sqlite:///C:/Users/me/my%20shop%20100%25%23.db");
            let read = parse(&url).unwrap().url;
            assert_eq!(read.database, r"C:\Users\me\my shop 100%#.db");
            assert_eq!(read.suggested_name(), "my shop 100%#.db");
        }
        assert_eq!(parse(r"sqlite:///D:\shop.db").unwrap().url.database, r"D:\shop.db");
        assert!(ConnectionUrl::of_file(Path::new("shop.db")).unwrap().to_url().is_err());
    }

    #[test]
    fn secrets_never_reach_the_connection_list() {
        let text = "postgres://db.example/shop?user=me&password=leaked1&sslpassword=leaked2&pgbouncer=true";
        let pasted = parse(text).unwrap();
        assert_eq!(pasted.password.as_deref(), Some("leaked1"));
        assert_eq!(pasted.secret_options, [("sslpassword".to_owned(), Secret::new("leaked2".to_owned()))]);
        assert!(
            !pasted.url.to_url().unwrap().contains("leaked") && !format!("{pasted:?}").contains("leaked")
        );
    }

    #[test]
    fn drivers_only_get_what_they_know() {
        let text =
            "cockroachdb://me:secret@localhost/shop?pgbouncer=true&connection_limit=1&options=-c%20a%3Db";
        assert_eq!(parse(text).unwrap().url.unused_options(), ["pgbouncer", "connection_limit"]);
        let (engine, url, password) = for_driver(text, None).unwrap();
        assert_eq!((engine, password.as_deref()), (Engine::Postgres, Some("secret")));
        assert_eq!(url, "postgres://me@localhost:26257/shop?options=-c%20a%3Db");
        assert_eq!(for_driver("dragonfly://a?tls=true", None).unwrap().1, "rediss://a");
        assert_eq!(for_driver("clickhouse://a?secure=1", None).unwrap().1, "clickhouse://a?secure=true");
    }

    #[test]
    fn other_text_is_not_a_connection() {
        assert_eq!(parse("db.example"), None);
        assert_eq!(parse("https://db.example"), None);
        let message = unknown_scheme("oracle://db.example").unwrap();
        assert!(message.contains("oracle://") && message.contains("MongoDB"), "{message}");
        assert_eq!(unknown_scheme("postgres://db.example").or(unknown_scheme("db.example")), None);
        assert!(ConnectionUrl::new(Product::of_engine(Engine::Postgres)).to_url().is_err());
    }
}
