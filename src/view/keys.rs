//! The keys that work everywhere, and the ones of the tree. `docs/SHORTCUTS.md` lists all of them.

use gpui_kit::{Action, App, KeyBinding, actions};

use super::palette::OpenPalette;

actions!(
    swale,
    [
        NewConnection,
        ToggleTree,
        FocusTree,
        SwitchArea,
        ReloadPage,
        OpenOverview,
        OpenHealth,
        OpenChanges,
        OpenBackup,
        OpenActivity,
        OpenDiagram,
        OpenTreeRow
    ]
);

/// Opens the review that takes back the change with this record.
#[derive(Clone, PartialEq, Eq, Debug, Action)]
#[action(namespace = swale, no_json)]
pub struct UndoChange(pub String);

/// Command on macOS, Control elsewhere.
macro_rules! secondary {
    ($key:literal) => {
        if cfg!(target_os = "macos") { concat!("cmd-", $key) } else { concat!("ctrl-", $key) }
    };
}

/// Around the tree.
pub const TREE_CONTEXT: &str = "DatabaseTree";

pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new(secondary!("p"), OpenPalette, None),
        // The one that the search field shows. Not Control on macOS, where it deletes to the end of the line.
        KeyBinding::new(secondary!("k"), OpenPalette, None),
        KeyBinding::new(secondary!("shift-n"), NewConnection, None),
        KeyBinding::new(secondary!("b"), ToggleTree, None),
        KeyBinding::new(secondary!("shift-e"), FocusTree, None),
        // Next and previous are the same as long as there are only two areas.
        KeyBinding::new("shift-f6", SwitchArea, None),
        KeyBinding::new("f6", SwitchArea, None),
        KeyBinding::new("f5", ReloadPage, None),
        // The last one for an action is the one that tooltips show.
        KeyBinding::new(secondary!("r"), ReloadPage, None),
        KeyBinding::new(secondary!("shift-o"), OpenOverview, None),
        KeyBinding::new(secondary!("shift-d"), OpenDiagram, None),
        KeyBinding::new(secondary!("shift-h"), OpenHealth, None),
        KeyBinding::new(secondary!("shift-a"), OpenActivity, None),
        KeyBinding::new("enter", OpenTreeRow, Some(TREE_CONTEXT)),
    ]);
}
