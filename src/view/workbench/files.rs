//! The query files beside the editor. Every query tab shows the same list.

use std::{path::Path, rc::Rc};

use anyhow::Result;
use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariant, ButtonVariants as _},
        h_flex,
        input::{Input, InputState},
        menu::{DropdownMenu as _, PopupMenuItem},
        notification::Notification,
        scroll::ScrollableElement as _,
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};

use super::dialog_button;
use crate::{
    theme,
    view::{parts::bar, settings},
    workbench::saved::SavedQueries,
};

pub enum FileEvent {
    /// An empty query. It becomes a file when the person saves it.
    New,
    Open(String),
    Renamed {
        from: String,
        to: String,
    },
}

pub struct QueryFiles {
    saved: SavedQueries,
    /// With their folders, and what is in a folder together.
    names: Vec<String>,
    error: Option<String>,
    /// Of the query in front. None when it is not saved.
    current: Option<String>,
    /// In the title of its tab.
    number: usize,
}

impl EventEmitter<FileEvent> for QueryFiles {}

impl QueryFiles {
    pub fn new(data_folder: &Path) -> Self {
        let saved = SavedQueries::in_data_folder(data_folder);
        let mut files = Self { saved, names: Vec::new(), error: None, current: None, number: 0 };
        files.read();
        files
    }

    fn read(&mut self) {
        match self.saved.list() {
            Ok(queries) => {
                (self.names, self.error) = (queries.into_iter().map(|query| query.name).collect(), None);
            }
            Err(error) => self.error = Some(format!("{error:#}")),
        }
    }

    /// Another program may have changed the folder too.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let before = (self.names.clone(), self.error.clone());
        self.read();
        if before != (self.names.clone(), self.error.clone()) {
            cx.notify();
        }
    }

    /// Called while the tab around it is drawn, so it needs no other frame.
    pub fn set_current(&mut self, name: Option<&str>, number: usize) {
        self.number = number;
        if self.current.as_deref() != name {
            self.current = name.map(str::to_owned);
        }
    }

    fn rename(&mut self, from: &str, to: &str, cx: &mut Context<Self>) -> Result<()> {
        if from != to {
            self.saved.rename(from, to)?;
            self.reload(cx);
            cx.emit(FileEvent::Renamed { from: from.to_owned(), to: to.to_owned() });
        }
        Ok(())
    }

    fn render_file(&self, index: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let name = self.names[index].clone();
        let (folder, title) = name.rsplit_once('/').unwrap_or(("", &name));
        let (is_in_folder, title) = (!folder.is_empty(), title.to_owned());
        let is_current = self.current.as_deref() == Some(&name);
        let theme = cx.theme();
        let (active, hovered) = (theme.list_active, theme.list_hover);
        let group = SharedString::from(format!("query-file-{index}"));
        let menu = Button::new(("query-file-menu", index))
            .ghost()
            .xsmall()
            .icon(IconName::Ellipsis)
            .tooltip(tr!("Rename or delete"))
            .dropdown_menu({
                let (files, name) = (cx.entity(), name.clone());
                move |menu, _, _| {
                    let (renamed, deleted) = ((files.clone(), name.clone()), (files.clone(), name.clone()));
                    menu.item(PopupMenuItem::new(tr!("Rename…")).on_click(move |_, window, cx| {
                        let (files, from) = renamed.clone();
                        ask_for_name(
                            tr!("Rename query"),
                            tr!("Rename"),
                            from.clone(),
                            window,
                            cx,
                            move |to, cx| files.update(cx, |files, cx| files.rename(&from, to, cx)),
                        );
                    }))
                    .item(PopupMenuItem::new(tr!("Delete…")).on_click(
                        move |_, window, cx| {
                            let (files, name) = deleted.clone();
                            confirm_deleting(name, files, window, cx);
                        },
                    ))
                }
            });
        h_flex()
            .id(("query-file", index))
            .test_support()
            .role(Role::Button)
            .aria_label(name.clone())
            .group(group.clone())
            .h_8()
            .flex_shrink_0()
            .pl(if is_in_folder { px(24.) } else { px(12.) })
            .pr_1()
            .gap_1()
            .text_sm()
            .cursor_pointer()
            .when(is_current, |this| this.bg(active))
            .hover(move |this| this.bg(if is_current { active } else { hovered }))
            .on_click(cx.listener(move |_, _, _, cx| cx.emit(FileEvent::Open(name.clone()))))
            .child(div().flex_1().min_w_0().truncate().child(title))
            .child(
                div()
                    // A click on it opens no file.
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .when(!is_current, |this| this.invisible().group_hover(group, |this| this.visible()))
                    .child(menu),
            )
    }
}

