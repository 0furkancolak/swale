//! What a container was started with: its variables and its command. The names of the variables that hold a login are
//! those of the images that `products` lists.

use serde::Deserialize;

use super::login::Way;
use crate::{db::Engine, products::Product, secrets::Secret};

/// A command or a variable with this option says the password of Redis and its relatives.
const PASSWORD_OPTION: &str = "--requirepass";
/// Variables that images of Redis and Valkey add to the command.
const COMMAND_VARIABLES: [&str; 3] = ["REDIS_ARGS", "REDIS_EXTRA_FLAGS", "VALKEY_EXTRA_FLAGS"];

/// Every value counts as secret, because nobody knows what a person put there.
#[derive(Debug, Default)]
pub struct StartedWith {
    variables: Vec<(String, Secret)>,
    arguments: Vec<Secret>,
}

/// How the engine tells it. No `Debug`, because it holds passwords.
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Details {
    args: Option<Vec<String>>,
    config: Config,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Config {
    env: Option<Vec<String>>,
}

/// The variables that an image reads one login from.
struct LoginVariables {
    user: Option<&'static str>,
    /// Who it is without that variable. None when the image then makes no login.
    usual_user: Option<&'static str>,
    password: &'static str,
    /// Which database the image makes. MongoDB makes none, so its variable is left out.
    database: Option<&'static str>,
}

const POSTGRES: [LoginVariables; 3] = [
    LoginVariables {
        user: Some("POSTGRES_USER"),
        usual_user: Some("postgres"),
        password: "POSTGRES_PASSWORD",
        database: Some("POSTGRES_DB"),
    },
    LoginVariables {
        user: Some("POSTGRESQL_USERNAME"),
        usual_user: Some("postgres"),
        password: "POSTGRESQL_PASSWORD",
        database: Some("POSTGRESQL_DATABASE"),
    },
    LoginVariables {
        user: Some("COCKROACH_USER"),
        usual_user: None,
        password: "COCKROACH_PASSWORD",
        database: Some("COCKROACH_DATABASE"),
    },
];

/// The user of the project comes before root, who may do more than a look needs.
const MYSQL: [LoginVariables; 4] = [
    LoginVariables {
        user: Some("MARIADB_USER"),
        usual_user: None,
        password: "MARIADB_PASSWORD",
        database: Some("MARIADB_DATABASE"),
    },
    LoginVariables {
        user: Some("MYSQL_USER"),
        usual_user: None,
        password: "MYSQL_PASSWORD",
        database: Some("MYSQL_DATABASE"),
    },
    LoginVariables {
        user: None,
        usual_user: Some("root"),
        password: "MARIADB_ROOT_PASSWORD",
        database: Some("MARIADB_DATABASE"),
    },
    LoginVariables {
        user: None,
        usual_user: Some("root"),
        password: "MYSQL_ROOT_PASSWORD",
        database: Some("MYSQL_DATABASE"),
    },
];

const MONGODB: [LoginVariables; 3] = [
    LoginVariables {
        user: Some("MONGO_INITDB_ROOT_USERNAME"),
        usual_user: None,
        password: "MONGO_INITDB_ROOT_PASSWORD",
        database: None,
    },
    LoginVariables {
        user: Some("MONGODB_INITDB_ROOT_USERNAME"),
        usual_user: None,
        password: "MONGODB_INITDB_ROOT_PASSWORD",
        database: None,
    },
    LoginVariables {
        user: Some("MONGODB_ROOT_USER"),
        usual_user: Some("root"),
        password: "MONGODB_ROOT_PASSWORD",
        database: None,
    },
];

const CLICKHOUSE: [LoginVariables; 2] = [
    LoginVariables {
        user: Some("CLICKHOUSE_USER"),
        usual_user: Some("default"),
        password: "CLICKHOUSE_PASSWORD",
        database: Some("CLICKHOUSE_DB"),
    },
    LoginVariables {
        user: Some("CLICKHOUSE_ADMIN_USER"),
        usual_user: Some("default"),
        password: "CLICKHOUSE_ADMIN_PASSWORD",
        database: None,
    },
];

const CASSANDRA: [LoginVariables; 1] = [LoginVariables {
    user: Some("CASSANDRA_USER"),
    usual_user: Some("cassandra"),
    password: "CASSANDRA_PASSWORD",
    database: None,
}];

const REDIS: [LoginVariables; 4] = [
    only_password("REDIS_PASSWORD", ""),
    only_password("VALKEY_PASSWORD", ""),
    only_password("DFLY_requirepass", ""),
    only_password("DFLY_PASSWORD", ""),
];

const SQL_SERVER: [LoginVariables; 2] =
    [only_password("MSSQL_SA_PASSWORD", "sa"), only_password("SA_PASSWORD", "sa")];

const ELASTICSEARCH: [LoginVariables; 3] = [
    only_password("ELASTIC_PASSWORD", "elastic"),
    only_password("ELASTICSEARCH_PASSWORD", "elastic"),
    only_password("OPENSEARCH_INITIAL_ADMIN_PASSWORD", "admin"),
];

const QDRANT: [LoginVariables; 1] = [only_password("QDRANT__SERVICE__API_KEY", "")];

const fn only_password(password: &'static str, user: &'static str) -> LoginVariables {
    LoginVariables { user: None, usual_user: Some(user), password, database: None }
}

fn login_variables(engine: Engine) -> &'static [LoginVariables] {
    match engine {
        Engine::Postgres => &POSTGRES,
        Engine::MySql => &MYSQL,
        Engine::MongoDb => &MONGODB,
        Engine::ClickHouse => &CLICKHOUSE,
        Engine::Cassandra => &CASSANDRA,
        Engine::Redis => &REDIS,
        Engine::SqlServer => &SQL_SERVER,
        Engine::Elasticsearch => &ELASTICSEARCH,
        Engine::Qdrant => &QDRANT,
        Engine::Sqlite => &[],
    }
}

