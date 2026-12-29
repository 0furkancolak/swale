//! The settings, in one window with its pages at the left. The list of shortcuts is one of them.

use gpui_kit::{
    component::{
        ActiveTheme as _, Selectable as _, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        kbd::Kbd,
        menu::{DropdownMenu as _, PopupMenuItem},
        notification::Notification,
        scroll::ScrollableElement as _,
        switch::Switch,
        v_flex,
    },
    *,
};

use super::{
    claude_reach::ClaudeReach,
    menus::SHORTCUTS,
    update_bar::{ChangeUpdateChecks, LOOK_LABEL, LookForUpdate},
};
use crate::{
    assistant::Model,
    language,
    settings::{self, Appearance, Density, Settings},
    update::choice::{self, Checks},
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    General,
    Appearance,
    Editor,
    Data,
    Assistant,
    Shortcuts,
}

impl Page {
    const ALL: [Self; 6] =
        [Self::General, Self::Appearance, Self::Editor, Self::Data, Self::Assistant, Self::Shortcuts];

    fn label(self) -> String {
        match self {
            Self::General => tr!("General"),
            Self::Appearance => tr!("Appearance"),
            Self::Editor => tr!("Editor"),
            Self::Data => tr!("Data"),
            Self::Assistant => tr!("Assistant"),
            Self::Shortcuts => tr!("Shortcuts"),
        }
    }
}

struct SettingsView {
    page: Page,
    /// Made when its page is opened, because looking whether Claude answers starts a program.
    claude_reach: Option<Entity<ClaudeReach>>,
}

pub fn open_settings(window: &mut Window, cx: &mut App) {
    open_page(Page::General, window, cx);
}

pub fn open_data_settings(window: &mut Window, cx: &mut App) {
    open_page(Page::Data, window, cx);
}

pub fn open_shortcuts(window: &mut Window, cx: &mut App) {
    open_page(Page::Shortcuts, window, cx);
}

fn open_page(page: Page, window: &mut Window, cx: &mut App) {
    let view = cx.new(|_| SettingsView { page, claude_reach: None });
    window.open_dialog(cx, move |dialog, _, _| dialog.title(tr!("Settings")).w(px(720.)).child(view.clone()));
}

impl SettingsView {
    fn claude_reach(&mut self, cx: &mut Context<Self>) -> Entity<ClaudeReach> {
        self.claude_reach.get_or_insert_with(|| cx.new(ClaudeReach::new)).clone()
    }
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let names = Page::ALL.map(|page| {
            Button::new(page.label())
                .ghost()
                .small()
                .w_full()
                .accessibility_label(page.label())
                // A label of the button would stand in its middle.
                .child(div().w_full().child(page.label()))
                .selected(page == self.page)
                .on_click(cx.listener(move |view, _, _, cx| {
                    view.page = page;
                    cx.notify();
                }))
        });
        let settings = cx.global::<Settings>().clone();
        let page = v_flex().flex_1().min_w_0().h_full().overflow_y_scrollbar().id(self.page.label());
        let page = match self.page {
            Page::General => page
                .child(row(tr!("Language"), language_menu(&settings), cx))
                .child(row(tr!("Continue where I left off"), session_switch(&settings), cx))
                .child(row(tr!("Look for updates every day"), update_switch(), cx))
                .child(row(tr!("Updates"), update_button(), cx)),
            Page::Appearance => page
                .child(row(tr!("Colours"), appearance_menu(&settings), cx))
                .child(row(tr!("Font size"), font_size_menu(&settings), cx))
                .child(row(tr!("Table rows"), density_menu(&settings), cx)),
            Page::Editor => page
                .child(row(tr!("Suggest names while typing"), suggestions_switch(&settings), cx))
                .child(row(tr!("Wrap long lines"), wrap_switch(&settings), cx))
                .child(row(tr!("Tab width"), tab_menu(&settings), cx)),
            Page::Data => page
                .child(row(tr!("Rows loaded at a time"), page_menu(&settings), cx))
                .child(row(tr!("Stop a query after"), time_menu(&settings), cx))
                .child(row(tr!("Keep a history of queries"), history_switch(&settings), cx))
                .child(row(tr!("Space to undo changes"), undo_menu(&settings), cx))
                .child(div().py_2().text_xs().text_color(cx.theme().muted_foreground).child(tr!(
                    "Kept for 7 days, encrypted. Swale has to run for older records to be deleted."
                ))),
            Page::Assistant => {
                page.child(self.claude_reach(cx)).child(row(tr!("Model"), model_menu(), cx)).child(
                    div().py_3().text_sm().text_color(cx.theme().muted_foreground).child(tr!(
                        "It sees table and column names, the query and its error. Beside a query it can ask you for rows."
                    )),
                )
            }
            Page::Shortcuts => page.child(shortcuts(window, cx)),
        };
        h_flex()
            .h(px(400.))
            .items_start()
            .gap_6()
            .child(v_flex().w(px(150.)).flex_shrink_0().gap_1().children(names))
            .child(page)
    }
}

