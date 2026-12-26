# Databases found on this Mac

What runs locally is found, instead of typing host and port. Databases in containers often listen on ports like 42432, so a search for known ports alone would miss them.

## How it looks

Two sources, both read-only, both about 40 ms here:

1. **Containers:** the list of the Docker engine (`GET /containers/json` on its local socket; Docker Desktop, OrbStack, Colima, Podman). Image and inner port tell the product, the published port the address, the name of the container the name of the connection. Nothing is sent to the database. Only this one request: never the details of a container, because they hold passwords.
2. **Programs:** the listening ports of this Mac with the name of their program (`postgres`, `mysqld`, `redis-server`, `mongod`, `clickhouse`...), without the ports of the container engine. A known port with an unknown program is shown as "Probably PostgreSQL". PostgreSQL's socket in `/tmp` counts too.

- Only this Mac: loopback addresses, never the network, and never a port that was not listening already.
- No unknown port is spoken to. Whether a guess is right shows when the person connects.
- It looks when the page with the connections or "Add connection" opens, in the background, and again on "Look again". Not at every start, not on a timer. An engine that does not answer within 500 ms is left out without an error.
- The assistant and MCP clients get no access to the list.

## How it is shown

In "Add connection" and on the page without a connection, above the list of products, under **Running on this Mac**: logo, name, product and version, address. For instance `shop-postgres-1`, PostgreSQL 17.11, `localhost:42432`. Containers of one Compose project stand together under its name.

- A click fills the form with product, host, port, name, and the usual user of that product. Nothing connects by itself, and no password is guessed.
- What is saved already is marked "Saved" and opens on a click. The same place counts as saved whether it says `localhost`, `127.0.0.1` or `::1`.
- Found connections are marked Development by default, except when the name looks like production, or the port belongs to a tunnel (`ssh`, `cloudflared`, `kubectl`): then the database is somewhere else, the row says "Through a tunnel", and it stays unmarked, which counts as production.
- Nothing found: the section is not there.

The quick search offers them as well, as "Connect to shop-postgres-1".
