//! The logins that this person already gave to `psql` and `mysql`: a few variables, `~/.pgpass` and `~/.my.cnf`.

use std::{env, fs, net::IpAddr, path::Path};

use super::{HOST, login::Way};
use crate::{db::Engine, platform, products::Product, secrets::Secret};

/// Rights that others may not have to a file. The usual clients ignore the file otherwise.
#[cfg(unix)]
mod refused_rights {
    /// Of `~/.pgpass`: none at all.
    pub const ANY: u32 = 0o077;
    /// Of `~/.my.cnf`: nobody else may write it.
    pub const WRITING: u32 = 0o002;
}
/// Windows has no such rights, and its clients do not check.
#[cfg(windows)]
mod refused_rights {
    pub const ANY: u32 = 0;
    pub const WRITING: u32 = 0;
}

/// Everything that is read, before anything is chosen from it.
#[derive(Debug, Default)]
pub struct ClientFiles {
    pub postgres: PostgresVariables,
    pub pgpass: Option<Secret>,
    pub my_cnf: Option<Secret>,
    /// The name of the person on this computer.
    pub login_name: Option<String>,
}

/// `PGHOST`, `PGPORT`, `PGUSER` and `PGPASSWORD`.
#[derive(Debug, Default)]
pub struct PostgresVariables {
    pub host: Option<String>,
    pub port: Option<String>,
    pub user: Option<String>,
    pub password: Option<Secret>,
}

impl ClientFiles {
    /// This blocks.
    pub fn read() -> Self {
        let variable = |name: &str| env::var(name).ok().filter(|value| !value.is_empty());
        let home = env::home_dir().unwrap_or_default();
        let pgpass = env::var_os("PGPASSFILE").map(Into::into).unwrap_or_else(|| {
            if cfg!(windows) {
                platform::settings_of_programs(&home).join("postgresql").join("pgpass.conf")
            } else {
                home.join(".pgpass")
            }
        });
        Self {
            postgres: PostgresVariables {
                host: variable("PGHOST"),
                port: variable("PGPORT"),
                user: variable("PGUSER"),
                password: variable("PGPASSWORD").map(Secret::new),
            },
            pgpass: read_file(&pgpass, refused_rights::ANY),
            my_cnf: read_file(&home.join(".my.cnf"), refused_rights::WRITING),
            login_name: variable(if cfg!(windows) { "USERNAME" } else { "USER" }),
        }
    }

    /// None when they say nothing about a server of this product on this port.
    pub fn way(&self, product: &Product, port: u16) -> Option<Way> {
        match product.engine() {
            Engine::Postgres => self.postgres_way(product.usual_user(), port),
            Engine::MySql => self.mysql_way(port),
            _ => None,
        }
    }

    fn postgres_way(&self, usual_user: &str, port: u16) -> Option<Way> {
        // The variables describe one server, and that can be another one.
        let variables = Some(&self.postgres).filter(|variables| variables.are_for(port));
        let user = variables.and_then(|variables| variables.user.clone());
        if let Some(password) = variables.and_then(|variables| variables.password.clone()) {
            let user = user.unwrap_or_else(|| usual_user.to_owned());
            return Some(Way { user, password: Some(password), database: String::new() });
        }
        let asked = match &user {
            Some(user) => AskedUser::Named(user),
            None => AskedUser::Usual { usual_user, login_name: self.login_name.as_deref() },
        };
        let from_file = self.pgpass.as_ref().and_then(|file| way_in_pgpass(file.expose(), port, asked));
        from_file.or_else(|| Some(Way { user: user?, password: None, database: String::new() }))
    }

    fn mysql_way(&self, port: u16) -> Option<Way> {
        let options = client_options(self.my_cnf.as_ref()?.expose());
        // The last one counts.
        let option = |name: &str| {
            let found = options.iter().rev().find(|(known, _)| known == name);
            found.map(|(_, value)| value.expose()).filter(|value| !value.is_empty())
        };
        let is_this_server = option("host").is_none_or(is_this_computer)
            && option("port").is_none_or(|text| text.parse() == Ok(port));
        let password = option("password").map(|password| Secret::new(password.to_owned()));
        if !is_this_server || (password.is_none() && option("user").is_none()) {
            return None;
        }
        let user = option("user").or(self.login_name.as_deref())?.to_owned();
        Some(Way { user, password, database: String::new() })
    }
}

impl PostgresVariables {
    fn are_for(&self, port: u16) -> bool {
        // A path is the folder of a local socket.
        let is_here = |host: &String| host.starts_with('/') || is_this_computer(host);
        let is_port = |text: &String| text.parse() == Ok(port);
        self.host.as_ref().is_none_or(is_here) && self.port.as_ref().is_none_or(is_port)
    }
}

fn is_this_computer(host: &str) -> bool {
    host == HOST || host.parse::<IpAddr>().is_ok_and(|address| address.is_loopback())
}