fn row(name: String, field: impl IntoElement, cx: &App) -> impl IntoElement {
    h_flex()
        .h_11()
        .justify_between()
        .border_b_1()
        .border_color(cx.theme().border)
        .text_sm()
        .child(name)
        .child(field)
}

/// Shows the change at once and writes it down.
pub fn change(change: impl FnOnce(&mut Settings), window: &mut Window, cx: &mut App) {
    let mut settings = cx.global::<Settings>().clone();
    change(&mut settings);
    let saved = settings::save(&settings);
    settings::apply(settings, cx);
    if let Err(error) = saved {
        window.push_notification(Notification::error(format!("{error:#}")), cx);
    }
}

fn choice_menu<T: Clone + PartialEq + 'static>(
    id: &'static str,
    choices: Vec<(T, String)>,
    chosen: T,
    choose: fn(&mut Settings, T),
) -> impl IntoElement {
    let label = choices.iter().find(|(value, _)| *value == chosen).map(|(_, label)| label.clone());
    // A value written into the file by hand is not among the choices.
    let label = label.unwrap_or_else(|| tr!("Custom"));
    Button::new(id).outline().small().label(label).dropdown_caret(true).dropdown_menu(move |menu, _, _| {
        choices.iter().fold(menu, |menu, (value, label)| {
            let value = value.clone();
            let item = PopupMenuItem::new(label.clone()).checked(value == chosen);
            menu.item(item.on_click(move |_, window, cx| {
                let value = value.clone();
                change(|settings| choose(settings, value), window, cx);
            }))
        })
    })
}

fn language_menu(settings: &Settings) -> impl IntoElement + use<> {
    let languages = language::all().into_iter().map(|(language, own_name)| (Some(language), own_name));
    let system = (None, tr!("Same as the system"));
    let choices = std::iter::once(system).chain(languages).collect();
    choice_menu("language", choices, settings.language.clone(), |settings, language| {
        settings.language = language;
    })
}

fn appearance_menu(settings: &Settings) -> impl IntoElement + use<> {
    let choices = Appearance::ALL.map(|appearance| (appearance, tr!(appearance.label()))).to_vec();
    choice_menu("appearance", choices, settings.appearance, |settings, appearance| {
        settings.appearance = appearance;
    })
}

fn font_size_menu(settings: &Settings) -> impl IntoElement + use<> {
    let sizes = Settings::FONT_SIZES.map(|size| (size, format!("{size} px"))).to_vec();
    choice_menu("font-size", sizes, settings.font_size, |settings, size| settings.font_size = size)
}

fn density_menu(settings: &Settings) -> impl IntoElement + use<> {
    let choices = Density::ALL.map(|density| (density, tr!(density.label()))).to_vec();
    choice_menu("density", choices, settings.density, |settings, density| settings.density = density)
}

fn page_menu(settings: &Settings) -> impl IntoElement + use<> {
    let choices = Settings::PAGE_ROWS.map(|rows| (rows, rows.to_string())).to_vec();
    choice_menu("page-rows", choices, settings.page_rows, |settings, rows| settings.page_rows = rows)
}

