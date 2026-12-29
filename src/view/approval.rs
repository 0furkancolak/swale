//! The one dialog that every change goes through. Nothing else in Swale can make a `Confirmed`, and without one
//! there is no `Approval`.

use std::{
    fmt::Write as _,
    sync::{Arc, Weak},
    time::{Duration, SystemTime},
};

use gpui_kit::{
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _, StyledExt as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        dialog::DialogId,
        h_flex,
        input::{Input, InputEvent, InputState},
        notification::Notification,
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};

use super::{
    keys::{OpenBackup, OpenChanges},
    menus::OpenDataSettings,
    parts::{error_text, sql},
    transfer::can_transfer,
};
use crate::{
    connections::Environment,
    db::Server,
    discovery,
    guard::{Approval, Author, Change, Class, Place, Undo, login},
    runtime,
    undo::{Loss, Outlook},
};

/// More than this is not drawn at once. The dialog says so.
const SHOWN_CHARS: usize = 20_000;

/// Proof that a person pressed the button of this dialog, or ran their query on a development database. Only this file
/// can make one, so keep the field private.
pub struct Confirmed(());

/// Which connection each open server belongs to.
#[derive(Default)]
struct OpenPlaces(Vec<(Weak<Server>, Place)>);

impl Global for OpenPlaces {}

/// Call it once for every server that opens, before anything can be changed on it.
pub fn opened(server: &Arc<Server>, place: Place, cx: &mut App) {
    let places = &mut cx.default_global::<OpenPlaces>().0;
    places.retain(|(server, _)| server.strong_count() > 0);
    places.push((Arc::downgrade(server), place.clone()));
    let local_port = place.connection.port_on_this_computer();
    if let Some(port) = local_port.filter(|_| place.connection.environment == Some(Environment::Development))
    {
        let place = place.clone();
        drop(runtime::spawn(cx, async move {
            place.found_whether_it_runs_here(discovery::runs_here(port).await);
            Ok(())
        }));
    }
    if place.is_protected() {
        let server = server.clone();
        // The badge shows it at its next tick.
        drop(runtime::spawn(cx, async move {
            if login::can_write(&server).await == Some(true) {
                place.found_login_that_can_write();
            }
            Ok(())
        }));
    }
}

pub fn place_of(server: &Arc<Server>, cx: &App) -> Option<Place> {
    let places = &cx.try_global::<OpenPlaces>()?.0;
    let own = places.iter().find(|(open, _)| std::ptr::eq(open.as_ptr(), Arc::as_ptr(server)));
    own.map(|(_, place)| place.clone())
}

/// For what the person just ran or saved, and so has before their eyes: on a development database it goes on at once.
/// Everywhere else it is shown first.
pub fn ask_unless_development(
    change: Change,
    server: &Arc<Server>,
    window: &mut Window,
    cx: &mut App,
    on_approved: impl FnOnce(Approval, &mut Window, &mut App) + 'static,
) {
    let place = place_of(server, cx).filter(Place::is_development);
    let Some(place) = place.filter(|_| !matches!(change.author, Author::Client(_))) else {
        return ask(change, server, window, cx, on_approved);
    };
    match Approval::give(Confirmed(()), change, place, server.clone(), "") {
        Ok(approval) => window.defer(cx, move |window, cx| on_approved(approval, window, cx)),
        Err(error) => window.push_notification(Notification::error(format!("{error:#}")), cx),
    }
}

