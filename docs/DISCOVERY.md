# Databases found on this Mac

What runs locally is found, instead of typing host and port. Databases in containers often listen on ports like 42432, so a search for known ports alone would miss them.

## How it looks

Two sources, both read-only, both about 40 ms here:

1. **Containers:** the list of the Docker engine (`GET /containers/json` on its local socket; Docker Desktop, OrbStack, Colima, Podman). Image and inner port tell the product, the published port the address, the name of the container the name of the connection. Nothing is sent to the database. While looking, only this one request: the details of a container hold passwords, so they are read for one container and only after a click on it.
2. **Programs:** the listening ports of this Mac with the name of their program (`postgres`, `mysqld`, `redis-server`, `mongod`, `clickhouse`...), without the ports of the container engine. A known port with an unknown program is shown as "Probably PostgreSQL". PostgreSQL's socket in `/tmp` counts too.

- Only this Mac: loopback addresses, never the network, and never a port that was not listening already.
- Looking speaks to no port. Whether a guess is right shows when the person clicks it.
- It looks when the page with the connections or "Add connection" opens, in the background, and again on "Look again". Not at every start, not on a timer. An engine that does not answer within 500 ms is left out without an error.
- The assistant and MCP clients get no access to the list, and nothing of the logins below.

## How it is shown

In "Add connection" and on the page without a connection, above the list of products, under **Running on this Mac**: logo, name, product and version, address. For instance `shop-postgres-1`, PostgreSQL 17.11, `localhost:42432`. Containers of one Compose project stand together under its name.

- A click logs in and opens the database, without the form. The row says "Logging in" meanwhile. What worked is saved like any other connection, with its password in the keychain.
- What is saved already is marked "Saved" and opens on a click. The same place counts as saved whether it says `localhost`, `127.0.0.1` or `::1`.
- Found connections are marked Development by default, except when the name looks like production, or the port belongs to a tunnel (`ssh`, `cloudflared`, `kubectl`): then the database is somewhere else, the row says "Through a tunnel", and it stays unmarked, which counts as production. A click there only fills in the form, because that database does not run here.
- Nothing found: the section is not there.

The quick search offers them as well, as "Connect to shop-postgres-1", and logs in the same way.

## How it logs in

Only after a click, only to `localhost`, and first it checks that something answers there at all. Then these, in this order, each login once, until one works:

1. **What the container was started with.** `GET /containers/<id>/json` of the engine that listed it gives the variables of the image (`POSTGRES_USER`, `MYSQL_PASSWORD`, `MONGO_INITDB_ROOT_USERNAME`...) and, for Redis and its relatives, `--requirepass` in the command. `src/discovery/started_with.rs` has the whole list. MySQL and MariaDB try the user of the project before root. A variable that ends in `_FILE` names a file in the container, which is not read.
2. **What this person gave to the usual clients.** For PostgreSQL `PGUSER` and `PGPASSWORD`, unless `PGHOST` or `PGPORT` name another server, then the first line of `~/.pgpass` that fits. A line for every host (`*`) counts only for the usual user and for the name of the person on this computer, because it may be meant for a server far away. For MySQL and MariaDB `[client]` in `~/.my.cnf`, with the same rule for host and port. Files that others can open are ignored, as the clients do. None of this goes to a program that was only recognised by its port.
3. **The usual user without a password.** For PostgreSQL outside of a container also the login name of this computer. SQL Server is left out: it has no such login and may lock the account.

There is no list of common passwords, and there will be none.

- When no login works, the form opens filled in, says that a password is needed, and has the cursor in that field. A server that does not answer, or that answers with another problem, is told in other words.
- A password that did not work is forgotten at once. None is ever in a log, an error or the URL on screen (`docs/SAFETY.md`).
- Elasticsearch and OpenSearch encrypt with a certificate of their own unless told otherwise. Swale does not accept it by itself, so these need the form.
