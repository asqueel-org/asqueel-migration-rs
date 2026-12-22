"""Check the caller session of the Rust engine against Python 0.6.1.

Run after `cargo build --examples`, with the Python reference
asqueel-migration 0.6.1 on the import path. PostgreSQL runs in a disposable
cluster, as in `pipeline_parity.py`.

The Rust engine runs as `examples/session`. This script is the caller: it
holds one connection and runs each step of the protocol on it.

No hidden connection: `catalog` and `contract` jobs give connection
parameters that cannot connect. `migration_plan` and `migrate` jobs give
the real parameters, because `plan_id` contains them. There the PostgreSQL
caller counts the other client backends of the cluster after each step,
and the count must be zero. The SQLite caller opens the database with
`timeout=0`, so a second writer of the engine fails on the lock.

Groups:

- `idle`: the session has no transaction. `migration_plan` and `migrate`
  must give the result of Python on its own connection (SQLite: the
  borrowed connection), with the same data after the step.
- `caller_tx`: the caller has an open transaction and a temporary table.
  The engine works in a savepoint. The transaction and the temporary table
  stay; the caller's rollback undoes the migration, its commit keeps it.
- `locks` (PostgreSQL): the conversion locks stay until the caller commits.
- `failure`: a failed DDL statement rolls back to the savepoint and the
  caller's transaction stays usable.
- `rebuild` (SQLite): a rebuild inside the caller's transaction needs the
  foreign key pragma off before that transaction.
- `reservation` (SQLite): a write reservation of another connection stops
  the migration.
- `contract`: requests outside `asqueel-migration/1`.
"""
import copy
import json
import sqlite3
import subprocess
import warnings
from pathlib import Path
from tempfile import TemporaryDirectory

import psycopg

from asqueel_migration import JsonStructureProducer, database_for, migrate, migration_plan

from pipeline_parity import Postgres, Sqlite, cluster

warnings.simplefilter("ignore", DeprecationWarning)

SESSION = Path(__file__).resolve().parents[1] / "target/debug/examples/session"
CONTRACT = "asqueel-migration/1"
FAILURES = []
STEPS = []


def model(schema, columns, tables=("items",), unique=None):
    table_items = []
    for name in tables:
        table = {"name": name, "columns": copy.deepcopy(columns)}
        if unique:
            table["indexes"] = [{"name": f"{name}_{unique}_key", "columns": [unique], "unique": True}]
        table_items.append(table)
    return JsonStructureProducer({"db": "example", "schemas": [
        {"name": schema, "tables": table_items}]}).get_json_struct()


def encode(value):
    """The value encoding of the session contract."""
    if isinstance(value, (bytes, bytearray, memoryview)):
        return list(bytes(value))
    if isinstance(value, (list, tuple)):
        return [encode(item) for item in value]
    if value is None or isinstance(value, (bool, int, float, str, dict)):
        return value
    return str(value)


class PgCaller:
    """The caller side of the protocol on one psycopg connection."""

    def __init__(self, backend):
        self.connection = psycopg.connect(**backend.connection(), autocommit=True)
        self.statements = []
        self.others = 0

    def watch(self):
        """Count the other client backends of the cluster."""
        if self.connection.info.transaction_status == psycopg.pq.TransactionStatus.INERROR:
            return  # the next step of the engine is the rollback to its savepoint
        with psycopg.RawCursor(self.connection) as cursor:
            cursor.execute("SELECT count(*) FROM pg_stat_activity WHERE backend_type = "
                           "'client backend' AND pid <> pg_backend_pid()")
            self.others = max(self.others, cursor.fetchone()[0])

    def query(self, sql, parameters):
        with psycopg.RawCursor(self.connection) as cursor:
            cursor.execute(sql, parameters or None)
            rows = cursor.fetchall() if cursor.description else []
        return [[encode(value) for value in row] for row in rows]

    def batch(self, sql):
        self.connection.execute(sql)

    def in_transaction(self):
        return self.connection.info.transaction_status != psycopg.pq.TransactionStatus.IDLE

    def close(self):
        self.connection.close()


