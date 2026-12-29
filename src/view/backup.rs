//! The dialogs that write connections to an encrypted file, and that take them over from one or from iCloud.

use std::path::{Path, PathBuf};

use gpui_kit::{
    component::{
        ActiveTheme as _, Disableable as _, StyledExt as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        form::{field, v_form},
        h_flex,
        input::{Input, InputState},
        notification::Notification,
        v_flex,
    },
    *,
};

use super::{approval::visible, parts::error_text};
use crate::{
    backup::{self, Effect, Entry},
    connections::Connection,
    runtime,
    secrets::Secret,
};

const FILE_NAME: &str = "Swale connections.age";

// Writing

pub struct ExportForm {
    connections: Vec<Connection>,
    passphrase: Entity<InputState>,
    repeated: Entity<InputState>,
    working: Option<Task<()>>,
    error: Option<String>,
}

pub fn open_export(connections: Vec<Connection>, window: &mut Window, cx: &mut App) {
    let form = cx.new(|cx| ExportForm {
        connections,
        passphrase: cx.new(|cx| InputState::new(window, cx).masked(true)),
        repeated: cx.new(|cx| InputState::new(window, cx).masked(true)),
        working: None,
        error: None,
    });
    let shown = form.clone();
    window.open_dialog(cx, move |dialog, _, _| {
        dialog.title(tr!("Export connections")).w(px(480.)).child(shown.clone()).on_ok(|_, _, _| false)
    });
    form.read(cx).passphrase.focus_handle(cx).focus(window, cx);
}

impl ExportForm {
    fn choose_place(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let passphrase = Secret::new(self.passphrase.read(cx).value().to_string());
        let repeated = Secret::new(self.repeated.read(cx).value().to_string());
        let is_short = passphrase.expose().chars().count() < backup::MIN_PASSPHRASE_CHARS;
        self.error = if is_short {
            Some(tr!("Use at least %{shortest} characters", shortest = backup::MIN_PASSPHRASE_CHARS))
        } else if passphrase.expose() != repeated.expose() {
            Some(tr!("The two passphrases are not the same"))
        } else {
            None
        };
        cx.notify();
        if self.error.is_some() || self.working.is_some() {
            return;
        }
        let home = std::env::home_dir().unwrap_or_default();
        let chosen = cx.prompt_for_new_path(&home.join("Documents"), Some(FILE_NAME));
        let connections = self.connections.clone();
        self.working = Some(cx.spawn_in(window, async move |form, cx| {
            let written = match chosen.await {
                Ok(Ok(Some(path))) => {
                    let writing = cx.update(|_, cx| {
                        runtime::spawn_blocking(cx, move || write(&path, &connections, &passphrase))
                    });
                    match writing {
                        Ok(writing) => Some(writing.await),
                        Err(_) => return,
                    }
                }
                Ok(Err(error)) => Some(Err(error)),
                Ok(Ok(None)) | Err(_) => None,
            };
            _ = form.update_in(cx, |form, window, cx| {
                form.working = None;
                match written {
                    Some(Ok(())) => {
                        window.close_dialog(cx);
                        window.push_notification(Notification::success(tr!("The backup was written")), cx);
                    }
                    Some(Err(error)) => form.error = Some(format!("{error:#}")),
                    None => {}
                }
                cx.notify();
            });
        }));
    }
}

/// Reads it again before it counts as written, because nobody looks at a backup until it is needed.
fn write(path: &Path, connections: &[Connection], passphrase: &Secret) -> anyhow::Result<()> {
    let entries = backup::collect(connections)?;
    backup::write_file(path, &backup::encrypt(&entries, passphrase)?)?;
    let read = backup::decrypt(&backup::read_file(path)?, passphrase)?;
    anyhow::ensure!(read.len() == entries.len(), said!("The file does not hold every connection"));
    Ok(())
}

