# asqueel-migration-rs

Rust port of the Asqueel migrator [asqueel-migration](https://github.com/asqueel-org/asqueel-migration) 0.4.0. It compares a `structure-1.0` document with a live database and produces the SQL that aligns the database.

The crate on crates.io is `asqueel-migration`, the same name as the Python package.

The port is a translation, not a second design. Each Rust module translates the Python module of the same name. Functions, steps, branches and names are the same. A name changes only for the Rust convention: `prepareMigrationCommands` becomes `prepare_migration_commands`. A reader who knows one implementation can find each function in the other.

## Backends

| Backend | Python class | Rust type |
| --- | --- | --- |
| PostgreSQL | `PgDatabase` | `adapters::PgDatabase` |
| SQLite | `SqliteDatabase` | `adapters::SqliteDatabase` |
| DuckDB | `DuckdbDatabase` | `adapters::DuckdbDatabase` |
| MySQL | `MysqlDatabase` | `adapters::MysqlDatabase` |
| SQL Server | `MssqlDatabase` | `adapters::MssqlDatabase` |

### DuckDB

The `duckdb` crate compiles its bundled DuckDB 2.0.1, the engine of the Python `duckdb` 2.0.1 package. A database file written by one implementation opens in the other. The first build of the crate takes several minutes.

Python `duckdb.connect(path)` returns a connection to one database instance per file in the process. The Rust `DuckdbDatabase` keeps the same rule: the database, its adapter and its reader share one instance. `close_connection` closes it and releases the file.

### MySQL

The `mysql` crate replaces pymysql, without TLS. The connection parameters are the pymysql keywords plus `dbname`, for example `{"host": "127.0.0.1", "port": 3306, "user": "root", "password": "...", "dbname": "work"}`. MySQL schemas are databases: an application schema `alfa` is a database beside `dbname`. Every connection runs in `ANSI_QUOTES` mode. MySQL commits each DDL statement, so a failed migration can stay partially applied, as in Python.

### SQL Server

The `tiberius` crate replaces pymssql. tiberius is asynchronous; `readers::mssql_reader::PymssqlConnection` drives it with a current-thread tokio runtime, so the API stays synchronous as in Python. Like pymssql, a connection without autocommit runs `BEGIN TRAN` and opens the next transaction after each commit or rollback. The client does not ask for TLS. The connection parameters are the pymssql keywords plus `dbname`, for example `{"server": "127.0.0.1", "port": "1433", "user": "sa", "password": "...", "dbname": "work"}`. The manager connection uses the `master` database.

## Library

The service functions have the same arguments and results as Python 0.6.1 `migration_plan` and `migrate`. The results are the same JSON dicts, with the same `plan_id` and `analysis_id`. A plan from Python is valid for Rust, and a plan from Rust is valid for Python.

```rust
use asqueel_migration::{database_for, migrate, migration_plan};
use serde_json::json;

let params = json!({"dbname": "clienti.db"}).as_object().unwrap().clone();
let mut database = database_for("sqlite", params, Some(vec!["main".into()]), None, None, None)?;
let structure = serde_json::from_str(&std::fs::read_to_string("model.json")?)?;
// analyze, allow_removals, force, backup, ignore_constraint_name
let plan = migration_plan(&mut *database, &structure, false, false, false, false, true)?;
// expected_plan: None, a plan dict or a plan identifier
let result = migrate(&mut *database, &structure, Some(&plan), false, false, false, true)?;
assert_eq!(result["verified"], true);
```

A structural plan reads no table data. With `analyze`, the plan also counts the incompatible values and the NULL values of each converted column, with one query per table. `migrate` measures again before it applies the DDL. On PostgreSQL it locks the converted tables in `ACCESS EXCLUSIVE` mode first. On SQLite it reserves the database with `BEGIN IMMEDIATE`. The measure, the catalog reading and the DDL use that transaction. A plan that no longer agrees with the database is refused before any change. `database.migration_plan(...)` and `database.migrate(...)` do the same on a `dyn Database`.

`plan_migration` and `apply_migration` stay available and are deprecated, as in Python 0.6.1.

For PostgreSQL, the connection parameters are the psycopg keywords, for example `{"host": "/tmp", "user": "postgres", "dbname": "clienti"}`. Only SQLite accepts a connection that the caller opened, as in Python.

## Command line

The command `asqueel-migrate` translates the Python command of the same name. It reads a JSON job on stdin with `connection`, `structure` and optional `options`, and it migrates a PostgreSQL database.

```sh
cargo run -- migrate < job.json
cargo run -- migrate --apply < job.json
cargo run -- check < job.json
```

## Module map

| Python | Rust |
| --- | --- |
| `structures.py`, `validation.py`, `json_producer.py` | `structures.rs`, `validation.rs`, `json_producer.rs` |
| `dictdiffer.diff` (dictdiffer 0.9.0) | `dictdiffer.rs` |
| `diff_engine.py`, `command_builder.py`, `executor.py` | `diff_engine.rs`, `command_builder.rs`, `executor.rs` |
| `migrator.py`, `service.py`, `cli.py` | `migrator.rs`, `service.rs`, `cli.rs` |
| `database.py`, `adapters/`, `readers/`, `writers/` | `database.rs`, `adapters/`, `readers/`, `writers/` |
| `sqlite_conversion.py` | `sqlite_conversion.rs` |

`python.rs` gives the Python meaning of the built-in operations that the reference uses: truth value, `==`, `defaultdict` access, `str.format` and `json.dumps(sort_keys=True)`. The Python mixins of `SqlMigrator` become `impl` blocks of one struct. The XML producer and the editor service are not part of the migrator and are not ported.

## Bindings

The engine runs one request of the contract `asqueel-migration/1` (`contract::run_job`). Two bindings expose it. They are workspace members and are not published to crates.io.

| Binding | Folder | Package | Built with |
| --- | --- | --- | --- |
| Python | `bindings/python` | `asqueel-migration-engine` on PyPI | PyO3, maturin (`abi3`, Python 3.10+) |
| Node.js and Bun | `bindings/node` | `@asqueel/asqueel-migration-engine` on npm | napi-rs |

The callers select the engine explicitly: `database_for(..., engine="rust")` in asqueel-migration, `databaseFor(..., {engine: 'rust'})` in asqueel-js. A caller connection goes through the step protocol of `session.rs`: `PySession` calls the Python connection; `ChannelSession` sends each step to JavaScript. Each folder has a README and an example.

## Parity tests

The parity scripts run the Python reference and the Rust port on the same databases. They need a Python environment with `asqueel-migration[postgresql]` 0.7.0. Build the test harness first:

```sh
cargo build --example service
```

`tests/pipeline_parity.py` runs each step twice on the same database: Python first, then Rust on a restored copy. The plan and apply results must be equal, including `plan_id`. The data after each step must be equal. The steps cover creation, added columns, removals, conversions in strict, force and backup modes, sequences, foreign keys, CHECK constraints and index changes. On DuckDB they also cover the conversion refusal on an indexed table and the removal of a serial sequence. The Python environment needs the `duckdb`, `pymysql` and `pymssql` packages. The MySQL and SQL Server steps start disposable `mysql:8` and `mcr.microsoft.com/mssql/server:2022-latest` containers, so Docker must run. PostgreSQL runs in a disposable cluster with a private Unix socket. `initdb` and `pg_ctl` must be on PATH.

```sh
cd tests
LC_ALL=en_US.UTF-8 python pipeline_parity.py
```

`tests/parity.py`, `tests/conversions.py` and `tests/backups.py` also compare with the JavaScript migrator on SQLite. They need Node with `node:sqlite` and a checkout of `asqueel-js` with its dependencies. Set `ASQUEEL_JS` if the checkout is not the sibling directory.

`tests/service_parity.py` compares `migration_plan` and `migrate` with Python 0.6.1 on SQLite and PostgreSQL: structural and analysed plans, reviews by plan dict and by identifier, stale and invalid reviews, conversions in strict, force and backup modes and the exchange of plans between the two engines. `tests/postgres_service.py` starts a disposable cluster and runs `tests/postgres_service.rs`: table locks, rollback, late writes and the guarded DDL of a low-level `SqlMigrator`. Without that cluster, `cargo test` reports these tests as passed and prints that they are skipped.

```sh
cd tests
LC_ALL=en_US.UTF-8 python service_parity.py
LC_ALL=en_US.UTF-8 python postgres_service.py
```

```sh
cd tests
python parity.py
python conversions.py
python backups.py
cargo test
```

### Engine and binding parity

These scripts need the branch `feat/rust-engine` of asqueel-migration on the import path and the Python binding installed (`maturin develop` in `bindings/python`).

- `tests/engine_parity.py` runs each step with `database_for(engine="python")` and `database_for(engine="rust")` on restored copies of the same database. It covers composite foreign keys with an optional parent and ON UPDATE CASCADE, NULL and Unicode data, refused data loss, reviewed and stale plans, the empty second plan, partial MySQL DDL, two concurrent migrations, PostgreSQL lock waits, caller connections and the engine selection errors. Give the backends as arguments: `sqlite duckdb postgres mysql mssql`.
- `tests/binding_parity.py` runs the same steps through the Python engine, the Rust engine from Python (own and caller connections), asqueel-js in Node.js (own and caller connections) and asqueel-js in Bun (caller connection), on SQLite and PostgreSQL. Set `ASQUEEL_JS` to an asqueel-js checkout with `@asqueel/asqueel-migration-engine` in its `node_modules`.
- `tests/asqueel_postgres.py` runs the PostgreSQL tests of Asqueel on a disposable cluster, once with each engine. `tests/asqueel_plugin/asqueel_rust_engine.py` is the pytest plugin that selects the Rust engine for every `database_for` call of Asqueel.

```sh
cd tests
LC_ALL=en_US.UTF-8 python engine_parity.py sqlite duckdb postgres mysql mssql
LC_ALL=en_US.UTF-8 python binding_parity.py
```

### PostgreSQL key types

**`citext` is forbidden in primary keys and at either end of a relation,
including virtual relations.** This applies to every component of a composite
key, including nullable columns. Use `text` for the key. A descriptive column
may still use PostgreSQL `citext`.

Migration checks the live PostgreSQL type before planning any DDL, even
when the application describes the column as `T`. The table attribute
`relation_keys` lists physical column names used as logical or virtual keys
without a foreign key constraint. This validation hint creates no constraint
or index. A mismatch stops the migration, even with `force`. Review the
application's equality rules and existing data before changing a physical type.