class SqliteCaller:
    """The caller side of the protocol on one sqlite3 connection."""

    def __init__(self, backend, foreign_keys=True):
        self.connection = sqlite3.connect(backend.path, isolation_level=None, timeout=0)
        self.connection.execute(f"PRAGMA foreign_keys = {'ON' if foreign_keys else 'OFF'}")
        self.statements = []
        self.others = 0

    def watch(self):
        """A second SQLite connection of the engine shows as a lock error."""

    def query(self, sql, parameters):
        rows = self.connection.execute(sql, parameters).fetchall()
        return [[encode(value) for value in row] for row in rows]

    def batch(self, sql):
        self.connection.execute(sql)

    def in_transaction(self):
        return self.connection.in_transaction

    def close(self):
        self.connection.close()


def unreachable(backend):
    """Connection parameters that cannot connect: only the database name counts."""
    if backend.name == "sqlite":
        return {"dbname": str(backend.path) + ".unreachable/none"}
    return {"host": "/nonexistent-asqueel-session", "port": "1", "user": "nobody", "dbname": "work"}


def session_run(backend, caller, request, reachable=None):
    """Run one request through the step protocol on the caller connection."""
    if reachable is None:
        reachable = request.get("op") in ("migration_plan", "migrate")
    params = backend.connection() if reachable else unreachable(backend)
    job = {"backend": backend.name, "connection": params,
           "application_schemas": backend.schemas, "request": request}
    process = subprocess.Popen([SESSION], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                               stderr=subprocess.PIPE, text=True)
    process.stdin.write(json.dumps(job) + "\n")
    process.stdin.flush()
    while True:
        line = process.stdout.readline()
        if not line:
            raise AssertionError(process.stderr.read())
        step = json.loads(line)
        if step["step"] == "result":
            process.stdin.close()
            process.wait()
            return step["response"]
        caller.statements.append(step)
        try:
            if step["step"] == "query":
                reply = {"rows": caller.query(step["sql"], step["parameters"])}
            elif step["step"] == "batch":
                caller.batch(step["sql"])
                reply = {"done": True}
            else:
                reply = {"in_transaction": caller.in_transaction()}
        except Exception as error:  # noqa: BLE001 - the error goes back to the engine
            reply = {"error": str(error).strip()}
        caller.watch()
        if caller.others:
            reply = {"error": f"{caller.others} other client backends during the session"}
        process.stdin.write(json.dumps(reply) + "\n")
        process.stdin.flush()


def python_run(backend, op, structure, flags, connection=None):
    db = database_for(backend.name, backend.connection(), application_schemas=backend.schemas,
                      connection=connection)
    try:
        if op == "migration_plan":
            return migration_plan(db, structure, **flags)
        return migrate(db, structure, **flags)
    except Exception as error:  # noqa: BLE001 - compared with the contract error
        return {"error": str(error), "type": type(error).__name__}
    finally:
        db.closeConnection()


def request(op, structure, **options):
    expected = options.pop("expected_plan", None)
    body = {"contract": CONTRACT, "op": op, "structure": structure, "options": options}
    if expected is not None:
        body["expected_plan"] = expected
    return body


def as_python(response):
    """The response in the shape of the Python result."""
    if response["ok"]:
        return response["result"]
    return {"error": response["error"]["message"], "type": response["error"]["type"]}


def check(label, condition, detail=""):
    STEPS.append(label)
    if not condition:
        FAILURES.append(f"{label}: {detail}")
        print(f"FAIL {label}: {detail}")
    else:
        print(f"ok   {label}")


def same(label, python, rust):
    python = json.loads(json.dumps(python))
    check(label, python == rust, f"\npython={json.dumps(python, sort_keys=True)}\n"
                                 f"rust  ={json.dumps(rust, sort_keys=True)}")