/// Shows the change. `on_approved` runs only if the person confirms it, once.
pub fn ask(
    change: Change,
    server: &Arc<Server>,
    window: &mut Window,
    cx: &mut App,
    on_approved: impl FnOnce(Approval, &mut Window, &mut App) + 'static,
) {
    let Some(place) = place_of(server, cx) else {
        let error = tr!("Nothing was sent, because Swale does not know which connection this belongs to");
        return window.push_notification(Notification::error(error), cx);
    };
    let is_from_elsewhere = matches!(change.author, Author::Client(_));
    let length: usize = change.statements.iter().map(String::len).sum();
    if is_from_elsewhere && length > SHOWN_CHARS {
        let error = tr!("This proposal is too long to be read whole, so it cannot be run");
        return window.push_notification(Notification::error(error), cx);
    }
    let loss = match &change.outlook {
        Outlook::CannotBeUndone(loss) => Some(loss.clone()),
        Outlook::CanBeUndone { .. } => None,
    };
    let rows = change.rows;
    let needs_two_steps = change.needs_two_steps(server.engine(), &place);
    let wanted = Wanted::Change { change, server: server.clone(), on_approved: Box::new(on_approved) };
    match loss {
        Some(loss) if needs_two_steps => warn_of_loss(place, loss, rows, wanted, window, cx),
        _ => open_dialog(place, wanted, window, cx),
    }
}

/// The first of two dialogs for a change that has no way back. It leads to the review and gives nothing itself.
struct LossWarning {
    place: Place,
    loss: Loss,
    rows: Option<u64>,
    /// None once it has been handed to the review.
    wanted: Option<Wanted>,
    cancel: FocusHandle,
    dialog: Option<DialogId>,
}

fn warn_of_loss(
    place: Place,
    loss: Loss,
    rows: Option<u64>,
    wanted: Wanted,
    window: &mut Window,
    cx: &mut App,
) {
    let cancel = cx.focus_handle();
    let warning = cx.new(|_| LossWarning {
        place,
        loss,
        rows,
        wanted: Some(wanted),
        cancel: cancel.clone(),
        dialog: None,
    });
    let shown = warning.clone();
    let dialog = window.open_dialog(cx, move |dialog, _, _| {
        dialog
            .title(tr!("This cannot be undone"))
            .w(px(520.))
            .overlay_closable(false)
            .child(shown.clone())
            .on_ok(|_, _, _| false)
    });
    warning.update(cx, |warning, _| warning.dialog = Some(dialog));
    cancel.focus(window, cx);
}

impl LossWarning {
    fn go_on(&mut self, event: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        if is_enter(event) {
            return;
        }
        let Some(wanted) = self.wanted.take() else { return };
        close_dialog(self.dialog, window, cx);
        let place = self.place.clone();
        window.defer(cx, move |window, cx| open_dialog(place, wanted, window, cx));
    }
}

impl LossWarning {
    /// Leaves the change as it is and goes where room can be made for its record.
    fn leave(&mut self, action: Box<dyn Action>, window: &mut Window, cx: &mut Context<Self>) {
        close_dialog(self.dialog, window, cx);
        window.defer(cx, move |window, cx| window.dispatch_action(action, cx));
    }

    /// Only where Swale has a page for it.
    fn render_backup(&self, cx: &mut Context<Self>) -> Option<Button> {
        let Some(Wanted::Change { server, .. }) = &self.wanted else { return None };
        can_transfer(server.engine()).then(|| {
            Button::new("back-up-first").outline().label(tr!("Save a backup first")).on_click(
                cx.listener(|warning, _, window, cx| warning.leave(Box::new(OpenBackup), window, cx)),
            )
        })
    }

    /// Only when more room would make an undo possible.
    fn render_ways_to_make_room(&self, cx: &mut Context<Self>) -> Option<Div> {
        if !self.loss.needs_room {
            return None;
        }
        let older = Button::new("delete-older-records").outline().small().label(tr!("Delete older records"));
        let older = older.on_click(cx.listener(|warning, _, window, cx| {
            warning.leave(Box::new(OpenChanges), window, cx);
        }));
        let more = Button::new("allow-more-space").outline().small().label(tr!("Allow more space"));
        let more = more.on_click(cx.listener(|warning, _, window, cx| {
            warning.leave(Box::new(OpenDataSettings), window, cx);
        }));
        let text = tr!("With more room it could be undone. This change then has to be asked for again.");
        Some(v_flex().gap_2().text_sm().child(text).child(h_flex().gap_2().child(older).child(more)))
    }
}