/// None when it is missing, or when others have rights to it that they should not have.
fn read_file(path: &Path, refused_rights: u32) -> Option<Secret> {
    #[cfg(unix)]
    let rights = std::os::unix::fs::PermissionsExt::mode(&fs::metadata(path).ok()?.permissions());
    #[cfg(windows)]
    let rights = 0;
    let is_open_to_others = rights & refused_rights != 0;
    fs::read_to_string(path).ok().filter(|_| !is_open_to_others).map(Secret::new)
}

/// Whom a line of `~/.pgpass` has to be for.
#[derive(Clone, Copy)]
enum AskedUser<'a> {
    Named(&'a str),
    /// Nobody named one, so a line that names this server may do it.
    Usual {
        usual_user: &'a str,
        login_name: Option<&'a str>,
    },
}

/// `host:port:database:user:password`, where the first line that fits counts and `*` fits everything. A colon or a
/// backslash inside a field stands behind a backslash.
fn way_in_pgpass(file: &str, port: u16, asked: AskedUser) -> Option<Way> {
    file.lines().filter(|line| !line.starts_with('#')).find_map(|line| {
        let mut fields = fields_of(line).into_iter();
        let [host, line_port, database, user, password] = std::array::from_fn(|_| fields.next());
        let (host, line_port, database, user) = (host?, line_port?, database?, user?);
        let is_for_every_host = host == "*";
        let is_this_server =
            (is_for_every_host || host == HOST) && (line_port == "*" || line_port.parse() == Ok(port));
        // This word stands for copying a server, not for a database.
        if !is_this_server || database == "replication" {
            return None;
        }
        let user = match asked {
            AskedUser::Named(name) => (user == "*" || user == name).then(|| name.to_owned())?,
            AskedUser::Usual { usual_user, .. } if user == "*" => usual_user.to_owned(),
            AskedUser::Usual { usual_user, login_name } => {
                // The line may be meant for a server far away, whose password has no business here.
                let is_expected = user == usual_user || Some(user.as_str()) == login_name;
                (!is_for_every_host || is_expected).then_some(user)?
            }
        };
        let password = password.filter(|password| !password.is_empty()).map(Secret::new)?;
        let database = if database == "*" { String::new() } else { database };
        Some(Way { user, password: Some(password), database })
    })
}

fn fields_of(line: &str) -> Vec<String> {
    let mut fields = vec![String::new()];
    let mut characters = line.chars();
    while let Some(character) = characters.next() {
        let is_escape = character == '\\';
        let character = if is_escape { characters.next().unwrap_or('\\') } else { character };
        if character == ':' && !is_escape {
            fields.push(String::new());
        } else if let Some(field) = fields.last_mut() {
            field.push(character);
        }
    }
    fields
}

/// The options under `[client]` in `~/.my.cnf`, in their order.
/// shortcut: files that it includes are not read, upgrade when someone keeps the login in one.
fn client_options(file: &str) -> Vec<(String, Secret)> {
    let mut is_in_client = false;
    let mut options = Vec::new();
    for line in file.lines().map(str::trim) {
        if let Some(group) = line.strip_prefix('[') {
            is_in_client = group.split(']').next().is_some_and(|name| name.trim() == "client");
        } else if is_in_client
            && !line.starts_with(['#', ';', '!'])
            && let Some((name, value)) = line.split_once('=')
        {
            options.push((name.trim().replace('_', "-"), Secret::new(option_value(value.trim()))));
        }
    }
    options
}