def twin(backend, label, op, structure, **flags):
    """Python on its own connection, then Rust on the caller session of a restored copy."""
    backend.save()
    if backend.name == "sqlite" and backend.path.exists():
        borrowed = sqlite3.connect(backend.path, isolation_level=None)
        python = python_run(backend, op, structure, flags, connection=borrowed)
        borrowed.close()
    else:
        python = python_run(backend, op, structure, flags)
    python_dump = backend.dump()
    backend.restore()
    caller = (SqliteCaller if backend.name == "sqlite" else PgCaller)(backend)
    rust = as_python(session_run(backend, caller, request(op, structure, **flags)))
    caller.close()
    same(f"{backend.name} {label}", python, rust)
    check(f"{backend.name} {label} data", python_dump == backend.dump(), "data differs")
    return rust


def idle(backend, schema):
    base = model(schema, [{"name": "a", "dtype": "T"}, {"name": "b", "dtype": "T"}])
    extended = model(schema, [{"name": "a", "dtype": "T"}, {"name": "b", "dtype": "T"},
                              {"name": "note", "dtype": "T", "name_long": "Note ü"}])
    retyped = model(schema, [{"name": "a", "dtype": "T"}, {"name": "b", "dtype": "L"},
                             {"name": "note", "dtype": "T", "name_long": "Note ü"}])
    if backend.name == "postgres":
        backend.admin("CREATE DATABASE work")
    else:
        sqlite3.connect(backend.path).close()
    twin(backend, "idle create plan", "migration_plan", base)
    twin(backend, "idle create", "migrate", base)
    backend.execute(f"INSERT INTO {qualified(backend, schema)} (a, b) VALUES ('x', '1'), ('ñ', NULL)")
    twin(backend, "idle add column", "migrate", extended)
    twin(backend, "idle analyze", "migration_plan", retyped, analyze=True)
    plan = python_run(backend, "migration_plan", retyped, {"analyze": True})
    twin(backend, "idle convert with plan", "migrate", retyped, expected_plan=plan["plan_id"])
    twin(backend, "idle second plan", "migration_plan", retyped)
    caller = (SqliteCaller if backend.name == "sqlite" else PgCaller)(backend)
    catalog = session_run(backend, caller, {"contract": CONTRACT, "op": "catalog"})
    caller.close()
    db = database_for(backend.name, backend.connection(), application_schemas=backend.schemas)
    python_catalog = db.adapter.reader.get_json_struct(db.get_dbname(), backend.schemas)
    db.closeConnection()
    rust_catalog = catalog.get("result", {}).get("catalog", {})
    check(f"{backend.name} idle catalog database name",
          rust_catalog.get("root", {}).get("entity_name") == unreachable(backend)["dbname"])
    if rust_catalog.get("root"):
        rust_catalog["root"]["entity_name"] = python_catalog["root"]["entity_name"]
    same(f"{backend.name} idle catalog", {"catalog": python_catalog}, {"catalog": rust_catalog})
    return retyped


def qualified(backend, schema, table="items"):
    return f'"{table}"' if backend.name == "sqlite" else f'"{schema}"."{table}"'


def columns(backend, schema):
    if backend.name == "sqlite":
        with sqlite3.connect(backend.path) as db:
            return [row[1] for row in db.execute('PRAGMA table_info("items")')]
    with psycopg.connect(**backend.connection()) as db:
        return [row[0] for row in db.execute(
            "SELECT column_name FROM information_schema.columns WHERE table_schema=%s "
            "AND table_name='items' ORDER BY ordinal_position", (schema,))]


