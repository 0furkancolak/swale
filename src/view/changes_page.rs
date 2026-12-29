//! What Swale changed in the last seven days, newest first, with a way back where there is one.

use std::{
    collections::HashMap,
    rc::Rc,
    sync::Arc,
    time::{Duration, SystemTime},
};

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputState},
        label::Label,
        scroll::ScrollableElement as _,
        spinner::Spinner,
        v_flex,
    },
    *,
};

use super::{
    approval,
    keys::ReloadPage,
    parts::{bar, error_text, message, sql},
    practice::{Answer, ask},
};
use crate::{
    db::Server,
    guard::{Author, Change, Undo},
    runtime,
    undo::{
        Entry, Outlook, State, Store,
        back::{Preview, Verdict, Way},
        store::{now_in_milliseconds, size},
    },
};

const CLEAN_UP_EVERY: Duration = Duration::from_secs(60 * 60);

/// Deletes records older than seven days, now and once an hour.
pub fn clean_up_regularly(cx: &mut App) {
    cx.spawn(async move |cx| {
        loop {
            let cleaned = cx.update(|cx| runtime::spawn_blocking(cx, || Store::open_default()?.clean_up()));
            // A record that cannot be deleted now is tried again. The list leaves it out already.
            _ = cleaned.await;
            cx.background_executor().timer(CLEAN_UP_EVERY).await;
        }
    })
    .detach();
}

/// Rows were taken back, so what is on the screen elsewhere is old.
pub struct WentBack;

enum Listing {
    Reading { _task: Task<()> },
    Read(Rc<Vec<Entry>>),
    Failed(String),
}

/// What became known about one change since the page was opened.
enum Finding {
    Looking { _task: Task<()> },
    Looked { verdict: Verdict, way: Option<Arc<(Way, Preview)>> },
    Failed(String),
}

pub struct ChangesPage {
    server: Arc<Server>,
    connection_id: String,
    database: String,
    listing: Listing,
    findings: HashMap<String, Finding>,
    /// For a deleted database whose name is taken, by the change.
    new_names: HashMap<String, Entity<InputState>>,
    working: Option<Task<()>>,
    error: Option<String>,
}

impl EventEmitter<WentBack> for ChangesPage {}

impl ChangesPage {
    /// The server has to be announced with `approval::opened`, or its changes are not known.
    pub fn new(server: Arc<Server>, cx: &mut Context<Self>) -> Self {
        let place = approval::place_of(&server, cx);
        let (connection_id, database) =
            place.map(|place| (place.connection.id, place.database)).unwrap_or_default();
        let mut page = Self {
            server,
            connection_id,
            database,
            listing: Listing::Failed(String::new()),
            findings: HashMap::new(),
            new_names: HashMap::new(),
            working: None,
            error: None,
        };
        page.read_again(cx);
        page
    }

    pub fn read_again(&mut self, cx: &mut Context<Self>) {
        let (server, connection_id) = (self.server.clone(), self.connection_id.clone());
        let database = self.database.clone();
        let read = runtime::spawn(cx, async move {
            // A change whose end nobody saw is settled first, so the list is true.
            let settled = server.settle_changes(&connection_id, &database).await;
            let entries = Store::open_default()?.entries()?;
            let own = |entry: &Entry| entry.connection_id == connection_id && entry.database == database;
            let entries: Vec<Entry> = entries.into_iter().filter(own).collect();
            // Without the server the list is still worth reading.
            Ok((entries, settled.err().map(|error| format!("{error:#}"))))
        });
        self.findings.clear();
        self.listing = Listing::Reading {
            _task: cx.spawn(async move |page, cx| {
                let read = read.await;
                _ = page.update(cx, |page: &mut Self, cx| {
                    page.listing = match read {
                        Ok((entries, error)) => {
                            page.error = error;
                            Listing::Read(Rc::new(entries))
                        }
                        Err(error) => Listing::Failed(format!("{error:#}")),
                    };
                    cx.notify();
                });
            }),
        };
        cx.notify();
    }

