# Changelog

## 0.4.1

- Swale speaks English, German and Turkish. It takes the language of the system, and the settings have another choice.
- A light appearance beside the dark one, under Appearance in the settings. It can also follow the system. Swale stays dark until you choose.
- In a narrow window the buttons of a query go to a second line and no longer overlap.

## 0.4.0

- Columns are as narrow as their name and values, so more of them fit on the screen. The type stands in the header where there is room for it, and always under Structure.
- Ask can open Codex or Cursor beside the query, in a terminal inside Swale and with your own sign-in. It writes into the file of the query, and the editor shows it at once. The menu beside Ask chooses, and Claude with an API key works as before.
- The program beside a query talks to Swale directly: it reads the structure, asks you in the window before it reads rows, and proposes changes that you review there. On production, each proposal needs the name of the connection typed.
- Your own changes on production no longer need an unlock for 15 minutes. You review each one, as everywhere.
- "Change in all rows…" and "Delete all rows…" in the menu of a column write the statement for every row that the filter leaves.
- A page with the slowest queries of PostgreSQL, MySQL and ClickHouse. Each opens in the editor or goes to the assistant.
- On a connection marked Development, queries and edits in the grid run at once, also ones that change data. Production, and what nobody marked, stays protected.
- "Run all" shows one review for all statements that change data, not one for each.
- Closing a tab or Swale ends the assistant beside the query and everything it started, also when it does not answer.
- "Fix with AI" sends the statement that failed along with its error.
- A change can be undone with 1 GB of free disk. It took 10 GB before.
- The query files stand in a list beside the editor: open, add, rename and delete them there.
- UUIDs, hashes and other random ids show only their start and end. A button in the header shows them whole, and a table remembers it.
- The middle mouse button closes a tab.
- A connection opens faster on a distant server, because Swale asks for the databases, tables and functions at the same time.

## 0.3.0

- The window tells when a new version is out, and installs it when you click. The daily look can be turned off in the settings. Unsaved rows are asked about before the installation.

## 0.2.0

- The licence is now Apache-2.0. Earlier versions stay under MIT.
- One Mac app for Apple silicon and Intel. After installation it is called "Swale.app". An older "Nafru Swale Database Management.app" stays beside it and can be removed. Connections, passwords and settings stay where they are.
- First installers for Windows (setup program) and Linux (`.deb`, and `.tar.gz` for other distributions).
- On Linux, Nafru Swale keeps its files in `~/.local/share/swale` and moves files to the trash of the desktop.
- Moving a file to the trash also works on a Mac older than macOS 15.
- A click on a database under "Running on this Mac" logs in and opens it. Nafru Swale tries what the container was started with, then the logins you gave to `psql` and `mysql` (`~/.pgpass`, `~/.my.cnf`), then the usual user without a password. It never guesses a password. When none works, the form opens and asks for it.
- The form says that the database is optional. Without one, PostgreSQL opens the database named after the user, or else `postgres`, and Cassandra opens the first keyspace.
- The program for Windows has an icon.
- On Windows, SQLite files open: a path such as `C:\Users\me\shop.db` was refused before.
- `swale --version` says the version.

## 0.1.1

- The app is called Nafru Swale Database Management, Nafru Swale for short.

## 0.1.0

- First public version, for Macs with Apple silicon.