impl StartedWith {
    /// Reads the answer of the engine. The error is left out, because it could repeat a password.
    pub fn read(answer: &[u8]) -> Option<Self> {
        let details: Details = serde_json::from_slice(answer).ok()?;
        let variables = details.config.env.into_iter().flatten().filter_map(|variable| {
            let variable = Secret::new(variable);
            let (name, value) = variable.expose().split_once('=')?;
            Some((name.to_owned(), Secret::new(value.to_owned())))
        });
        Some(Self {
            variables: variables.collect(),
            arguments: details.args.into_iter().flatten().map(Secret::new).collect(),
        })
    }

    /// The logins that it was set up with. A password in a file of the container stays unknown.
    pub fn ways(&self, product: &Product) -> Vec<Way> {
        let engine = product.engine();
        let in_command = if engine == Engine::Redis { self.password_in_command() } else { None };
        let in_command = in_command.map(|password| Way {
            user: String::new(),
            password: Some(password),
            database: String::new(),
        });
        let in_variables = login_variables(engine).iter().filter_map(|names| self.way_of(names));
        in_command.into_iter().chain(in_variables).collect()
    }

    fn way_of(&self, names: &LoginVariables) -> Option<Way> {
        let password = self.variable(names.password).cloned();
        let is_in_file = self.variable(&format!("{}_FILE", names.password)).is_some();
        if password.is_none() && is_in_file {
            return None;
        }
        let user = names.user.and_then(|name| self.variable(name)).map(Secret::expose);
        let usual_user = names.usual_user.filter(|_| password.is_some());
        let database = names.database.and_then(|name| self.variable(name)).map(Secret::expose);
        Some(Way {
            user: user.or(usual_user)?.to_owned(),
            password,
            database: database.unwrap_or_default().to_owned(),
        })
    }

    /// Empty counts as missing, as it does for the images.
    fn variable(&self, name: &str) -> Option<&Secret> {
        let found = self.variables.iter().find(|(known, _)| known == name);
        found.map(|(_, value)| value).filter(|value| !value.is_empty())
    }