impl Render for LossWarning {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut lost: Vec<String> = self.loss.lost.iter().map(|line| visible(line)).collect();
        if lost.is_empty() {
            lost.push(match self.rows {
                Some(rows) => {
                    counted!(
                        rows,
                        "What is in %{count} row now",
                        "What is in %{count} rows now",
                        count = rows
                    )
                }
                None => tr!("Swale does not know how much"),
            });
        }
        let go_on =
            Button::new("accept-loss").outline().label(tr!("Continue")).on_click(cx.listener(Self::go_on));
        let cancel = Button::new("cancel-loss")
            .primary()
            .label(tr!("Cancel"))
            .track_focus(&self.cancel)
            .on_click(cx.listener(|warning, _, window, cx| close_dialog(warning.dialog, window, cx)));
        v_flex()
            .pt_2()
            .gap_4()
            .child(div().font_medium().child(describe_place(&self.place)))
            .child(div().text_sm().child(visible(&self.loss.reason)))
            .child(
                v_flex()
                    .gap_1()
                    .text_sm()
                    .child(div().font_medium().text_color(cx.theme().danger).child(tr!("This will be lost:")))
                    .children(lost.into_iter().map(|line| div().child(line))),
            )
            .child(
                div()
                    .text_sm()
                    .child(tr!("Earlier changes to the same data may then stay as they are, too.")),
            )
            .children(self.render_ways_to_make_room(cx))
            .child(h_flex().gap_2().justify_end().children(self.render_backup(cx)).child(go_on).child(cancel))
    }
}

/// The space bar presses the focused button, but Enter is pressed too easily.
fn is_enter(event: &ClickEvent) -> bool {
    matches!(event, ClickEvent::Keyboard(KeyboardClickEvent { button: KeyboardButton::Enter, .. }))
}

/// After the update that is going on.
fn close_dialog(dialog: Option<DialogId>, window: &mut Window, cx: &mut App) {
    window.defer(cx, move |window, cx| {
        if let Some(dialog) = dialog {
            window.close_dialog_by_id(dialog, cx);
        }
    });
}

/// Such as "Shop, Production, database orders".
fn describe_place(place: &Place) -> String {
    let mut text =
        format!("{}, {}", visible(&place.connection.name), tr!(place.connection.environment_label()));
    if !place.database.is_empty() {
        text = tr!("%{place}, database %{database}", place = text, database = visible(&place.database));
    }
    text
}

type OnApproved = Box<dyn FnOnce(Approval, &mut Window, &mut App)>;

enum Wanted {
    Change {
        change: Change,
        server: Arc<Server>,
        on_approved: OnApproved,
    },
    /// It was confirmed, and the dialog is closing.
    Nothing,
}

struct ApprovalForm {
    place: Place,
    wanted: Wanted,
    class: Class,
    shown_text: SharedString,
    /// What gets destroyed, or the connection on which something foreign runs.
    destroyed_name: Entity<InputState>,
    cancel: FocusHandle,
    dialog: Option<DialogId>,
    error: Option<String>,
    _typing: Subscription,
}

fn open_dialog(place: Place, wanted: Wanted, window: &mut Window, cx: &mut App) {
    let title = match &wanted {
        Wanted::Change { change, server, .. } if change.class(server.engine()) == Class::Destroys => {
            tr!("Review what will be destroyed")
        }
        Wanted::Change { .. } => tr!("Review the change"),
        Wanted::Nothing => tr!("Review the change"),
    };
    let form = cx.new(|cx| ApprovalForm::new(place, wanted, window, cx));
    let cancel = form.read(cx).cancel.clone();
    let shown_form = form.clone();
    let dialog = window.open_dialog(cx, move |dialog, _, _| {
        dialog
            .title(title.clone())
            .w(px(640.))
            .overlay_closable(false)
            .child(shown_form.clone())
            // Enter lands here wherever the focus is, and it never confirms.
            .on_ok(|_, _, _| false)
    });
    form.update(cx, |form, _| form.dialog = Some(dialog));
    cancel.focus(window, cx);
}

