//! Decides what may run. A statement that writes runs only with an `Approval`, and only the approval dialog can
//! make one. `docs/SAFETY.md` has the rules.
//!
//! The server's own read-only session is the first line of defence and this is the second one: it reads the text
//! and does not know what a function or view on the server does.

mod classify;
mod functions;
pub mod log;
pub mod login;
#[cfg(test)]
mod tests;
mod words;

use std::{
    collections::VecDeque,
    fmt,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Result, bail, ensure};
use sha2::{Digest as _, Sha256};

pub use classify::{
    classify, count_statement, is_one_query, is_plain_condition, is_system_name, names_system_tables,
    only_creates,
};

pub(crate) use words::{Token, read_tokens, without_values};

use crate::{
    connections::{Connection, Environment},
    db::{Engine, Server},
    undo::{self, LossAccepted, Outlook, Safeguard},
    view::Confirmed,
};

/// An approval is used right away. One that is still around after this long belongs to something that hung.
const APPROVAL_LIFETIME: Duration = Duration::from_secs(60);

/// What a statement can do, from harmless to worst.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Class {
    Reads,
    Changes,
    /// Also everything that is not understood.
    Destroys,
}

/// Refuses everything that is not surely a reading statement.
pub fn refuse_writes(engine: Engine, text: &str) -> Result<()> {
    if classify(engine, text) != Class::Reads {
        bail!(NeedsApproval);
    }
    Ok(())
}

/// Refuses a filter that is more than a condition, such as one that ends the statement and starts another.
pub fn refuse_writes_in_filter(engine: Engine, filter: &str) -> Result<()> {
    if engine.speaks_sql() && !filter.trim().is_empty() && !is_plain_condition(engine, filter) {
        bail!(
            "This filter was not sent, because it may do more than read. A filter is one condition, such as {}",
            engine.filter_example()
        );
    }
    Ok(())
}

/// The error for a statement that was not sent because it may change something. `error.is::<NeedsApproval>()`
/// tells it apart from the errors of the server.
#[derive(Debug)]
pub struct NeedsApproval;

impl fmt::Display for NeedsApproval {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("This may change data, so it was not sent. It has to be reviewed first")
    }
}

impl std::error::Error for NeedsApproval {}

/// Where an open server belongs: the saved connection and the database.
#[derive(Clone, Debug)]
pub struct Place {
    pub connection: Connection,
    /// Empty when the engine has only one.
    pub database: String,
    login_can_write: Arc<AtomicBool>,
    /// An address on this computer can be a tunnel to production, so it counts only after a look at the port.
    is_where_it_says: Arc<AtomicBool>,
}

impl Place {
    pub fn new(connection: Connection, database: String) -> Self {
        let is_where_it_says = Arc::new(AtomicBool::new(connection.port_on_this_computer().is_none()));
        Self { connection, database, login_can_write: Arc::default(), is_where_it_says }
    }

    /// Another database of the same connection.
    pub fn of_database(&self, database: String) -> Self {
        Self { database, ..self.clone() }
    }

    /// Production, and what nobody marked: what Claude or a client wrote needs the name of the connection there.
    pub fn is_protected(&self) -> bool {
        self.connection.is_protected()
    }

    /// Made to be changed: a query of the person runs at once there, and nothing asks twice or for a name.
    pub fn is_development(&self) -> bool {
        self.connection.environment == Some(Environment::Development)
            && self.is_where_it_says.load(Ordering::Relaxed)
    }

    pub fn found_whether_it_runs_here(&self, runs_here: bool) {
        self.is_where_it_says.store(runs_here, Ordering::Relaxed);
    }

    /// False as well when the server did not say.
    pub fn login_can_write(&self) -> bool {
        self.login_can_write.load(Ordering::Relaxed)
    }

    pub fn found_login_that_can_write(&self) {
        self.login_can_write.store(true, Ordering::Relaxed);
    }
}

/// Who wrote the statement.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Author {
    #[default]
    Person,
    Assistant,
    /// An MCP client, by the name it gave itself.
    Client(String),
}

/// What happens when it fails halfway or hits another number of rows than was shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Undo {
    /// It runs in a transaction and is rolled back.
    RolledBack,
    /// What ran stays. The dialog says so.
    Stays,
}

