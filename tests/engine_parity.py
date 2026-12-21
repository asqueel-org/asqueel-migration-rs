"""Compare the Python engine and the Rust engine through `database_for(..., engine=...)`.

Run with the asqueel-migration branch that has `engine="rust"` on the import
path and the binding `asqueel-migration-engine` installed (`maturin develop`
in `bindings/python`). PostgreSQL runs in a disposable cluster, MySQL and
SQL Server in disposable local containers, as in `pipeline_parity.py`.

Each step runs twice on the same database: the Python engine first, then
the Rust engine on a restored copy. Results, exception classes, messages
and the data after the step must be equal.

Fixture: `region` has the composite primary key (country, code); `site`
refers to it with an optional composite foreign key, ON UPDATE CASCADE.
The data has NULL and Unicode values.

Groups:

- `steps`: create, cascade, add column, refused data loss, force, plan
  exchange in both directions, stale plan, empty second plan. All backends.
- `partial` (MySQL): non-atomic DDL; the first statement stays after a failure.
- `concurrency` (SQLite, PostgreSQL): two threads migrate with the same
  reviewed plan; engine pairs python/python, rust/rust, python/rust.
- `lock_wait` (PostgreSQL): the conversion waits for the lock of another session.
- `caller` (SQLite, PostgreSQL): the caller's connection in a transaction.
- `selection`: unknown engine, missing engine, wrong version or contract.
"""
import copy
import json
import sqlite3
import sys
import threading
import time
import types
import warnings
from pathlib import Path
from tempfile import TemporaryDirectory

import psycopg

from asqueel_migration import JsonStructureProducer, database_for, migrate, migration_plan
from asqueel_migration.exceptions import SqlMigrationError

from pipeline_parity import Duckdb, Mssql, Mysql, Postgres, Sqlite, cluster, mssql_server, mysql_server

warnings.simplefilter("ignore", DeprecationWarning)

STEPS = []
ASQUEEL_ERRORS = {"SqlMigrationError", "StaleMigrationPlan", "UnsupportedMigration", "SqlValidationError",
                  "MigrationExecutionError", "NonExistingDbException", "SqlConnectionException",
                  "ValueError", "TypeError"}
STALE_RACE = {"The catalog changed during conversion planning",
              "The migration plan changed; request and review a new plan"}
FAILURES = []


def check(label, condition, detail=""):
    STEPS.append(label)
    if condition:
        print(f"ok   {label}")
    else:
        FAILURES.append(label)
        print(f"FAIL {label}: {detail}")


def model(schema, *, site_extra=(), population="T", unique_name=False, on_update="CASCADE"):
    site_columns = [
        {"name": "id", "dtype": "L"},
        {"name": "name", "dtype": "T"},
        {"name": "country", "dtype": "A", "size": "0:2"},
        {"name": "code", "dtype": "A", "size": "0:8"},
        {"name": "population", "dtype": population},
        *site_extra,
    ]
    site = {"name": "site", "pkey": "id", "columns": site_columns,
            "relations": [{"columns": ["country", "code"], "related_schema": schema,
                           "related_table": "region", "related_columns": ["country", "code"],
                           **({"on_update": on_update} if on_update else {})}]}
    if unique_name:
        site["indexes"] = [{"name": "site_name_key", "columns": ["name"], "unique": True}]
    return JsonStructureProducer({"db": "example", "schemas": [{"name": schema, "tables": [
        {"name": "region", "pkey": "country,code", "columns": [
            {"name": "country", "dtype": "A", "size": "0:2"},
            {"name": "code", "dtype": "A", "size": "0:8"},
            {"name": "label", "dtype": "T"}]},
        site,
    ]}]}).get_json_struct()


def table(backend, name):
    schema = backend.schemas[0]
    if backend.name == "sqlite":
        return f'"{name}"'
    if backend.name == "mysql":
        return f"`{schema}`.`{name}`"
    return f'"{schema}"."{name}"'


