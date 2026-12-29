//! Takes back for seven days what Swale changed. `docs/UNDO.md` has the rules.
//!
//! No change is committed without a `Proof`: the record that can undo it is on the disk, or a person accepted in two
//! dialogs that there is none, or in one for a small edit of their own in the grid.

pub mod back;
pub mod dropped;
pub mod effects;
mod facts;
mod file_table;
pub mod keeping;
mod record;
pub mod statement;
pub mod store;
mod structure;

use std::{
    fmt,
    time::{Duration, SystemTime},
};

use crate::{db::Engine, view::Confirmed};

pub use keeping::Keeping;
pub use store::{Entry, State, Store};

pub const KEPT_FOR: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// What the review promises.
#[derive(Clone, Debug)]
pub enum Outlook {
    /// The notes are whole sentences about what does not come back.
    CanBeUndone {
        until: SystemTime,
        notes: Vec<String>,
    },
    CannotBeUndone(Loss),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Loss {
    /// A whole sentence, such as "orders has no primary key, so nothing names its rows."
    pub reason: String,
    /// What goes for good, such as "1204 rows of shop.orders".
    pub lost: Vec<String>,
    /// It could be kept if there were more room for records.
    pub needs_room: bool,
}

impl Outlook {
    pub fn kept(notes: Vec<String>) -> Self {
        Self::CanBeUndone { until: SystemTime::now() + KEPT_FOR, notes }
    }

    pub fn lost(reason: impl fmt::Display) -> Self {
        Self::CannotBeUndone(Loss { reason: reason.to_string(), lost: Vec::new(), needs_room: false })
    }

    /// For changes that Swale does not know how to take back yet.
    pub fn no_records_yet(engine: Engine) -> Self {
        Self::lost(why_no_records(engine))
    }
}

pub fn why_no_records(engine: Engine) -> String {
    let engine_name = engine.label();
    match engine {
        Engine::Postgres | Engine::MySql | Engine::Sqlite => {
            tr!("Swale cannot undo this kind of change yet.")
        }
        Engine::SqlServer => tr!("Swale cannot undo changes in %{engine_name}.", engine_name),
        Engine::ClickHouse => {
            tr!(
                "%{engine_name} has no key that names a single row, so its old state cannot be put back.",
                engine_name
            )
        }
        Engine::Redis | Engine::Qdrant | Engine::MongoDb | Engine::Cassandra | Engine::Elasticsearch => {
            tr!(
                "%{engine_name} cannot hold the data still while Swale saves its old state, so the old state would not be \
             certain.",
                engine_name
            )
        }
    }
}

/// The record could not be made, so nothing was changed. The change can be asked again as one without undo.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CannotBeKept(pub Loss);

impl CannotBeKept {
    pub fn because(reason: impl fmt::Display) -> Self {
        Self(Loss { reason: reason.to_string(), lost: Vec::new(), needs_room: false })
    }
}

impl fmt::Display for CannotBeKept {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        let reason = &self.0.reason;
        formatter
            .write_str(&tr!("Nothing was changed, because it could not be undone later. %{reason}", reason))
    }
}

impl std::error::Error for CannotBeKept {}

/// A person accepted that there is no way back: in two dialogs, or in the review of a small edit of their own. Not
/// `Clone`, because it holds for one change.
#[derive(Debug)]
pub struct LossAccepted(());

impl LossAccepted {
    /// `Confirmed` exists only in the approval dialog.
    pub fn give(_: Confirmed) -> Self {
        Self(())
    }

    /// The person said yes to several statements at once.
    pub fn for_next_statement(&self) -> Self {
        Self(())
    }

    #[cfg(any(test, all(feature = "driver", debug_assertions)))]
    pub fn for_test() -> Self {
        Self(())
    }
}

/// How an approved change has to be made safe.
#[derive(Debug)]
pub enum Safeguard {
    /// The review promised an undo, so nothing is committed before the record is on the disk.
    Keep,
    LossAccepted(LossAccepted),
}

/// The record is complete and on the disk. Only the store makes one.
#[derive(Debug)]
pub struct Kept {
    id: String,
}

impl Kept {
    pub fn id(&self) -> &str {
        &self.id
    }
}

/// What a commit asks for.
#[derive(Debug)]
pub enum Proof<'a> {
    Kept(Kept),
    LossAccepted(&'a LossAccepted),
}

/// When a change failed only because its old state could not be kept, it can be asked again without undo.
pub fn loss_of(error: &anyhow::Error) -> Option<Loss> {
    error.downcast_ref::<CannotBeKept>().map(|CannotBeKept(loss)| loss.clone())
}

/// An error on the way to a promise is no promise.
pub fn why_not(error: anyhow::Error) -> Outlook {
    match error.downcast::<CannotBeKept>() {
        Ok(CannotBeKept(loss)) => Outlook::CannotBeUndone(loss),
        Err(error) => Outlook::lost(tr!(
            "Swale could not look at the old state: %{error}.",
            error = format!("{error:#}")
        )),
    }
}
