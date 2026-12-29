//! Which connections have a copy in iCloud Keychain. Nothing goes there until the person switches it on here.

use gpui_kit::{
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputEvent, InputState},
        switch::Switch,
        v_flex,
    },
    *,
};

use super::{
    approval::visible,
    backup::{ImportForm, open_entries},
    parts::error_text,
    practice::{Answer, ask},
};
use crate::{
    backup::Entry,
    cloud,
    connections::{Connection, Environment},
    runtime,
};

/// The person switched it for one connection. Whoever keeps the list has to save it, and call
/// `cloud::copy_connection` whenever the details of a connection that is in iCloud change.
pub struct ICloudChanged {
    pub connection_id: String,
    pub is_in_icloud: bool,
}

/// The dialog that takes copies over is open. Subscribe to it as to every import.
pub struct Importing(pub Entity<ImportForm>);

pub struct ICloudView {
    connections: Vec<Connection>,
    copies: Vec<Entry>,
    /// Why this copy of Swale cannot use iCloud Keychain.
    unavailable: Option<String>,
    working: Option<Task<()>>,
    error: Option<String>,
}

impl EventEmitter<ICloudChanged> for ICloudView {}
impl EventEmitter<Importing> for ICloudView {}

/// What is done in iCloud, one after the other, without the window waiting.
#[derive(Clone)]
enum Step {
    Copy(Connection),
    /// The id. Deleted on every device.
    Delete(String),
}

impl Step {
    fn run(&self) -> anyhow::Result<()> {
        match self {
            Self::Copy(connection) => cloud::copy_connection(connection),
            Self::Delete(connection_id) => cloud::delete(connection_id),
        }
    }
}

pub fn open_icloud(connections: Vec<Connection>, window: &mut Window, cx: &mut App) -> Entity<ICloudView> {
    let view = cx.new(|cx| {
        let unavailable = cloud::check_available().err().map(|error| format!("{error:#}"));
        let mut view =
            ICloudView { connections, copies: Vec::new(), unavailable, working: None, error: None };
        view.run(Vec::new(), cx);
        view
    });
    let shown = view.clone();
    window.open_dialog(cx, move |dialog, _, _| {
        dialog.title(tr!("iCloud Keychain")).w(px(560.)).child(shown.clone()).on_ok(|_, _, _| false)
    });
    view
}

/// The person is asked by name. What nobody marked counts as production, as everywhere.
fn is_asked_by_name(connection: &Connection) -> bool {
    !matches!(connection.environment, Some(Environment::Staging | Environment::Development))
}

