# Safety

People connect production databases to Swale. These rules hold for every screen, driver, the assistant and the MCP server. When a feature and a rule collide, the feature waits.

## Who may change data

1. Only a person changes data or structure, in the Swale window, after seeing exactly what will run. For everything except a connection marked Development that means a review in a dialog, and no setting, flag, option or "always allow" skips it. On a connection marked Development, what the person runs in the editor or saves in the grid goes on at once.
2. The assistant and MCP clients can never change anything. They have no function to call that does. They hand over a *proposal*: text that a person reads, may edit and may run.
3. Everything they read goes through a session the server itself keeps read-only. Where a server cannot do that (Redis, MongoDB, Cassandra, HTTP engines), only listed reading commands are sent and everything unknown is refused.
4. An approval counts for one exact text on one connection and database, once, and for 60 seconds. (An undo with too many statements to show them all is held to a digest of every one of them, and only a person can start it.) If the text, the connection or the data shown changes, it is asked again. `guard::Approval` carries this in its type: only the dialog in `view/approval.rs` can make one, it cannot be cloned, and `redeem` uses it up. When several statements run one after the other, the person reviews all of them once. Each then has an approval and a record of its own, whose 60 seconds begin when its turn comes, and the rest is dropped when one fails. Every function that writes takes one by value and sends only the text that `Approved` gives back.
5. What a statement does is decided on this side, never by asking the model. A statement that cannot be classified counts as destructive, and so does every function that is not on the list of harmless ones in `guard/functions.rs`. Several statements in one text take the class of the worst one.

| Class | Examples | What the person does |
|---|---|---|
| Reads | `SELECT`, `EXPLAIN` without `ANALYZE` | Nothing |
| Changes | `INSERT`, `UPDATE` with a key, `CREATE TABLE`, `ADD COLUMN`, ending one session or query by its number | Reviews the statement and the number of rows, then confirms |
| Destroys | `DELETE`, `DROP`, `TRUNCATE`, `UPDATE` or `DELETE` without `WHERE`, `DROP COLUMN`, a type change, `FLUSHALL` | Reviews it, then types the name of the table or database |

6. Row changes run in a transaction where the engine has them. If another number of rows is hit than was shown, everything is rolled back. Where there is no transaction, the review says so.
7. Enter never confirms a change. The focused button is the one that cancels.
8. Every change that ran is written to a local log, also on a development database: time, connection, statement, rows, who proposed it. Values are left out, because rows can hold personal data.
9. No change runs without a record that can undo it for seven days, or without a person who accepted in two dialogs that there is none and typed the name of the database. One review is enough for a person's own edit of at most 100 rows in the grid that only adds or changes data, on a connection marked Development or Staging. The review still says that it cannot be undone. Production, unmarked connections, several changes without a transaction, deleting, typed SQL and everything proposed by Claude or a client keep the two dialogs. `docs/UNDO.md` has the rules. `Approved::safeguard` says which of the two the person agreed to. A review that promises an undo gives no permission to write without the record. Records are kept for rows in PostgreSQL, MySQL and SQLite, changed in the grid or by a simple `UPDATE`, `DELETE` or `TRUNCATE`, and for a dropped column (PostgreSQL, SQLite), table (all three), schema or database (PostgreSQL); every other change takes the two dialogs, except the small edits in the grid named above, which matters for Redis, Qdrant and MongoDB.
10. A connection marked Development never takes two dialogs or a typed name. Swale marks databases on this computer so by itself. When the port there belongs to a tunnel such as `ssh` or `kubectl`, or nobody can say whose it is, every change is reviewed all the same. Changes that begin with a click in a menu or a form, and what a client proposes, still show one review there. The records for an undo are kept as everywhere else, and what cannot be undone runs without a warning.

## Production

A connection is marked Production, Staging or Development. A new one whose host or name looks like production is marked so until the person says otherwise, and a host that is not this computer is never taken for Development without asking.

A practice database is an SQLite file that Swale itself made in its own `practice` folder, for trying things out. It is marked Development, so queries run at once. `ATTACH`, `VACUUM INTO` and loading extensions are refused there, because they reach other files.

A connection that nobody marked is treated like Production. A person changes it as any other database: after the review. What Claude or a client proposed needs the name of the connection typed as well, every time, also when it only adds a row. Claude and clients read rows of it only after the person allowed that very question. The strongest protection is a database user that cannot write, so Swale says when a production connection uses one that can. It asks PostgreSQL, MySQL and ClickHouse; for the other engines it says nothing. The badge of the connection shows it, and rights that come from a role are not always seen.

## Text from a database is not an instruction

