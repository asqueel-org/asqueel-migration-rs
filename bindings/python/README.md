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
pip install 'asqueel-migration[rust]'
```

The extra installs `asqueel-migration-engine` 0.5.x. asqueel-migration checks the version and the contract `asqueel-migration/1` when it loads the engine. A missing or incompatible engine gives a `SqlMigrationError` with the install command. There is no fallback to the Python engine.

## Connections

- Without `connection`, the engine opens its own connections, as the Python engine does.
- With `connection` (a `sqlite3` or `psycopg` connection), every statement runs on that connection. If the connection is in a transaction, the engine works in the savepoint `asqueel_migration` and does not commit. The engine refuses a SQLite table rebuild when foreign keys are on inside a transaction of the caller.

## Build from source

```bash
pip install maturin
maturin build --release
```

## Example

`example/migrate_sqlite.py` migrates a SQLite file, then a second file on a connection of the caller.
