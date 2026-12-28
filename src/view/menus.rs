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
    pub name: &'static str,
    pub action: fn() -> Box<dyn Action>,
}

macro_rules! shortcuts {
    ($($name:literal => $action:expr),* $(,)?) => {
        &[$(Shortcut { name: $name, action: || Box::new($action) }),*]
    };
}

pub const SHORTCUTS: &[ShortcutGroup] = &[
    ShortcutGroup {
        title: "Everywhere",
        context: None,
        shortcuts: shortcuts![
            "Quick search" => OpenPalette,
            "New connection" => NewConnection,
            "Show or hide the tree" => ToggleTree,
            "Go to the tree" => FocusTree,
            "Next area" => SwitchArea,
            "Reload" => ReloadPage,
            "Overview" => OpenOverview,
            "Diagram" => OpenDiagram,
            "Health" => OpenHealth,
            "Activity" => OpenActivity,
        ],
    },
    ShortcutGroup {
        title: "Tabs",
        context: None,
        shortcuts: shortcuts![
            "New query" => NewQuery,
            "Close tab" => CloseTab,
            "Reopen closed tab" => ReopenTab,
            "Next tab" => NextTab,
            "Previous tab" => PreviousTab,
            "First tab, and so on up to 8" => GoToTab(0),
            "Last tab" => GoToTab(8),
        ],
    },
    ShortcutGroup {
        title: "Query",
        context: Some("SwaleQuery"),
        shortcuts: shortcuts![
            "Run the statement or selection" => super::workbench::RunQuery,
            "Run all" => RunAll,
            "Stop" => StopQuery,
            "Explain" => ExplainQuery,
            "Format" => FormatQuery,
            "Comment lines" => ToggleComment,
            "Save" => SaveQuery,
            "Saved queries" => ShowSaved,
            "Earlier queries" => ShowHistory,
        ],
    },
    ShortcutGroup {
        title: "Table",
        context: None,
        shortcuts: shortcuts![
            "Copy the value or the selected rows" => CopyValue,
            "Paste a value or rows" => PasteRows,
            "Show the whole value" => ShowValue,
            "Edit the cell" => EditCell,
            "Set the cell to NULL" => SetNull,
            "Show the selected row as a form" => ShowRowForm,
            "Filter the rows" => FilterRows,
            "Find in the loaded rows" => FindInRows,
            "Add a row" => AddRow,
            "Mark rows for deletion" => DeleteRows,
            "Undo an edit" => UndoEdit,
            "Repeat an edit" => RedoEdit,
            "Review the changes" => SaveChanges,
            "Export" => ExportRows,
            "First row" => FirstRow,
            "Last row" => LastRow,
            "First column" => FirstColumn,
            "Last column" => LastColumn,
        ],
    },
    ShortcutGroup {
        title: "Text",
        context: Some("Input"),
        shortcuts: shortcuts!["Find" => Search, "Find and replace" => Replace, "Undo" => Undo, "Redo" => Redo],
    },
    ShortcutGroup {
        title: "Swale",
        context: None,
        shortcuts: shortcuts![
            "Ask the assistant" => AskAssistant,
            "Settings" => OpenSettings,
            "Keyboard shortcuts" => ShowShortcuts,
            "Quit" => Quit,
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
            MenuItem::action(LOOK_LABEL, LookForUpdate),
            MenuItem::action(CHECKS_LABEL, ChangeUpdateChecks),
            MenuItem::separator(),
            MenuItem::action("Settings…", OpenSettings),
            MenuItem::separator(),
            MenuItem::os_submenu("Services", SystemMenuType::Services),
            MenuItem::separator(),
            MenuItem::action("Hide Swale", HideSwale),
            MenuItem::action("Hide Others", HideOthers),
            MenuItem::action("Show All", ShowAll),
            MenuItem::separator(),
            MenuItem::action("Quit Swale", Quit),
        ]),
        Menu::new("File").items([
            MenuItem::action("New Query", NewQuery),
            MenuItem::action("New Connection…", NewConnection),
            MenuItem::action("Quick Search…", OpenPalette),
            MenuItem::action("Open Saved Query…", ShowSaved),
            MenuItem::action("Reopen Closed Tab", ReopenTab),
            MenuItem::separator(),
            MenuItem::action("Save Query", SaveQuery),
            MenuItem::action("Close Tab", CloseTab),
        ]),
        Menu::new("Edit").items([
            MenuItem::os_action("Undo", Undo, OsAction::Undo),
            MenuItem::os_action("Redo", Redo, OsAction::Redo),
            MenuItem::separator(),
            MenuItem::os_action("Cut", Cut, OsAction::Cut),
            MenuItem::os_action("Copy", Copy, OsAction::Copy),
            MenuItem::os_action("Paste", Paste, OsAction::Paste),
            MenuItem::os_action("Select All", SelectAll, OsAction::SelectAll),
            MenuItem::separator(),
            MenuItem::action("Find…", Search),
            MenuItem::action("Find and Replace…", Replace),
        ]),
        Menu::new("Query").items([
            MenuItem::action("Run", super::workbench::RunQuery),
            MenuItem::action("Run All", RunAll),
            MenuItem::action("Stop", StopQuery),
            MenuItem::separator(),
            MenuItem::action("Explain", ExplainQuery),
            MenuItem::action("Run and Explain", ExplainAndRun),
            MenuItem::action("Ask the Assistant", AskAssistant),
            MenuItem::separator(),
            MenuItem::action("Format", FormatQuery),
            MenuItem::action("Comment Lines", ToggleComment),
            MenuItem::separator(),
            MenuItem::action("Earlier Queries…", ShowHistory),
        ]),
        Menu::new("View").items([
            MenuItem::action("Show or Hide the Tree", ToggleTree),
            MenuItem::action("Reload", ReloadPage),
            MenuItem::action("Overview", OpenOverview),
            MenuItem::action("Diagram", OpenDiagram),
            MenuItem::action("Health", OpenHealth),
            MenuItem::action("Activity", OpenActivity),
        ]),
        Menu::new("Window").items([
            MenuItem::action("Minimize", Minimize),
            MenuItem::action("Zoom", Zoom),
            MenuItem::separator(),
            MenuItem::action("Next Tab", NextTab),
            MenuItem::action("Previous Tab", PreviousTab),
        ]),
        Menu::new("Help").items([MenuItem::action("Keyboard Shortcuts", ShowShortcuts)]),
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
