//! The menu bar of macOS, and the one list of shortcuts that the window with them shows.

use gpui_kit::{
    component::input::{Copy, Cut, Paste, Redo, Replace, Search, SelectAll, Undo},
    *,
};

use super::{
    export_button::ExportRows,
    grid::{CopyValue, EditCell, FirstColumn, FirstRow, LastColumn, LastRow, PasteRows, SetNull, ShowValue},
    keys::{
        FocusTree, NewConnection, OpenActivity, OpenDiagram, OpenHealth, OpenOverview, ReloadPage,
        SwitchArea, ToggleTree,
    },
    palette::OpenPalette,
    settings::{open_data_settings, open_settings, open_shortcuts},
    table_view::{AddRow, DeleteRows, FilterRows, FindInRows, RedoEdit, SaveChanges, ShowRowForm, UndoEdit},
    update_bar::{CHECKS_LABEL, ChangeUpdateChecks, LOOK_LABEL, LookForUpdate},
    workbench::{
        AskAssistant, CloseTab, ExplainAndRun, ExplainQuery, FormatQuery, GoToTab, NewQuery, NextTab,
        PreviousTab, ReopenTab, RunAll, SaveQuery, ShowHistory, ShowSaved, StopQuery, ToggleComment,
    },
};

actions!(
    swale,
    [OpenSettings, OpenDataSettings, ShowShortcuts, HideSwale, HideOthers, ShowAll, Minimize, Zoom, Quit]
);

pub struct ShortcutGroup {
    pub title: &'static str,
    /// Where the keys work. None is everywhere.
    pub context: Option<&'static str>,
    pub shortcuts: &'static [Shortcut],
}

pub struct Shortcut {
    /// In English, as the title.
    pub name: &'static str,
    pub action: fn() -> Box<dyn Action>,
}

macro_rules! shortcuts {
    ($($name:expr => $action:expr),* $(,)?) => {
        &[$(Shortcut { name: $name, action: || Box::new($action) }),*]
    };
}

pub const SHORTCUTS: &[ShortcutGroup] = &[
    ShortcutGroup {
        title: phrase!("Everywhere"),
        context: None,
        shortcuts: shortcuts![
            phrase!("Quick search") => OpenPalette,
            phrase!("New connection") => NewConnection,
            phrase!("Show or hide the tree") => ToggleTree,
            phrase!("Go to the tree") => FocusTree,
            phrase!("Next area") => SwitchArea,
            phrase!("Reload") => ReloadPage,
            phrase!("Overview") => OpenOverview,
            phrase!("Diagram") => OpenDiagram,
            phrase!("Health") => OpenHealth,
            phrase!("Activity") => OpenActivity,
        ],
    },
    ShortcutGroup {
        title: phrase!("Tabs"),
        context: None,
        shortcuts: shortcuts![
            phrase!("New query") => NewQuery,
            phrase!("Close tab") => CloseTab,
            phrase!("Reopen closed tab") => ReopenTab,
            phrase!("Next tab") => NextTab,
            phrase!("Previous tab") => PreviousTab,
            phrase!("First tab, and so on up to 8") => GoToTab(0),
            phrase!("Last tab") => GoToTab(8),
        ],
    },
    ShortcutGroup {
        title: phrase!("Query"),
        context: Some("SwaleQuery"),
        shortcuts: shortcuts![
            phrase!("Run the statement or selection") => super::workbench::RunQuery,
            phrase!("Run all") => RunAll,
            phrase!("Stop") => StopQuery,
            phrase!("Explain") => ExplainQuery,
            phrase!("Format") => FormatQuery,
            phrase!("Comment lines") => ToggleComment,
            phrase!("Save") => SaveQuery,
            phrase!("Saved queries") => ShowSaved,
            phrase!("Earlier queries") => ShowHistory,
        ],
    },
    ShortcutGroup {
        title: phrase!("Table"),
        context: None,
        shortcuts: shortcuts![
            phrase!("Copy the value or the selected rows") => CopyValue,
            phrase!("Paste a value or rows") => PasteRows,
            phrase!("Show the whole value") => ShowValue,
            phrase!("Edit the cell") => EditCell,
            phrase!("Set the cell to NULL") => SetNull,
            phrase!("Show the selected row as a form") => ShowRowForm,
            phrase!("Filter the rows") => FilterRows,
            phrase!("Find in the loaded rows") => FindInRows,
            phrase!("Add a row") => AddRow,
            phrase!("Mark rows for deletion") => DeleteRows,
            phrase!("Undo an edit") => UndoEdit,
            phrase!("Repeat an edit") => RedoEdit,
            phrase!("Review the changes") => SaveChanges,
            phrase!("Export") => ExportRows,
            phrase!("First row") => FirstRow,
            phrase!("Last row") => LastRow,
            phrase!("First column") => FirstColumn,
            phrase!("Last column") => LastColumn,
        ],
    },
    ShortcutGroup {
        title: phrase!("Text"),
        context: Some("Input"),
        shortcuts: shortcuts![phrase!("Find") => Search, phrase!("Find and replace") => Replace, phrase!("Undo") => Undo, phrase!("Redo") => Redo],
    },
    ShortcutGroup {
        title: phrase!("Swale"),
        context: None,
        shortcuts: shortcuts![
            phrase!("Ask the assistant") => AskAssistant,
            phrase!("Settings") => OpenSettings,
            phrase!("Keyboard shortcuts") => ShowShortcuts,
            phrase!("Quit") => Quit,
        ],
    },
];

