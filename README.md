<div align="center">

<img src="brand/logo/app-icon.svg" width="112" alt="Logo of Nafru Swale">

<h1>Nafru Swale Database Management</h1>

A desktop app for your databases that shows every change before it runs and can take many of them back for seven days.

[Website](https://swale.nafru.com/en/) | [Download](https://github.com/0furkancolak/swale/releases/latest) | [Sponsor](https://github.com/sponsors/nafrucom)

English | [Türkçe](README.tr.md) | [Deutsch](README.de.md)

[![Latest release](https://img.shields.io/github/v/release/0furkancolak/swale?label=release)](https://github.com/0furkancolak/swale/releases/latest)
[![State of the CI](https://github.com/0furkancolak/swale/actions/workflows/ci.yml/badge.svg)](https://github.com/0furkancolak/swale/actions/workflows/ci.yml)
[![Licence: Apache-2.0](https://img.shields.io/badge/licence-Apache--2.0-blue)](LICENSE)

</div>

![The Nafru Swale window: a tree of databases on the left, the paid orders of the orders table on the right](docs/swale.png)

## One wrong statement on production

You work with more than one kind of database, each with its own tool, and one of the open windows is production. A forgotten `WHERE` is enough to lose data.

Nafru Swale opens PostgreSQL as well as Redis in one window. Every change waits for a review that shows the statement and the number of rows. A connection marked as production, or not marked at all, opens read-only. Many changes can be undone for seven days, and when one cannot, the review says so before it runs. It is written in Rust with [GPUI](https://gpui.rs).

## Features

- **One click into a local database.** Nafru Swale finds what runs on your computer, in containers too, and logs in with what the container or your own `~/.pgpass` and `~/.my.cnf` say. It never guesses a password.
- **One tree for a whole server.** Every database, down to columns, indexes and the SQL that creates a table.
- **Editing in the grid.** Changes wait until you save them, and the review shows the statement and the number of rows first.
- **Undo for seven days.** Saved changes, deleted rows and dropped tables in PostgreSQL, MySQL and SQLite. When something is too large to keep, you are warned twice before it runs.
- **Queries.** Suggestions, one statement at a time, history, saved queries, EXPLAIN, and export as CSV, JSON, Markdown and Excel.
- **Diagrams.** Tables and their relations, designs in DBML, and the steps that bring a design into a database.
- **A view for each kind.** A tree of keys for Redis, documents for MongoDB and Qdrant.
- **SSH tunnels.** Through the `ssh` of your computer, so `~/.ssh/config`, the agent and ProxyCommand keep working.
- **Claude as an assistant, if you like.** With your own API key it writes, explains or fixes a query. It never sees rows, and nothing it writes runs by itself. A local MCP server can offer the structure to other clients and is off by default.

Passwords stay in the system keychain and are never written to a readable file. [docs/SAFETY.md](docs/SAFETY.md) has all the rules, and what Nafru Swale cannot protect against.

## Databases

| Rows can be edited | Fields can be edited | Reading only |
| --- | --- | --- |
| PostgreSQL, MySQL, MariaDB, SQLite | MongoDB, Redis, Qdrant | ClickHouse, SQL Server |

CockroachDB, TimescaleDB, Supabase, Neon, PlanetScale, Valkey and Dragonfly connect through the engine they are compatible with.

**Never tried with a real server or account:** SQL Server, Supabase, Neon, PlanetScale, Cassandra, ScyllaDB, Elasticsearch and OpenSearch.

## Install

Once installed, the app is called "Swale": `Swale.app` on the Mac, "Swale" in the Start menu of Windows and in the menu of a Linux desktop.

### macOS

With [Homebrew](https://brew.sh). The Mac package runs on Apple Silicon and Intel.

```sh
brew install --cask 0furkancolak/tap/swale
```

### Windows

With [Scoop](https://scoop.sh):

```powershell
scoop bucket add 0furkancolak https://github.com/0furkancolak/scoop-bucket
scoop install swale
```

### Installers

[The page of the latest release](https://github.com/0furkancolak/swale/releases/latest) has `.dmg` for Mac, `-setup.exe` for Windows and `.deb` for Debian and Ubuntu, and a `.tar.gz` for other Linux systems. The Mac package is signed and approved by Apple. The Windows file is not signed, so Windows warns when it is opened.

### From source

With [Rust](https://rustup.rs), and Xcode on a Mac. The packages that Linux needs are in [ci.yml](.github/workflows/ci.yml).

```sh
git clone https://github.com/0furkancolak/swale
cd swale
cargo run --release
```

`SWALE_DATA_DIR=/some/folder` keeps a trial apart from your real connections. `packaging/package.sh` and `packaging/installers.sh` make what is on the release page.

## Quick start

1. Open "Add connection". Databases that run on your computer, in containers too, are listed there. A click logs in, and opens the form when a password is missing.
2. Mark the connection as Development, Staging or Production. Without a mark it is treated as production and opens read-only. Typing its name unlocks writing for 15 minutes.
3. Choose a table in the tree, and type into a cell to change it. Nothing is written yet.
4. Save to open the review. It shows the statement and the rows it hits, and only you can confirm it.
5. The page Changes lists what ran and takes it back where that is possible.

| Key | What it does |
| --- | --- |
| `⌘K` | Quick search for tables, connections and pages |
| `⌘⇧N` | New connection |
| `⌘T` | New query |
| `⌘Enter` | Runs the statement or selection. One that changes data opens the review first |
| `⌘F` | Filters the rows of a table |
| `⌘S` | Opens the review of your changes in a table |
| `F1` | Lists all keys |

On Windows and Linux, Ctrl takes the place of ⌘. Enter never confirms a change.

## Limits

**Keep a backup of anything that matters**, as with every tool that can change a database. **Nobody has used Nafru Swale by hand on Windows or Linux yet.**

| System | What was tried |
| --- | --- |
| Mac, Apple Silicon | Used by hand on macOS 27. The window also opens on macOS 15 at GitHub |
| Mac, Intel | The window opens under Rosetta on macOS 15. Never tried on a real Intel Mac |
| Windows, 64 bit | On Windows Server 2022 at GitHub the installer runs, the window opens and the tests pass |
| Linux, 64 bit | On Ubuntu 22.04 at GitHub the `.deb` installs, the window opens on X11 and Wayland, and the tests pass |

- The strongest protection for production is a database user that cannot write. The review reads the text of a statement and cannot see everything a function on the server does.
- SQL Server, MongoDB, Cassandra and ScyllaDB have no read-only session. For them, and for Redis, Qdrant, Elasticsearch and OpenSearch, lists of allowed commands are the only protection besides the rights of the user.
- On Windows and Linux, the system hands a saved password to every program of the same person without asking.
- Undo covers PostgreSQL, MySQL and SQLite. What a trigger did elsewhere does not come back.
- Backup, restore and the undo of some dropped objects are missing on Windows.
- The Mac app is built for macOS 11 and newer, but nothing older than macOS 15 was tried.
- On Windows, tunnels, the assistant, and clicking and typing in the real window were never tried.

More in [docs/SAFETY.md](docs/SAFETY.md), [docs/WINDOWS.md](docs/WINDOWS.md) and [docs/LINUX.md](docs/LINUX.md).

## Documentation

These pages have the details:

- [Safety](docs/SAFETY.md) and [undo](docs/UNDO.md): who may change data, what is kept and for how long
- [Keyboard shortcuts](docs/SHORTCUTS.md)
- [How databases are found](docs/DISCOVERY.md) on your computer
- [Windows](docs/WINDOWS.md) and [Linux](docs/LINUX.md): what is different there and what is missing
- [Changelog](CHANGELOG.md)

## Contributing

Bugs and ideas are welcome in [the issues](https://github.com/0furkancolak/swale/issues). `cargo test --features driver` runs the tests. [docs/CONTRIBUTING.md](docs/CONTRIBUTING.md) shows where things are. A security problem does not belong in a public issue. [SECURITY.md](SECURITY.md) says how to report it privately.

## Support

If Nafru Swale is useful to you, you can support it on [GitHub Sponsors](https://github.com/sponsors/nafrucom). Every feature stays free either way. For anything else there is [the contact page of Nafru](https://nafru.com/en/contact).

## Licence

[Apache-2.0](LICENSE). The licences of the software inside are in [THIRD_PARTY_LICENSES.txt](THIRD_PARTY_LICENSES.txt). Versions before 0.2.0 were published under the MIT licence. The fonts Outfit and Geist Mono have the SIL Open Font License. The logos of the databases are trademarks of their owners and only name the database a connection belongs to.
