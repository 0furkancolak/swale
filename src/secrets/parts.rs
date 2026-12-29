//! The Credential Manager of Windows takes 2,560 bytes for one secret, and a key or a certificate can be longer. A
//! long secret is split over several entries there, so no part of it is ever in a file.

use anyhow::{Context as _, Result, ensure};
use zeroize::Zeroizing;

use super::Secret;

/// `CRED_MAX_CREDENTIAL_BLOB_SIZE`.
const MAX_ENTRY_BYTES: usize = 2_560;
/// 160 KB. Nothing that a connection needs comes near it.
const MAX_PARTS: usize = 64;
/// Instead of the secret, the entry says with this where the parts are: `swale:parts:a:3`.
const PARTS_MARK: &str = "swale:parts:";
/// New parts go to the set that is not in use, so a crash halfway leaves the old secret whole.
const SETS: [&str; 2] = ["a", "b"];

/// Entries by name.
pub trait Entries {
    fn read(&self, name: &str) -> Result<Option<Zeroizing<Vec<u8>>>>;
    fn write(&self, name: &str, content: &[u8]) -> Result<()>;
    /// Fine when there is no such entry.
    fn delete(&self, name: &str) -> Result<()>;
}

/// Which set holds the secret, and in how many parts.
struct Parts {
    set: &'static str,
    count: usize,
}

impl Parts {
    /// None when the entry holds the secret itself.
    fn named_in(entry: &[u8]) -> Result<Option<Self>> {
        let Some(place) = entry.strip_prefix(PARTS_MARK.as_bytes()) else { return Ok(None) };
        let parse = || {
            let (set, count) = std::str::from_utf8(place).ok()?.split_once(':')?;
            let set = SETS.into_iter().find(|known| *known == set)?;
            let count = count.parse().ok().filter(|count| (1..=MAX_PARTS).contains(count))?;
            Some(Self { set, count })
        };
        parse().context(said!("The saved password is damaged")).map(Some)
    }
}

fn part_name(name: &str, set: &str, number: usize) -> String {
    format!("{name}/{set}/{number}")
}

pub fn read(entries: &impl Entries, name: &str) -> Result<Option<Secret>> {
    let Some(entry) = entries.read(name)? else { return Ok(None) };
    let content = match Parts::named_in(&entry)? {
        None => entry,
        Some(parts) => {
            // Large enough from the start, because a buffer that grows leaves copies behind.
            let mut content = Zeroizing::new(Vec::with_capacity(parts.count * MAX_ENTRY_BYTES));
            for number in 0..parts.count {
                let part = entries.read(&part_name(name, parts.set, number))?;
                content.extend_from_slice(&part.context(said!("A part of the saved password is missing"))?);
            }
            content
        }
    };
    let text = std::str::from_utf8(&content).ok().context(said!("The saved password is not text"))?;
    Ok(Some(Secret::new(text.to_owned())))
}

pub fn write(entries: &impl Entries, name: &str, secret: &Secret) -> Result<()> {
    let content = secret.expose().as_bytes();
    let count = content.len().div_ceil(MAX_ENTRY_BYTES);
    ensure!(count <= MAX_PARTS, said!("It is too long"));
    // Damaged parts are in no use either.
    let used = entries.read(name)?.and_then(|entry| Parts::named_in(&entry).ok().flatten());
    let [first, second] = SETS;
    let new_set = if used.is_some_and(|parts| parts.set == first) { second } else { first };
    let old_set = if new_set == first { second } else { first };

    if count <= 1 && !content.starts_with(PARTS_MARK.as_bytes()) {
        entries.write(name, content)?;
        delete_parts(entries, name, new_set, 0)?;
        return delete_parts(entries, name, old_set, 0);
    }
    let write_parts = || {
        for (number, part) in content.chunks(MAX_ENTRY_BYTES).enumerate() {
            entries.write(&part_name(name, new_set, number), part)?;
        }
        entries.write(name, format!("{PARTS_MARK}{new_set}:{count}").as_bytes())
    };
    if let Err(error) = write_parts() {
        _ = delete_parts(entries, name, new_set, 0);
        return Err(error);
    }
    // Longer ones that a crash left.
    delete_parts(entries, name, new_set, count)?;
    delete_parts(entries, name, old_set, 0)
}

