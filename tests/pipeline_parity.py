"""Compare the Rust port with the Python reference asqueel-migration 0.4.0.

Run after `cargo build --example service`, with the Python reference on the
import path. PostgreSQL runs in a disposable cluster: initdb and pg_ctl must
be on PATH, and LC_ALL must name a valid locale.

Each step runs twice on the same database. The script keeps a copy of the
database, runs Python, reads the result and the data, restores the copy, and
runs Rust. The plan and apply results must be equal, including `plan_id`, and
the data after the step must be equal.
"""
import copy
import json
import shutil
import sqlite3
import subprocess
from contextlib import contextmanager
from pathlib import Path
from tempfile import TemporaryDirectory

import psycopg
from psycopg import sql

from asqueel_migration import JsonStructureProducer, apply_migration, database_for, plan_migration
PROJECT = Path(__file__).resolve().parents[1]
SERVICE = PROJECT / "target/debug/examples/service"
FIXTURES = PROJECT / "tests/fixtures"


@contextmanager
def cluster(root):
    """Start a disposable PostgreSQL cluster with a private Unix socket only."""
    data = root / "cluster"
    subprocess.run(["initdb", "-D", data, "-A", "trust", "--no-locale", "-E", "UTF8", "-U", "parity"],
                   check=True, stdout=subprocess.DEVNULL)
    log = root / "postgres.log"
    ctl = ["pg_ctl", "-D", str(data), "-w"]
    start = subprocess.run([*ctl, "-l", log, "-o", f"-k {root} -p 5432 -c listen_addresses=''", "start"],
                           capture_output=True, text=True)
    if start.returncode:
        raise RuntimeError(start.stderr + (log.read_text() if log.exists() else ""))
    try:
        yield {"host": str(root), "port": "5432", "user": "parity"}
    finally:
        subprocess.run([*ctl, "-m", "fast", "stop"], check=True, stdout=subprocess.DEVNULL)


def python_run(backend, op, model, flags):
    db = database_for(backend.name, backend.connection(), application_schemas=backend.schemas)
    try:
        plan = plan_migration(db, model, **flags)
        if op == "plan":
            return plan
        return apply_migration(db, model, expected_plan=plan["plan_id"], **flags)
    except Exception as error:  # noqa: BLE001 - the message is compared with Rust
        return {"error": str(error)}
    finally:
        db.closeConnection()


def rust_run(backend, op, model, flags):
    job = {"backend": backend.name, "connection": backend.connection(),
           "application_schemas": backend.schemas, "structure": model, "op": op, **flags}
    process = subprocess.run([SERVICE], input=json.dumps(job), capture_output=True, text=True)
    if process.returncode and not process.stdout:
        raise AssertionError(process.stderr)
    return json.loads(process.stdout)


def same_error(python, rust):
    """Driver messages differ; the migrator part of the message must be equal."""
    if python == rust:
        return True
    prefix = "migration phase "
    return python.startswith(prefix) and python.split("): ")[0] == rust.split("): ")[0]


def twin(backend, label, op, model, **flags):
    backend.save()
    python = json.loads(json.dumps(python_run(backend, op, model, flags)))
    python_data = backend.dump()
    backend.restore()
    rust = rust_run(backend, op, model, flags)
    rust_data = backend.dump()
    if "error" in python or "error" in rust:
        assert "error" in python and "error" in rust, (label, python, rust)
        assert same_error(python["error"], rust["error"]), (label, python["error"], rust["error"])
    else:
        assert python == rust, (label, json.dumps(python, indent=1), json.dumps(rust, indent=1))
    assert python_data == rust_data, (label, python_data, rust_data)
    summary = rust.get("error") or (f"{len(rust['sql'].splitlines())} SQL lines, "
                                    f"{len(rust['skipped'])} skipped")
    print(f"  {backend.name:8} {label:42} {op:5} {summary[:90]}")
    return rust


class Sqlite:
    name = "sqlite"
    schemas = ["main"]

    def __init__(self, root):
        self.path = root / "work.db"
        self.copy = root / "copy.db"
        self.existed = False

    def connection(self):
        return {"dbname": str(self.path)}

    def save(self):
        self.existed = self.path.exists()
        if self.existed:
            shutil.copyfile(self.path, self.copy)

    def restore(self):
        if self.existed:
            shutil.copyfile(self.copy, self.path)
        else:
            self.path.unlink(missing_ok=True)

    def reset(self):
        self.path.unlink(missing_ok=True)

    def execute(self, *statements):
        with sqlite3.connect(self.path) as db:
            for statement in statements:
                db.execute(statement)

    def dump(self):
        if not self.path.exists():
            return None
        with sqlite3.connect(self.path) as db:
            objects = db.execute("SELECT type, name, sql FROM sqlite_schema ORDER BY name").fetchall()
            rows = {}
            for (name,) in db.execute("SELECT name FROM sqlite_schema WHERE type='table' ORDER BY name"):
                rows[name] = db.execute(f'SELECT *, typeof(rowid) FROM "{name}" ORDER BY rowid').fetchall()
        return objects, rows