impl Render for ExportForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let count = self.connections.len();
        let what = counted!(
            count,
            "%{count} connection with passwords, in one encrypted file. It opens only with this passphrase.",
            "%{count} connections with passwords, in one encrypted file. It opens only with this passphrase.",
            count
        );
        let warning =
            tr!("Swale does not keep the passphrase. If it is forgotten, nobody can open the file.");
        let passphrase = Input::new(&self.passphrase).id("backup-passphrase").aria_label(tr!("Passphrase"));
        let repeated =
            Input::new(&self.repeated).id("backup-passphrase-again").aria_label(tr!("Passphrase again"));
        let is_working = self.working.is_some();
        let export = Button::new("export-connections")
            .primary()
            .label(tr!("Choose a place…"))
            .loading(is_working)
            .disabled(is_working)
            .on_click(cx.listener(|form, _, window, cx| form.choose_place(window, cx)));
        v_flex()
            .pt_2()
            .gap_4()
            .child(div().text_sm().child(what))
            .child(
                v_form()
                    .child(field().label(tr!("Passphrase")).child(passphrase))
                    .child(field().label(tr!("Passphrase again")).child(repeated)),
            )
            .child(div().text_sm().font_medium().child(warning))
            .children(self.error.clone().map(|error| error_text("export-error", error, cx)))
            .child(h_flex().justify_end().child(export))
    }
}

// Taking over

/// The connections the person chose. Their secrets are in the keychain already. Whoever keeps the list has to add
/// each one, or put it in the place of the one with the same id.
pub struct TakenOver(pub Vec<Connection>);

struct Offered {
    entry: Entry,
    is_chosen: bool,
}

pub struct ImportForm {
    saved: Vec<Connection>,
    /// None when the entries do not come from a file.
    file: Option<Vec<u8>>,
    passphrase: Entity<InputState>,
    offered: Vec<Offered>,
    working: Option<Task<()>>,
    error: Option<String>,
}

impl EventEmitter<TakenOver> for ImportForm {}

/// Asks for the file first. `on_form` gets the dialog's content, to subscribe to it.
pub fn choose_import(
    saved: Vec<Connection>,
    window: &mut Window,
    cx: &mut App,
    on_form: impl FnOnce(Entity<ImportForm>, &mut Window, &mut App) + 'static,
) {
    let options = PathPromptOptions { files: true, directories: false, multiple: false, prompt: None };
    let chosen = cx.prompt_for_paths(options);
    window
        .spawn(cx, async move |cx| {
            let Ok(Ok(Some(paths))) = chosen.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            _ = cx.update(|window, cx| {
                let form = open_import(path, saved, window, cx);
                on_form(form, window, cx);
            });
        })
        .detach();
}

