# Undo for seven days

What Swale changed can be taken back for seven days, up to a deleted database, without using much space. What cannot be kept is warned about twice, and the name of the database is typed.

## The one rule

**No change runs without a record that can undo it, or without a person who accepted twice that there is none.** The types carry this, like `Approval`: a function that writes needs `undo::Kept` (the record is on the disk) or `undo::LossAccepted` (made only by the second dialog). An engine, a statement or a size that Swale cannot handle falls into the second case by itself, so nothing is ever promised that does not hold.

## What is kept

Only what is needed to go back, never a copy of the whole table for a few rows.

| Change | Record |
|---|---|
| Insert | The keys of the new rows |
| Update | The key and the old values of the changed columns |
| Delete, truncate | The whole rows, also those that go with them by `ON DELETE CASCADE` |
| Create, add column, rename, index | The statement that reverses it |
| Drop column, change of type | Its definition, and the key and old value of each row |
| Drop table, schema, database | A backup by the engine's own tool, with owners, rights, indexes, keys, triggers and sequences |

Next to the old state lies a fingerprint of the state that the change left behind (a hash for each row, a hash of the definition for a table). It costs a few bytes for each row and shows later whether something else has changed it.

- The old rows are read and locked in the transaction that changes them. The record is on the disk before the commit. After a crash in between, the start compares the fingerprint with the server and marks the record as done or never happened.
- The statement must hit exactly the rows that were kept. Under READ COMMITTED it can also hit a row that began to match after the old ones were read, and an equal count does not show that. So the transaction is REPEATABLE READ, or the keys that were hit are compared before the commit.
- When the connection breaks during a commit, nobody knows whether it happened. That is treated like a crash: compare first. A state that fits neither side is shown as unknown, and only the old values can be seen.
- A free statement is kept when the rows it hits can be read first with the same plain condition and the table has a key. Everything else (`UPDATE ... FROM`, calls of functions, `DO` blocks, tables without a key) counts as not keepable.
- What a trigger did elsewhere, a sequence that went on, and messages that were sent do not come back. When the table has triggers, the review says so.
- **Deleting a database or table:** nothing written between the copy and the deletion may be lost unnoticed. In PostgreSQL the database is first renamed, so that nobody writes to it any more, then copied, the copy is checked, and only then it is deleted; when the copy fails, it gets its name back. The real name is on the disk before the renaming, so after a crash the start offers to give it back. PostgreSQL only renames a database that nobody uses, so ending those connections stands in the review as well, and its administrators can still get in after that. A table is locked against writing during its copy. Where an engine cannot do this, the change counts as not keepable. All of these statements stand in the review.

## Space and memory

- At most 2 GB for everything (setting), and never so much that less than 10 GB stay free on the disk.
- Compressed, written and read in a stream: at most 16 MB of memory, however large the database is.
- The size is estimated before the review opens, and counted while writing. When the limit is passed, the copy stops, nothing was deleted yet, and the change is asked again as one that cannot be kept.
- Nothing is thrown out before its seven days to make room. The person is asked instead: remove older records, raise the limit, save a backup to a file of their choice, or go on without undo.
- Older than seven days is deleted at the start and once an hour. Swale has to run for that, which the settings say.

## Too large, or not possible

Two dialogs, one after the other, in place of the usual one:

1. "This cannot be undone": why (48 GB, and there is room for 2 GB), what will be lost, with row counts. Choices: Cancel (focused), Save a backup first, Continue.
2. The statements, and a field for the **name of the database**, also when it is about a table. The button stays off until the name is right. Enter does not confirm.

The approval stays bound to one text, one connection and 60 seconds, counted from the second dialog. A copy may take longer than that, so `Approval::redeem` checks the time first and the copy belongs to the approved work. An unlock of production that runs out meanwhile does not stop it either.

## Going back, and changes on top of each other

Undo compares each row or table with its fingerprint first, in the same transaction that writes.

| State | Shown | What is possible |
|---|---|---|
| Nothing changed since | Can be undone | Undo |
| Swale changed it again later | 3 later changes depend on this | Undo these together, newest first, all or nothing |
| Someone else changed some rows since | 2 of 40 rows changed since | Undo the other 38, or nothing. The old values can be seen and copied |
| Someone else changed all of it, or the table is gone or has another shape | Can no longer be undone, with the reason | See and copy the old values |
| A later change on it had no record | Can no longer be undone, with the reason | See and copy the old values |
| Older than seven days | Not listed | |

- Undo never overwrites what someone else wrote. There is no "undo anyway".
- Later changes count as dependent when they touch the same row, the same column definition, the same table when it was created, dropped or truncated, or a row that refers to it by a foreign key.
- A deleted database comes back under its name. When the name is taken, it asks for another one and leaves the other database alone.
- **An undo is a change like any other:** it shows its statements, needs the person's yes, an unlocked production connection, and leaves a record itself, so it can be undone too.
- The assistant and MCP clients can neither start an undo nor read a record.

## Records hold real data

Records are the only place where Swale writes row values to the disk by itself.

- Each file is encrypted (`age`, a key made on this Mac and kept in the keychain), readable by this user only, and left out of Time Machine. Without the key nothing is written, and the change counts as not keepable.
- The public key is as secret as the private one and is never written to a file: whoever has it can write a record that Swale would trust. Server, database and statements are taken from the encrypted record and compared with the open connection, never from the list. A connection that was edited to point to another server does not match.
- Fingerprints stay in the encrypted record. A hash of a short value can be guessed.
- The list beside them holds times, names, counts and states, no values.
- Someone who deletes data because it has to be gone (a request under a privacy law) chooses "Delete for good" in the list (snapshots that macOS makes of the disk can keep the encrypted file for a day), for one record or all of a connection. The settings can switch records off for one connection; its changes are then warned about twice.

## Where it is seen

- After a change: "3 rows deleted" with Undo, for ten seconds.
- The page **Changes**, in the menu beside the search: newest first, for this connection, with what, when, how many rows, who proposed it, the state and how long it stays. It takes the place of a separate view of the log.
- The review says in one line what holds: "Can be undone until 1 January" or "Cannot be undone".

## Order

PostgreSQL, SQLite and MySQL first, rows before tables before databases. Then SQL Server, MongoDB and Redis. Every other engine counts as not keepable until it is built and tested on a real server.

## Tests that have to pass

Undo of each kind returns the same rows, types, indexes, rights and `NULL`s; a chain of three changes on one row; a row changed by another connection is not overwritten; a dropped database with a write in between; a copy that fails or fills the limit deletes nothing; a crash before and after the commit; no value readable in any file; memory stays below the limit with a table of 1 GB; a statement that is not understood gets the two warnings.
