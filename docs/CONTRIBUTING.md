# Working on Swale

## Where things are

| Path | What it does |
|---|---|
| `src/db/mod.rs` | `Engine`, `Server` and the shared types. Every engine has the same functions, and nothing in the views asks which engine it is. |
| `src/db/<engine>.rs` | One driver. |
| `src/schema.rs`, `src/suggest.rs` | Names in the database, and code suggestions made from them. |
| `src/health/` | Checks that find problems. |
| `src/assistant.rs` | Questions to Claude. |
| `src/view/workspace.rs` | The window: connections, title bar, what is open. |
| `src/view/browser.rs`, `sidebar.rs` | The tree on the left, and what shows on the right. |
| `src/view/table_view.rs`, `grid.rs`, `rows.rs` | One open table. |
| `src/view/query.rs`, `ask_bar.rs`, `completion.rs` | The query screen. |
| `src/view/parts.rs` | Shared pieces. `bar` is every 40 px strip, `sql` is coloured SQL. |

## Rules

- Rust reads like prose: full names, no magic indices, no bare `true`/`false` arguments, no squeezed one-liners. Comments say why.
- The smallest complete change. A known limit gets `shortcut: <the limit>, <when to upgrade>`.
- Interface text is plain English in sentence case. No em dash anywhere.
- A text for people goes through `tr!`, or `said!` in an error, and gets a line in every file of `locales/`. A test says what is missing. A new language is a copy of `locales/de.yml` with other texts, called like its code, such as `fr.yml`.
- Black and neutral greys. No green. One height for bars, one left edge (12 px), 28 px tree rows.
- Memory is counted. Nothing is loaded before it is looked at, and a page of rows is capped.
- Only `gpui-kit =1.1.0`. Never add `gpui` directly.
- Rows and queries never change data unless the person asked for that change and saw it. `docs/SAFETY.md` is binding for everything that writes, asks Claude, talks MCP or touches a password.

## Checks

`cargo fmt`, `cargo test --features driver`. Tests against a server read its URL from `SWALE_TEST_<ENGINE>` and skip without it.