/// The parts go first. When that fails, the entry is still there to be deleted again.
pub fn delete(entries: &impl Entries, name: &str) -> Result<()> {
    for set in SETS {
        delete_parts(entries, name, set, 0)?;
    }
    entries.delete(name)
}

/// All that could be there from this number on, because a crash can leave any of them.
fn delete_parts(entries: &impl Entries, name: &str, set: &str, first: usize) -> Result<()> {
    (first..MAX_PARTS).try_for_each(|number| entries.delete(&part_name(name, set, number)))
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, collections::BTreeMap};

    use anyhow::bail;

    use super::*;

    /// Refuses what Windows refuses, and fails once `writes_left` is used up.
    struct InMemory {
        entries: RefCell<BTreeMap<String, Vec<u8>>>,
        writes_left: RefCell<usize>,
    }

    impl InMemory {
        fn new() -> Self {
            Self { entries: RefCell::default(), writes_left: RefCell::new(usize::MAX) }
        }

        fn names(&self) -> Vec<String> {
            self.entries.borrow().keys().cloned().collect()
        }
    }

    impl Entries for InMemory {
        fn read(&self, name: &str) -> Result<Option<Zeroizing<Vec<u8>>>> {
            Ok(self.entries.borrow().get(name).cloned().map(Zeroizing::new))
        }

        fn write(&self, name: &str, content: &[u8]) -> Result<()> {
            ensure!(content.len() <= 2_560, "too long for one entry");
            let mut writes_left = self.writes_left.borrow_mut();
            if *writes_left == 0 {
                bail!("the store is full");
            }
            *writes_left -= 1;
            self.entries.borrow_mut().insert(name.to_owned(), content.to_vec());
            Ok(())
        }

        fn delete(&self, name: &str) -> Result<()> {
            self.entries.borrow_mut().remove(name);
            Ok(())
        }
    }

    /// Two bytes for each letter, and one before them, so parts end inside a letter.
    fn secret_of_bytes(length: usize) -> Secret {
        Secret::new(format!("x{}", "ğ".repeat(length / 2)))
    }

    #[test]
    fn every_length_comes_back_and_leaves_nothing_behind() {
        let store = InMemory::new();
        // Left by a crash.
        store.write("a1/a/5", b"old").unwrap();
        let lengths = [2_561, 1, 2_559, 7_001, 5_201, 11, 9_001, 159_999];
        for secret in lengths.map(secret_of_bytes) {
            write(&store, "a1", &secret).unwrap();
            assert!(read(&store, "a1").unwrap() == Some(secret.clone()));
            let parts = secret.expose().len().div_ceil(2_560);
            let expected = if parts == 1 { 1 } else { parts + 1 };
            assert_eq!(store.names().len(), expected, "{:?}", store.names());
        }
        assert!(write(&store, "a1", &secret_of_bytes(170_001)).is_err());
        delete(&store, "a1").unwrap();
        delete(&store, "a1").unwrap();
        assert_eq!(store.names(), Vec::<String>::new());
        assert!(read(&store, "a1").unwrap().is_none());
    }

    #[test]
    fn a_write_that_fails_halfway_keeps_the_old_secret() {
        for old in [secret_of_bytes(9), secret_of_bytes(6_001)] {
            let store = InMemory::new();
            write(&store, "a1", &old).unwrap();
            let before = store.names();
            for writes_left in 0..4 {
                *store.writes_left.borrow_mut() = writes_left;
                assert!(write(&store, "a1", &secret_of_bytes(7_001)).is_err());
                assert!(read(&store, "a1").unwrap() == Some(old.clone()));
                assert_eq!(store.names(), before);
            }
        }
    }

    #[test]
    fn a_missing_part_is_an_error_and_a_secret_cannot_pose_as_a_mark() {
        let store = InMemory::new();
        write(&store, "a1", &secret_of_bytes(6_001)).unwrap();
        store.delete("a1/a/1").unwrap();
        assert!(read(&store, "a1").is_err());

        let posing = Secret::new("swale:parts:a:9".to_owned());
        write(&store, "a1", &posing).unwrap();
        assert!(read(&store, "a1").unwrap() == Some(posing));
        store.write("a1", b"swale:parts:c:900").unwrap();
        assert!(read(&store, "a1").is_err());
        delete(&store, "a1").unwrap();
        assert!(store.names().is_empty());
    }
}