class Postgres:
    name = "postgres"

    def __init__(self, server, schema):
        self.server = server
        self.schemas = [schema]
        self.existed = False

    def connection(self):
        return {**self.server, "dbname": "work"}

    def admin(self, statement):
        with psycopg.connect(**self.server, dbname="postgres", autocommit=True) as db:
            db.execute(statement)

    def exists(self, name):
        with psycopg.connect(**self.server, dbname="postgres") as db:
            return bool(db.execute("SELECT 1 FROM pg_database WHERE datname=%s", (name,)).fetchone())

    def save(self):
        self.existed = self.exists("work")
        self.admin("DROP DATABASE IF EXISTS copy")
        if self.existed:
            self.admin("CREATE DATABASE copy TEMPLATE work")

    def restore(self):
        self.admin("DROP DATABASE IF EXISTS work")
        if self.existed:
            self.admin("CREATE DATABASE work TEMPLATE copy")

    def reset(self):
        self.admin("DROP DATABASE IF EXISTS work")

    def execute(self, *statements):
        with psycopg.connect(**self.connection()) as db:
            for statement in statements:
                db.execute(statement)

    def dump(self):
        if not self.exists("work"):
            return None
        with psycopg.connect(**self.connection()) as db:
            columns = db.execute("""SELECT table_schema, table_name, column_name, data_type,
                character_maximum_length, numeric_precision, numeric_scale, is_nullable, column_default
                FROM information_schema.columns WHERE table_schema = ANY(%s)
                ORDER BY 1, 2, ordinal_position""", (self.schemas,)).fetchall()
            constraints = db.execute("""SELECT n.nspname, c.conname, pg_get_constraintdef(c.oid)
                FROM pg_constraint c JOIN pg_namespace n ON n.oid = c.connamespace
                WHERE n.nspname = ANY(%s) ORDER BY 1, 2""", (self.schemas,)).fetchall()
            indexes = db.execute("""SELECT schemaname, indexname, indexdef FROM pg_indexes
                WHERE schemaname = ANY(%s) ORDER BY 1, 2""", (self.schemas,)).fetchall()
            comments = db.execute("""SELECT c.relname, a.attname, col_description(c.oid, a.attnum)
                FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
                JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum > 0
                WHERE n.nspname = ANY(%s) AND col_description(c.oid, a.attnum) IS NOT NULL
                ORDER BY 1, 2""", (self.schemas,)).fetchall()
            rows = {}
            for schema, table in db.execute("""SELECT schemaname, tablename FROM pg_tables
                    WHERE schemaname = ANY(%s) ORDER BY 1, 2""", (self.schemas,)).fetchall():
                query = sql.SQL("SELECT * FROM {}.{} ORDER BY 1").format(sql.Identifier(schema), sql.Identifier(table))
                rows[f"{schema}.{table}"] = [tuple(map(str, row)) for row in db.execute(query).fetchall()]
            sequences = db.execute("SELECT schemaname, sequencename, last_value FROM pg_sequences ORDER BY 1, 2").fetchall()
        return columns, constraints, indexes, comments, rows, sequences


def upgraded(model, schema):
    model = copy.deepcopy(model)
    columns = model["root"]["schemas"][schema]["tables"]["customer"]["columns"]
    for name, attrs in [("note", {}), ("status", {"notnull": True, "sqldefault": "'active'"})]:
        columns[name] = {**columns["name"], "entity_name": name, "column_name": name,
                         "attributes": {"dtype": "T", **attrs}}
    return model


def retyped(model, schema, table, column, **attributes):
    model = copy.deepcopy(model)
    model["root"]["schemas"][schema]["tables"][table]["columns"][column]["attributes"].update(attributes)
    return model


def customer_invoice(backend, fixture, schema):
    backend.reset()
    initial = json.loads((FIXTURES / fixture).read_text())
    twin(backend, "initial on a missing database", "plan", initial)
    twin(backend, "initial on a missing database", "apply", initial)
    backend.execute(f"INSERT INTO {schema}.customer(id, name) VALUES ('a', 'Èva'), ('b', NULL)",
                    f"INSERT INTO {schema}.invoice(id, customer_id, total) VALUES (7, 'a', 42.50)")
    twin(backend, "aligned", "plan", initial)
    twin(backend, "aligned", "apply", initial)
    newer = upgraded(initial, schema)
    twin(backend, "add columns", "plan", newer)
    twin(backend, "add columns", "apply", newer)
    twin(backend, "aligned after add", "plan", newer)
    twin(backend, "stale plan of older model", "plan", initial)
    with_removals = {"allow_removals": True}
    twin(backend, "remove added columns", "plan", initial, **with_removals)
    twin(backend, "remove added columns", "apply", initial, **with_removals)