    /// Asks the server what is possible, and opens the review when everything can go back.
    pub fn look_back(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let (server, wanted) = (self.server.clone(), id.clone());
        let new_name = self.new_names.get(&id).map(|input| input.read(cx).value().trim().to_owned());
        let new_name = new_name.filter(|name| !name.is_empty());
        let looked =
            runtime::spawn(cx, async move { server.look_back_as(&wanted, new_name.as_deref()).await });
        let found_id = id.clone();
        let task = cx.spawn_in(window, async move |page, cx| {
            let looked = looked.await;
            _ = page.update_in(cx, |page: &mut Self, window, cx| {
                let finding = match looked {
                    Ok((verdict, way)) => Finding::Looked { verdict, way: way.map(Arc::new) },
                    Err(error) => Finding::Failed(format!("{error:#}")),
                };
                let is_whole = matches!(finding, Finding::Looked { verdict: Verdict::Whole, .. });
                if matches!(finding, Finding::Looked { verdict: Verdict::NameTaken(_), .. }) {
                    let make = |window: &mut Window, cx: &mut Context<InputState>| {
                        InputState::new(window, cx).placeholder(tr!("Another name"))
                    };
                    page.new_names.entry(found_id.clone()).or_insert_with(|| cx.new(|cx| make(window, cx)));
                }
                page.findings.insert(found_id.clone(), finding);
                if is_whole {
                    page.review(&found_id, window, cx);
                }
                cx.notify();
            });
        });
        self.findings.insert(id, Finding::Looking { _task: task });
        cx.notify();
    }

    /// An undo is a change like any other, so it goes through the same review.
    fn review(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Finding::Looked { way: Some(way), .. }) = self.findings.get(id) else { return };
        let way = way.clone();
        let change = Change {
            statements: way.1.shown.clone(),
            rows: Some(way.0.rows),
            // The name to type, when the undo deletes rows again.
            table: way.0.only_table().map(str::to_owned),
            undo: Undo::RolledBack,
            author: Author::Person,
            outlook: Outlook::kept(Vec::new()),
            more: way.1.more(),
        };
        let page = cx.weak_entity();
        approval::ask(change, &self.server, window, cx, move |approval, _, cx| {
            _ = page.update(cx, |page, cx| {
                let server = page.server.clone();
                let went = runtime::spawn(cx, async move {
                    let (way, preview) = &*way;
                    server.go_back(way, preview, approval).await
                });
                page.working = Some(cx.spawn(async move |page, cx| {
                    let went = went.await;
                    _ = page.update(cx, |page: &mut Self, cx| {
                        page.working = None;
                        page.read_again(cx);
                        match went {
                            Ok(_) => cx.emit(WentBack),
                            Err(error) => page.error = Some(format!("{error:#}")),
                        }
                    });
                }));
                cx.notify();
            });
        });
    }

    fn delete_for_good(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let page = cx.weak_entity();
        let delete = Answer::new("delete-record", tr!("Delete for good"), move |_, cx| {
            _ = page.update(cx, |page, cx| {
                let deleted = Store::open_default().and_then(|store| store.delete(&id));
                page.read_again(cx);
                page.error = deleted.err().map(|error| format!("{error:#}"));
            });
        });
        let title = tr!("Delete this record?");
        let description = tr!("The change itself stays. After this it cannot be undone.");
        ask(title, description, vec![delete.loses_data()], window, cx);
    }

    fn render_entry(&self, entry: &Entry, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme();
        let (muted, border) = (theme.muted_foreground, theme.border);
        let mono = theme.mono_font_family.clone();
        let heading = h_flex()
            .gap_3()
            .text_sm()
            .child(div().flex_1().min_w_0().truncate().child(readable("change", entry, what_happened(entry))))
            .child(div().text_color(muted).child(time_ago(entry.time)))
            .children(self.render_actions(entry, cx));
        let statements = div().text_xs().font_family(mono).max_h(px(80.)).overflow_hidden();
        let statements = statements.child(sql(entry.statements.join("\n").into(), cx));
        v_flex()
            .px_3()
            .py_2()
            .gap_1()
            .border_b_1()
            .border_color(border)
            .child(heading)
            .child(statements)
            .child(readable("outlook", entry, self.outlook_of(entry)).text_xs().text_color(muted))
            .children(self.render_choice(entry, cx))
    }

    fn render_actions(&self, entry: &Entry, cx: &mut Context<Self>) -> Vec<Button> {
        if !entry.is_kept {
            return Vec::new();
        }
        let is_busy =
            self.working.is_some() || matches!(self.findings.get(&entry.id), Some(Finding::Looking { .. }));
        let (undone, deleted) = (entry.id.clone(), entry.id.clone());
        let undo = Button::new(SharedString::from(format!("undo-{}", entry.id)))
            .outline()
            .small()
            .label(tr!("Undo"))
            .loading(is_busy)
            .on_click(cx.listener(move |page, _, window, cx| page.look_back(undone.clone(), window, cx)));
        let delete = Button::new(SharedString::from(format!("delete-{}", entry.id)))
            .ghost()
            .small()
            .icon(IconName::Trash)
            .tooltip(tr!("Delete the record for good"))
            .on_click(cx.listener(move |page, _, window, cx| {
                page.delete_for_good(deleted.clone(), window, cx);
            }));
        let undo = (entry.state == State::Done).then_some(undo);
        undo.into_iter().chain([delete]).collect()
    }

    fn outlook_of(&self, entry: &Entry) -> String {
        let author = &entry.proposed_by;
        let proposed =
            if author == "person" { String::new() } else { tr!("Proposed by %{author}. ", author) };
        let state = match (entry.is_kept, entry.state) {
            (false, _) => tr!("Cannot be undone, it was made without a record."),
            (true, State::Undone) => tr!("Undone."),
            (true, State::Sent) => tr!("Swale does not know yet whether it happened."),
            (true, State::Done) => {
                let left = entry.until().duration_since(SystemTime::now()).unwrap_or_default();
                tr!(
                    "Can be undone for %{seconds}. The record takes %{bytes}.",
                    seconds = span(left.as_secs()),
                    bytes = size(entry.bytes)
                )
            }
        };
        proposed + &state
    }

    /// What was found after pressing Undo, when it is not simply the whole change.
    fn render_choice(&self, entry: &Entry, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (text, label) = match self.findings.get(&entry.id)? {
            Finding::Looking { .. } | Finding::Looked { verdict: Verdict::Whole, .. } => return None,
            Finding::Failed(error) => {
                return Some(error_text("look-back-error", error.clone(), cx).into_any_element());
            }
            Finding::Looked { verdict: Verdict::No(reason), .. } => {
                (tr!("This cannot be undone. %{reason}", reason), None)
            }
            Finding::Looked { verdict: Verdict::NameTaken(name), .. } => {
                return Some(self.render_new_name(entry, name, cx));
            }
            Finding::Looked { verdict: Verdict::Together(later), .. } => {
                let count = later.len() as u64;
                let text = counted!(
                    count,
                    "%{count} later change of Swale touched the same rows. They can only go back together.",
                    "%{count} later changes of Swale touched the same rows. They can only go back together.",
                    count
                );
                (text, Some(tr!("Undo all %{count}", count = count + 1)))
            }
            Finding::Looked { verdict: Verdict::Part { changed, left }, .. } => {
                let text = counted!(
                    *changed,
                    "%{count} row changed since, by somebody else. Swale leaves it as it is.",
                    "%{count} rows changed since, by somebody else. Swale leaves those as they are.",
                    count = changed
                );
                (text, (*left > 0).then(|| tr!("Undo the other %{left}", left)))
            }
        };
        let id = entry.id.clone();
        let button = label.map(|label| {
            Button::new(SharedString::from(format!("choice-{id}")))
                .outline()
                .small()
                .label(label)
                .on_click(cx.listener(move |page, _, window, cx| page.review(&id, window, cx)))
        });
        let choice = h_flex()
            .gap_3()
            .text_sm()
            .child(div().flex_1().min_w_0().child(readable("choice", entry, text)))
            .children(button);
        Some(choice.into_any_element())
    }
}

