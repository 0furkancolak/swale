//! Looks for secrets where they must not be, and for files that others could read.

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt as _;
use std::{fs, path::PathBuf};

use swale::{
    connections::{ClientAccess, Connection, ConnectionStore, Environment},
    secrets::{self, Credentials, IsTunnelled, NeedsEncryption, Secret},
};

const PASSWORD: &str = "p@ss/w:rd+%41 ü";
const ENCODED: &str = "p%40ss%2Fw%3Ard+%2541%20%C3%BC";

fn new_folder(name: &str) -> PathBuf {
    let folder = std::env::temp_dir().join(format!("swale-secrets-{name}-{}", std::process::id()));
    _ = fs::remove_dir_all(&folder);
    folder
}

#[cfg(unix)]
fn mode(path: &std::path::Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn a_url_gives_up_everything_secret() {
    let url =
        format!("postgres://ayse:{ENCODED}@db.example/shop?sslmode=require&sslpassword=k%2By&API-Key=abc");
    let (plain, credentials) = secrets::split_url(&url).unwrap();
    assert_eq!(plain, "postgres://ayse@db.example/shop?sslmode=require");
    assert_eq!(credentials.password.as_ref().unwrap().expose(), PASSWORD);
    let options: Vec<_> =
        credentials.options.iter().map(|(name, value)| (name.as_str(), value.expose())).collect();
    assert_eq!(options, [("sslpassword", "k+y"), ("API-Key", "abc")]);
    assert!(secrets::is_in_url(&url) && !secrets::is_in_url(&plain));
    let whole = secrets::url_for_driver(&plain, &credentials).unwrap();
    assert!(whole.expose().ends_with("?sslmode=require&sslpassword=k%2By&API-Key=abc"));

    let shown = format!("{credentials:?} {whole:?} {:?}", credentials.password);
    for secret in [PASSWORD, ENCODED, "k+y", "k%2By", "abc"] {
        assert!(!shown.contains(secret), "{shown}");
    }
}

#[test]
fn errors_do_not_repeat_a_password() {
    let credentials = Credentials {
        password: Some(Secret::new(PASSWORD.into())),
        options: vec![("token".into(), Secret::new("tok en".into()))],
    };
    let message = format!("cannot reach postgres://ayse:{PASSWORD}@db with tok en or tok+en");
    let hidden = secrets::hide_in(&message, &credentials);
    assert_eq!(hidden, "cannot reach postgres://ayse:[hidden]@db with [hidden] or [hidden]");
    let not_a_url = secrets::split_url("postgres//ayse:hunter2@db").unwrap_err();
    assert!(!format!("{not_a_url:#} {not_a_url:?}").contains("hunter2"));
}

#[test]
fn files_belong_to_this_user_and_hold_no_password() {
    let folder = new_folder("files");
    let store = ConnectionStore::in_folder(folder.clone());
    let safe = Connection::new("Shop".into(), "postgres://ayse@db.example/shop".into());
    store.save(std::slice::from_ref(&safe)).unwrap();
    let file = folder.join("connections.json");
    #[cfg(unix)]
    assert_eq!((mode(&folder), mode(&file)), (0o700, 0o600));
    assert!(file.is_file());

    for url in ["postgres://ayse:hunter2@db.example/shop", "postgres://db.example/shop?password=hunter2"] {
        let leaking = Connection::new("Leak".into(), url.into());
        let error = store.save(&[safe.clone(), leaking]).unwrap_err();
        assert!(!format!("{error:#}").contains("hunter2"));
    }
    assert_eq!(store.load().unwrap(), [safe]);
    for entry in fs::read_dir(&folder).unwrap() {
        assert!(!fs::read_to_string(entry.unwrap().path()).unwrap().contains("hunter2"));
    }
    fs::remove_dir_all(folder).unwrap();
}

#[test]
fn an_older_file_loads_and_gets_protected() {
    let folder = new_folder("older");
    fs::create_dir_all(&folder).unwrap();
    let file = folder.join("connections.json");
    let content = r#"[
        {"id": "1", "name": "Shop", "url": "postgres://ayse@db.example/shop"},
        {"id": "2", "name": "Shop prod", "url": "postgres://ayse@db.example/shop"},
        {"id": "3", "name": "Mine", "url": "postgres://ayse@localhost/shop"}]"#;
    fs::write(&file, content).unwrap();
    #[cfg(unix)]
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    let loaded = ConnectionStore::in_folder(folder.clone()).load().unwrap();
    let environments: Vec<_> = loaded.iter().map(|connection| connection.environment).collect();
    assert_eq!(environments, [None, Some(Environment::Production), Some(Environment::Development)]);
    assert!(loaded.iter().all(|connection| connection.client_access == ClientAccess::Nothing));
    assert!(loaded.iter().all(|connection| !connection.allows_plain_password));
    #[cfg(unix)]
    assert_eq!((mode(&folder), mode(&file)), (0o700, 0o600));
    fs::remove_dir_all(folder).unwrap();
}

#[test]
fn a_damaged_file_is_an_error_and_stays_as_it_is() {
    let folder = new_folder("damaged");
    let store = ConnectionStore::in_folder(folder.clone());
    assert_eq!(store.load().unwrap(), []);
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("connections.json"), "{").unwrap();
    assert!(store.load().is_err());
    assert_eq!(fs::read_to_string(folder.join("connections.json")).unwrap(), "{");
    fs::remove_dir_all(folder).unwrap();
}