impl ICloudView {
    /// Stops at the first step that fails, and then reads what is in iCloud.
    fn run(&mut self, steps: Vec<Step>, cx: &mut Context<Self>) {
        if self.unavailable.is_some() || self.working.is_some() {
            return;
        }
        let running = runtime::spawn_blocking(cx, move || {
            let mut copied = Vec::new();
            let mut failed = None;
            for step in steps {
                if let Err(error) = step.run() {
                    failed = Some(error);
                    break;
                }
                if let Step::Copy(connection) = step {
                    copied.push(connection.id);
                }
            }
            let copies = cloud::list();
            Ok((copied, failed, copies))
        });
        self.error = None;
        self.working = Some(cx.spawn(async move |view, cx| {
            let ran = running.await;
            _ = view.update(cx, |view, cx| {
                view.working = None;
                match ran {
                    Ok((copied, failed, copies)) => {
                        copied.into_iter().for_each(|id| view.mark(id, true, cx));
                        let copies = copies.map(|copies| view.copies = copies);
                        view.error = failed.or(copies.err()).map(|error| format!("{error:#}"));
                    }
                    Err(error) => view.error = Some(format!("{error:#}")),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn mark(&mut self, connection_id: String, is_in_icloud: bool, cx: &mut Context<Self>) {
        if let Some(connection) = self.connections.iter_mut().find(|own| own.id == connection_id) {
            connection.is_in_icloud = is_in_icloud;
        }
        cx.emit(ICloudChanged { connection_id, is_in_icloud });
        cx.notify();
    }

    /// Every connection except files, and except production, which is asked about one by one.
    fn turn_on(&mut self, cx: &mut Context<Self>) {
        let connections = self.connections.iter();
        let harmless = connections.filter(|own| !cloud::connection_is_file(own) && !is_asked_by_name(own));
        let steps = harmless.cloned().map(Step::Copy).collect();
        self.run(steps, cx);
    }

    /// Asks whether the copies stay. `turned_off` leaves this Mac's list of copies either way.
    fn ask_to_turn_off(&mut self, turned_off: Vec<Connection>, window: &mut Window, cx: &mut Context<Self>) {
        let answer = |id, label, deletes: bool| {
            let (view, turned_off) = (cx.entity().downgrade(), turned_off.clone());
            Answer::new(id, label, move |_, cx| {
                _ = view.update(cx, |view, cx| {
                    let ids: Vec<String> = turned_off.iter().map(|own| own.id.clone()).collect();
                    ids.iter().for_each(|id| view.mark(id.clone(), false, cx));
                    if deletes {
                        view.run(ids.into_iter().map(Step::Delete).collect(), cx);
                    }
                });
            })
        };
        let keep = answer("keep-copies", tr!("Keep the copies"), false);
        let delete = answer("delete-copies", tr!("Delete on every device"), true).loses_data();
        let title = match turned_off.as_slice() {
            [connection] => {
                tr!("Take %{connection} out of iCloud Keychain?", connection = visible(&connection.name))
            }
            _ => tr!("Take every connection out of iCloud Keychain?"),
        };
        let description =
            tr!("It stays on this Mac. Copies that are kept are no longer updated from here. Deleting them \
                           deletes them on every device with the same Apple account.");
        ask(title, description, vec![keep, delete], window, cx);
    }

    fn ask_to_delete_copy(&mut self, copy: &Connection, window: &mut Window, cx: &mut Context<Self>) {
        let (view, id) = (cx.entity().downgrade(), copy.id.clone());
        let delete = Answer::new("delete-copies", tr!("Delete on every device"), move |_, cx| {
            _ = view.update(cx, |view, cx| view.run(vec![Step::Delete(id.clone())], cx));
        });
        let title = tr!("Delete the copy of %{copy}?", copy = visible(&copy.name));
        let description = tr!(
            "It is deleted from iCloud Keychain on every device with the same Apple account. A connection on this Mac \
             stays."
        );
        ask(title, description, vec![delete.loses_data()], window, cx);
    }

    fn switch(&mut self, connection: Connection, is_on: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !is_on {
            self.ask_to_turn_off(vec![connection], window, cx);
        } else if is_asked_by_name(&connection) {
            ask_by_name(connection, window, cx);
        } else {
            self.run(vec![Step::Copy(connection)], cx);
        }
    }

    fn in_icloud(&self) -> Vec<Connection> {
        self.connections.iter().filter(|own| own.is_in_icloud).cloned().collect()
    }

    /// Copies from another device.
    fn elsewhere(&self) -> Vec<Entry> {
        let is_here = |copy: &Entry| self.connections.iter().any(|own| own.id == copy.connection.id);
        self.copies.iter().filter(|copy| !is_here(copy)).cloned().collect()
    }

    fn take_over(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (entries, saved) = (self.elsewhere(), self.connections.clone());
        window.close_dialog(cx);
        let form = open_entries(tr!("Add from iCloud Keychain"), entries, saved, window, cx);
        cx.emit(Importing(form));
    }

    // Rendering

    fn render_connection(&self, index: usize, connection: &Connection, cx: &mut Context<Self>) -> Div {
        let switched = connection.clone();
        let switch = Switch::new(("in-icloud", index))
            .label(visible(&connection.name))
            .checked(connection.is_in_icloud)
            .disabled(self.working.is_some())
            .on_change(cx.listener(move |view, is_on: &bool, window, cx| {
                view.switch(switched.clone(), *is_on, window, cx);
            }));
        let has_old_copy =
            !connection.is_in_icloud && self.copies.iter().any(|copy| copy.connection.id == connection.id);
        let copy = has_old_copy.then(|| self.render_delete(("delete-old-copy", index), connection, cx));
        h_flex()
            .justify_between()
            .child(switch)
            .child(h_flex().gap_2().child(muted(tr!(connection.environment_label()), cx)).children(copy))
    }

    fn render_delete(&self, id: impl Into<ElementId>, copy: &Connection, cx: &mut Context<Self>) -> Button {
        let copy = copy.clone();
        Button::new(id)
            .ghost()
            .small()
            .label(tr!("Delete the copy"))
            .disabled(self.working.is_some())
            .on_click(cx.listener(move |view, _, window, cx| view.ask_to_delete_copy(&copy, window, cx)))
    }
}

fn muted(text: impl Into<SharedString>, cx: &App) -> Div {
    div().text_sm().text_color(cx.theme().muted_foreground).child(text.into())
}

impl Render for ICloudView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = v_flex().pt_2().gap_4();
        if let Some(reason) = &self.unavailable {
            return content.child(div().id("icloud-unavailable").text_sm().child(format!("{reason}.")));
        }
        let is_on = self.connections.iter().any(|own| own.is_in_icloud);
        let switch = Switch::new("keep-in-icloud")
            .label(tr!("Keep connections in iCloud Keychain"))
            .checked(is_on)
            .disabled(self.working.is_some())
            .on_change(cx.listener(|view, is_on: &bool, window, cx| {
                if *is_on {
                    view.turn_on(cx);
                } else {
                    let turned_off = view.in_icloud();
                    view.ask_to_turn_off(turned_off, window, cx);
                }
            }));
        let explanation = tr!(
            "Names, addresses and passwords go to every device with your Apple account that has iCloud \
                           Keychain on. Production is added one by one. New connections are not added by themselves."
        );
        let connections = self.connections.clone();
        let rows: Vec<Div> = connections
            .iter()
            .enumerate()
            .filter(|(_, connection)| !cloud::connection_is_file(connection))
            .map(|(index, connection)| self.render_connection(index, connection, cx))
            .collect();
        let elsewhere = self.elsewhere();
        let found: Vec<Div> = elsewhere
            .iter()
            .enumerate()
            .map(|(index, copy)| {
                h_flex()
                    .justify_between()
                    .child(div().text_sm().child(visible(&copy.connection.name)))
                    .child(self.render_delete(("delete-copy", index), &copy.connection, cx))
            })
            .collect();
        let found = (!found.is_empty()).then(|| {
            let add = Button::new("add-from-icloud")
                .outline()
                .small()
                .label(tr!("Add to this Mac…"))
                .disabled(self.working.is_some())
                .on_click(cx.listener(|view, _, window, cx| view.take_over(window, cx)));
            v_flex()
                .gap_2()
                .child(h_flex().justify_between().child(tr!("In iCloud, not on this Mac")).child(add))
                .children(found)
        });
        content
            .child(switch)
            .child(muted(explanation, cx))
            .child(
                v_flex().id("icloud-connections").max_h(px(320.)).overflow_y_scroll().gap_2().children(rows),
            )
            .children(found)
            .children(self.error.clone().map(|error| error_text("icloud-error", error, cx)))
    }
}

// Production goes only after its name was typed

struct NameQuestion {
    connection: Connection,
    typed: Entity<InputState>,
    view: WeakEntity<ICloudView>,
    _typing: Subscription,
}

fn ask_by_name(connection: Connection, window: &mut Window, cx: &mut Context<ICloudView>) {
    let view = cx.entity().downgrade();
    let typed = cx.new(|cx| InputState::new(window, cx));
    let question = cx.new(|cx| NameQuestion {
        connection,
        typed: typed.clone(),
        view,
        _typing: cx.subscribe(&typed, |_, _, _: &InputEvent, cx| cx.notify()),
    });
    window.open_dialog(cx, move |dialog, _, _| {
        dialog
            .title(tr!("Send a production password to iCloud?"))
            .w(px(480.))
            .child(question.clone())
            .on_ok(|_, _, _| false)
    });
    typed.focus_handle(cx).focus(window, cx);
}

impl NameQuestion {
    fn is_typed(&self, cx: &App) -> bool {
        self.typed.read(cx).value().trim() == self.connection.name.trim()
    }

    fn agree(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_typed(cx) {
            return;
        }
        window.close_dialog(cx);
        let connection = self.connection.clone();
        _ = self.view.update(cx, |view, cx| view.run(vec![Step::Copy(connection)], cx));
    }
}

impl Render for NameQuestion {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let name = visible(&self.connection.name);
        let text = tr!("Everyone who can use a device with your Apple account may then reach %{name}.", name);
        let input = Input::new(&self.typed).id("icloud-name").aria_label(tr!("Name of the connection"));
        let agree = Button::new("send-to-icloud")
            .danger()
            .label(tr!("Send to iCloud"))
            .disabled(!self.is_typed(cx))
            .on_click(cx.listener(|question, _, window, cx| question.agree(window, cx)));
        v_flex()
            .pt_2()
            .gap_4()
            .child(div().text_sm().child(text))
            .child(
                v_flex()
                    .gap_1()
                    .child(div().text_sm().child(tr!("Type %{name} to confirm", name)))
                    .child(input),
            )
            .child(h_flex().justify_end().child(agree))
    }
}
