# Keyboard shortcuts

Everything in Swale works without a mouse. This is the one list: a key that is not here is not bound, and a new one is added here first. ⌘ is Ctrl on other systems (`secondary-` in a key binding).

## Rules

1. **No key approves a change.** Enter and ⌘Enter never confirm a change or a deletion, as `SAFETY.md` says. A key may open the review, and Escape always leaves it without doing anything.
2. The same key does the same thing on every page. Where a page has nothing for it, nothing happens.
3. Keys without ⌘ (arrows, Enter, Space, Delete) work only where the focus is, never while text is being typed.
4. The focus is always visible, and Tab reaches every control.
5. Each key also stands in the tooltip of its button and, for the main ones, in the menu bar. The text comes from the binding, it is not typed twice.
6. Turkish Q and other layouts have no `/`, `?`, `[` or `]` of their own, so a shortcut on one of these has a second key without it.

## Everywhere

| Key | Does |
| --- | --- |
| ⌘K, ⌘P | Quick search: tables, connections, pages, rows of the open table |
| ⌘⇧N | New connection |
| ⌘B | Show or hide the tree |
| ⌘⇧E | Go to the tree |
| F6, ⇧F6 | Next, previous area: tree, page, answer |
| ⌘R, F5 | Load again what the page shows |
| ⌘I | Ask AI, which opens Claude Code, Codex or Cursor beside the query |
| ⌘⇧O | Overview |
| ⌘⇧D | Diagram |
| ⌘⇧H | Health |
| ⌘⇧A | Activity |
| ⌘T, ⌘W, ⌘⇧T | New query, close tab (the middle mouse button on a tab does too), open the closed one again |
| ⌃Tab, ⌃⇧Tab, ⌘1 to ⌘9 | Next, previous, numbered tab |
| ⌘, | Settings |
| F1, ⌘? | This list, in a window |
| Escape | Close what lies on top; otherwise nothing |

## Tree

| Key | Does |
| --- | --- |
| ↑ ↓ | Move |
| → ← | Open, close; ← on a closed entry goes to its parent |
| Enter | Open the table or page |
| Letters, Escape | Leave only the names that contain them, show all again |

## Table

| Key | Does |
| --- | --- |
| Arrows, ⌘ with an arrow | Move by a cell, to the edge |
| ⇧ with an arrow | Select a block of cells. Dragging does the same, ⇧ or ⌘ with a click selects whole rows |
| Page Up, Page Down | Move by a screen |
| Space | Show the whole value |
| Any letter or digit | Replace the value of the selected cell, in every selected row |
| Delete, Backspace | Set the selected cells to NULL, where the column accepts it |
| ⌘⇧I | Show or hide the selected row as a form |
| Enter, Tab, Escape | Edit the cell, keep and go on, drop the edit |
| ⌘C | Copy the value, or the selected cells or rows for a spreadsheet |
| ⌘V | Paste a value into every selected cell, cells into a block of the same size, or rows from a spreadsheet as new rows |
| ⌘F | Filter the rows |
| ⌘⇧F | Find in the rows that are loaded |
| ⌘N | Add a row |
| ⌘Delete | Mark the rows for deletion; deletes nothing by itself |
| ⌘Z, ⌘⇧Z | Take back, repeat an edit that is not saved yet |
| ⌘S | Open the review of the changes |
| ⌘⇧S | Export |

In a tree of keys or documents:

| Key | Does |
| --- | --- |
| Arrows | Move, open and close |
| Enter, Space | Edit or show the selected value, or open the line |

The keys above for whole rows work there too.

## Query

| Key | Does |
| --- | --- |
| ⌘Enter, ⌘⇧Enter | Run the statement or selection, run all. A statement that changes data opens the review first |
| ⌘. | Stop |
| ⌘E | Explain |
| ⌘⌥L | Format |
| ⌘/, ⌘⌥C | Comment lines |
| ⌘S, ⌘O, ⌘Y | Save, saved queries, earlier queries |
| ⌘F, ⌘⌥F | Find, find and replace |

## How it is built

Each page binds its own keys next to its actions, in its own key context, and adds them to `SHORTCUTS` in `src/view/menus.rs`, which the window and the tooltips read. One test makes sure that no two bindings with the same key can be active in the same place, and that every entry of `SHORTCUTS` has a binding.