#[test]
fn a_password_does_not_travel_in_the_open() {
    let credentials = Credentials { password: Some(Secret::new("x".into())), options: Vec::new() };
    let check = |url: &str| {
        secrets::check_encryption(&Connection::new("a".into(), url.into()), &credentials, IsTunnelled::No)
            .is_ok()
    };
    assert!(!check("postgres://ayse@db.example/shop"));
    assert!(!check("postgres://ayse@192.168.1.4/shop"));
    // Names that only look like this computer.
    assert!(!check("postgres://ayse@localhost.example/shop"));
    assert!(!check("postgres://ayse@127.0.0.1.example/shop"));
    assert!(check("postgres://ayse@localhost/shop") && check("postgres://ayse@[::1]/shop"));
    assert!(check("postgres://ayse@db.example/shop?sslmode=require") && check("rediss://db.example"));
    assert!(!check("postgres://ayse@db.example/shop?sslmode=prefer"));

    let mut allowed = Connection::new("a".into(), "postgres://ayse@db.example/shop".into());
    let refused = secrets::check_encryption(&allowed, &credentials, IsTunnelled::No).unwrap_err();
    assert!(refused.is::<NeedsEncryption>());
    assert!(secrets::check_encryption(&allowed, &credentials, IsTunnelled::Yes).is_ok());
    assert!(secrets::check_encryption(&allowed, &Credentials::default(), IsTunnelled::No).is_ok());
    allowed.allows_plain_password = true;
    assert!(secrets::check_encryption(&allowed, &credentials, IsTunnelled::No).is_ok());
}

#[test]
fn what_was_allowed_for_one_server_is_not_allowed_for_another() {
    let mut old = Connection::new("Shop".into(), "postgres://ayse@localhost/shop".into());
    old.client_access = ClientAccess::Rows;
    old.allows_plain_password = true;
    let same = old.with_details("Renamed".into(), "postgres://mehmet@localhost/other".into(), String::new());
    assert_eq!((same.client_access, same.allows_plain_password), (ClientAccess::Rows, true));
    let other = old.with_details("Shop".into(), "postgres://ayse@db.example/shop".into(), String::new());
    assert_eq!((other.client_access, other.allows_plain_password), (ClientAccess::Nothing, false));
    assert_eq!((other.id.as_str(), other.environment), (old.id.as_str(), None));
    // The same address, seen from another computer.
    let tunnelled = old.with_details("Shop".into(), old.url.clone(), "me@bastion.example".into());
    assert_eq!((tunnelled.client_access, tunnelled.allows_plain_password), (ClientAccess::Nothing, false));
}

#[test]
fn a_database_behind_a_tunnel_is_never_taken_for_a_harmless_one() {
    let url = "postgres://ayse@localhost/shop";
    let environment =
        |name: &str| Connection::new(name.into(), url.into()).through("bastion".into()).environment;
    assert_eq!(Connection::new("Shop".into(), url.into()).environment, Some(Environment::Development));
    assert_eq!(environment("Shop"), None);
    assert_eq!(environment("Shop live"), Some(Environment::Production));
}

/// Whoever can only write the list of connections must not get the password that way.
#[cfg(feature = "driver")]
#[test]
fn a_password_goes_only_to_the_server_it_was_saved_for() {
    secrets::keep_in_memory();
    let mut own = Connection::new("Shop".into(), "postgres://ayse@db.example/shop?sslmode=require".into());
    let credentials = Credentials {
        password: Some(Secret::new(PASSWORD.into())),
        options: vec![("sslpassword".into(), Secret::new("k".into()))],
    };
    secrets::save(&own, &credentials).unwrap();
    assert_eq!(secrets::load(&own).unwrap(), credentials);
    for url in [
        "postgres://ayse@evil.example/shop?sslmode=require",
        "postgres://ayse@db.example:6000/shop?sslmode=require",
        "postgres://ayse@db.example/shop",
        "postgres://ayse@db.example/shop?sslmode=require&sslrootcert=/tmp/evil.pem",
        "postgres://ayse@localhost/shop?sslmode=require",
        "nonsense",
    ] {
        let moved = Connection { url: url.into(), ..own.clone() };
        let error = secrets::load(&moved).unwrap_err();
        assert!(!format!("{error:#} {error:?}").contains(PASSWORD));
    }
    let detoured = Connection { ssh_server: "evil.example".into(), ..own.clone() };
    assert!(secrets::load(&detoured).is_err());
    own.url = "postgres://mehmet@DB.example:5432/other?sslmode=require".into();
    assert_eq!(secrets::load(&own).unwrap(), credentials);

    // An item of an older version is only the password.
    let older = Connection { id: "older".into(), ..own.clone() };
    secrets::write_item(&older.id, &Secret::new(PASSWORD.into())).unwrap();
    assert_eq!(secrets::load(&older).unwrap().password.unwrap().expose(), PASSWORD);
    let moved = Connection { url: "postgres://ayse@evil.example/shop?sslmode=require".into(), ..older };
    assert!(secrets::load(&moved).is_err());

    secrets::delete(&own.id).unwrap();
    assert_eq!(secrets::load(&own).unwrap(), Credentials::default());
}

#[test]
fn a_login_inside_an_option_is_secret_too() {
    let (url, credentials) =
        secrets::split_url("postgres://db.example/shop?proxy=http://me:hunter2@proxy.example").unwrap();
    assert!(!url.contains("hunter2") && credentials.options.len() == 1, "{url}");
}

#[cfg(target_os = "macos")]
#[test]
fn a_test_build_is_not_let_into_icloud() {
    let refusal = swale::cloud::check_available().unwrap_err().to_string();
    assert!(refusal.contains("Developer ID"), "{refusal}");
}
