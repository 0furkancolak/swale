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
    guard::{Approval, Author, Change, Class, Place, Undo, login},
    runtime,
    undo::{Loss, Outlook},
};

/// More than this is not drawn at once. The dialog says so.
const SHOWN_CHARS: usize = 20_000;

/// Proof that a person pressed the button of this dialog. Only this file can make one, so keep the field private.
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

/// Shows the change. `on_approved` runs only if the person confirms it, once.
pub fn ask(
    change: Change,
    server: &Arc<Server>,
    window: &mut Window,
    cx: &mut App,
    on_approved: impl FnOnce(Approval, &mut Window, &mut App) + 'static,
) {
    let Some(place) = place_of(server, cx) else {
        let error = "Nothing was sent, because Swale does not know which connection this belongs to";
        return window.push_notification(Notification::error(error), cx);
    };
    let is_from_elsewhere = matches!(change.author, Author::Client(_));
    let length: usize = change.statements.iter().map(String::len).sum();
    if is_from_elsewhere && length > SHOWN_CHARS {
        let error = "This proposal is too long to be read whole, so it cannot be run";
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
            .title("This cannot be undone")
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
            Button::new("back-up-first").outline().label("Save a backup first").on_click(
                cx.listener(|warning, _, window, cx| warning.leave(Box::new(OpenBackup), window, cx)),
            )
        })
    }

    /// Only when more room would make an undo possible.
    fn render_ways_to_make_room(&self, cx: &mut Context<Self>) -> Option<Div> {
        if !self.loss.needs_room {
            return None;
        }
        let older = Button::new("delete-older-records").outline().small().label("Delete older records");
        let older = older.on_click(cx.listener(|warning, _, window, cx| {
            warning.leave(Box::new(OpenChanges), window, cx);
        }));
        let more = Button::new("allow-more-space").outline().small().label("Allow more space");
        let more = more.on_click(cx.listener(|warning, _, window, cx| {
            warning.leave(Box::new(OpenDataSettings), window, cx);
        }));
        let text = "With more room it could be undone. This change then has to be asked for again.";
        Some(v_flex().gap_2().text_sm().child(text).child(h_flex().gap_2().child(older).child(more)))
    }
}

impl Render for LossWarning {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut lost: Vec<String> = self.loss.lost.iter().map(|line| visible(line)).collect();
        if lost.is_empty() {
            lost.push(match self.rows {
                Some(1) => "What is in 1 row now".to_owned(),
                Some(rows) => format!("What is in {rows} rows now"),
                None => "Swale does not know how much".to_owned(),
            });
        }
        let go_on = Button::new("accept-loss").outline().label("Continue").on_click(cx.listener(Self::go_on));
        let cancel = Button::new("cancel-loss")
            .primary()
            .label("Cancel")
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
                    .child(div().font_medium().text_color(cx.theme().danger).child("This will be lost:"))
                    .children(lost.into_iter().map(|line| div().child(line))),
            )
            .child(div().text_sm().child("Earlier changes to the same data may then stay as they are, too."))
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
    let mut text = format!("{}, {}", visible(&place.connection.name), place.connection.environment_label());
    if !place.database.is_empty() {
        _ = write!(text, ", database {}", visible(&place.database));
    }
    text
}

/// Shows what unlocking means. The connection can then be written to for a while, with a review each time.
pub fn ask_to_unlock(place: Place, window: &mut Window, cx: &mut App) {
    open_dialog(place, Wanted::Unlock, window, cx);
}

type OnApproved = Box<dyn FnOnce(Approval, &mut Window, &mut App)>;

enum Wanted {
    Change {
        change: Change,
        server: Arc<Server>,
        on_approved: OnApproved,
    },
    Unlock,
    /// It was confirmed, and the dialog is closing.
    Nothing,
}

struct ApprovalForm {
    place: Place,
    wanted: Wanted,
    class: Class,
    shown_text: SharedString,
    /// The name of the connection, asked for while it is locked.
    connection_name: Entity<InputState>,
    /// What gets destroyed.
    destroyed_name: Entity<InputState>,
    cancel: FocusHandle,
    dialog: Option<DialogId>,
    error: Option<String>,
    _typing: [Subscription; 2],
}