def database(backend, engine, connection=None):
    return database_for(backend.name, backend.connection(), application_schemas=backend.schemas,
                        connection=connection, engine=engine)


def driver_fields(error):
    """What the exception of a database driver carries: module, class, text, args and codes."""
    if not isinstance(error, BaseException):
        return error
    return {"module": type(error).__module__.split(".")[0], "class": type(error).__name__, "str": str(error),
            "args": repr(error.args), "sqlstate": getattr(error, "sqlstate", None),
            "sqlite_errorcode": getattr(error, "sqlite_errorcode", None)}


def run(backend, engine, op, structure, flags, connection=None):
    db = database(backend, engine, connection)
    try:
        if op == "migration_plan":
            return migration_plan(db, structure, **flags)
        return migrate(db, structure, **flags)
    except Exception as error:  # noqa: BLE001 - class and message are compared
        return {"error": str(error), "type": type(error).__name__,
                "attributes": {key: getattr(error, key) for key in
                               ("errors", "phase", "rolled_back", "partial_state_possible")
                               if hasattr(error, key)},
                "driver": driver_fields(error) if type(error).__name__ not in ASQUEEL_ERRORS else None,
                "original_error": driver_fields(getattr(error, "original_error", None))}
    finally:
        db.closeConnection()


def outcome(result):
    """`ok`, `skipped`, `empty` (a plan without SQL) or the exception class."""
    if "error" in result:
        return result["type"]
    if result.get("skipped"):
        return "skipped"
    return "empty" if result.get("empty") else "ok"


def twin(backend, label, op, structure, *, after=None, expect="ok", **flags):
    """Python engine, then Rust engine on a restored copy; compare everything.

    `expect` is the outcome both engines must have, so that equal failures
    never pass as parity.
    """
    backend.save()
    python = json.loads(json.dumps(run(backend, "python", op, structure, flags)))
    if after:
        after()
    python_dump = backend.dump()
    backend.restore()
    rust = json.loads(json.dumps(run(backend, "rust", op, structure, flags)))
    if after:
        after()
    rust_dump = backend.dump()
    check(f"{backend.name} {label}", python == rust,
          f"\npython={json.dumps(python, sort_keys=True)[:3000]}\nrust  ={json.dumps(rust, sort_keys=True)[:3000]}")
    check(f"{backend.name} {label} data", python_dump == rust_dump,
          f"\npython={python_dump}\nrust  ={rust_dump}")
    check(f"{backend.name} {label} outcome {expect}", outcome(python) == expect,
          json.dumps(python)[:1500])
    return python