    fn password_in_command(&self) -> Option<Secret> {
        let from_variables = COMMAND_VARIABLES.iter().filter_map(|name| self.variable(name));
        let mut words = self.arguments.iter().chain(from_variables).flat_map(|text| words_of(text.expose()));
        let password = loop {
            let word = words.next()?;
            if word == PASSWORD_OPTION {
                break words.next()?;
            }
            if let Some(password) = word.strip_prefix(PASSWORD_OPTION).and_then(|rest| rest.strip_prefix('='))
            {
                break password;
            }
        };
        // A shell in the container fills in `$NAME` and `${NAME}`.
        let name = password.strip_prefix('$').map(|name| name.trim_matches(['{', '}']));
        let filled_in = name.and_then(|name| self.variable(name)).cloned();
        let password = filled_in.unwrap_or_else(|| Secret::new(password.to_owned()));
        Some(password).filter(|password| !password.is_empty())
    }
}

/// One argument is one word, except where it is a whole command for a shell.
fn words_of(argument: &str) -> Vec<&str> {
    let begins_with_password =
        argument.strip_prefix(PASSWORD_OPTION).is_some_and(|rest| rest.starts_with('='));
    if argument.contains(PASSWORD_OPTION) && !begins_with_password {
        argument.split_whitespace().map(|word| word.trim_matches(['"', '\''])).collect()
    } else {
        vec![argument]
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn started_with(variables: &[&str], arguments: &[&str]) -> StartedWith {
        let answer = json!({
            "Id": "0a1b", "Path": "docker-entrypoint.sh", "Args": arguments,
            "Config": {"Env": variables, "Image": "one"},
        });
        StartedWith::read(answer.to_string().as_bytes()).unwrap()
    }

    fn ways(image: &str, variables: &[&str], arguments: &[&str]) -> Vec<Way> {
        started_with(variables, arguments).ways(Product::of_image(image).expect(image))
    }

    fn way(user: &str, password: &str, database: &str) -> Way {
        Way {
            user: user.to_owned(),
            password: Some(Secret::new(password.to_owned())).filter(|password| !password.is_empty()),
            database: database.to_owned(),
        }
    }

    #[test]
    fn every_image_says_its_login_in_its_own_variables() {
        for (image, variables, expected) in [
            ("postgres", &["PATH=/bin", "POSTGRES_PASSWORD=a=b"][..], way("postgres", "a=b", "")),
            (
                "timescale/timescaledb",
                &["POSTGRES_USER=shop", "POSTGRES_PASSWORD=pw", "POSTGRES_DB=orders"],
                way("shop", "pw", "orders"),
            ),
            ("postgres", &["POSTGRES_USER=shop", "POSTGRES_HOST_AUTH_METHOD=trust"], way("shop", "", "")),
            (
                "bitnami/postgresql",
                &["POSTGRESQL_USERNAME=shop", "POSTGRESQL_PASSWORD=pw", "POSTGRESQL_DATABASE=orders"],
                way("shop", "pw", "orders"),
            ),
            (
                "cockroachdb/cockroach",
                &["COCKROACH_USER=shop", "COCKROACH_DATABASE=orders"],
                way("shop", "", "orders"),
            ),
            (
                "mysql",
                &["MYSQL_ROOT_PASSWORD=pw", "MYSQL_DATABASE=orders", "MYSQL_PASSWORD=ignored"],
                way("root", "pw", "orders"),
            ),
            ("mariadb", &["MARIADB_ROOT_PASSWORD=pw"], way("root", "pw", "")),
            (
                "mongo",
                &[
                    "MONGO_INITDB_ROOT_USERNAME=me",
                    "MONGO_INITDB_ROOT_PASSWORD=pw",
                    "MONGO_INITDB_DATABASE=x",
                ],
                way("me", "pw", ""),
            ),
            ("bitnami/mongodb", &["MONGODB_ROOT_PASSWORD=pw"], way("root", "pw", "")),
            ("bitnami/redis", &["REDIS_PASSWORD=pw"], way("", "pw", "")),
            ("valkey/valkey", &["VALKEY_EXTRA_FLAGS=--save 60 1 --requirepass pw"], way("", "pw", "")),
            ("dragonflydb/dragonfly", &["DFLY_requirepass=pw"], way("", "pw", "")),
            (
                "clickhouse/clickhouse-server",
                &["CLICKHOUSE_USER=me", "CLICKHOUSE_PASSWORD=pw", "CLICKHOUSE_DB=orders"],
                way("me", "pw", "orders"),
            ),
            ("mcr.microsoft.com/mssql/server", &["ACCEPT_EULA=Y", "SA_PASSWORD=pw"], way("sa", "pw", "")),
            ("mcr.microsoft.com/mssql/server", &["MSSQL_SA_PASSWORD=pw"], way("sa", "pw", "")),
            ("bitnami/cassandra", &["CASSANDRA_PASSWORD=pw"], way("cassandra", "pw", "")),
            ("elasticsearch", &["ELASTIC_PASSWORD=pw"], way("elastic", "pw", "")),
            (
                "opensearchproject/opensearch",
                &["OPENSEARCH_INITIAL_ADMIN_PASSWORD=pw"],
                way("admin", "pw", ""),
            ),
            ("qdrant/qdrant", &["QDRANT__SERVICE__API_KEY=pw"], way("", "pw", "")),
        ] {
            assert!(ways(image, variables, &[]) == [expected], "{image} {variables:?}");
        }
    }

    #[test]
    fn the_user_of_the_project_comes_before_root() {
        let variables =
            ["MYSQL_ROOT_PASSWORD=top", "MYSQL_USER=shop", "MYSQL_PASSWORD=pw", "MYSQL_DATABASE=orders"];
        assert!(
            ways("mysql", &variables, &[]) == [way("shop", "pw", "orders"), way("root", "top", "orders")]
        );
    }

    #[test]
    fn the_command_of_redis_says_its_password() {
        for arguments in [
            &["redis-server", "--requirepass", "p w"][..],
            &["--requirepass=p w", "--port", "6379"],
            &["sh", "-c", "exec redis-server --requirepass \"$CACHE_SECRET\""],
            &["sh", "-c", "redis-server --requirepass ${CACHE_SECRET} --save ''"],
        ] {
            let found = ways("redis", &["CACHE_SECRET=p w"], arguments);
            assert!(found == [way("", "p w", "")], "{arguments:?}");
        }
        assert!(ways("redis", &[], &["redis-server", "--requirepass", ""]).is_empty());
        assert!(ways("redis", &[], &["redis-server", "--requirepass"]).is_empty());
    }

    #[test]
    fn what_is_not_known_is_not_tried() {
        assert!(ways("postgres", &["POSTGRES_USER=shop", "POSTGRES_PASSWORD_FILE=/run/pw"], &[]).is_empty());
        assert!(ways("mysql", &["MYSQL_RANDOM_ROOT_PASSWORD=yes"], &[]).is_empty());
        assert!(ways("postgres", &["POSTGRES_PASSWORD="], &[]).is_empty());
        // The variable of another product.
        assert!(ways("redis", &["POSTGRES_PASSWORD=pw"], &[]).is_empty());
        for broken in ["", "{}", r#"{"Config": {"Env": "hunter2"}}"#] {
            assert!(StartedWith::read(broken.as_bytes()).is_none());
        }
        let bare = StartedWith::read(br#"{"Args": null, "Config": {"Env": null}}"#).unwrap();
        assert!(bare.ways(Product::of_engine(Engine::Postgres)).is_empty());
    }

    #[test]
    fn debug_shows_no_value() {
        let started = started_with(&["POSTGRES_PASSWORD=hunter2"], &["--requirepass", "hunter2"]);
        let shown = format!("{started:?} {:?}", started.ways(Product::of_engine(Engine::Postgres)));
        assert!(shown.contains("POSTGRES_PASSWORD") && !shown.contains("hunter2"), "{shown}");
    }
}