/// Binds a key. `secondary-` in it is Cmd on a Mac and Ctrl elsewhere, which `KeyBinding::new` does not know.
pub fn key(keys: &str, action: impl Action, context: Option<&str>, cx: &App) -> KeyBinding {
    let context =
        context.map(|context| KeyBindingContextPredicate::parse(context).expect("a valid context").into());
    KeyBinding::load(keys, Box::new(action), context, false, None, cx).expect("a valid key")
}

pub fn init(cx: &mut App) {
    let keys = [
        key("secondary-,", OpenSettings, None, cx),
        key("f1", ShowShortcuts, None, cx),
        key("secondary-?", ShowShortcuts, None, cx),
        key("secondary-q", Quit, None, cx),
        key("secondary-alt-f", Replace, Some("Input"), cx),
    ];
    cx.bind_keys(keys);
    // Only a Mac hides apps, and gpui stops the app when it is asked for that on Windows.
    if cfg!(target_os = "macos") {
        cx.bind_keys([
            key("secondary-h", HideSwale, None, cx),
            key("secondary-alt-h", HideOthers, None, cx),
            key("secondary-m", Minimize, None, cx),
        ]);
        cx.on_action(|_: &HideSwale, cx| cx.hide());
        cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
        cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
    }
    cx.on_action(|_: &OpenSettings, cx| in_front_window(cx, open_settings));
    cx.on_action(|_: &OpenDataSettings, cx| in_front_window(cx, open_data_settings));
    cx.on_action(|_: &ShowShortcuts, cx| in_front_window(cx, open_shortcuts));
    cx.on_action(|_: &Minimize, cx| in_front_window(cx, |window, _| window.minimize_window()));
    cx.on_action(|_: &Zoom, cx| in_front_window(cx, |window, _| window.zoom_window()));
    show(cx);
}

/// Again when the language changes.
pub fn show(cx: &mut App) {
    cx.set_menus(menus());
}

/// The window is busy while it hands out the action, so this waits until it is done.
fn in_front_window(cx: &mut App, act: fn(&mut Window, &mut App)) {
    // None is active while another app is in front.
    let Some(window) = cx.active_window().or_else(|| cx.windows().first().copied()) else { return };
    cx.defer(move |cx| _ = window.update(cx, |_, window, cx| act(window, cx)));
}