def caller_tx(backend, schema, current):
    target_model = model(schema, [{"name": "a", "dtype": "T"}, {"name": "b", "dtype": "L"},
                                  {"name": "note", "dtype": "T", "name_long": "Note ü"},
                                  {"name": "extra", "dtype": "T"}])
    for end in ("rollback", "commit"):
        caller = (SqliteCaller if backend.name == "sqlite" else PgCaller)(backend)
        caller.batch("BEGIN")
        caller.batch("CREATE TEMP TABLE scratch (v TEXT)")
        caller.batch("INSERT INTO scratch VALUES ('kept')")
        caller.batch(f"INSERT INTO {qualified(backend, schema)} (a, b) VALUES ('tx', 7)")
        response = session_run(backend, caller, request("migrate", target_model))
        check(f"{backend.name} caller_tx {end} ok", response["ok"], json.dumps(response))
        check(f"{backend.name} caller_tx {end} still in transaction", caller.in_transaction())
        check(f"{backend.name} caller_tx {end} temp table",
              caller.query("SELECT v FROM scratch", []) == [["kept"]])
        sql = [step["sql"] for step in caller.statements if step["step"] == "batch"]
        check(f"{backend.name} caller_tx {end} savepoint",
              "SAVEPOINT asqueel_migration" in sql
              and not any(text.strip().upper() in ("COMMIT", "ROLLBACK", "BEGIN") for text in sql),
              json.dumps(sql))
        caller.batch(end.upper())
        caller.close()
        expected = ["a", "b", "note", "extra"] if end == "commit" else ["a", "b", "note"]
        check(f"{backend.name} caller_tx {end} columns", columns(backend, schema) == expected,
              json.dumps(columns(backend, schema)))
    return target_model


def locks(backend, schema, current):
    """The conversion locks stay until the caller commits."""
    target = model(schema, [{"name": "a", "dtype": "T"}, {"name": "b", "dtype": "T"},
                            {"name": "note", "dtype": "T", "name_long": "Note ü"},
                            {"name": "extra", "dtype": "T"}])
    plan = python_run(backend, "migration_plan", target, {"analyze": True})
    caller = PgCaller(backend)
    caller.batch("BEGIN")
    response = session_run(backend, caller, request("migrate", target, expected_plan=plan["plan_id"]))
    check("postgres locks ok", response["ok"], json.dumps(response))
    pid = caller.connection.info.backend_pid
    with psycopg.connect(**backend.connection(), autocommit=True) as other:
        held = other.execute(
            "SELECT c.relname, l.mode FROM pg_locks l JOIN pg_class c ON c.oid = l.relation "
            "WHERE l.pid = %s AND l.mode = 'AccessExclusiveLock' AND c.relname = 'items'",
            (pid,)).fetchall()
        check("postgres locks held until commit", held == [("items", "AccessExclusiveLock")],
              json.dumps(held))
        backends = other.execute(
            "SELECT count(*) FROM pg_stat_activity WHERE datname = 'work' AND pid <> pg_backend_pid()"
        ).fetchone()[0]
        check("postgres locks single session", backends == 1, f"{backends} sessions")
    caller.batch("COMMIT")
    with psycopg.connect(**backend.connection(), autocommit=True) as other:
        held = other.execute("SELECT count(*) FROM pg_locks WHERE pid = %s AND mode = "
                             "'AccessExclusiveLock'", (pid,)).fetchone()[0]
    check("postgres locks released by commit", held == 0, f"{held} locks")
    caller.close()
    return target


def failure(backend, schema, current):
    """A DDL error rolls back to the savepoint; the caller's transaction stays usable."""
    target = model(schema, [{"name": "a", "dtype": "T"}, {"name": "b", "dtype": "L"},
                            {"name": "note", "dtype": "T", "name_long": "Note ü"},
                            {"name": "extra", "dtype": "T"}], unique="a")
    backend.execute(f"INSERT INTO {qualified(backend, schema)} (a) VALUES ('dup'), ('dup')")
    backend.save()
    python = python_run(backend, "migrate", target, {})
    backend.restore()
    caller = (SqliteCaller if backend.name == "sqlite" else PgCaller)(backend)
    rust = as_python(session_run(backend, caller, request("migrate", target)))
    same(f"{backend.name} failure idle", python, rust)
    caller.batch("BEGIN")
    caller.batch("CREATE TEMP TABLE scratch (v TEXT)")
    response = session_run(backend, caller, request("migrate", target))
    check(f"{backend.name} failure in transaction refused", not response["ok"], json.dumps(response))
    check(f"{backend.name} failure transaction usable", caller.in_transaction()
          and caller.query("SELECT count(*) FROM scratch", []) == [[0]])
    caller.batch("ROLLBACK")
    caller.close()
    backend.execute(f"DELETE FROM {qualified(backend, schema)} WHERE a = 'dup'")


