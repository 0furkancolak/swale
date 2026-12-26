<p align="center"><img src="brand/logo/app-icon.svg" width="112" alt="Nafru Swale"></p>

# Nafru Swale Database Management

Nafru Swale is a desktop app for your databases, written in Rust with [GPUI](https://gpui.rs). It opens PostgreSQL as well as Redis, shows
every change before it runs, and can take many of them back for seven days.

[Install](#install) · [swale.nafru.com](https://swale.nafru.com/en/) · [Türkçe](https://swale.nafru.com)

![The Nafru Swale window: a tree of databases on the left, the rows of a table on the right](docs/swale.png)

## What it does

- **One tree for a whole server.** Every database, down to columns, indexes and the SQL that creates a table.
- **Local databases open with one click.** Nafru Swale finds what runs on your computer, in containers too, and logs in with what the container or your own `~/.pgpass` and `~/.my.cnf` say. It never guesses a password.
- **Editing in the grid.** Changes wait until you save them, and the review shows the statement and the number of rows first.
- **Undo for seven days.** Saved changes, deleted rows and dropped tables in PostgreSQL, MySQL and SQLite. When something is too large to keep, Nafru Swale warns twice before it runs.
- **Queries.** Suggestions, one statement at a time, history, saved queries, EXPLAIN, export as CSV, JSON, Markdown and Excel.
- **Diagrams.** Tables and their relations, designs in DBML, and the steps that bring a design into a database.
- **A view for each kind.** A tree of keys for Redis, documents for MongoDB and Qdrant.
- **Production is locked.** A connection marked as production, or not marked at all, opens read-only.
- **SSH tunnels.** Through the `ssh` of your computer, so `~/.ssh/config`, the agent and ProxyCommand keep working.
- **Claude, if you like.** With your own API key it writes, explains or fixes a query. It never sees rows, and nothing it writes runs by itself. A local MCP server offers the structure to other clients, off by default.

Passwords stay in the keychain of the system and are never written to a file: Keychain on a Mac, Credential Manager on Windows, Secret Service on Linux. [docs/SAFETY.md](docs/SAFETY.md) has all the rules, and what Nafru Swale cannot protect against.

## Databases

| Rows can be edited | Fields can be edited | Reading only |
|---|---|---|
| PostgreSQL, MySQL, MariaDB, SQLite | MongoDB, Redis, Qdrant | ClickHouse, SQL Server |

CockroachDB, TimescaleDB, Supabase, Neon, PlanetScale, Valkey and Dragonfly connect through the engine they are compatible
with. Never tried with a real server or account: SQL Server, Supabase, Neon, PlanetScale, Cassandra, ScyllaDB, Elasticsearch
and OpenSearch.

## Install

On a Mac with [Homebrew](https://brew.sh), for Apple silicon and Intel:

```sh
brew install --cask 0furkancolak/tap/swale
```

On Windows with [Scoop](https://scoop.sh):

```powershell
scoop bucket add 0furkancolak https://github.com/0furkancolak/scoop-bucket
scoop install swale
```

Installers are on [the page of the latest release](https://github.com/0furkancolak/swale/releases/latest): `.dmg` for the Mac,
`-setup.exe` for Windows, `.deb` for Debian and Ubuntu, and `.tar.gz` for other Linux systems. The Mac app is signed and
notarized by Apple. The Windows file is not signed, so Windows warns when it is opened.

## Where it stands

| System | What was tried |
|---|---|
| Mac, Apple silicon | Used by hand on macOS 27. The window also opens on macOS 15 at GitHub |
| Mac, Intel | The window opens under Rosetta on macOS 15. Never tried on a real Intel Mac |
| Windows, 64 bit | On Windows Server 2022 at GitHub the installer runs, the window opens and the tests pass |
| Linux, 64 bit | On Ubuntu 22.04 at GitHub the `.deb` installs, the window opens on X11 and Wayland, and the tests pass |

**Nobody has used it by hand on Windows or Linux yet.** The Mac app is built for macOS 11 and newer, but nothing older than
macOS 15 was tried. [docs/WINDOWS.md](docs/WINDOWS.md) and [docs/LINUX.md](docs/LINUX.md) say what is different there and what is
missing. Keep a backup of anything that matters, as with every tool that can change a database.

## Building it

With [Rust](https://rustup.rs), and Xcode on a Mac. The packages that Linux needs are in [ci.yml](.github/workflows/ci.yml).

```sh
cargo run --release
```

`SWALE_DATA_DIR=/some/folder` keeps a trial apart from your real connections. `packaging/package.sh` and
`packaging/installers.sh` make what is on the release page.
[docs/CONTRIBUTING.md](docs/CONTRIBUTING.md) shows where things are and how the tests run.

## Licence

[Apache License 2.0](LICENSE). Versions before 0.2.0 were published under the MIT licence.
[THIRD_PARTY_LICENSES.txt](THIRD_PARTY_LICENSES.txt) lists the software inside. The fonts Outfit and Geist Mono have the SIL Open Font License. The logos of the databases are trademarks of
their owners and only name the database a connection belongs to.

If Nafru Swale is useful to you, you can support it on [GitHub Sponsors](https://github.com/sponsors/nafrucom).