impl Render for QueryFiles {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut rows: Vec<AnyElement> = Vec::new();
        if self.current.is_none() {
            let unsaved = h_flex()
                .id("unsaved-query")
                .test_support()
                .h_8()
                .flex_shrink_0()
                .px_3()
                .gap_2()
                .text_sm()
                .bg(cx.theme().list_active)
                .child(
                    div().flex_1().min_w_0().truncate().child(tr!("Query %{number}", number = self.number)),
                )
                .child(div().text_xs().text_color(theme::faint()).child(tr!("Not saved")));
            rows.push(unsaved.into_any_element());
        }
        let mut last_folder = "";
        for (index, name) in self.names.iter().enumerate() {
            let folder = name.rsplit_once('/').map_or("", |(folder, _)| folder);
            if folder != last_folder && !folder.is_empty() {
                let heading = div().flex_shrink_0().px_3().pt_2().pb_1().text_xs().text_color(theme::faint());
                rows.push(heading.truncate().child(folder.to_owned()).into_any_element());
            }
            last_folder = folder;
            rows.push(self.render_file(index, cx).into_any_element());
        }
        let hint = match &self.error {
            Some(error) => Some(error.clone()),
            None if self.names.is_empty() => Some(tr!("Queries that you save are listed here.")),
            None => None,
        };
        let hint = hint.map(|hint| div().p_3().text_sm().text_color(cx.theme().muted_foreground).child(hint));
        let add = Button::new("new-query-file")
            .ghost()
            .small()
            .icon(IconName::Plus)
            .tooltip(tr!("New query"))
            .on_click(cx.listener(|_, _, _, cx| cx.emit(FileEvent::New)));
        let hide = Button::new("hide-query-files")
            .ghost()
            .small()
            .icon(IconName::Close)
            .tooltip(tr!("Hide"))
            .on_click(|_, window, cx| settings::change(|all| all.shows_query_files = false, window, cx));
        v_flex()
            .id("query-files")
            .test_support()
            .size_full()
            .child(bar(cx).child(div().flex_1().child(tr!("Query files"))).child(add).child(hide))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(v_flex().size_full().overflow_y_scrollbar().children(hint).children(rows)),
            )
    }
}

/// `keep` says why a name does not do, and the dialog stays open.
pub fn ask_for_name(
    title: String,
    button: String,
    name: String,
    window: &mut Window,
    cx: &mut App,
    keep: impl Fn(&str, &mut App) -> Result<()> + 'static,
) {
    let field = cx.new(|cx| InputState::new(window, cx).placeholder(tr!("Folder/Name")).default_value(name));
    let error = cx.new(|_| String::new());
    let needs_focus = std::cell::Cell::new(true);
    let keep = Rc::new(keep);
    window.open_dialog(cx, move |dialog, window, cx| {
        if needs_focus.replace(false) {
            field.focus_handle(cx).focus(window, cx);
        }
        let (keep, typed, shown_error) = (keep.clone(), field.clone(), error.clone());
        let error_line = Some(error.read(cx).clone()).filter(|error| !error.is_empty());
        let error_line = error_line.map(|error| div().text_sm().text_color(cx.theme().danger).child(error));
        let field = Input::new(&field).id("query-name").aria_label(tr!("Name"));
        dialog
            .title(title.clone())
            .w(px(420.))
            .child(v_flex().gap_2().child(field).children(error_line))
            .footer(dialog_button("save-query", button.clone()))
            .on_ok(move |_, _, cx| {
                let name = typed.read(cx).value().trim().to_owned();
                let Err(problem) = keep(&name, cx) else { return true };
                shown_error.update(cx, |error, cx| {
                    *error = format!("{problem:#}");
                    cx.notify();
                });
                false
            })
    });
}

pub fn confirm_deleting(name: String, files: Entity<QueryFiles>, window: &mut Window, cx: &mut App) {
    window.open_alert_dialog(cx, move |alert, _, _| {
        let (deleted, files) = (name.clone(), files.clone());
        alert
            .title(tr!("Delete %{name}?", name))
            .description(tr!("The file is deleted too."))
            .show_cancel(true)
            .ok_text(tr!("Delete"))
            .ok_variant(ButtonVariant::Danger)
            .on_ok(move |_, window, cx| {
                files.update(cx, |files, cx| {
                    if let Err(error) = files.saved.delete(&deleted) {
                        window.push_notification(Notification::error(format!("{error:#}")), cx);
                    }
                    files.reload(cx);
                });
                true
            })
    });
}
