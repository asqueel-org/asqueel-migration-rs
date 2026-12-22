# asqueel-migration-engine (Python)

The Python binding of the Rust engine of asqueel-migration. It is built with PyO3 and maturin as one `abi3` wheel for Python 3.10 and later.

Do not call this package directly. asqueel-migration selects it:

```python
from asqueel_migration import database_for, migrate

db = database_for("sqlite", {"dbname": "app.db"}, engine="rust")
migrate(db, structure)
```

## Install

```bash
pip install asqueel-migration asqueel-migration-engine
```

Install the 0.5.x engine alongside asqueel-migration 0.7.0. asqueel-migration checks the version and the contract `asqueel-migration/1` when it loads the engine. A missing or incompatible engine gives a `SqlMigrationError` with the install command. There is no fallback to the Python engine.

## Connections

- Without `connection`, the engine opens its own connections, as the Python engine does.
- With `connection` (a `sqlite3` or `psycopg` connection), every statement runs on that connection. If the connection is in a transaction, the engine works in the savepoint `asqueel_migration` and does not commit. The engine refuses a SQLite table rebuild when foreign keys are on inside a transaction of the caller.

## Platforms

Wheels: macOS arm64 and Linux x86_64 (`manylinux_2_28`), one `abi3` wheel per platform for Python 3.10 and later. The workflow `.github/workflows/bindings.yml` builds each wheel, installs it in a new environment and runs `example/smoke.py`.

## Database errors

A database error raises the exception of the Python driver, as with the Python engine: the same class, `str()` text (with the `LINE` context of libpq for PostgreSQL), SQLSTATE or error number. An error of a caller's connection raises the exception object of that connection.

## Build from source

```bash
pip install maturin
maturin build --release
```

## Example

`example/migrate_sqlite.py` migrates a SQLite file, then a second file on a connection of the caller.