fn menus() -> [Menu; 7] {
    [
        Menu::new("Swale").items([
            MenuItem::action(tr!(LOOK_LABEL), LookForUpdate),
            MenuItem::action(tr!(CHECKS_LABEL), ChangeUpdateChecks),
            MenuItem::separator(),
            MenuItem::action(tr!("Settings…"), OpenSettings),
            MenuItem::separator(),
            MenuItem::os_submenu(tr!("Services"), SystemMenuType::Services),
            MenuItem::separator(),
            MenuItem::action(tr!("Hide Swale"), HideSwale),
            MenuItem::action(tr!("Hide Others"), HideOthers),
            MenuItem::action(tr!("Show All"), ShowAll),
            MenuItem::separator(),
            MenuItem::action(tr!("Quit Swale"), Quit),
        ]),
        Menu::new(tr!("File")).items([
            MenuItem::action(tr!("New Query"), NewQuery),
            MenuItem::action(tr!("New Connection…"), NewConnection),
            MenuItem::action(tr!("Quick Search…"), OpenPalette),
            MenuItem::action(tr!("Open Saved Query…"), ShowSaved),
            MenuItem::action(tr!("Reopen Closed Tab"), ReopenTab),
            MenuItem::separator(),
            MenuItem::action(tr!("Save Query"), SaveQuery),
            MenuItem::action(tr!("Close Tab"), CloseTab),
        ]),
        Menu::new(tr!("Edit")).items([
            MenuItem::os_action(tr!("Undo"), Undo, OsAction::Undo),
            MenuItem::os_action(tr!("Redo"), Redo, OsAction::Redo),
            MenuItem::separator(),
            MenuItem::os_action(tr!("Cut"), Cut, OsAction::Cut),
            MenuItem::os_action(tr!("Copy"), Copy, OsAction::Copy),
            MenuItem::os_action(tr!("Paste"), Paste, OsAction::Paste),
            MenuItem::os_action(tr!("Select All"), SelectAll, OsAction::SelectAll),
            MenuItem::separator(),
            MenuItem::action(tr!("Find…"), Search),
            MenuItem::action(tr!("Find and Replace…"), Replace),
        ]),
        Menu::new(tr!("Query")).items([
            MenuItem::action(tr!("Run"), super::workbench::RunQuery),
            MenuItem::action(tr!("Run All"), RunAll),
            MenuItem::action(tr!("Stop"), StopQuery),
            MenuItem::separator(),
            MenuItem::action(tr!("Explain"), ExplainQuery),
            MenuItem::action(tr!("Run and Explain"), ExplainAndRun),
            MenuItem::action(tr!("Ask the Assistant"), AskAssistant),
            MenuItem::separator(),
            MenuItem::action(tr!("Format"), FormatQuery),
            MenuItem::action(tr!("Comment Lines"), ToggleComment),
            MenuItem::separator(),
            MenuItem::action(tr!("Earlier Queries…"), ShowHistory),
        ]),
        Menu::new(tr!("View")).items([
            MenuItem::action(tr!("Show or Hide the Tree"), ToggleTree),
            MenuItem::action(tr!("Reload"), ReloadPage),
            MenuItem::action(tr!("Overview"), OpenOverview),
            MenuItem::action(tr!("Diagram"), OpenDiagram),
            MenuItem::action(tr!("Health"), OpenHealth),
            MenuItem::action(tr!("Activity"), OpenActivity),
        ]),
        Menu::new(tr!("Window")).items([
            MenuItem::action(tr!("Minimize"), Minimize),
            MenuItem::action(tr!("Zoom"), Zoom),
            MenuItem::separator(),
            MenuItem::action(tr!("Next Tab"), NextTab),
            MenuItem::action(tr!("Previous Tab"), PreviousTab),
        ]),
        Menu::new(tr!("Help")).items([MenuItem::action(tr!("Keyboard Shortcuts"), ShowShortcuts)]),
    ]
}

#[cfg(test)]
mod tests {
    // Not everything, because gpui has a `test` of its own.
    use gpui_kit::{Action, KeyBinding, TestAppContext};

    use super::SHORTCUTS;

    fn is_ours(action: &dyn Action) -> bool {
        action.name().starts_with("swale::")
    }

    #[gpui_kit::test]
    fn no_key_does_two_things_and_every_listed_action_has_one(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::init(cx);
            crate::view::init(cx);
            let keymap = cx.key_bindings();
            let keymap = keymap.borrow();
            let ours: Vec<&KeyBinding> =
                keymap.bindings().filter(|binding| is_ours(binding.action())).collect();
            for (index, one) in ours.iter().enumerate() {
                for other in &ours[index + 1..] {
                    // Without a context a key works everywhere, so inside every other context too.
                    let can_meet = match (one.predicate(), other.predicate()) {
                        (Some(one), Some(other)) => one == other,
                        _ => true,
                    };
                    let is_same_key = one.keystrokes() == other.keystrokes();
                    let does_the_same = one.action().partial_eq(other.action());
                    assert!(
                        !(can_meet && is_same_key) || does_the_same,
                        "{:?} and {:?} share {:?}",
                        one.action(),
                        other.action(),
                        one.keystrokes()
                    );
                }
            }
            for shortcut in SHORTCUTS.iter().flat_map(|group| group.shortcuts) {
                let action = (shortcut.action)();
                assert!(
                    keymap.bindings_for_action(&*action).next().is_some(),
                    "{} has no key",
                    shortcut.name
                );
            }
        });
    }
}