def steps(backend):
    schema = backend.schemas[0]
    on_update = "CASCADE"
    if backend.name == "duckdb":
        twin(backend, "cascade refused", "migration_plan", model(schema), expect="SqlMigrationError")
        on_update = None

    def m(**options):
        return model(schema, on_update=on_update, **options)

    base = m()
    twin(backend, "create plan", "migration_plan", base)
    twin(backend, "create", "migrate", base)
    backend.execute(
        f"INSERT INTO {table(backend, 'region')} (country, code, label) VALUES "
        f"('IT', 'MI', 'Milano'), ('DE', 'BE', 'Berlin ü'), ('JP', 'TYO', '東京')",
        f"INSERT INTO {table(backend, 'site')} (id, name, country, code, population) VALUES "
        f"(1, 'Duomo', 'IT', 'MI', '1350000'), (2, 'Zürich ohne Region', NULL, NULL, NULL), "
        f"(3, '浅草', 'JP', 'TYO', 'abc'), (4, NULL, 'DE', 'BE', '3600000')")
    extended = m(site_extra=[{"name": "note", "dtype": "T"}])

    update = f"UPDATE {table(backend, 'region')} SET code = 'MIL' WHERE code = 'MI'"

    def cascade():
        """ON UPDATE CASCADE; DuckDB refuses to update a referenced key."""
        if backend.name == "sqlite":
            with sqlite3.connect(backend.path) as db:
                db.execute("PRAGMA foreign_keys = ON")
                db.execute(update)
        elif backend.name != "duckdb":
            backend.execute(update)

    twin(backend, "add column, cascade", "migrate", extended, after=cascade)
    if backend.name != "duckdb":
        check(f"{backend.name} cascade reached the optional child", "'MIL'" in repr(backend.dump())
              and "'MI'" not in repr(backend.dump()), repr(backend.dump()))
    lossy = m(site_extra=[{"name": "note", "dtype": "T"}], population="L")
    twin(backend, "lossy plan", "migration_plan", lossy, analyze=True, expect="skipped")
    twin(backend, "lossy refused", "migrate", lossy, expect="UnsupportedMigration")
    python_plan = run(backend, "python", "migration_plan", lossy, {"analyze": True, "force": True})
    twin(backend, "force with python plan", "migrate", lossy, force=True, expected_plan=python_plan)
    backend.execute(f"UPDATE {table(backend, 'site')} SET population = NULL")
    back = m(site_extra=[{"name": "note", "dtype": "T"}, {"name": "kind", "dtype": "T"}])
    rust_plan = run(backend, "rust", "migration_plan", back, {"analyze": True})
    python_again = run(backend, "python", "migration_plan", back, {"analyze": True})
    check(f"{backend.name} plan identifiers equal", rust_plan.get("plan_id") == python_again.get("plan_id")
          and rust_plan == python_again, f"{rust_plan}\n{python_again}")
    twin(backend, "migrate with rust plan", "migrate", back, expected_plan=rust_plan["plan_id"])
    stale_plan = run(backend, "python", "migration_plan", lossy, {"analyze": True, "allow_removals": True})

    def stale_write():
        backend.execute(f"INSERT INTO {table(backend, 'site')} (id, name, population) VALUES (9, 'late', NULL)")

    stale_write()
    twin(backend, "stale plan", "migrate", lossy, allow_removals=True, expected_plan=stale_plan,
         expect="StaleMigrationPlan")
    twin(backend, "second plan", "migration_plan", back, analyze=True, expect="empty")
    return back


def driver_failure(backend, current):
    """A unique index on duplicate rows: the driver error inside MigrationExecutionError.

    MySQL: DDL is not atomic; the first statement stays after the failure.
    """
    schema = backend.schemas[0]
    backend.execute(f"INSERT INTO {table(backend, 'site')} (id, name) VALUES (20, 'dup'), (21, 'dup')")
    target = model(schema, site_extra=[{"name": "note", "dtype": "T"}, {"name": "kind", "dtype": "T"},
                                       {"name": "extra", "dtype": "T"}], unique_name=True,
                   on_update=None if backend.name == "duckdb" else "CASCADE")
    result = twin(backend, "driver failure", "migrate", target, expect="MigrationExecutionError")
    check(f"{backend.name} driver failure keeps the driver exception",
          isinstance(result["original_error"], dict), json.dumps(result))
    if backend.name == "mysql":
        check(f"{backend.name} partial state possible",
              result.get("attributes", {}).get("partial_state_possible") is True, json.dumps(result))
    backend.execute(f"DELETE FROM {table(backend, 'site')} WHERE name = 'dup'")