impl ApprovalForm {
    fn new(place: Place, wanted: Wanted, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (class, shown_text) = match &wanted {
            Wanted::Change { change, server, .. } => {
                (change.class(server.engine()), shown_text(&change.statements).into())
            }
            Wanted::Nothing => (Class::Reads, SharedString::default()),
        };
        let destroyed_name = cx.new(|cx| InputState::new(window, cx));
        let redraw =
            |_: &mut Self, _: Entity<InputState>, _: &InputEvent, cx: &mut Context<Self>| cx.notify();
        let typing = cx.subscribe(&destroyed_name, redraw);
        Self {
            place,
            wanted,
            class,
            shown_text,
            destroyed_name,
            cancel: cx.focus_handle(),
            dialog: None,
            error: None,
            _typing: typing,
        }
    }

    /// What has to be typed before anything is destroyed.
    fn name_to_type(&self) -> Option<String> {
        match &self.wanted {
            Wanted::Change { change, server, .. } => change.name_to_type(server.engine(), &self.place),
            _ => None,
        }
    }

    fn is_complete(&self, cx: &App) -> bool {
        let typed = self.destroyed_name.read(cx).value();
        self.name_to_type().is_none_or(|name| typed.as_ref() == name)
    }

    fn confirm(&mut self, event: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        if is_enter(event) || !self.is_complete(cx) {
            return;
        }
        if let Wanted::Change { change, server, on_approved } =
            std::mem::replace(&mut self.wanted, Wanted::Nothing)
        {
            let typed = self.destroyed_name.read(cx).value();
            match Approval::give(Confirmed(()), change, self.place.clone(), server, &typed) {
                // After this update, because it may well open another dialog.
                Ok(approval) => window.defer(cx, move |window, cx| on_approved(approval, window, cx)),
                Err(error) => return self.fail(error, cx),
            }
        }
        self.close(window, cx);
    }

    fn fail(&mut self, error: anyhow::Error, cx: &mut Context<Self>) {
        self.error = Some(format!("{error:#}"));
        cx.notify();
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        close_dialog(self.dialog, window, cx);
    }

    /// A change that adds or replaces data and needs one step.
    fn is_light(&self) -> bool {
        let needs_one_step = matches!(&self.wanted, Wanted::Change { change, server, .. }
            if !change.needs_two_steps(server.engine(), &self.place));
        needs_one_step && self.class == Class::Changes && self.name_to_type().is_none()
    }