/// A change that someone wants to make. The person sees exactly this.
#[derive(Clone, Debug)]
pub struct Change {
    /// What will be sent, word for word and in this order.
    pub statements: Vec<String>,
    /// How many rows it hits. None when nobody knows, which the dialog says.
    pub rows: Option<u64>,
    /// The table, or None when it is about more than one. For what destroys, its name has to be typed.
    pub table: Option<String>,
    pub undo: Undo,
    pub author: Author,
    /// Whether it can be taken back later. Without that the person is warned twice.
    pub outlook: Outlook,
    /// The rest of an undo that has too many statements to hold them all.
    pub more: Option<More>,
}

/// Statements that follow the ones in `Change`. The dialog says how many there are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct More {
    pub statements: u64,
    /// Of every statement of the change, also the ones that are shown.
    pub digest: [u8; 32],
}

/// The digest of statements in their order.
#[derive(Clone, Debug, Default)]
pub struct StatementDigest(Sha256);

impl StatementDigest {
    /// With the length in front, so that two statements never look like one.
    pub fn add(&mut self, statement: &str) {
        self.0.update((statement.len() as u64).to_le_bytes());
        self.0.update(statement);
    }

    pub fn finish(self) -> [u8; 32] {
        self.0.finalize().into()
    }
}

impl Change {
    /// The worst of its statements. No statements at all is not a change anyone understands.
    pub fn class(&self, engine: Engine) -> Class {
        let classes = self.statements.iter().map(|statement| classify(engine, statement));
        classes.max().unwrap_or(Class::Destroys)
    }

    pub fn can_be_undone(&self) -> bool {
        matches!(self.outlook, Outlook::CanBeUndone { .. })
    }

    /// Only what cannot be undone and is more than a person's own edit of a few rows in the grid, which shows them,
    /// or a person's own new table, view or index, which loses nothing.
    /// Production, and what could stop halfway and stay so, always takes both steps.
    pub fn needs_two_steps(&self, engine: Engine, place: &Place) -> bool {
        const FEW_ROWS: u64 = 100;
        let stays_whole = self.undo == Undo::RolledBack || self.rows == Some(1);
        let is_small_edit = self.author == Author::Person
            && !place.is_protected()
            && stays_whole
            && self.table.is_some()
            && self.rows.is_some_and(|rows| rows <= FEW_ROWS)
            && self.class(engine) == Class::Changes;
        let is_only_new = self.author == Author::Person
            && !place.is_protected()
            && !self.statements.is_empty()
            && self.more.is_none()
            && self.statements.iter().all(|statement| only_creates(engine, statement));
        !place.is_development() && !self.can_be_undone() && !is_small_edit && !is_only_new
    }

    /// What the person types before something is destroyed, or changed for good. None when nothing has to be typed.
    /// What cannot be undone asks for the database, also when it is about one table.
    pub fn name_to_type(&self, engine: Engine, place: &Place) -> Option<String> {
        if place.is_development() {
            return None;
        }
        // One name at most, and here it says where this runs.
        if self.author != Author::Person && place.is_protected() {
            return Some(place.connection.name.clone());
        }
        if !self.needs_two_steps(engine, place) && self.class(engine) != Class::Destroys {
            return None;
        }
        let is_name = |name: &String| !name.trim().is_empty();
        let table = self.table.clone().filter(|name| is_name(name) && self.can_be_undone());
        let database = Some(place.database.clone()).filter(is_name);
        Some(table.or(database).unwrap_or_else(|| place.connection.name.clone()))
    }
}

/// A person's yes to exact statements on one open server, for one use.
///
/// It has no public constructor, cannot be cloned, and gives the statements away only by being used up.
#[must_use]
pub struct Approval {
    change: Change,
    place: Place,
    server: Arc<Server>,
    given: Instant,
    safeguard: Safeguard,
    /// The name of what is written down about this change.
    record_id: String,
    is_logged: bool,
}

/// A used approval: what may be sent now. A function of a driver that writes cannot be called without one.
#[derive(Debug)]
#[must_use]
pub struct Approved {
    engine: Engine,
    change: Change,
    place: Place,
    safeguard: Safeguard,
    record_id: String,
    is_logged: bool,
}

