//! From a statement that may change data to the dialog in which the person decides.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use gpui_kit::{
    component::{WindowExt as _, notification::Notification},
    *,
};

use super::super::approval;
use crate::{
    db::{Engine, Server, script},
    guard::{self, Approval, Approvals, Author, Change, Undo},
    runtime,
    undo::{self, Loss, Outlook},
};

/// Counting the rows for the review is not worth waiting longer.
const COUNTING_TIMEOUT: Duration = Duration::from_secs(5);
/// After this long, the rest of several statements counts as one that cannot be undone.
const LOOKING_TIMEOUT: Duration = Duration::from_secs(15);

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
    // The number is for the review, which a development database does without.
    let is_shown = !approval::place_of(&server, cx).is_some_and(|place| place.is_development());
    let count = is_shown.then(|| guard::count_statement(engine, &statement)).flatten();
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
            approval::ask_unless_development(change, &server, window, cx, on_approved);
        });
    })
}

/// One review for all of them. They run one after the other, and nothing is counted, because the first ones change what
/// the later ones hit.
pub fn review_all(
    statements: Vec<String>,
    author: Author,
    server: Arc<Server>,
    window: &mut Window,
    cx: &mut App,
    on_approved: impl FnOnce(Approvals, &mut Window, &mut App) + 'static,
) -> Task<()> {
    let looked = runtime::spawn(cx, {
        let (server, statements) = (server.clone(), statements.clone());
        async move {
            let began = Instant::now();
            let mut outlooks = Vec::new();
            for statement in &statements {
                outlooks.push(match began.elapsed() < LOOKING_TIMEOUT {
                    true => server.outlook_of_statement(statement).await,
                    false => Outlook::lost(tr!("There was no time to look at every statement.")),
                });
            }
            Ok(outlooks)
        }
    });
    window.spawn(cx, async move |cx| {
        let Ok(outlooks) = looked.await else { return };
        let change = |statements, outlook| Change {
            statements,
            rows: None,
            table: None,
            undo: Undo::Stays,
            author: author.clone(),
            outlook,
            more: None,
        };
        let whole = change(statements.clone(), outlook_of_all(&outlooks));
        let each = statements.into_iter().zip(outlooks);
        let each: Vec<Change> = each.map(|(statement, outlook)| change(vec![statement], outlook)).collect();
        _ = cx.update(|window, cx| {
            approval::ask(whole, &server, window, cx, move |approval, window, cx| {
                match Approvals::split(approval, each) {
                    Ok(approvals) => on_approved(approvals, window, cx),
                    Err(error) => {
                        window.push_notification(Notification::error(format!("{error:#}")), cx);
                    }
                }
            });
        });
    })
}

/// Undoable only when every one is.
fn outlook_of_all(outlooks: &[Outlook]) -> Outlook {
    let (mut notes, mut losses): (Vec<String>, Vec<&Loss>) = Default::default();
    for outlook in outlooks {
        match outlook {
            Outlook::CanBeUndone { notes: more, .. } => notes.extend_from_slice(more),
            Outlook::CannotBeUndone(loss) => losses.push(loss),
        }
    }
    let Some(first) = losses.first() else {
        notes.dedup();
        return Outlook::kept(notes);
    };
    Outlook::CannotBeUndone(Loss {
        reason: tr!(
            "%{count} of these %{all} statements cannot be undone. %{reason}",
            count = losses.len(),
            all = outlooks.len(),
            reason = first.reason
        ),
        lost: losses.iter().flat_map(|loss| loss.lost.clone()).collect(),
        needs_room: losses.iter().any(|loss| loss.needs_room),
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
