//! Changes to the structure of a database and to who may use it. Everything here is either a question, which goes
//! through the reading connection, or a list of `Step`s that a person sees and approves before `run` sends them.

pub mod maintenance;
pub mod names;
pub mod objects;
pub mod password;
pub mod rights;
pub mod session;
pub mod table;

use anyhow::{Context as _, Result};

use crate::{
    db::{Engine, Server},
    guard::{Approval, Undo},
};
use session::Session;

/// One statement, and what it does to a database that is in use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    pub statement: String,
    pub effect: Effect,
    /// Such as `VACUUM` or `CREATE INDEX CONCURRENTLY`, which the server refuses inside a transaction.
    pub runs_outside_transaction: bool,
}

/// What others who use the table notice while the step runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Effect {
    Quick,
    /// Takes long on a large table, but others can go on.
    Slow,
    BlocksWrites,
    BlocksEverything,
    /// Blocks everything, and needs the space of the table once more.
    Rewrites,
}

impl Effect {
    /// None when there is nothing to know.
    pub fn warning(self) -> Option<String> {
        match self {
            Self::Quick => None,
            Self::Slow => Some(tr!("Takes long on a large table. Reading and writing go on.")),
            Self::BlocksWrites => Some(tr!("Nobody can write to the table until this is done.")),
            Self::BlocksEverything => Some(tr!("Nobody can read or write the table until this is done.")),
            Self::Rewrites => Some(tr!(
                "Writes the whole table again. Nobody can read or write it until this is done, and it needs as much \
                 free space as the table has."
            )),
        }
    }
}

impl Step {
    pub fn quick(statement: impl Into<String>) -> Self {
        Self::with_effect(statement, Effect::Quick)
    }

    pub fn with_effect(statement: impl Into<String>, effect: Effect) -> Self {
        Self { statement: statement.into(), effect, runs_outside_transaction: false }
    }

    pub fn outside_transaction(self) -> Self {
        Self { runs_outside_transaction: true, ..self }
    }
}

pub fn statements(steps: &[Step]) -> Vec<String> {
    steps.iter().map(|step| step.statement.clone()).collect()
}

/// Whether a failure halfway leaves something behind.
pub fn undo(engine: Engine, steps: &[Step]) -> Undo {
    // MySQL ends the transaction before every change of the structure.
    let is_one_transaction = engine == Engine::Postgres;
    let has_outsider = steps.iter().any(|step| step.runs_outside_transaction);
    // A single statement that fails leaves nothing behind, except an index that was being built concurrently.
    if is_one_transaction && !has_outsider { Undo::RolledBack } else { Undo::Stays }
}

/// Runs the approved steps on a connection of their own. The error says which one failed and what stays.
pub async fn run(server: &Server, approval: Approval, steps: &[Step]) -> Result<()> {
    let approved = approval.redeem(server)?;
    approved.covers(&statements(steps))?;
    approved.loss_accepted()?;
    let ran = run_approved(server, steps).await;
    approved.finish(&ran, None);
    ran
}

async fn run_approved(server: &Server, steps: &[Step]) -> Result<()> {
    let mut session = Session::open(server).await?;
    if undo(server.engine(), steps) == Undo::RolledBack {
        session.begin().await?;
        for (index, step) in steps.iter().enumerate() {
            if let Err(error) = session.execute(&step.statement).await {
                // A connection that broke takes its transaction with it.
                _ = session.rollback().await;
                return Err(error).context(failure(index, steps.len(), &tr!("Nothing was changed")));
            }
        }
        return session.commit().await;
    }
    for (index, step) in steps.iter().enumerate() {
        let stays = if index == 0 { tr!("Nothing before it ran") } else { tr!("The steps before it stay") };
        session.execute(&step.statement).await.with_context(|| failure(index, steps.len(), &stays))?;
    }
    Ok(())
}

fn failure(index: usize, count: usize, consequence: &str) -> String {
    if count == 1 {
        return tr!("The server refused it");
    }
    tr!("Step %{index} of %{count} failed. %{consequence}", index = index + 1, count, consequence)
}