    fn describe_change(&self, change: &Change, cx: &App) -> Div {
        let muted = cx.theme().muted_foreground;
        // Little to read for a small edit, so that the long warnings keep their weight.
        let is_light = self.is_light();
        let class = match self.class {
            Class::Reads => tr!("This only reads."),
            Class::Changes => tr!("This adds or changes data."),
            Class::Destroys => tr!("This can destroy data, or Swale cannot tell what it does."),
        };
        let rows = match change.rows {
            Some(rows) => counted!(rows, "It hits %{count} row.", "It hits %{count} rows.", count = rows),
            None => tr!("Swale does not know how many rows it hits."),
        };
        let undo = match (change.undo, change.rows) {
            (Undo::RolledBack, Some(_)) => {
                tr!("If it fails or hits another number of rows, everything is undone.")
            }
            (Undo::RolledBack, None) => tr!("If it fails, everything is undone."),
            (Undo::Stays, _) => {
                tr!("There is no transaction here: what already ran stays, even if a later part fails.")
            }
        };
        let (outlook, notes) = match &change.outlook {
            Outlook::CanBeUndone { until, notes } => {
                const SECONDS_PER_DAY: u64 = 24 * 60 * 60;
                let left = until.duration_since(SystemTime::now()).unwrap_or_default();
                let days = left.as_secs().div_ceil(SECONDS_PER_DAY);
                let text = counted!(
                    days,
                    "Can be undone for %{count} day.",
                    "Can be undone for %{count} days.",
                    count = days
                );
                (text, notes.as_slice())
            }
            Outlook::CannotBeUndone(_) => (tr!("Cannot be undone."), [].as_slice()),
        };
        let more = change.more.map(|more| {
            counted!(
                more.statements,
                "%{count} more statement follows the ones shown here.",
                "%{count} more statements follow the ones shown here.",
                count = more.statements
            )
        });
        let author = match &change.author {
            Author::Person => None,
            Author::Assistant => Some(tr!("AI wrote this. Read it before you run it.")),
            Author::Client(name) => Some(tr!(
                "Proposed by %{client}, over MCP. Read it before you run it.",
                client = visible(name)
            )),
        };
        let class = (!is_light).then(|| {
            div()
                .font_medium()
                .when(self.class == Class::Destroys, |this| this.text_color(cx.theme().danger))
                .child(class)
        });
        let is_cut = self.shown_text.chars().count() > SHOWN_CHARS;
        let copied = change.statements.join("\n");
        let copy =
            is_cut.then(|| {
                Button::new("copy-change").outline().small().label(tr!("Copy the whole text")).on_click(
                    move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(copied.clone())),
                )
            });
        let statement = div()
            .id("reviewed-statement")
            .max_h(px(280.))
            .overflow_y_scroll()
            .p_3()
            .border_1()
            .border_color(cx.theme().border)
            .bg(crate::theme::well())
            .text_sm()
            .font_family(cx.theme().mono_font_family.clone())
            .child(sql(self.shown_text.clone(), cx));
        v_flex()
            .gap_3()
            .children(author.map(|author| div().text_sm().child(author)))
            .child(statement)
            .children(copy)
            .child(
                v_flex()
                    .gap_1()
                    .text_sm()
                    .children(class)
                    .children(more.map(|more| div().child(more)))
                    .child(div().text_color(muted).child(format!("{rows} {undo}")))
                    .child(div().when(!change.can_be_undone(), |this| this.font_medium()).child(outlook))
                    .children(notes.iter().map(|note| div().text_color(muted).child(visible(note)))),
            )
    }
}

impl Render for ApprovalForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let typed_name = |id: &'static str, label: String, state: &Entity<InputState>| {
            let input = Input::new(state).id(id).aria_label(label.clone());
            v_flex().gap_1().child(div().text_sm().child(label)).child(input)
        };
        let destroyed = self.name_to_type().map(|name| {
            typed_name(
                "destroyed-name",
                tr!("Type %{name} to confirm", name = visible(&name)),
                &self.destroyed_name,
            )
        });
        let described = match &self.wanted {
            Wanted::Change { change, .. } => self.describe_change(change, cx),
            Wanted::Nothing => div(),
        };
        let confirm_label = match self.class {
            Class::Destroys => tr!("Destroy"),
            _ => tr!("Run change"),
        };
        let confirm = Button::new("confirm-change")
            .map(|this| match self.class {
                Class::Destroys => this.danger(),
                _ if self.is_light() => this.primary(),
                _ => this.outline(),
            })
            .label(confirm_label)
            .disabled(!self.is_complete(cx))
            .on_click(cx.listener(Self::confirm));
        let cancel = Button::new("cancel-change")
            .map(|this| if self.is_light() { this.ghost() } else { this.primary() })
            .label(tr!("Cancel"))
            .track_focus(&self.cancel)
            .on_click(cx.listener(|form, _, window, cx| form.close(window, cx)));
        v_flex()
            .pt_2()
            .gap_4()
            .child(div().font_medium().child(describe_place(&self.place)))
            .child(described)
            .children(destroyed)
            .children(self.error.clone().map(|error| error_text("approval-error", error, cx)))
            .child(h_flex().gap_2().justify_end().child(confirm).child(cancel))
    }
}

