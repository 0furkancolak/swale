//! The real keychain of this computer, with made-up secrets. Not for a computer that somebody uses:
//! `cargo test --test keychain -- --ignored`

use swale::secrets::{self, Secret};

#[test]
#[ignore = "writes to the keychain of whoever runs it"]
fn a_secret_of_any_length_is_kept_replaced_and_deleted() {
    let name = format!("trial-{}", std::process::id());
    // Long ones are split into parts on Windows, and changing between the two must leave none behind.
    for text in ["short ü".to_owned(), "long".repeat(2_000), "short again".to_owned()] {
        secrets::write_item(&name, &Secret::new(text.clone())).unwrap();
        assert_eq!(secrets::read_item(&name).unwrap().unwrap().expose(), text);
    }
    #[cfg(windows)]
    {
        let saved = std::process::Command::new("cmdkey").arg("/list").output().unwrap();
        let saved = String::from_utf8_lossy(&saved.stdout).into_owned();
        // Each entry has a line for its target and one for its user.
        let targets = saved.lines().filter(|line| line.contains("Target:") && line.contains(&name));
        assert_eq!(targets.count(), 1, "{saved}");
    }
    secrets::delete_item(&name).unwrap();
    assert!(secrets::read_item(&name).unwrap().is_none());
    secrets::delete_item(&name).unwrap();
}

/// Run with `DBUS_SESSION_BUS_ADDRESS=unix:path=/nowhere`.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "needs a desktop without a keychain"]
fn without_a_keychain_saving_fails_and_says_where() {
    let error = secrets::write_item("trial", &Secret::new("made up".into())).unwrap_err();
    println!("{error:#}");
    assert!(format!("{error:#}").starts_with("Could not save it in the system keychain"));
}