impl Approval {
    /// `Confirmed` exists only in the approval dialog, at the moment the person presses its button.
    pub fn give(
        confirmed: Confirmed,
        change: Change,
        place: Place,
        server: Arc<Server>,
        typed_name: &str,
    ) -> Result<Self> {
        if let Some(name) = change.name_to_type(server.engine(), &place) {
            ensure!(typed_name == name, "The typed name does not match");
        }
        // Not everything is on the screen then, so it has to come from the person's own records.
        ensure!(
            change.more.is_none() || change.author == Author::Person,
            "This change is too long to be read whole"
        );
        let safeguard = match change.can_be_undone() {
            true => Safeguard::Keep,
            false => Safeguard::LossAccepted(LossAccepted::give(confirmed)),
        };
        let record_id = undo::Store::new_id();
        Ok(Self { change, place, server, given: Instant::now(), safeguard, record_id, is_logged: true })
    }

    /// The record that will be able to undo it. None when the person accepted that there is none.
    pub fn undo_id(&self) -> Option<String> {
        matches!(self.safeguard, Safeguard::Keep).then(|| self.record_id.clone())
    }

    /// Uses it up, and writes the change to the list of changes first. Fails when it was given for another open
    /// connection or database, or has become old, or when the list cannot be written. Do it before a record is made,
    /// because that may take longer than an approval lives.
    pub fn redeem(self, server: &Server) -> Result<Approved> {
        // The approval keeps its server alive, so no other one can have the same address.
        ensure!(
            std::ptr::eq(server, &*self.server),
            "This was approved for another connection, so nothing was sent"
        );
        ensure!(
            self.given.elapsed() < APPROVAL_LIFETIME,
            "The approval is too old, so nothing was sent. Review the change again"
        );
        let engine = server.engine();
        let Self { change, place, safeguard, record_id, is_logged, .. } = self;
        let approved = Approved { engine, change, place, safeguard, record_id, is_logged };
        approved.log(log::Outcome::Sent, None)?;
        Ok(approved)
    }

    /// For tests against real servers. It is not part of a release build.
    #[cfg(any(test, all(feature = "driver", debug_assertions)))]
    pub fn for_test(server: &Arc<Server>, statements: &[String], rows: Option<u64>) -> Self {
        let connection = Connection {
            // The same one each time, so that changes find the ones before them.
            id: format!("test-{}", server.engine().label()),
            environment: Some(Environment::Development),
            ..Connection::new("Test".into(), String::new())
        };
        let change = Change {
            statements: statements.to_vec(),
            rows,
            table: None,
            undo: Undo::RolledBack,
            author: Author::Person,
            outlook: Outlook::no_records_yet(server.engine()),
            more: None,
        };
        Self {
            change,
            place: Place::new(connection, String::new()),
            server: server.clone(),
            given: Instant::now(),
            safeguard: Safeguard::LossAccepted(LossAccepted::for_test()),
            record_id: undo::Store::new_id(),
            is_logged: false,
        }
    }

    /// As `for_test`, and the change leaves a record.
    #[cfg(any(test, all(feature = "driver", debug_assertions)))]
    pub fn for_test_with_undo(server: &Arc<Server>, statements: &[String], more: Option<More>) -> Self {
        let mut approval = Self::for_test(server, statements, None);
        approval.change.more = more;
        Self { safeguard: Safeguard::Keep, ..approval }
    }
}

/// One yes to several statements that run one after the other. Each has an approval and a record of its own.
#[derive(Default)]
pub struct Approvals(VecDeque<Approval>);

impl Approvals {
    pub fn one(approval: Approval) -> Self {
        Self(VecDeque::from([approval]))
    }

    /// From the yes to all of `changes` together. Each has one statement, in the order that was shown.
    pub fn split(whole: Approval, changes: Vec<Change>) -> Result<Self> {
        let statements = changes.iter().flat_map(|change| &change.statements);
        ensure!(
            whole.change.more.is_none() && whole.change.statements.iter().eq(statements),
            "The statements are no longer the ones that were approved, so nothing was sent"
        );
        let approvals = changes.into_iter().map(|change| {
            let safeguard = match &whole.safeguard {
                Safeguard::LossAccepted(accepted) if !change.can_be_undone() => {
                    Safeguard::LossAccepted(accepted.for_next_statement())
                }
                _ => Safeguard::Keep,
            };
            Approval {
                change,
                place: whole.place.clone(),
                server: whole.server.clone(),
                given: whole.given,
                safeguard,
                record_id: undo::Store::new_id(),
                is_logged: whole.is_logged,
            }
        });
        Ok(Self(approvals.collect()))
    }

