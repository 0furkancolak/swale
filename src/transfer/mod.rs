//! Moves data in and out: files, scripts, backups and copies between databases.

pub mod backup;
pub mod copy;
pub mod csv;
pub mod file;
pub mod json;
pub mod kind;
pub mod load;
#[cfg_attr(windows, path = "prompted_windows.rs")]
pub mod prompted;
pub mod run_script;
pub mod script;
pub mod tools;

use std::sync::Arc;

use anyhow::{Result, bail};
use tokio::sync::mpsc;

use crate::db::{Row, Server};
use copy::Source;
use file::{Inspection, Progress};
use load::Load;

/// One row of a file, and where it is, so a refused one can be found again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    /// The line in a CSV file, or the number of the row anywhere else.
    pub line: u64,
    pub values: Row,
}

/// Rows on their way. Only a few batches exist at a time, however many rows there are.
#[derive(Debug, Default)]
pub struct Batch {
    pub records: Vec<Record>,
    bytes: usize,
}

impl Batch {
    pub fn push(&mut self, record: Record) {
        self.bytes += record.values.iter().flatten().map(String::len).sum::<usize>();
        self.records.push(record);
    }

    pub fn is_full(&self) -> bool {
        self.bytes >= load::BATCH_BYTES || self.records.len() >= load::BATCH_ROWS
    }
}

/// A few batches may wait, so reading and writing overlap.
const WAITING_BATCHES: usize = 2;

/// Writes the chosen columns of a file. Nothing is final before `Load::keep`.
pub async fn import(
    load: Load,
    file: Arc<Inspection>,
    chosen: Vec<usize>,
    progress: Arc<Progress>,
    on_written: impl FnMut(&Load),
) -> Result<Load> {
    let (output, input) = mpsc::channel(WAITING_BATCHES);
    let reading = progress.clone();
    tokio::task::spawn_blocking(move || file.read(&chosen, &reading, &output));
    receive(load, input, &progress, on_written).await
}

/// Writes every row of the source. Nothing is final before `Load::keep`.
pub async fn copy_rows(
    load: Load,
    from: Arc<Server>,
    source: Source,
    progress: Arc<Progress>,
    on_written: impl FnMut(&Load),
) -> Result<Load> {
    let (output, input) = mpsc::channel(WAITING_BATCHES);
    let reading = progress.clone();
    tokio::spawn(async move { source.read(&from, &reading, &output).await });
    receive(load, input, &progress, on_written).await
}

/// Writes what arrives until the source ends. The transaction stays open for the decision.
async fn receive(
    mut load: Load,
    mut input: mpsc::Receiver<Result<Batch>>,
    progress: &Progress,
    mut on_written: impl FnMut(&Load),
) -> Result<Load> {
    while let Some(batch) = input.recv().await {
        if progress.is_stopped() {
            load.undo().await?;
            bail!(said!("Stopped. Nothing was kept"));
        }
        let written = match batch {
            Ok(batch) => load.write(&batch.records).await,
            Err(error) => Err(error),
        };
        if let Err(error) = written {
            // When the connection is gone the server undoes it.
            let undone = load.undo().await;
            return Err(match undone {
                Ok(()) => error,
                Err(more) => error.context(format!("{more:#}")),
            });
        }
        on_written(&load);
    }
    Ok(load)
}