def rebuild(backend, schema):
    """SQLite: a rebuild inside the caller's transaction needs the pragma off first."""
    target = model(schema, [{"name": "a", "dtype": "T"}, {"name": "b", "dtype": "T"},
                            {"name": "note", "dtype": "T", "name_long": "Note ü"},
                            {"name": "extra", "dtype": "T"}])
    plan = python_run(backend, "migration_plan", target, {"analyze": True})
    caller = SqliteCaller(backend)
    caller.batch("BEGIN")
    response = session_run(backend, caller, request("migrate", target, expected_plan=plan["plan_id"]))
    check("sqlite rebuild in transaction refused with foreign keys on",
          not response["ok"] and "foreign_keys=OFF" in response["error"]["message"], json.dumps(response))
    caller.batch("ROLLBACK")
    caller.close()
    caller = SqliteCaller(backend, foreign_keys=False)
    caller.batch("BEGIN")
    response = session_run(backend, caller, request("migrate", target, expected_plan=plan["plan_id"]))
    check("sqlite rebuild in transaction with foreign keys off", response["ok"], json.dumps(response))
    check("sqlite rebuild still in transaction", caller.in_transaction())
    caller.batch("COMMIT")
    caller.close()
    with sqlite3.connect(backend.path) as db:
        declared = [row[2] for row in db.execute('PRAGMA table_info("items")')]
    check("sqlite rebuild committed", declared[1].upper() == "TEXT", json.dumps(declared))


def reservation(backend, schema):
    """SQLite: another connection that holds the write reservation stops the migration."""
    target = model(schema, [{"name": "a", "dtype": "T"}, {"name": "b", "dtype": "T"},
                            {"name": "note", "dtype": "T", "name_long": "Note ü"},
                            {"name": "extra", "dtype": "T"}])
    plan = python_run(backend, "migration_plan", target, {"analyze": True})
    other = sqlite3.connect(backend.path, isolation_level=None)
    other.execute("BEGIN IMMEDIATE")
    caller = SqliteCaller(backend)
    response = session_run(backend, caller, request("migrate", target, expected_plan=plan["plan_id"]))
    check("sqlite reservation blocks", not response["ok"]
          and "locked" in response["error"]["message"], json.dumps(response))
    check("sqlite reservation caller idle", not caller.in_transaction())
    caller.close()
    other.execute("ROLLBACK")
    other.close()


def contract(backend):
    caller = (SqliteCaller if backend.name == "sqlite" else PgCaller)(backend)
    response = session_run(backend, caller, {"contract": "asqueel-migration/0", "op": "catalog"})
    check(f"{backend.name} contract version", response["error"]["type"] == "ContractError"
          and "asqueel-migration/1" in response["error"]["message"], json.dumps(response))
    response = session_run(backend, caller, {"contract": CONTRACT, "op": "migrate"})
    check(f"{backend.name} contract structure required",
          response["error"]["type"] == "ContractError", json.dumps(response))
    response = session_run(backend, caller, {"contract": CONTRACT, "op": "migration_plan",
                                             "structure": {"db": "x"}, "options": {"bogus": True}})
    check(f"{backend.name} contract unknown option",
          response["error"]["type"] == "ContractError", json.dumps(response))
    check(f"{backend.name} contract no statements", caller.statements == [],
          json.dumps(caller.statements))
    caller.close()


def main():
    with TemporaryDirectory() as directory:
        root = Path(directory)
        sqlite = Sqlite(root)
        contract(sqlite)
        current = idle(sqlite, "main")
        current = caller_tx(sqlite, "main", current)
        failure(sqlite, "main", current)
        reservation(sqlite, "main")
        rebuild(sqlite, "main")
        with cluster(root) as server:
            postgres = Postgres(server, "sales")
            current = idle(postgres, "sales")
            contract(postgres)
            current = caller_tx(postgres, "sales", current)
            failure(postgres, "sales", current)
            locks(postgres, "sales", current)
    print(f"{len(STEPS)} checks, {len(FAILURES)} failures")
    if FAILURES:
        raise SystemExit(1)


if __name__ == "__main__":
    main()
