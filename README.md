<p align="center"><img src="brand/logo/app-icon.svg" width="112" alt="Nafru Swale"></p>

# Nafru Swale Database Management

Nafru Swale is a desktop app for your databases, written in Rust with [GPUI](https://gpui.rs). It opens PostgreSQL as well as Redis, shows
every change before it runs, and can take many of them back for seven days.

[Download for macOS](https://github.com/0furkancolak/swale/releases/latest) · [swale.nafru.com](https://swale.nafru.com/en/) · [Türkçe](https://swale.nafru.com)

![The Nafru Swale window: a tree of databases on the left, the rows of a table on the right](docs/swale.png)

## What it does

- **One tree for a whole server.** Every database, down to columns, indexes and the SQL that creates a table.
- **Editing in the grid.** Changes wait until you save them, and the review shows the statement and the number of rows first.
- **Undo for seven days.** Saved changes, deleted rows and dropped tables in PostgreSQL, MySQL and SQLite. When something is too large to keep, Nafru Swale warns twice before it runs.
- **Queries.** Suggestions, one statement at a time, history, saved queries, EXPLAIN, export as CSV, JSON, Markdown and Excel.
- **Diagrams.** Tables and their relations, designs in DBML, and the steps that bring a design into a database.
- **A view for each kind.** A tree of keys for Redis, documents for MongoDB and Qdrant.
- **Production is locked.** A connection marked as production, or not marked at all, opens read-only.
- **SSH tunnels.** Through the `ssh` of your Mac, so `~/.ssh/config`, the agent and ProxyCommand keep working.
- **Claude, if you like.** With your own API key it writes, explains or fixes a query. It never sees rows, and nothing it writes runs by itself. A local MCP server offers the structure to other clients, off by default.

Passwords stay in the system keychain and are never written to a file. [docs/SAFETY.md](docs/SAFETY.md) has all the rules, and what Nafru Swale cannot protect against.

## Databases

| Rows can be edited | Fields can be edited | Reading only |
|---|---|---|
| PostgreSQL, MySQL, MariaDB, SQLite | MongoDB, Redis, Qdrant | ClickHouse, SQL Server |

CockroachDB, TimescaleDB, Supabase, Neon, PlanetScale, Valkey and Dragonfly connect through the engine they are compatible
with. Never tried with a real server or account: SQL Server, Supabase, Neon, PlanetScale, Cassandra, ScyllaDB, Elasticsearch
and OpenSearch.

## Where it stands

The download is for a Mac with Apple silicon, is signed and notarized by Apple, and has only been
tried on macOS 27. The code compiles for Windows, but nobody has started it there: [docs/WINDOWS.md](docs/WINDOWS.md).
Keep a backup of anything that matters, as with every tool that can change a database.

## Building it

With [Rust](https://rustup.rs) and Xcode on a Mac:

```sh
cargo run --release
```

`SWALE_DATA_DIR=/some/folder` keeps a trial apart from your real connections. `scripts/bundle.sh` makes the app.
[docs/CONTRIBUTING.md](docs/CONTRIBUTING.md) shows where things are and how the tests run.

## Licence

[MIT](LICENSE). The fonts Outfit and Geist Mono have the SIL Open Font License. The logos of the databases are trademarks of
their owners and only name the database a connection belongs to.

If Nafru Swale is useful to you, you can support it on [GitHub Sponsors](https://github.com/sponsors/nafrucom).
