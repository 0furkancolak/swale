//! Turns a new password into what the server stores. The statement then holds only that, so the password itself
//! never reaches the server's log, the review or Swale's own log.
//!
//! The server cannot check the length of a password it never sees, so its own password rules do not apply.

use std::{fs::File, io::Read as _};

use anyhow::{Context as _, Result, ensure};
use sha1::Sha1;
use sha2::{Digest as _, Sha256};

/// How a server keeps passwords.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Storage {
    /// PostgreSQL's SCRAM-SHA-256, known since version 10.
    Scram,
    /// MySQL 8's `caching_sha2_password`.
    CachingSha2,
    /// MariaDB's `mysql_native_password`.
    Native,
}

const SHORTEST: usize = 12;

/// What follows `PASSWORD` in PostgreSQL, or the name of the user in MySQL and MariaDB.
pub fn clause(storage: Storage, password: &str) -> Result<String> {
    ensure!(password.chars().count() >= SHORTEST, "Use a password of at least {SHORTEST} characters");
    Ok(match storage {
        Storage::Scram => {
            format!("'{}'", postgres_protocol::password::scram_sha_256(password.as_bytes()))
        }
        Storage::CachingSha2 => {
            let stored = caching_sha2(password.as_bytes(), &random_text(20)?);
            format!("IDENTIFIED WITH caching_sha2_password AS '{stored}'")
        }
        Storage::Native => {
            let digest = Sha1::digest(Sha1::digest(password.as_bytes()));
            let hex: String = digest.iter().map(|byte| format!("{byte:02X}")).collect();
            format!("IDENTIFIED VIA mysql_native_password USING '*{hex}'")
        }
    })
}

/// A password nobody has to think of.
pub fn generate() -> Result<String> {
    random_text(28)
}

/// Letters and digits, so it needs no quoting anywhere.
fn random_text(length: usize) -> Result<String> {
    const LETTERS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789AZ";
    let mut bytes = vec![0; length];
    let mut source = File::open("/dev/urandom").context("The system has no random numbers")?;
    source.read_exact(&mut bytes).context("The system has no random numbers")?;
    Ok(bytes.iter().map(|byte| char::from(LETTERS[usize::from(byte % 64)])).collect())
}

/// `$A$005$`, the salt and the SHA-256 crypt of the password with 5000 rounds, as MySQL stores it.
fn caching_sha2(password: &[u8], salt: &str) -> String {
    let digest = sha256_crypt(password, salt.as_bytes(), 5000);
    format!("$A$005${salt}{}", crypt_base64(&digest))
}

/// Ulrich Drepper's SHA-crypt, <https://www.akkadia.org/drepper/SHA-crypt.txt>. MySQL differs in using the whole
/// salt of 20 bytes.
fn sha256_crypt(password: &[u8], salt: &[u8], rounds: usize) -> [u8; 32] {
    let alternate = Sha256::new().chain_update(password).chain_update(salt).chain_update(password).finalize();
    let mut first = Sha256::new().chain_update(password).chain_update(salt);
    first.update(repeat_to(&alternate, password.len()));
    let mut bits = password.len();
    while bits > 0 {
        if bits & 1 == 1 {
            first.update(alternate);
        } else {
            first.update(password);
        }
        bits >>= 1;
    }
    let mut digest: [u8; 32] = first.finalize().into();

    let repeated_password: Vec<u8> = password.repeat(password.len());
    let password_bytes = repeat_to(&Sha256::digest(repeated_password), password.len());
    let repeated_salt: Vec<u8> = salt.repeat(16 + usize::from(digest[0]));
    let salt_bytes = repeat_to(&Sha256::digest(repeated_salt), salt.len());

    for round in 0..rounds {
        let is_odd = round % 2 == 1;
        let mut next = Sha256::new();
        next.update(if is_odd { password_bytes.as_slice() } else { digest.as_slice() });
        if round % 3 != 0 {
            next.update(&salt_bytes);
        }
        if round % 7 != 0 {
            next.update(&password_bytes);
        }
        next.update(if is_odd { digest.as_slice() } else { password_bytes.as_slice() });
        digest = next.finalize().into();
    }
    digest
}

fn repeat_to(digest: &[u8], length: usize) -> Vec<u8> {
    digest.iter().copied().cycle().take(length).collect()
}

/// The order of the bytes and the alphabet come from the same document.
fn crypt_base64(digest: &[u8; 32]) -> String {
    const ALPHABET: &[u8; 64] = b"./0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    let mut text = String::new();
    let mut push = |bits: u32, letters: usize| {
        for place in 0..letters {
            text.push(char::from(ALPHABET[(bits >> (6 * place)) as usize & 63]));
        }
    };
    let (mut high, mut middle, mut low) = (0, 10, 20);
    for _ in 0..10 {
        let bits = u32::from(digest[high]) << 16 | u32::from(digest[middle]) << 8 | u32::from(digest[low]);
        push(bits, 4);
        (high, middle, low) = (low + 1, high + 1, middle + 1);
    }
    push(u32::from(digest[31]) << 8 | u32::from(digest[30]), 3);
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_what_openssl_makes() {
        let digest = sha256_crypt(b"Hello world!", b"saltstring", 5000);
        assert_eq!(crypt_base64(&digest), "5B8vYYiY.CVt1RlTTf8KbXBH3hsxY/GNooZaBBGWEc5");
    }

    #[test]
    fn no_clause_holds_the_password() {
        let password = "correct horse battery";
        for storage in [Storage::Scram, Storage::CachingSha2, Storage::Native] {
            let clause = clause(storage, password).unwrap();
            assert!(!clause.contains(password), "{clause}");
            assert_eq!(clause.matches('\'').count(), 2, "{clause}");
        }
        assert!(clause(Storage::Scram, "short").is_err());
        assert_ne!(generate().unwrap(), generate().unwrap());
    }
}