fn open_dialog(place: Place, wanted: Wanted, window: &mut Window, cx: &mut App) {
    let title = match &wanted {
        Wanted::Change { change, server, .. } if change.class(server.engine()) == Class::Destroys => {
            "Review what will be destroyed"
        }
        Wanted::Change { .. } => "Review the change",
        Wanted::Unlock | Wanted::Nothing => "Unlock writing",
    };
    let form = cx.new(|cx| ApprovalForm::new(place, wanted, window, cx));
    let cancel = form.read(cx).cancel.clone();
    let shown_form = form.clone();
    let dialog = window.open_dialog(cx, move |dialog, _, _| {
        dialog
            .title(title)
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
            Wanted::Unlock | Wanted::Nothing => (Class::Reads, SharedString::default()),
        };
        let connection_name = cx.new(|cx| InputState::new(window, cx));
        let destroyed_name = cx.new(|cx| InputState::new(window, cx));
        let redraw =
            |_: &mut Self, _: Entity<InputState>, _: &InputEvent, cx: &mut Context<Self>| cx.notify();
        let typing = [cx.subscribe(&connection_name, redraw), cx.subscribe(&destroyed_name, redraw)];
        Self {
            place,
            wanted,
            class,
            shown_text,
            connection_name,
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
        let is_unlocked = self.place.may_write()
            || self.connection_name.read(cx).value().as_ref() == self.place.connection.name;
        let typed = self.destroyed_name.read(cx).value();
        is_unlocked && self.name_to_type().is_none_or(|name| typed.as_ref() == name)
    }

    fn confirm(&mut self, event: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        if is_enter(event) || !self.is_complete(cx) {
            return;
        }
        if !self.place.may_write()
            && let Err(error) = self.place.unlock(Confirmed(()), &self.connection_name.read(cx).value())
        {
            return self.fail(error, cx);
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

    /// A change that adds or replaces data and needs one step, on a connection that is not locked.
    fn is_light(&self) -> bool {
        let needs_one_step = matches!(&self.wanted, Wanted::Change { change, server, .. }
            if !change.needs_two_steps(server.engine(), &self.place));
        needs_one_step && self.class == Class::Changes && self.place.may_write()
    }

    fn describe_change(&self, change: &Change, cx: &App) -> Div {
        let muted = cx.theme().muted_foreground;
        // Little to read for a small edit, so that the long warnings keep their weight.
        let is_light = self.is_light();
        let class = match self.class {
            Class::Reads => "This only reads.",
            Class::Changes => "This adds or changes data.",
            Class::Destroys => "This can destroy data, or Swale cannot tell what it does.",
        };
        let rows = match change.rows {
            Some(1) => "It hits 1 row.".to_owned(),
            Some(rows) => format!("It hits {rows} rows."),
            None => "Swale does not know how many rows it hits.".to_owned(),
        };
        let undo = match (change.undo, change.rows) {
            (Undo::RolledBack, Some(_)) => {
                "If it fails or hits another number of rows, everything is undone."
            }
            (Undo::RolledBack, None) => "If it fails, everything is undone.",
            (Undo::Stays, _) => {
                "There is no transaction here: what already ran stays, even if a later part fails."
            }
        };
        let (outlook, notes) = match &change.outlook {
            Outlook::CanBeUndone { until, notes } => {
                const SECONDS_PER_DAY: u64 = 24 * 60 * 60;
                let left = until.duration_since(SystemTime::now()).unwrap_or_default();
                let days = left.as_secs().div_ceil(SECONDS_PER_DAY);
                (format!("Can be undone for {days} days."), notes.as_slice())
            }
            Outlook::CannotBeUndone(_) => ("Cannot be undone.".to_owned(), [].as_slice()),
        };
        let more = change
            .more
            .map(|more| format!("{} more statements follow the ones shown here.", more.statements));
        let author = match &change.author {
            Author::Person => None,
            Author::Assistant => Some("Claude wrote this. Read it before you run it.".to_owned()),
            Author::Client(name) => {
                Some(format!("Proposed by {}, over MCP. Read it before you run it.", visible(name)))
            }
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
                Button::new("copy-change").outline().small().label("Copy the whole text").on_click(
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
        let name = &self.place.connection.name;
        let typed_name = |id: &'static str, label: String, state: &Entity<InputState>| {
            let input = Input::new(state).id(id).aria_label(label.clone());
            v_flex().gap_1().child(div().text_sm().child(label)).child(input)
        };
        let unlock = (!self.place.may_write()).then(|| {
            let label = format!("Type {} to unlock writing for 15 minutes", visible(name));
            typed_name("connection-name", label, &self.connection_name)
        });
        let destroyed = self.name_to_type().map(|name| {
            typed_name("destroyed-name", format!("Type {} to confirm", visible(&name)), &self.destroyed_name)
        });
        let described = match &self.wanted {
            Wanted::Change { change, .. } => self.describe_change(change, cx),
            Wanted::Unlock | Wanted::Nothing => div().text_sm().child(
                "Every change is still shown before it runs. Closing the window locks the connection again.",
            ),
        };
        let confirm_label = match (&self.wanted, self.class) {
            (Wanted::Unlock | Wanted::Nothing, _) => "Unlock",
            (_, Class::Destroys) => "Destroy",
            _ => "Run change",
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
            .label("Cancel")
            .track_focus(&self.cancel)
            .on_click(cx.listener(|form, _, window, cx| form.close(window, cx)));
        v_flex()
            .pt_2()
            .gap_4()
            .child(div().font_medium().child(describe_place(&self.place)))
            .child(described)
            .children(unlock)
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
    format!("{start}\n\n-- {} more characters are not shown here", length - SHOWN_CHARS)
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

/// Shows in the title bar what kind of connection is open, and how long writing stays unlocked. A click locks or
/// unlocks it.
pub struct EnvironmentBadge {
    place: Place,
    _ticking: Task<()>,
}

impl EnvironmentBadge {
    pub fn new(place: Place, cx: &mut Context<Self>) -> Self {
        let ticking = cx.spawn(async move |badge, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let ticked = badge.update(cx, |badge: &mut Self, cx| {
                    if badge.place.is_protected() {
                        cx.notify();
                    }
                });
                if ticked.is_err() {
                    return;
                }
            }
        });
        Self { place, _ticking: ticking }
    }
}

impl Render for EnvironmentBadge {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let label = self.place.connection.environment_label();
        let left = self.place.unlocked_for();
        let state = match left {
            Some(left) => format!("{label}, writing for {}:{:02}", left.as_secs() / 60, left.as_secs() % 60),
            None if self.place.is_protected() && self.place.login_can_write() => {
                format!("{label}, read only in Swale")
            }
            None if self.place.is_protected() => format!("{label}, read only"),
            None => label.to_owned(),
        };
        let is_production = self.place.connection.environment == Some(Environment::Production);
        let place = self.place.clone();
        let button = Button::new("environment").ghost().xsmall().child(
            div()
                .when(is_production || left.is_some(), |this| this.text_color(cx.theme().danger))
                .when(!is_production && left.is_none(), |this| this.text_color(cx.theme().muted_foreground))
                .child(state),
        );
        match (self.place.is_protected(), left) {
            (false, _) => button,
            (true, Some(_)) => button.tooltip("Lock it now").on_click(cx.listener(|badge, _, _, cx| {
                badge.place.lock();
                cx.notify();
            })),
            (true, None) => button
                .tooltip(if self.place.login_can_write() {
                    "This login can change data. One that can only read is safer. Click to unlock writing for 15 minutes"
                } else {
                    "Unlock writing for 15 minutes"
                })
                .on_click(move |_, window, cx| ask_to_unlock(place.clone(), window, cx)),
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