/// Takes off the quotes, or a comment behind a value without them, and reads the escapes.
fn option_value(text: &str) -> String {
    let quote = text.chars().next().filter(|first| ['"', '\''].contains(first));
    let mut value = String::new();
    let mut characters = text.chars().skip(usize::from(quote.is_some()));
    while let Some(character) = characters.next() {
        match character {
            '\\' => match characters.next() {
                Some('n') => value.push('\n'),
                Some('t') => value.push('\t'),
                Some('r') => value.push('\r'),
                Some('b') => value.push('\u{8}'),
                Some('s') => value.push(' '),
                Some(escaped @ ('\\' | '"' | '\'')) => value.push(escaped),
                Some(other) => value.extend(['\\', other]),
                None => value.push('\\'),
            },
            _ if Some(character) == quote => return value,
            '#' if quote.is_none() => return value.trim_end().to_owned(),
            _ => value.push(character),
        }
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    const PORT: u16 = 5433;

    fn way(user: &str, password: &str, database: &str) -> Option<Way> {
        Some(Way {
            user: user.to_owned(),
            password: Some(Secret::new(password.to_owned())).filter(|password| !password.is_empty()),
            database: database.to_owned(),
        })
    }

    fn postgres() -> &'static Product {
        Product::of_engine(Engine::Postgres)
    }

    fn mysql() -> &'static Product {
        Product::of_engine(Engine::MySql)
    }

    fn with_pgpass(file: &str) -> ClientFiles {
        ClientFiles {
            pgpass: Some(Secret::new(file.to_owned())),
            login_name: Some("ayse".to_owned()),
            ..ClientFiles::default()
        }
    }

    fn with_my_cnf(file: &str) -> ClientFiles {
        ClientFiles {
            my_cnf: Some(Secret::new(file.to_owned())),
            login_name: Some("ayse".to_owned()),
            ..ClientFiles::default()
        }
    }

    #[test]
    fn the_first_line_of_pgpass_that_fits_counts() {
        for (file, expected) in [
            ("localhost:5433:orders:shop:pw", way("shop", "pw", "orders")),
            ("# localhost:5433:*:shop:no\n\nlocalhost:5433:*:shop:pw", way("shop", "pw", "")),
            ("localhost:5432:*:*:no\ndb.example:5433:*:*:no\n*:*:*:*:pw", way("postgres", "pw", "")),
            ("localhost:*:*:one:first\nlocalhost:*:*:two:second", way("one", "first", "")),
            (r"localhost:5433:a\:b:c\\d:p\:w\\", way(r"c\d", r"p:w\", "a:b")),
            ("localhost:5433:*:shop:pw:rest", way("shop", "pw", "")),
            ("localhost:5433:replication:copy:no\nlocalhost:5433:*:shop:pw", way("shop", "pw", "")),
            // For every server, so only for the names that would be typed here.
            ("*:*:*:admin_of_production:no\n*:*:*:ayse:pw", way("ayse", "pw", "")),
            ("127.0.0.1:5433:*:shop:pw", None),
            ("localhost:5433:*:shop:", None),
            ("localhost:5433:*:shop", None),
            ("", None),
        ] {
            assert!(with_pgpass(file).way(postgres(), PORT) == expected, "{file}");
        }
        assert!(with_pgpass("*:*:*:*:pw").way(mysql(), PORT).is_none());
    }

    #[test]
    fn the_variables_of_psql_come_before_its_file() {
        let mut files = with_pgpass("localhost:*:*:shop:file\nlocalhost:*:*:me:mine");
        files.postgres.user = Some("me".to_owned());
        assert!(files.way(postgres(), PORT) == way("me", "mine", ""));
        files.postgres.password = Some(Secret::new("variable".to_owned()));
        assert!(files.way(postgres(), PORT) == way("me", "variable", ""));
        files.postgres.user = None;
        assert!(files.way(postgres(), PORT) == way("postgres", "variable", ""));

        // They are for another server.
        files.postgres.host = Some("db.example".to_owned());
        assert!(files.way(postgres(), PORT) == way("shop", "file", ""));
        files.postgres.host = Some("127.0.0.1".to_owned());
        files.postgres.port = Some("5432".to_owned());
        assert!(files.way(postgres(), PORT) == way("shop", "file", ""));

        let user = Some("me".to_owned());
        let only_user = PostgresVariables { user, ..PostgresVariables::default() };
        let files = ClientFiles { postgres: only_user, ..ClientFiles::default() };
        assert!(files.way(postgres(), PORT) == way("me", "", ""));
    }

    #[test]
    fn my_cnf_is_read_like_the_client_reads_it() {
        for (file, expected) in [
            ("[client]\nuser = shop\npassword = pw", way("shop", "pw", "")),
            ("[client]\nuser=shop\npassword=\"p#w \" # note", way("shop", "p#w ", "")),
            ("[client]\nuser=shop\npassword=p\\sw # note", way("shop", "p w", "")),
            ("[client]\npassword='it\\'s'", way("ayse", "it's", "")),
            ("[client]\nuser=one\nuser=two\n[mysql]\nuser=three", way("two", "", "")),
            ("[client]\nhost=127.0.0.1\nport=5433\nuser=shop\npassword=pw", way("shop", "pw", "")),
            ("[client]\nport=3306\nuser=shop\npassword=pw", None),
            ("[client]\nhost=db.example\nuser=shop\npassword=pw", None),
            ("[mysqld]\nuser=mysql\npassword=no", None),
            ("[client]\n# user=shop\n;password=no\npassword", None),
        ] {
            assert!(with_my_cnf(file).way(mysql(), PORT) == expected, "{file}");
        }
        assert!(with_my_cnf("[client]\nuser=shop\npassword=pw").way(postgres(), PORT).is_none());
    }

    #[test]
    fn debug_shows_no_password() {
        let mut files = with_pgpass("localhost:*:*:shop:hunter2");
        files.my_cnf = Some(Secret::new("[client]\npassword=hunter2".to_owned()));
        files.postgres.password = Some(Secret::new("hunter2".to_owned()));
        let shown = format!("{files:?} {:?}", files.way(postgres(), PORT));
        assert!(!shown.contains("hunter2"), "{shown}");
    }

    #[cfg(unix)]
    #[test]
    fn a_file_that_others_can_open_is_ignored() {
        use std::os::unix::fs::PermissionsExt as _;

        let path = env::temp_dir().join(format!("swale-pgpass-{}", std::process::id()));
        fs::write(&path, "*:*:*:*:pw").unwrap();
        let read = |mode: u32, refused: u32| {
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
            read_file(&path, refused).is_some()
        };
        assert!(read(0o600, refused_rights::ANY) && !read(0o640, refused_rights::ANY));
        assert!(read(0o644, refused_rights::WRITING) && !read(0o666, refused_rights::WRITING));
        fs::remove_file(&path).unwrap();
        assert!(read_file(&path, refused_rights::ANY).is_none());
    }
}