pub fn open_import(
    path: PathBuf,
    saved: Vec<Connection>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<ImportForm> {
    let (file, error) = match backup::read_file(&path) {
        Ok(file) => (file, None),
        Err(error) => (Vec::new(), Some(format!("{error:#}"))),
    };
    let form = show_import(tr!("Import connections"), saved, Some(file), window, cx);
    form.update(cx, |form, _| form.error = error);
    form.read(cx).passphrase.focus_handle(cx).focus(window, cx);
    form
}

/// For entries that are open already, such as those from iCloud Keychain.
#[cfg(target_os = "macos")]
pub fn open_entries(
    title: String,
    entries: Vec<Entry>,
    saved: Vec<Connection>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<ImportForm> {
    let form = show_import(title, saved, None, window, cx);
    form.update(cx, |form, _| form.offer(entries));
    form
}

fn show_import(
    title: String,
    saved: Vec<Connection>,
    file: Option<Vec<u8>>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<ImportForm> {
    let form = cx.new(|cx| ImportForm {
        saved,
        file,
        passphrase: cx.new(|cx| InputState::new(window, cx).masked(true)),
        offered: Vec::new(),
        working: None,
        error: None,
    });
    let shown = form.clone();
    window.open_dialog(cx, move |dialog, _, _| {
        dialog.title(title.clone()).w(px(520.)).child(shown.clone()).on_ok(|_, _, _| false)
    });
    form
}

impl ImportForm {
    /// What would replace something is not chosen until the person does it.
    fn offer(&mut self, entries: Vec<Entry>) {
        let offer = |entry: Entry| {
            let effect = backup::effect_of(&entry, &self.saved);
            Offered { entry, is_chosen: effect == Effect::Adds }
        };
        self.offered = entries.into_iter().map(offer).collect();
    }

    fn open_file(&mut self, cx: &mut Context<Self>) {
        let Some(file) = self.file.clone().filter(|_| self.working.is_none()) else { return };
        let passphrase = Secret::new(self.passphrase.read(cx).value().to_string());
        let opening = runtime::spawn_blocking(cx, move || backup::decrypt(&file, &passphrase));
        self.error = None;
        self.working = Some(cx.spawn(async move |form, cx| {
            let opened = opening.await;
            _ = form.update(cx, |form, cx| {
                form.working = None;
                match opened {
                    Ok(entries) if entries.is_empty() => form.error = Some(tr!("The backup is empty")),
                    Ok(entries) => form.offer(entries),
                    Err(error) => form.error = Some(format!("{error:#}")),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn take_over(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let chosen: Vec<Entry> = self
            .offered
            .iter()
            .filter(|offered| offered.is_chosen)
            .map(|offered| offered.entry.clone())
            .collect();
        if chosen.is_empty() || self.working.is_some() {
            return;
        }
        let taking = runtime::spawn_blocking(cx, move || backup::take_over(chosen));
        self.error = None;
        self.working = Some(cx.spawn_in(window, async move |form, cx| {
            let taken = taking.await;
            _ = form.update_in(cx, |form, window, cx| {
                form.working = None;
                match taken {
                    Ok(connections) => {
                        window.close_dialog(cx);
                        cx.emit(TakenOver(connections));
                    }
                    Err(error) => form.error = Some(format!("{error:#}")),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn render_offered(&self, index: usize, offered: &Offered, cx: &mut Context<Self>) -> Div {
        let connection = &offered.entry.connection;
        let host = crate::connection_url::parse(&connection.url).map(|pasted| pasted.url.summary());
        let detail =
            format!("{}, {}", tr!(connection.environment_label()), visible(&host.unwrap_or_default()));
        let replaced = self.saved.iter().find(|saved| saved.id == connection.id);
        let warning = replaced.map(|saved| {
            let text = tr!(
                "Replaces %{saved}, which is here already, and its password",
                saved = visible(&saved.name)
            );
            div().text_sm().text_color(cx.theme().danger).child(text)
        });
        let checkbox = Checkbox::new(("take-over", index))
            .label(visible(&connection.name))
            .checked(offered.is_chosen)
            .on_change(cx.listener(move |form, is_chosen: &bool, _, cx| {
                if let Some(offered) = form.offered.get_mut(index) {
                    offered.is_chosen = *is_chosen;
                }
                cx.notify();
            }));
        v_flex()
            .gap_1()
            .child(checkbox)
            .child(div().text_sm().text_color(cx.theme().muted_foreground).child(detail))
            .children(warning)
    }
}

impl Render for ImportForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_working = self.working.is_some();
        let error = self.error.clone().map(|error| error_text("import-error", error, cx));
        let content = v_flex().pt_2().gap_4();
        if self.offered.is_empty() {
            let passphrase =
                Input::new(&self.passphrase).id("import-passphrase").aria_label(tr!("Passphrase"));
            let open = Button::new("open-backup")
                .primary()
                .label(tr!("Open"))
                .loading(is_working)
                .disabled(is_working || self.file.is_none())
                .on_click(cx.listener(|form, _, _, cx| form.open_file(cx)));
            return content
                .child(v_form().child(field().label(tr!("Passphrase of the file")).child(passphrase)))
                .children(error)
                .child(h_flex().justify_end().child(open));
        }
        let rows: Vec<Div> = self
            .offered
            .iter()
            .enumerate()
            .map(|(index, offered)| self.render_offered(index, offered, cx))
            .collect();
        let take = Button::new("take-over-chosen")
            .primary()
            .label(tr!("Import"))
            .loading(is_working)
            .disabled(is_working || !self.offered.iter().any(|offered| offered.is_chosen))
            .on_click(cx.listener(|form, _, window, cx| form.take_over(window, cx)));
        content
            .child(
                v_flex().id("offered-connections").max_h(px(320.)).overflow_y_scroll().gap_3().children(rows),
            )
            .children(error)
            .child(h_flex().justify_end().child(take))
    }
}