fn time_menu(settings: &Settings) -> impl IntoElement + use<> {
    let label = |seconds: u64| match seconds {
        0 => tr!("Never"),
        1..60 => tr!("%{seconds} seconds", seconds),
        _ => tr!("%{seconds} minutes", seconds = seconds / 60),
    };
    let choices = Settings::TIME_LIMITS.map(|seconds| (seconds, label(seconds))).to_vec();
    choice_menu("time-limit", choices, settings.time_limit_seconds, |settings, seconds| {
        settings.time_limit_seconds = seconds;
    })
}

fn undo_menu(settings: &Settings) -> impl IntoElement + use<> {
    let choices = Settings::UNDO_GIGABYTES.map(|size| (size, format!("{size} GB"))).to_vec();
    choice_menu("undo-space", choices, settings.undo_gigabytes, |settings, size| {
        settings.undo_gigabytes = size
    })
}

fn tab_menu(settings: &Settings) -> impl IntoElement + use<> {
    let choices = Settings::TAB_WIDTHS.map(|width| (width, tr!("%{width} spaces", width))).to_vec();
    choice_menu("tab-width", choices, settings.tab_width, |settings, width| settings.tab_width = width)
}

fn switch(id: &'static str, is_on: bool, turn: fn(&mut Settings, bool)) -> impl IntoElement {
    Switch::new(id).small().checked(is_on).on_click(move |is_on, window, cx| {
        let is_on = *is_on;
        change(|settings| turn(settings, is_on), window, cx);
    })
}

fn history_switch(settings: &Settings) -> impl IntoElement + use<> {
    switch("keep-history", settings.keeps_history, |settings, is_on| settings.keeps_history = is_on)
}

fn session_switch(settings: &Settings) -> impl IntoElement + use<> {
    let is_on = settings.continues_last_session;
    switch("continue-session", is_on, |settings, is_on| settings.continues_last_session = is_on)
}

/// The bar about updates keeps this choice, in a file of its own.
fn update_switch() -> impl IntoElement {
    Switch::new("look-for-updates").small().checked(choice::read() == Checks::On).on_click(|_, window, cx| {
        window.dispatch_action(Box::new(ChangeUpdateChecks), cx);
        window.refresh();
    })
}

/// The answer appears in the window, so the settings make room for it.
fn update_button() -> impl IntoElement {
    Button::new("look-for-update").outline().small().label(tr!(LOOK_LABEL)).on_click(|_, window, cx| {
        window.close_dialog(cx);
        window.dispatch_action(Box::new(LookForUpdate), cx);
    })
}

fn suggestions_switch(settings: &Settings) -> impl IntoElement + use<> {
    switch("suggest-names", settings.suggests, |settings, is_on| settings.suggests = is_on)
}

fn wrap_switch(settings: &Settings) -> impl IntoElement + use<> {
    switch("wrap-lines", settings.wraps_lines, |settings, is_on| settings.wraps_lines = is_on)
}

/// The assistant keeps its model in a file of its own.
fn model_menu() -> impl IntoElement {
    let chosen = Model::load();
    let button = Button::new("assistant-model").outline().small().label(chosen.label()).dropdown_caret(true);
    button.dropdown_menu(move |menu, _, _| {
        Model::ALL.into_iter().fold(menu, |menu, model| {
            let item = PopupMenuItem::new(model.label()).checked(model == chosen);
            menu.item(item.on_click(move |_, window, cx| {
                if let Err(error) = model.save() {
                    window.push_notification(Notification::error(format!("{error:#}")), cx);
                }
                cx.refresh_windows();
            }))
        })
    })
}

/// Every shortcut as it is bound, so the list cannot be wrong.
fn shortcuts(window: &Window, cx: &App) -> impl IntoElement + use<> {
    let muted = cx.theme().muted_foreground;
    let groups = SHORTCUTS.iter().map(|group| {
        let rows = group.shortcuts.iter().filter_map(|shortcut| {
            let action = (shortcut.action)();
            let key = Kbd::binding_for_action(&*action, group.context, window)?;
            Some(h_flex().h_7().justify_between().text_sm().child(tr!(shortcut.name)).child(key))
        });
        v_flex()
            .child(div().pb_1().text_xs().text_color(muted).child(tr!(group.title)))
            .children(rows.collect::<Vec<_>>())
    });
    v_flex().gap_4().pr_3().children(groups.collect::<Vec<_>>())
}