impl ChangesPage {
    fn render_new_name(&self, entry: &Entry, taken: &str, cx: &mut Context<Self>) -> AnyElement {
        let id = entry.id.clone();
        let look = Button::new(SharedString::from(format!("new-name-{id}")))
            .outline()
            .small()
            .label(tr!("Use this name"))
            .on_click(cx.listener(move |page, _, window, cx| page.look_back(id.clone(), window, cx)));
        let text = tr!("There is another database called %{taken} by now. It stays as it is.", taken);
        let input =
            self.new_names.get(&entry.id).map(|input| div().w(px(200.)).child(Input::new(input).small()));
        let row = h_flex().gap_3().text_sm().child(div().flex_1().min_w_0().child(text));
        row.children(input).child(look).into_any_element()
    }
}

impl Render for ChangesPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let again = Button::new("read-changes-again")
            .ghost()
            .small()
            .icon(IconName::RefreshCw)
            .tooltip_with_action(tr!("Reload"), &ReloadPage, None)
            .loading(matches!(self.listing, Listing::Reading { .. }))
            .on_click(cx.listener(|page, _, _, cx| page.read_again(cx)));
        let header = bar(cx).justify_between().child(div().font_medium().child(tr!("Changes"))).child(again);
        let content = match &self.listing {
            Listing::Reading { .. } => {
                message(tr!("Reading the changes"), "", cx).child(Spinner::new()).into_any_element()
            }
            Listing::Failed(error) => {
                message(tr!("The changes could not be read"), error.clone(), cx).into_any_element()
            }
            Listing::Read(entries) if entries.is_empty() => {
                let detail = tr!(
                    "What you change here is listed for 7 days, with a way to take it back. Older records are \
                              deleted while Swale runs."
                );
                message(tr!("No changes yet"), detail, cx).into_any_element()
            }
            Listing::Read(entries) => {
                let entries = entries.clone();
                // shortcut: draws every change, upgrade to a virtual list when somebody makes hundreds in a week.
                let rows: Vec<_> = entries.iter().map(|entry| self.render_entry(entry, cx)).collect();
                div().size_full().overflow_y_scrollbar().children(rows).into_any_element()
            }
        };
        let error = self.error.clone();
        let error = error.map(|error| div().px_3().py_2().child(error_text("changes-error", error, cx)));
        v_flex().size_full().child(header).children(error).child(div().flex_1().min_h_0().child(content))
    }
}

