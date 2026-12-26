#!/usr/bin/env bash
# Starts one container of every kind of database for tests/local_login.rs. The passwords are made up.
set -euo pipefail

start() {
    local name="$1"
    local port="$2"
    shift 2
    docker run --detach --quiet --name "swale-login-$name" --publish "127.0.0.1::$port" "$@"
}

folder="$(mktemp -d)"
echo -n "in-a-file" > "$folder/password"
chmod -R a+rX "$folder"

start postgres 5432 -e POSTGRES_USER=shop -e POSTGRES_PASSWORD=made-up -e POSTGRES_DB=orders postgres:17-alpine
start secret 5432 -v "$folder:/run/made-up:ro" -e POSTGRES_PASSWORD_FILE=/run/made-up/password postgres:17-alpine
start cockroach 26257 cockroachdb/cockroach:v25.2.2 start-single-node --insecure
start mysql 3306 -e MYSQL_ROOT_PASSWORD=made-up-root -e MYSQL_USER=shop -e MYSQL_PASSWORD=made-up \
    -e MYSQL_DATABASE=orders mysql:8.4
start mariadb 3306 -e MARIADB_ROOT_PASSWORD=made-up mariadb:11.4
start redis 6379 redis:8-alpine redis-server --requirepass made-up
start valkey 6379 -e VALKEY_EXTRA_FLAGS="--requirepass made-up" valkey/valkey:8-alpine
start mongo 27017 -e MONGO_INITDB_ROOT_USERNAME=shop -e MONGO_INITDB_ROOT_PASSWORD=made-up mongo:8
start clickhouse 8123 -e CLICKHOUSE_USER=shop -e CLICKHOUSE_PASSWORD=made-up \
    clickhouse/clickhouse-server:25.8-alpine
start sqlserver 1433 -e ACCEPT_EULA=Y -e MSSQL_SA_PASSWORD=Made-up-1 -e MSSQL_MEMORY_LIMIT_MB=2048 \
    mcr.microsoft.com/mssql/server:2022-latest
start cassandra 9042 -e MAX_HEAP_SIZE=512M -e HEAP_NEWSIZE=100M cassandra:5.0
start elasticsearch 9200 -e discovery.type=single-node -e xpack.security.http.ssl.enabled=false \
    -e ELASTIC_PASSWORD=made-up -e ES_JAVA_OPTS="-Xms512m -Xmx512m" elasticsearch:8.19.0
start qdrant 6333 -e QDRANT__SERVICE__API_KEY=made-up qdrant/qdrant:v1.15.1