/// The statements as they will be sent, except that characters nobody can see are spelled out.
fn shown_text(statements: &[String]) -> String {
    let whole = visible(&statements.join("\n"));
    let length = whole.chars().count();
    if length <= SHOWN_CHARS {
        return whole;
    }
    let start: String = whole.chars().take(SHOWN_CHARS).collect();
    let hidden = length - SHOWN_CHARS;
    format!("{start}\n\n-- {}", tr!("%{hidden} more characters are not shown here", hidden))
}

/// Spells out control characters and the ones that turn the direction of text or take no space. They could make a
/// statement look like another one.
pub fn visible(text: &str) -> String {
    let mut shown = String::with_capacity(text.len());
    for character in text.chars() {
        let is_hidden = matches!(character,
            '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}' | '\u{180b}'..='\u{180f}'
            | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{3164}'
            | '\u{fe00}'..='\u{fe0f}' | '\u{feff}' | '\u{ffa0}' | '\u{fff0}'..='\u{fffb}' | '\u{e0000}'..='\u{e0fff}')
            || (character.is_control() && !matches!(character, '\n' | '\t'));
        if is_hidden {
            _ = write!(shown, "\\u{{{:x}}}", u32::from(character));
        } else {
            shown.push(character);
        }
    }
    shown
}

/// What the mark of a connection means for the person.
pub fn how_changes_run(environment: Option<Environment>) -> String {
    match environment {
        Some(Environment::Development) => tr!("Queries run at once, also ones that change data."),
        Some(Environment::Staging) => tr!("Every change is shown before it runs."),
        Some(Environment::Production) => {
            tr!("You see every change before it runs. AI needs your yes for each step.")
        }
        None => tr!("Treated as production until you choose."),
    }
}

/// Shows in the title bar what kind of connection is open.
pub struct EnvironmentBadge {
    place: Place,
    /// Whether the login can write is known a moment after the connection.
    _looking: Task<()>,
}

impl EnvironmentBadge {
    pub fn new(place: Place, cx: &mut Context<Self>) -> Self {
        let looking = cx.spawn(async move |badge, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let is_known = badge.update(cx, |badge: &mut Self, cx| {
                    let is_known = !badge.place.is_protected() || badge.place.login_can_write();
                    if is_known {
                        cx.notify();
                    }
                    is_known
                });
                if is_known.unwrap_or(true) {
                    return;
                }
            }
        });
        Self { place, _looking: looking }
    }
}

impl Render for EnvironmentBadge {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_production = self.place.connection.environment == Some(Environment::Production);
        let color = if is_production { cx.theme().danger } else { cx.theme().muted_foreground };
        let label = div().text_color(color).child(tr!(self.place.connection.environment_label()));
        let button = Button::new("environment").ghost().xsmall().child(label);
        if self.place.is_protected() && self.place.login_can_write() {
            button.tooltip(tr!("This login can change data. One that can only read is safer."))
        } else if self.place.connection.environment == Some(Environment::Development)
            && !self.place.is_development()
        {
            button.tooltip(tr!(
                "This may be a tunnel to another computer, so every change is shown before it runs."
            ))
        } else {
            button.tooltip(how_changes_run(self.place.connection.environment))
        }
    }
}

#[cfg(test)]
mod tests {
    // Not everything, because gpui has a `test` of its own.
    use super::{SHOWN_CHARS, shown_text, visible};

    #[test]
    fn text_that_hides_something_is_spelled_out() {
        assert_eq!(visible("a\u{202e}b\u{200b}c\r\u{1b}[0m"), "a\\u{202e}b\\u{200b}c\\u{d}\\u{1b}[0m");
        assert_eq!(visible("select 'İğne'\n\tfrom t"), "select 'İğne'\n\tfrom t");
        let long = shown_text(&["x".repeat(SHOWN_CHARS + 7)]);
        assert!(long.ends_with("-- 7 more characters are not shown here"));
    }
}