def concurrency(backend, current, schema):
    """Two threads migrate with the same reviewed plan."""
    target = model(schema, site_extra=[{"name": "note", "dtype": "T"}, {"name": "kind", "dtype": "L"}])
    outcomes = {}
    backend.save()
    for pair in (("python", "python"), ("rust", "rust"), ("python", "rust")):
        backend.restore()
        backend.execute(f"UPDATE {table(backend, 'site')} SET kind = '7'")
        plan = run(backend, "python", "migration_plan", target, {"analyze": True})
        barrier = threading.Barrier(2)
        results = [None, None]

        def worker(index, engine):
            barrier.wait()
            results[index] = run(backend, engine, "migrate", target, {"expected_plan": plan["plan_id"]})

        threads = [threading.Thread(target=worker, args=(index, engine)) for index, engine in enumerate(pair)]
        for thread in threads:
            thread.start()
        for thread in threads:
            thread.join()
        # The loser fails at the point where it sees the winner's change: the
        # message depends on that point, the class does not.
        messages = [result["error"] for result in results if "error" in result]
        # SQLite: the message depends on the race (STALE_RACE). PostgreSQL: the
        # loser gets the driver error, compared whole (class, text with the
        # libpq LINE context, SQLSTATE).
        summary = sorted(outcome(result) if backend.name == "sqlite"
                         else json.dumps({key: result.get(key) for key in ("type", "error", "driver")},
                                         sort_keys=True, default=str)
                         for result in results)
        outcomes[pair] = (summary, backend.dump())
        loser = [result for result in results if "error" in result]
        expected_loser = (len(loser) == 1 and (
            set(messages) <= STALE_RACE if backend.name == "sqlite"
            else loser[0]["type"] == "UndefinedFunction" and loser[0]["driver"]["sqlstate"] == "42883"
            and "\nLINE 1: " in loser[0]["error"]))
        check(f"{backend.name} concurrency {'/'.join(pair)} one winner", expected_loser,
              json.dumps(results)[:1500])
        print(f"     {'/'.join(pair)}: {messages}")
    first = outcomes[("python", "python")]
    for pair in (("rust", "rust"), ("python", "rust")):
        check(f"{backend.name} concurrency {'/'.join(pair)} equal to python/python", outcomes[pair] == first,
              f"\n{outcomes[pair][0]}\n{first[0]}")
    backend.restore()


def lock_wait(backend, schema):
    """PostgreSQL: the conversion waits for the lock that another session holds."""
    target = model(schema, site_extra=[{"name": "note", "dtype": "T"}, {"name": "kind", "dtype": "L"}])
    backend.save()
    timings = {}
    for engine in ("python", "rust"):
        backend.restore()
        backend.execute(f"UPDATE {table(backend, 'site')} SET kind = '7'")
        holder = psycopg.connect(**backend.connection())
        holder.execute(f"SELECT count(*) FROM {table(backend, 'site')}")
        plan = run(backend, "python", "migration_plan", target, {"analyze": True})
        release = threading.Timer(1.5, holder.commit)
        release.start()
        start = time.monotonic()
        result = run(backend, engine, "migrate", target, {"expected_plan": plan["plan_id"]})
        timings[engine] = (time.monotonic() - start, "error" not in result, result.get("error"))
        release.join()
        holder.close()
    for engine, (elapsed, ok, error) in timings.items():
        check(f"postgres lock wait {engine}", ok and elapsed >= 1.4, f"{elapsed:.2f}s ok={ok} {error}")
    backend.restore()


def caller(backend, schema):
    """The caller's connection in a transaction, with a temporary table."""
    target = model(schema, site_extra=[{"name": "note", "dtype": "T"}, {"name": "kind", "dtype": "T"},
                                       {"name": "remark", "dtype": "T"}])
    backend.save()
    for end in ("ROLLBACK", "COMMIT"):
        backend.restore()
        if backend.name == "sqlite":
            connection = sqlite3.connect(backend.path, isolation_level=None)
            connection.execute("BEGIN")
            connection.execute("CREATE TEMP TABLE scratch (v TEXT)")
            in_transaction = lambda: connection.in_transaction  # noqa: E731
        else:
            connection = psycopg.connect(**backend.connection(), autocommit=True)
            connection.execute("BEGIN")
            connection.execute("CREATE TEMP TABLE scratch (v TEXT)")
            in_transaction = lambda: (connection.info.transaction_status  # noqa: E731
                                      != psycopg.pq.TransactionStatus.IDLE)
        result = run(backend, "rust", "migrate", target, {}, connection=connection)
        check(f"{backend.name} caller {end.lower()} migrate", "error" not in result, json.dumps(result))
        check(f"{backend.name} caller {end.lower()} transaction kept", in_transaction())
        connection.execute("SELECT count(*) FROM scratch")
        connection.execute(end)
        connection.close()
        names = json.dumps(backend.dump())
        check(f"{backend.name} caller {end.lower()} outcome", ("remark" in names) == (end == "COMMIT"))
    backend.restore()
    if backend.name == "sqlite":
        connection = sqlite3.connect(backend.path, isolation_level=None)
        connection.execute("BEGIN")
        python = run(backend, "python", "migrate", target, {}, connection=connection)
        connection.execute("ROLLBACK")
        connection.close()
        check("sqlite caller python engine refuses a transaction",
              python.get("type") == "MigrationExecutionError" and python.get("error") ==
              "migration phase 'ddl' failed (DDL rolled back): Commit or rollback before applying a migration",
              json.dumps(python))
    else:
        connection = psycopg.connect(**backend.connection())
        try:
            python = run(backend, "python", "migrate", target, {}, connection=connection)
        except SqlMigrationError as error:
            python = {"error": str(error)}
        connection.close()
        check("postgres caller python engine refuses a connection",
              python.get("error") == "Only SQLite migrates through a caller connection, not postgres",
              json.dumps(python))
    backend.restore()


