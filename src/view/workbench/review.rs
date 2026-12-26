//! From a statement that may change data to the dialog in which the person decides.

use std::{sync::Arc, time::Duration};

use gpui_kit::*;

use super::super::approval;
use crate::{
    db::{Engine, Server, script},
    guard::{self, Approval, Author, Change, Undo},
    runtime, undo,
};

/// Counting the rows for the review is not worth waiting longer.
const COUNTING_TIMEOUT: Duration = Duration::from_secs(5);

/// Opens the review. `on_approved` runs only if the person confirms it. Dropping the task before the dialog is
/// there leaves it out.
pub fn review(
    statement: String,
    author: Author,
    server: Arc<Server>,
    window: &mut Window,
    cx: &mut App,
    on_approved: impl FnOnce(Approval, &mut Window, &mut App) + 'static,
) -> Task<()> {
    let engine = server.engine();
    let count = guard::count_statement(engine, &statement);
    let rows = runtime::spawn(cx, {
        let server = server.clone();
        async move {
            let Some(count) = count else { return Ok(None) };
            Ok(count_rows(&server, count).await)
        }
    });
    let looked = runtime::spawn(cx, {
        let (server, statement) = (server.clone(), statement.clone());
        async move { Ok(server.outlook_of_statement(&statement).await) }
    });
    window.spawn(cx, async move |cx| {
        let rows = rows.await.ok().flatten();
        let outlook = looked.await.unwrap_or_else(undo::why_not);
        _ = cx.update(|window, cx| {
            let has_transactions = matches!(engine, Engine::Postgres | Engine::MySql | Engine::Sqlite);
            let is_undone =
                (rows.is_some() && has_transactions) || script::is_undone_on_failure(&statement, engine);
            let change = Change {
                statements: vec![statement],
                rows,
                table: None,
                undo: if is_undone { Undo::RolledBack } else { Undo::Stays },
                author,
                outlook,
                more: None,
            };
            approval::ask(change, &server, window, cx, on_approved);
        });
    })
}

/// None when the server cannot say it soon, which the review then tells.
async fn count_rows(server: &Server, count: String) -> Option<u64> {
    match tokio::time::timeout(COUNTING_TIMEOUT, server.run(&count, 1)).await {
        Ok(result) => result.ok()?.rows.first()?.first()?.as_ref()?.parse().ok(),
        Err(_) => {
            _ = server.cancel().await;
            None
        }
    }
}
