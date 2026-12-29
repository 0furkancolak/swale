# The shell

`brand/ui/shell.html` is the picture to build after: `#overview` for the first page of a connection, `#menu` for the open menu, `#table` for an open table. Colours, sizes and radii come from `brand/tokens.json`. Where the picture and this text differ, this text counts.

## What the user rejected

Two boxed buttons and a search field stacked on top of the tree, the same logo on every row, an empty page that only says "No table open". They looked like a form, repeated what was already there, and helped nobody.

## Frame

- No rounded corners on anything with a border or a fill, by the user's wish. The theme has radius 0, so do not call `.rounded(..)`. Only small dots are round.
- What goes to Claude has the square speech bubble (`assets::ASK`), never sparkles.
- No bar across the window. The sidebar (256 px, can be dragged from 200 to 400, ⌘B hides it) and the row of tabs lie directly on the window colour. The page is one sheet on top: data colour, 1 px border, 8 px from the right and bottom edge.
- With the sidebar hidden, the window buttons keep their place and the tabs begin after them and the button that brings the sidebar back.

## Sidebar, from top to bottom

1. **Window row**, 44 px: window buttons, on the right the button that hides the sidebar.
2. **Connection**, 44 px: logo of the engine, name, below it the mark (Production in the danger colour, Staging in the number colour, Development, Practice). A click opens the other connections, "Add connection" and "Close". This is the only place with the logo.
3. **Search and pages**, one 28 px row: the search field, which opens the quick search (⌘K), and beside it one button that opens a menu with the pages: Overview, New query, Diagram, Health, Activity, Slow queries, Changes (`docs/UNDO.md`), Administration, each with its key. Only pages that work with this engine and are built. The user asked for this: a list of pages above the tree was too much. When Health found something, the button carries a small dot in the number colour, and the menu shows the number. A page opens as a tab, so the open ones are seen there and not in the sidebar. The quick search lists the pages too.
4. **Databases**, a quiet heading. On hover: create, load again.
5. **Tree**, taking the rest and scrolling alone. A database has a cylinder, never the logo. Tables and views stand directly under their database, or under a schema when there is more than one with content. No folder "Tables". Functions, sequences and types are closed folders below, muted. A table opens to its columns, with types; keys have an icon.
6. **Foot**, 40 px: state of the connection, and Settings.

In full screen there are no window buttons, so the search row takes their place at the very top, in line with the tabs, and the connection stands below it. The user asked for this.

There is no "Find a table" field. Typing while the tree has the focus narrows it, and the text shows in the heading, where Escape clears it.

## Where one lands

Swale never asks for a click that has only one answer, and it goes on where the person stopped.

- **Starting the app** opens the last connection with its tabs, the active one, the open branches of the tree, the scroll position, filter and sorting. The window appears at once and fills while it connects. When the connection fails, the tabs stay, with the reason and "Try again"; the list of connections is one click away. With one saved connection it opens that one; with none it shows what runs on this Mac (`docs/DISCOVERY.md`), "Add connection" and "New practice database".
- **Changing the connection** brings back what was open there.
- **One database** is opened by itself, and its row is left out: tables stand directly under the heading, which then carries the name of the database. **One schema with content** has no row either. System schemas and empty ones do not count, they are in the menu of the heading under "Show system objects". When a second one appears, the rows come back.
- **Several databases:** the one in the URL is open, otherwise the one used last, otherwise the only one with tables.
- **A single table** opens with the connection. Otherwise the Overview, unless tabs come back.
- **Quick search** with no text lists what was opened last, newest first.
- **A table** remembers its column widths, hidden columns, sorting and whether Data or Structure was open.
- **A query that was not saved** comes back as well.
- **What is gone** (a dropped table, a deleted connection) is left out silently, with no error on start.

Coming back never changes data and never runs a query: a query returns as text, and its result after Run. A table loads its first page, as always. Only names, positions and query texts are written down, in the data folder that only this user can read; filters are written down too, values of rows are not (the encrypted records of `docs/UNDO.md` are the one exception). Unsaved edits are therefore lost when the app closes, so closing asks first. The settings have a switch "Continue where I left off", on by default.

## Overview

The first page of a connection, and what one sees with no tab open: name of the database, size and version, the ask field, largest tables with a bar for their size, findings of Health, connections used, recent queries. What an engine cannot tell is left out, not shown as empty. Each part loads by itself, with no request that reads a whole table.

## Table

One toolbar, not two: Data and Structure, the filter, the number of rows, load again, export, add a row. Where the table lies stands in the tooltip of its tab. A foreign key is in the link colour, and ⌘click opens the row it points to. A column is as wide as its name and the values of the first page, with 9 px at each side, so that a number and the text beside it stay apart; its type shows only where that leaves room. Values that nobody reads, such as UUIDs and hashes, show four letters at each end until the button in the header widens the column. The user asked for all three. Changed cells are tinted with the number colour. Unsaved changes show in a floating bar at the bottom with Discard and Save. Typing on a selected cell replaces its value. Save shows what will run in one dialog; what can be undone is short to read and has the button that saves as the main one.

## Query

The editor with its answers below, and one panel on the right, never two. The panel is the list of query files, or the assistant while one is open: Codex or Cursor in a terminal, which edits the file of this query. Each keeps its own width, because a terminal needs more room than a list.

What an assistant or another client asks for, to read rows or to run a change, stands in a strip at the bottom of the window. It is not a dialog, so that nothing is pressed by accident while typing.

## A view for each kind of database

`src/view/shape.rs` is the only place that picks one. Every view draws the rows of the same `Grid`, so tabs, filter, paging, changes, saving and export are shared, and a change goes through the same guard everywhere.

- SQL and Cassandra: rows under columns. Cassandra marks the partition and clustering keys, and a line shows where a new partition begins.
- Redis, Valkey, Dragonfly: keys as a tree by their prefix, with time to live and type. The chosen key opens beside it in the form of its type. Lists, sets, sorted sets and streams are read only there and say so.
- MongoDB, Elasticsearch, Qdrant: documents as a tree with coloured types. A document is read whole when it opens and forgotten when it closes. Qdrant also finds the points most similar to one.
- "Table" is one click away in all of them, and is remembered.
- The words follow the kind too: keys, documents, points, collections. They are in `src/db/words.rs`.

## Everywhere

- One thing appears once. Before adding a label, a button or a line, look whether it is already on the screen.
- Hover shows more, but nothing is reachable by hover alone: the same thing is in the context menu, the quick search or on a key.
- An empty place offers the next step.
- Movement only answers an action, at most 150 ms, and none when the system asks for less motion.
- Dark and light are the same design with other values. Every colour of Swale's own has one value for each in `src/theme.rs`, and new text colours need a contrast of 4.5 to 1. Dark is the default, because Swale was always dark.
- Every text is written in English in the code, inside `tr!`, and has its translations in `locales/`. German and Turkish need about a third more room, so a text wraps or is cut with a tooltip, and no field has the width of its English text. Texts for Claude, SQL, logs and MCP answers stay English.
- No green, no shadows except under what floats, sentence case.