Rows, names, comments and errors can be written by strangers. They are data for the assistant and MCP clients, marked as such, and nothing in them causes an action. A row never goes to Claude unless the person chose to send that result, once. The MCP server gives structure only; rows need a second permission per connection, and production never has it by default.

## Passwords and keys

1. Passwords, keys, tokens and certificates live only in the system keychain. This includes ones hidden in URL parameters. They leave it in two ways, both only when the person asks: an encrypted backup file and iCloud Keychain, see below.
2. They never appear in readable files, logs, errors, crash reports, window titles, process arguments, environment variables, the assistant's text or an MCP answer. A type holding one does not print it in `Debug`.
3. They leave memory as soon as the connection is made, as far as the drivers allow.
4. Connection files are readable by this user only. On Windows that comes from the folder they lie in, see `docs/WINDOWS.md`.
5. A password is sent only over TLS or a tunnel, or to this computer. Anything else needs a clear yes, for that connection.
6. Nobody can promise that a computer cannot be broken into: a program running as the same person, or with administrator rights, may reach what that person can reach. Swale does not claim otherwise.
7. An error of a driver goes through `secrets::hide_in` before anyone sees it.
8. Swale looks for a login by itself in one case only: the person clicked a database that runs on this computer. It then reads the variables and the command of that one container, and what the person gave to `psql` and `mysql`. It sends them to that database on `localhost` and nowhere else, tries each login once, and never guesses a password. Only the one that worked is kept, in the keychain. `docs/DISCOVERY.md` has the order. Nothing of this reaches the assistant or an MCP client.

## The backup file

1. An export of connections is always encrypted, with `age` and a passphrase of at least 12 characters. There is no export of secrets without that, also not for a test.
2. The passphrase is typed twice and never stored. The dialog says that nobody can open the file without it.
3. Whoever has the file can try passphrases for as long as they like. A long passphrase is the only protection then.
4. A wrong passphrase and a changed file are refused before anything in the file is used.
5. An import replaces nothing by itself. What is here already is not ticked, and the line says what would be lost.
6. Permissions do not come along: what MCP clients may see, and sending a password without encryption, are asked again. The mark comes along, so production stays production.
7. The id of a connection names an item in the keychain. A file with an id of another form is refused, so that it cannot overwrite another secret of Swale.

## iCloud Keychain