/// Text that a screen reader reads too.
fn readable(name: &str, entry: &Entry, text: String) -> Label {
    Label::new(text).id(SharedString::from(format!("{name}-text-{}", entry.id)))
}

fn what_happened(entry: &Entry) -> String {
    let counts = &entry.counts;
    let what = if !entry.undoes.is_empty() {
        let count = entry.undoes.len();
        counted!(count, "Undid %{count} change", "Undid %{count} changes", count)
    } else {
        let added = counts.inserted;
        let changed = counts.updated;
        let deleted = counts.deleted;
        let parts = [
            (added, counted!(added, "%{count} row added", "%{count} rows added", count = added)),
            (changed, counted!(changed, "%{count} row changed", "%{count} rows changed", count = changed)),
            (deleted, counted!(deleted, "%{count} row deleted", "%{count} rows deleted", count = deleted)),
        ];
        let parts: Vec<_> = parts.into_iter().filter(|(count, _)| *count > 0).map(|(_, text)| text).collect();
        match entry.rows {
            _ if !parts.is_empty() => parts.join(", "),
            Some(rows) => {
                counted!(rows, "Changed %{count} row", "Changed %{count} rows", count = rows)
            }
            None => tr!("Ran a statement"),
        }
    };
    let Some(tables) = entry.tables.as_ref().filter(|tables| !tables.is_empty()) else { return what };
    let names: Vec<_> = tables.iter().map(|table| table.name.as_str()).collect();
    tr!("%{what} in %{names}", what, names = names.join(", "))
}

fn time_ago(milliseconds: u64) -> String {
    let seconds = now_in_milliseconds().saturating_sub(milliseconds) / 1000;
    let (count, unit) = largest_unit(seconds);
    match unit {
        _ if seconds < 60 => tr!("just now"),
        Unit::Day => counted!(count, "%{count} day ago", "%{count} days ago", count),
        Unit::Hour => counted!(count, "%{count} hour ago", "%{count} hours ago", count),
        Unit::Minute => counted!(count, "%{count} minute ago", "%{count} minutes ago", count),
    }
}

enum Unit {
    Day,
    Hour,
    Minute,
}

fn largest_unit(seconds: u64) -> (u64, Unit) {
    let (minute, hour, day) = (60, 60 * 60, 24 * 60 * 60);
    match seconds {
        _ if seconds >= day => (seconds / day, Unit::Day),
        _ if seconds >= hour => (seconds / hour, Unit::Hour),
        _ => ((seconds / minute).max(1), Unit::Minute),
    }
}

/// The largest whole unit, such as `6 days`.
fn span(seconds: u64) -> String {
    let (count, unit) = largest_unit(seconds);
    match unit {
        Unit::Day => counted!(count, "%{count} day", "%{count} days", count),
        Unit::Hour => counted!(count, "%{count} hour", "%{count} hours", count),
        Unit::Minute => counted!(count, "%{count} minute", "%{count} minutes", count),
    }
}

#[cfg(test)]
mod tests {
    use super::span;

    #[test]
    fn spans_name_the_largest_unit() {
        assert_eq!(span(5), "1 minute");
        assert_eq!(span(2 * 60 * 60 + 59), "2 hours");
        assert_eq!(span(6 * 24 * 60 * 60 + 5), "6 days");
    }
}