def selection(backend):
    try:
        database(backend, "bogus")
    except SqlMigrationError as error:
        check("selection unknown engine", str(error) == "Unknown migration engine 'bogus': use 'python' or 'rust'",
              str(error))
    saved = sys.modules.get("asqueel_migration_engine")
    try:
        sys.modules["asqueel_migration_engine"] = None
        try:
            database(backend, "rust")
            check("selection missing engine", False, "no error")
        except SqlMigrationError as error:
            check("selection missing engine", "pip install 'asqueel-migration[rust]'" in str(error), str(error))
        sys.modules["asqueel_migration_engine"] = types.SimpleNamespace(
            __version__="0.4.0", CONTRACT="asqueel-migration/1", run=None)
        try:
            database(backend, "rust")
            check("selection wrong version", False, "no error")
        except SqlMigrationError as error:
            check("selection wrong version", str(error) == (
                "asqueel-migration-engine 0.4.0 (contract asqueel-migration/1) does not match: "
                "asqueel-migration needs 0.5.x with contract asqueel-migration/1"), str(error))
        sys.modules["asqueel_migration_engine"] = types.SimpleNamespace(
            __version__="0.5.0", CONTRACT="asqueel-migration/2", run=None)
        try:
            database(backend, "rust")
            check("selection wrong contract", False, "no error")
        except SqlMigrationError as error:
            check("selection wrong contract", "contract asqueel-migration/2" in str(error), str(error))
    finally:
        if saved is None:
            sys.modules.pop("asqueel_migration_engine")
        else:
            sys.modules["asqueel_migration_engine"] = saved


def main():
    only = set(sys.argv[1:])
    with TemporaryDirectory(prefix="asqep-", dir="/tmp") as tmp:
        root = Path(tmp)
        if not only or "sqlite" in only:
            sqlite = Sqlite(root)
            selection(sqlite)
            current = steps(sqlite)
            driver_failure(sqlite, current)
            concurrency(sqlite, current, "main")
            caller(sqlite, "main")
        if not only or "duckdb" in only:
            duckdb_backend = Duckdb(root)
            driver_failure(duckdb_backend, steps(duckdb_backend))
        if not only or "postgres" in only:
            with cluster(root) as server:
                postgres = Postgres(server, "geo")
                postgres.admin("CREATE DATABASE work")
                current = steps(postgres)
                driver_failure(postgres, current)
                concurrency(postgres, current, "geo")
                lock_wait(postgres, "geo")
                caller(postgres, "geo")
        if not only or "mysql" in only:
            with mysql_server() as (container, conf):
                mysql = Mysql(container, conf)
                driver_failure(mysql, steps(mysql))
        if not only or "mssql" in only:
            with mssql_server() as conf:
                mssql = Mssql(conf)
                driver_failure(mssql, steps(mssql))
    print(f"{len(STEPS)} checks, {len(FAILURES)} failures")
    if FAILURES:
        raise SystemExit(1)


if __name__ == "__main__":
    main()
