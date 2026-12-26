//! Statements before they run, and the way to run them.

use std::sync::Arc;

use anyhow::Result;
use gpui_kit::{
    component::{ActiveTheme as _, WindowExt as _, notification::Notification, v_flex},
    *,
};

use super::super::{approval, parts::sql};
use crate::{
    admin::{self, Step},
    db::Server,
    guard::{Author, Change},
    runtime,
    undo::{self, Outlook},
};

/// Every statement, each with what it does to a table in use.
pub fn render_steps(steps: &[Step], cx: &App) -> Div {
    let theme = cx.theme();
    let steps = steps.iter().map(|step| {
        let warning = step.effect.warning();
        v_flex()
            .gap_1()
            .child(
                div()
                    .text_xs()
                    .font_family(theme.mono_font_family.clone())
                    .child(sql(format!("{};", step.statement).into(), cx)),
            )
            .children(warning.map(|text| div().text_xs().text_color(theme.muted_foreground).child(text)))
    });
    v_flex().gap_3().children(steps)
}

/// Shows the steps in the approval dialog, and runs them only when the person confirms. `name` is what has to be
/// typed before something is destroyed.
pub fn propose(
    server: &Arc<Server>,
    steps: Vec<Step>,
    name: Option<String>,
    window: &mut Window,
    cx: &mut App,
    on_finished: impl FnOnce(&Result<()>, &mut Window, &mut App) + 'static,
) {
    let server = server.clone();
    let looking = runtime::spawn(cx, {
        let (server, steps) = (server.clone(), steps.clone());
        async move { Ok(outlook(&server, &steps).await) }
    });
    let asking = window.spawn(cx, async move |cx| {
        let outlook = looking.await.unwrap_or_else(undo::why_not);
        _ = cx.update(|window, cx| {
            let is_kept = matches!(outlook, Outlook::CanBeUndone { .. });
            let change = Change {
                statements: admin::statements(&steps),
                rows: None,
                table: name,
                undo: admin::undo(server.engine(), &steps),
                author: Author::Person,
                outlook,
                more: None,
            };
            approval::ask(change, &server.clone(), window, cx, move |approval, window, cx| {
                let running = runtime::spawn(cx, async move {
                    match is_kept {
                        true => server.run_and_change(approval, 0).await.map(drop),
                        false => admin::run(&server, approval, &steps).await,
                    }
                });
                let finishing = window.spawn(cx, async move |cx| {
                    let result = running.await;
                    _ = cx.update(|window, cx| {
                        show_result(&result, "Done", window, cx);
                        on_finished(&result, window, cx);
                    });
                });
                // It ends by itself, and the person hears about it even when the screen is closed.
                finishing.detach();
            });
        });
    });
    asking.detach();
}

/// Only a single statement can leave a record.
async fn outlook(server: &Server, steps: &[Step]) -> Outlook {
    match steps {
        [only] if !only.runs_outside_transaction || only.statement.starts_with("DROP DATABASE") => {
            server.outlook_of_statement(&only.statement).await
        }
        _ => Outlook::no_records_yet(server.engine()),
    }
}

pub fn show_result<T>(result: &Result<T>, success: &str, window: &mut Window, cx: &mut App) {
    let notification = match result {
        Ok(_) => Notification::success(success.to_owned()),
        Err(error) => Notification::error(format!("{error:#}")),
    };
    window.push_notification(notification, cx);
}
