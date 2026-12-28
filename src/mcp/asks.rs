//! What a client may read only after the person allowed it, once. The client waits here until then.
//!
//! Any program of this user can write files, also a client with a shell. So an answer counts only with a code that
//! needs a key from the keychain, for exactly this question.

use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context as _, Result, bail, ensure};
use hmac::{Hmac, KeyInit as _, Mac as _};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use crate::{
    connections::write_private_file,
    secrets::{self, Secret},
    undo::store::now_in_milliseconds,
};

/// Then the client hears that nobody answered.
const WAITS_FOR: Duration = Duration::from_secs(120);
const LOOKS_EVERY: Duration = Duration::from_millis(300);
const KEY_NAME: &str = "client-answers-key";
const QUESTION: &str = "ask";
const ANSWER: &str = "answer";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ask {
    pub id: String,
    pub connection_id: String,
    /// Empty for the one that the connection opens.
    pub database: String,
    /// The statement, or the name of a table.
    pub wanted: String,
    pub client: String,
    asked_at: u64,
}

impl Ask {
    pub fn new(connection_id: String, database: String, wanted: String, client: String) -> Self {
        let asked_at = now_in_milliseconds();
        let id = format!("{asked_at:016x}-{}", std::process::id());
        Self { id, connection_id, database, wanted, client, asked_at }
    }

    fn is_over(&self) -> bool {
        now_in_milliseconds().saturating_sub(self.asked_at) > WAITS_FOR.as_millis() as u64
    }

    /// Of the whole question, so an answer to one never fits another.
    fn code(&self, key: &Secret, is_allowed: bool) -> Result<Hmac<Sha256>> {
        let mut code =
            Hmac::<Sha256>::new_from_slice(key.expose().as_bytes()).context("The key is damaged")?;
        code.update(&serde_json::to_vec(&(self, is_allowed))?);
        Ok(code)
    }
}

pub fn folder_in(data_folder: &Path) -> PathBuf {
    data_folder.join("asks")
}

fn file_of(folder: &Path, id: &str, ending: &str) -> PathBuf {
    folder.join(id).with_added_extension(ending)
}

/// The ones that still wait, the oldest first.
pub fn list(folder: &Path) -> Vec<Ask> {
    let files = fs::read_dir(folder).into_iter().flatten().filter_map(|entry| Some(entry.ok()?.path()));
    let mut asks: Vec<Ask> = files
        .filter(|file| file.extension().is_some_and(|ending| ending == QUESTION))
        .filter_map(|file| {
            let ask: Ask = serde_json::from_slice(&fs::read(&file).ok()?).ok()?;
            let is_its_own = file.file_stem()?.to_str()? == ask.id;
            if is_its_own && ask.is_over() {
                // Its client is gone.
                forget(folder, &ask);
            }
            (is_its_own && !ask.is_over() && !file_of(folder, &ask.id, ANSWER).exists()).then_some(ask)
        })
        .collect();
    asks.sort_by(|one, other| one.id.cmp(&other.id));
    asks
}

fn forget(folder: &Path, ask: &Ask) {
    for ending in [QUESTION, ANSWER] {
        _ = fs::remove_file(file_of(folder, &ask.id, ending));
    }
}

/// Only for a button that the person pressed.
pub fn answer(folder: &Path, ask: &Ask, is_allowed: bool) -> Result<()> {
    let key = match secrets::read_item(KEY_NAME)? {
        Some(key) => key,
        None => {
            let mut random = [0; 32];
            getrandom::fill(&mut random).context("The system gave no random numbers")?;
            let key = Secret::new(random.iter().map(|byte| format!("{byte:02x}")).collect());
            secrets::write_item(KEY_NAME, &key)?;
            key
        }
    };
    let code = ask.code(&key, is_allowed)?.finalize().into_bytes();
    write_private_file(&file_of(folder, &ask.id, ANSWER), &code)
}

/// Goes on only when the person allowed exactly this.
pub async fn wait(folder: &Path, ask: &Ask) -> Result<()> {
    write_private_file(&file_of(folder, &ask.id, QUESTION), &serde_json::to_vec(ask)?)?;
    let answered = async {
        loop {
            if let Ok(answer) = fs::read(file_of(folder, &ask.id, ANSWER)) {
                return answer;
            }
            tokio::time::sleep(LOOKS_EVERY).await;
        }
    };
    let answer = tokio::time::timeout(WAITS_FOR, answered).await;
    forget(folder, ask);
    let Ok(answer) = answer else {
        bail!("The person did not answer. Swale has to be open for that. Nothing was read");
    };
    let key = secrets::read_item(KEY_NAME)?.context("Swale could not check the answer")?;
    let is_allowed = ask.code(&key, true)?.verify_slice(&answer).is_ok();
    ensure!(is_allowed, "The person did not allow this. Nothing was read, so do not ask for it again");
    Ok(())
}

#[cfg(all(test, feature = "driver"))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn only_an_answer_of_the_person_to_this_question_counts() {
        secrets::keep_in_memory();
        let folder = std::env::temp_dir().join(format!("swale-asks-{}", std::process::id()));
        let ask = |wanted: &str| Ask::new("abc".into(), "shop".into(), wanted.into(), "Claude".into());
        let answered = async |ask: &Ask, write: &dyn Fn(&Ask)| {
            let answering = async {
                while list(&folder).is_empty() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                write(&list(&folder)[0]);
            };
            tokio::join!(wait(&folder, ask), answering).0
        };
        let rows = ask("select * from orders");
        answered(&rows, &|shown| answer(&folder, shown, true).unwrap()).await.unwrap();
        let refused = ask("select * from orders");
        assert!(answered(&refused, &|shown| answer(&folder, shown, false).unwrap()).await.is_err());
        // Another program wrote the file.
        let forged = ask("select * from people");
        let forge = |shown: &Ask| fs::write(file_of(&folder, &shown.id, ANSWER), b"true").unwrap();
        assert!(answered(&forged, &forge).await.is_err());
        // Another program showed the person a harmless question instead.
        let swapped = ask("select * from people");
        let swap = |shown: &Ask| {
            let harmless = Ask { wanted: "select 1".into(), ..shown.clone() };
            answer(&folder, &harmless, true).unwrap();
        };
        assert!(answered(&swapped, &swap).await.is_err());
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 0, "something was left behind");
        fs::remove_dir_all(folder).unwrap();
    }
}