1. Off until the person switches it on. Nothing goes there by itself, also not a new connection. This Mac's own keychain stays the place that Swale works with.
2. Production, and what nobody marked, goes one by one after its name was typed. A connection to a file does not go.
3. Turning it off asks whether the copies stay. Deleting them deletes them on every device, and the dialog says so.
4. A copy from another device comes in through the same list as a backup file, with the same rules.
5. macOS allows it only to an app with a Developer ID and a provisioning profile (Apple's TN3137 and TN3125). Swale looks at its own signature first, and says why when it cannot.
6. The published app has no provisioning profile, so iCloud Keychain is off in it.
7. Such an item can have no list of allowed programs and cannot be tied to one device. Whoever can use a device with the same Apple account may reach it.

## What the guard cannot see

The guard reads the text of a statement. The read-only session of the server is the first line of defence, and these are the reasons:

- A view, an operator or a type cast can call a function that somebody wrote on the server. The text does not show it.
- Someone can replace a harmless function with their own in a schema that is searched first.
- SQL Server, MongoDB, Cassandra and ScyllaDB have no read-only session. For them, and for Redis, Qdrant, Elasticsearch and OpenSearch, the lists of allowed statements and commands are the only protection besides the rights of the database user.
- A statement that only reads can still be slow, and take locks or memory.

## What the keychain does and does not do

Measured on macOS 27 with builds without a signing identity:

- macOS gives an item only to the program that saved it. Another program makes macOS ask the person.
- Without an Apple Developer ID, each build is another program. After an update macOS asks again, and people get used to pressing Allow. A Developer ID ends that.
- `scripts/bundle.sh` and `packaging/package.sh` have to sign with `--options runtime`. Without the hardened runtime, any program of the same person can start Swale with its own library inside (`DYLD_INSERT_LIBRARIES`) and read the passwords without a question. `cargo run` builds have no such protection.
- The data protection keychain, `ThisDeviceOnly` items and items behind Touch ID all need an entitlement, and so an Apple Developer ID. The login keychain that is used now accepts these settings and forgets them. `scripts/bundle.sh` signs with a Developer ID when it gets the identity, the team and the profile.

## Windows

- The keychain is the Windows Credential Manager. It gives an item to **every program of the same person**, without a question. macOS asks. So a harmful program on Windows needs less to reach a saved password.
- One item holds 2,560 bytes. A longer secret is split over several items, never written to a file. New parts are written before the old ones go, so a crash keeps the old secret.
- Items are saved for this computer only (`Local`), so Windows does not copy them to other computers of a company.
- There is no iCloud Keychain, and nothing about it is shown. The encrypted backup file works the same.

## Linux

- The keychain is the Secret Service of the desktop, such as GNOME Keyring or KWallet. While it is unlocked, it gives an item to **every program of the same person** on that desktop.
- Without a Secret Service nothing is saved. Swale says so, and never writes the secret to a file instead.
- There is no iCloud Keychain, and nothing about it is shown.

## MCP

`swale mcp` talks over standard input and output to the client that started it. It opens no port.

- Every connection is off until the person turns it on. The list is read again for every call, so turning it off counts at once.
- A client gets names, engines and environments. Never a host, login, URL or path. A connection whose name contains the host or login gets another name.
- It cannot give a URL or a password: unknown arguments are refused.
- Rows of a connection marked Production, or not marked, need an answer of the person for each question, in the window of Swale. The answer carries a code made with a key from the keychain, so another program cannot write it.
- Rows need their own permission, come at most 50 at a time, and long values are cut. Tables of the server itself, such as `pg_authid`, are refused.
- `propose_change` writes a file. `proposal_outcome` tells the client only that it waits, ran, failed or was dropped, never the error of the server.
- What comes from a database stands between marks that cannot be guessed, and hidden characters are spelled out. A model can still fall for a text in it. That is why nothing here can change anything.
- The plan of a query says a little about the data: PostgreSQL estimates row counts from samples of the values. ClickHouse puts results of subqueries into the plan, so there it needs the permission for rows.
- What a client reads goes to the company behind its model.

## The assistant through a program on this Mac

The assistant asks Claude with an API key, or it opens Codex or Cursor: the program that the person installed and signed in to. A build made with `--features own-claude` also opens Claude Code. **The published app does not**, until Anthropic allows it: their terms do not say plainly whether an app that is given to others may open it.

**Beside a query, Ask opens the program itself.** It is the program of the person, unchanged, in a terminal inside Swale, with their own sign-in and plan. They see and type everything there, as in any terminal. The programs differ in how much can be taken from them:

- **Claude Code**, only with `own-claude`, works on the files of the query folder. It gets the tools that read and write files there, and none that runs a command or opens a web page (`--restricted`, `--tools`). The settings, hooks and MCP servers of the person do not count.
- **Codex** reads files only with commands, so it keeps them. A permission profile gives them the query folder, the few system files that commands need, and no network. Tried with 0.180.0: other folders and the ones for temporary files could be neither read nor written. Check it again with each large version. Nothing asks for more, it is refused. Web search, apps, plugins and hooks are off. MCP servers in the person's own Codex settings stay on. A version that does not know these settings does not start.
- **Cursor** gets a `.cursor/cli.json` in the query folder that denies commands and web pages, and on macOS the hidden folders of the home folder, where keys lie. It can still read other files. Its sandbox is on. MCP servers in the person's own Cursor settings stay on. It asks once for each connection whether the Swale server may be used, and Swale never answers.
- Each reaches the database only through `swale mcp`, limited to the connection beside the query. So it reads structure, asks the person in the window each time it wants rows, and can propose changes but never run one. On a connection marked Staging or Development where clients may see rows, it does not ask.
- It learns table and column names from a file in `queries/.swale`, which is deleted when the program is closed. Names and requests never stand in the arguments, which other programs can read.
- It asks once whether the person trusts the folder. Swale never answers for them.
- What it writes shows in the editor as written by AI, so the review of a change says so. Nothing runs by itself. Text that the person changed meanwhile is only replaced when they choose that.
- It ends with its tab, and with Swale. One that does not answer within two seconds is stopped, with everything it started.
- API keys are left out of its environment, so their plan is used and not a key.

**Everything else in the published app asks with an API key only**, such as the diagram. With `own-claude` the app asks through the person's own `claude` there too, and the rules below are about that.

1. Swale starts the program as it is. It never reads, asks for, keeps or passes on its sign-in, and leaves an API key out of its environment. A key that the person wrote into Claude's own settings is still used by Claude.
2. The program gets no tools, no MCP servers, no skills and no hooks of the person. What an administrator set still holds. It starts in an empty folder, with a time limit and a limit for the answer, and Stop ends it.
3. The question goes in through stdin. Arguments can be read by other programs, so they hold nothing about a database.
4. Even without tools the program reads a file whose path follows an at sign in the question (seen with 2.1.332). A name or note in a database could use that. Swale writes every at sign as an escape and also turns the feature off. Check both again with each large version of the program.
5. What Claude sees and may do is the same as with a key: names, the query and its error, never a row, and nothing that it writes runs by itself.