def conversions(backend, fixture, schema):
    initial = json.loads((FIXTURES / fixture).read_text())
    as_integer = retyped(initial, schema, "customer", "name", dtype="I")
    for mode in ({}, {"force": True}, {"backup": True}):
        backend.reset()
        twin(backend, "conversion base", "apply", initial)
        backend.execute(f"INSERT INTO {schema}.customer(id, name) VALUES ('a', '42'), ('b', NULL), ('c', '0042')")
        label = "T -> I with a lost value " + (next(iter(mode)) if mode else "strict")
        twin(backend, label, "plan", as_integer, **mode)
        twin(backend, label, "apply", as_integer, **mode)
        twin(backend, label + ", next plan", "plan", as_integer, **mode)
    backend.execute(f"UPDATE {schema}.customer SET name = '9' WHERE id = 'c'")
    twin(backend, "T -> I exact", "apply", as_integer)
    twin(backend, "I -> T", "apply", initial)


def removals(backend, fixture, schema):
    model = json.loads((FIXTURES / fixture).read_text())
    tables = model["root"]["schemas"][schema]["tables"]

    def only(names):
        result = copy.deepcopy(model)
        for name in list(result["root"]["schemas"][schema]["tables"]):
            if name not in names:
                del result["root"]["schemas"][schema]["tables"][name]
        return result

    def without(source, key):
        result = copy.deepcopy(source)
        result["root"]["schemas"][schema]["tables"]["customer"][key] = {}
        return result

    cases = [
        ("no allow_removals", [], only(["region"]), False),
        ("removed index", [], without(model, "indexes"), True),
        ("removed foreign key", [], without(model, "relations"), True),
        ("removed tables", [], only(["region"]), True),
        ("referenced table", [f"DELETE FROM {schema}.note", f"DELETE FROM {schema}.customer"],
         without(only(["customer", "note"]), "relations"), True),
        ("removed column", [f"ALTER TABLE {schema}.region ADD COLUMN code TEXT"], model, True),
    ]
    assert set(tables) >= {"region", "customer", "note"}
    for label, setup, desired, allow in cases:
        backend.reset()
        twin(backend, f"removals base ({label})", "apply", model)
        backend.execute(f"INSERT INTO {schema}.region (id, name) VALUES (1, 'north')",
                        f"INSERT INTO {schema}.customer (id, region_id, name) VALUES (10, 1, 'acme')",
                        f"INSERT INTO {schema}.note (id, customer_id) VALUES (100, 10)", *setup)
        twin(backend, label, "plan", desired, allow_removals=allow)
        twin(backend, label, "apply", desired, allow_removals=allow)


def sequences(backend):
    source = {"db": "work", "schemas": [
        {"name": "billing", "tables": [{"name": "invoice", "pkey": "id", "comment": "bills",
            "columns": [{"name": "id", "dtype": "serial"}, {"name": "owner", "dtype": "I", "comment": "who"}],
            "relations": [{"columns": ["owner"], "related_schema": "people", "related_table": "customer",
                           "related_columns": ["id"], "deferrable": True, "initially_deferred": True}],
            "indexes": [{"columns": ["owner"], "name": "invoice_owner"}],
            "constraints": [{"type": "CHECK", "name": "owner_positive", "check_clause": "(owner > 0)"}]}]},
        {"name": "people", "tables": [{"name": "customer", "pkey": "id",
            "columns": [{"name": "id", "dtype": "serial4"}, {"name": "code", "dtype": "A", "size": "0:5", "unique": True}]}]},
    ]}
    model = JsonStructureProducer(source).get_json_struct()
    backend.reset()
    twin(backend, "serial, serial4, deferred FK, CHECK", "apply", model)
    backend.execute("INSERT INTO people.customer(code) VALUES ('x')", "INSERT INTO billing.invoice(owner) VALUES (1)")
    twin(backend, "serial aligned", "plan", model)
    wider = copy.deepcopy(source)
    wider["schemas"][1]["tables"][0]["columns"][1]["size"] = "0:12"
    wider["schemas"][0]["tables"][0]["indexes"][0]["unique"] = True
    twin(backend, "varchar widening, index change", "apply", JsonStructureProducer(wider).get_json_struct())


def main():
    with TemporaryDirectory(prefix="asqpp-", dir="/tmp") as tmp:
        root = Path(tmp)
        sqlite = Sqlite(root)
        customer_invoice(sqlite, "customer_invoice.json", "main")
        conversions(sqlite, "customer_invoice.json", "main")
        removals(sqlite, "removals.json", "main")
        with cluster(root) as server:
            postgres = Postgres(server, "app")
            customer_invoice(postgres, "customer_invoice_postgres.json", "app")
            conversions(postgres, "customer_invoice_postgres.json", "app")
            removals(Postgres(server, "alfa"), "removals_postgres.json", "alfa")
            postgres.schemas = ["billing", "people"]
            sequences(postgres)
    print("Python and Rust agree on every step.")


if __name__ == "__main__":
    main()