    /// The approval of this statement, if its turn has come. Its time begins now, because the statements before it
    /// may have taken long.
    pub fn next_for(&mut self, statement: &str) -> Option<Approval> {
        let is_next = self.0.front().is_some_and(|next| next.change.statements == [statement]);
        let next = is_next.then(|| self.0.pop_front()).flatten()?;
        Some(Approval { given: Instant::now(), ..next })
    }
}

impl Approved {
    /// The only text that may be sent.
    pub fn statements(&self) -> &[String] {
        &self.change.statements
    }

    pub fn safeguard(&self) -> &Safeguard {
        &self.safeguard
    }

    /// For writing without a record. Fails when the review promised that the change can be undone.
    pub fn loss_accepted(&self) -> Result<&LossAccepted> {
        match &self.safeguard {
            Safeguard::LossAccepted(accepted) => Ok(accepted),
            Safeguard::Keep => {
                bail!("Nothing was sent, because Swale could not keep what is needed to undo it")
            }
        }
    }

    /// How many rows the person saw. Roll back when another number is hit.
    pub fn rows(&self) -> Option<u64> {
        self.change.rows
    }

    /// What `undo::Keeping` begins with.
    pub fn keeping(&self) -> Result<undo::Keeping<'_>> {
        let entry = self.entry();
        Ok(match &self.safeguard {
            Safeguard::Keep => undo::Keeping::new(undo::Store::open_default()?, entry),
            Safeguard::LossAccepted(accepted) => undo::Keeping::nothing(accepted, entry),
        })
    }

    fn entry(&self) -> undo::Entry {
        undo::Entry::of_change(self.record_id.clone(), self.engine, &self.place, &self.change)
    }

    pub fn change(&self) -> &Change {
        &self.change
    }

    pub fn place(&self) -> &Place {
        &self.place
    }

    /// Notes how it ended. The change itself is over, so a list that cannot be written is no reason to fail.
    pub fn finish<T>(self, outcome: &Result<T>, affected_rows: Option<u64>) {
        let outcome = if outcome.is_ok() { log::Outcome::Done } else { log::Outcome::Failed };
        _ = self.log(outcome, affected_rows);
        // Later changes have to know that this one stands between, although it cannot be undone.
        if self.is_logged
            && matches!(outcome, log::Outcome::Done)
            && matches!(self.safeguard, Safeguard::LossAccepted(_))
            && let Ok(store) = undo::Store::open_default()
        {
            let entry = self.entry();
            _ = store.write_entry(&undo::Entry { state: undo::State::Done, rows: affected_rows, ..entry });
        }
    }

    fn log(&self, outcome: log::Outcome, rows: Option<u64>) -> Result<()> {
        if !self.is_logged {
            return Ok(());
        }
        log::write(self.engine, &self.place, &self.change, outcome, rows)
    }

    /// For a driver that builds its statements from rows again: they must be the ones that were shown.
    pub fn covers(&self, statements: &[String]) -> Result<()> {
        ensure!(
            self.change.more.is_none() && self.change.statements == statements,
            "The change is no longer the one that was approved, so nothing was sent"
        );
        Ok(())
    }

    /// For an undo, before anything is sent: what was shown, and the digest of the whole of it.
    pub fn covers_with_more(&self, shown: &[String], more: Option<More>) -> Result<()> {
        let is_same = self.change.statements == shown && self.change.more == more;
        ensure!(is_same, "The change is no longer the one that was approved, so nothing was sent");
        Ok(())
    }

    /// For a change with `more`. Ask before the commit, with everything that was sent.
    pub fn covers_digest(&self, sent: StatementDigest) -> Result<()> {
        let is_same = self.change.more.is_some_and(|more| more.digest == sent.finish());
        ensure!(is_same, "The change is no longer the one that was approved, so nothing was saved");
        Ok(())
    }
}
