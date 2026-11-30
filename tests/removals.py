"""Compare removals (allow_removals) of Python asqueel-migration and Rust on SQLite and PostgreSQL.

Run after cargo build, with the Python reference (v0.4.0 or later) on PYTHONPATH.
PostgreSQL runs in a disposable cluster: initdb and pg_ctl must be on PATH.
For each case both engines plan the same database. The script compares the
statements, the skipped changes, the data after apply and the next plan.
"""
import copy
import json
import re
import shutil
import sqlite3
import subprocess
from pathlib import Path
from tempfile import TemporaryDirectory

import psycopg
from psycopg.conninfo import make_conninfo

from asqueel_migration import apply_migration, database_for, plan_migration

PROJECT = Path(__file__).resolve().parents[1]
RUST = PROJECT / "target/debug/asqueel-migration-rs"
FIXTURES = {"sqlite": PROJECT / "tests/fixtures/removals.json",
            "postgres": PROJECT / "tests/fixtures/removals_postgres.json"}
SCHEMA = {"sqlite": "main", "postgres": "alfa"}
ROWS = ("INSERT INTO {s}.region (id, name) VALUES (1, 'north')",
        "INSERT INTO {s}.customer (id, region_id, name) VALUES (10, 1, 'acme')",
        "INSERT INTO {s}.note (id, customer_id) VALUES (100, 10)")


def only(model, schema, names):
    model = copy.deepcopy(model)
    tables = model["root"]["schemas"][schema]["tables"]
    for name in list(tables):
        if name not in names:
            del tables[name]
    return model


def without_customer(model, schema, key):
    model = copy.deepcopy(model)
    model["root"]["schemas"][schema]["tables"]["customer"][key] = {}
    return model


def cases(model, schema):
    """Name, setup SQL, desired structure. Same cases as Python tests/test_removals.py."""
    return [
        ("no allow_removals", [], only(model, schema, ["region"]), False),
        ("removed index", [], without_customer(model, schema, "indexes"), True),
        ("removed foreign key", [], without_customer(model, schema, "relations"), True),
        ("removed tables", [], only(model, schema, ["region"]), True),
        ("referenced table", [f"DELETE FROM {schema}.note", f"DELETE FROM {schema}.customer"],
         without_customer(only(model, schema, ["customer", "note"]), schema, "relations"), True),
        ("removed column", [f"ALTER TABLE {schema}.region ADD COLUMN code TEXT"], model, True),
    ]


def statements(sql):
    return [part.strip() for part in re.split(r";\s*\n|;\s*$", sql) if part.strip()]


class Sqlite:
    name = "sqlite"

    def __init__(self, root):
        self.root = root

    def target(self, label):
        return self.root / f"{label}.db"

    def execute(self, label, sqls):
        with sqlite3.connect(self.target(label)) as db:
            for sql in sqls:
                db.execute(sql)

    def python(self, label):
        return database_for("sqlite", {"dbname": str(self.target(label))}, application_schemas=["main"])

    def rust_args(self, label):
        return [str(self.target(label))]

    def state(self, label):
        with sqlite3.connect(self.target(label)) as db:
            tables = [row[0] for row in db.execute(
                "SELECT name FROM sqlite_schema WHERE type='table' ORDER BY name")]
            return {table: (db.execute(f'SELECT name FROM pragma_table_info("{table}")').fetchall(),
                            db.execute(f'SELECT * FROM "{table}" ORDER BY 1').fetchall())
                    for table in tables}


class Postgres:
    name = "postgres"

    def __init__(self, server):
        self.server = server

    def params(self, label):
        return {**self.server, "dbname": label.replace(" ", "_")}

    def create(self, label):
        with psycopg.connect(**self.server, dbname="postgres", autocommit=True) as db:
            db.execute(f'CREATE DATABASE "{self.params(label)["dbname"]}"')

    def execute(self, label, sqls):
        with psycopg.connect(**self.params(label)) as db:
            for sql in sqls:
                db.execute(sql)

    def python(self, label):
        return database_for("postgres", self.params(label), application_schemas=["alfa"])

    def rust_args(self, label):
        return ["--postgres", make_conninfo(**self.params(label))]

    def state(self, label):
        with psycopg.connect(**self.params(label)) as db:
            tables = [row[0] for row in db.execute(
                "SELECT tablename FROM pg_tables WHERE schemaname='alfa' ORDER BY tablename")]
            return {table: (db.execute("""SELECT column_name FROM information_schema.columns
                                WHERE table_schema='alfa' AND table_name=%s ORDER BY ordinal_position""",
                                       (table,)).fetchall(),
                            db.execute(f'SELECT * FROM alfa."{table}" ORDER BY 1').fetchall())
                    for table in tables}


def python(backend, label, op, model, allow_removals):
    db = backend.python(label)
    try:
        plan = plan_migration(db, model, allow_removals=allow_removals)
        if op == "apply":
            result = apply_migration(db, model, expected_plan=plan["plan_id"], allow_removals=allow_removals)
            assert result["verified"], result
        return statements(plan["sql"]), [change["warning"] for change in plan["skipped_changes"]]
    finally:
        db.closeConnection()


def rust(backend, label, op, model, allow_removals, root):
    path = root / f"{label}.json"
    path.write_text(json.dumps(model))
    flags = ["--allow-removals"] if allow_removals else []
    process = subprocess.run([RUST, op, *backend.rust_args(label), *flags, path],
                             capture_output=True, text=True)
    assert process.returncode == 0, process.stderr
    result = json.loads(process.stdout)
    return result["statements"], result["blocked"]


def compare(backend, root):
    schema = SCHEMA[backend.name]
    model = json.loads(FIXTURES[backend.name].read_text())
    differences = 0
    for index, (case, setup, desired, allow_removals) in enumerate(cases(model, schema)):
        labels = {engine: f"{backend.name} {index} {engine}" for engine in ("python", "rust")}
        for label in labels.values():
            if backend.name == "postgres":
                backend.create(label)
            python(backend, label, "apply", model, False)
            backend.execute(label, [sql.format(s=schema) for sql in ROWS] + setup)
        planned = {"python": python(backend, labels["python"], "plan", desired, allow_removals),
                   "rust": rust(backend, labels["rust"], "plan", desired, allow_removals, root)}
        same = planned["python"] == planned["rust"]
        states = {}
        if same and not planned["python"][1]:
            python(backend, labels["python"], "apply", desired, allow_removals)
            rust(backend, labels["rust"], "apply", desired, allow_removals, root)
            states = {engine: backend.state(label) for engine, label in labels.items()}
            replans = {"python": python(backend, labels["python"], "plan", desired, allow_removals),
                       "rust": rust(backend, labels["rust"], "plan", desired, allow_removals, root)}
            same = states["python"] == states["rust"] and replans["python"] == replans["rust"] == ([], [])
        if not same:
            differences += 1
            print(f"{backend.name} {case}: DIFF\n  python {planned['python']}\n  rust   {planned['rust']}")
            if states:
                print(f"  python state {states['python']}\n  rust state   {states['rust']}")
        else:
            print(f"{backend.name} {case}: same plan {planned['python']}")
    return differences


def main():
    if not all(shutil.which(cmd) for cmd in ("initdb", "pg_ctl")):
        raise SystemExit("PostgreSQL initdb and pg_ctl must be on PATH")
    with TemporaryDirectory(prefix="asqrm-", dir="/tmp") as tmp:
        root = Path(tmp)
        differences = compare(Sqlite(root), root)
        data = root / "cluster"
        subprocess.run(["initdb", "-D", data, "-A", "trust", "--no-locale", "-E", "UTF8", "-U", "removals"],
                       check=True, stdout=subprocess.DEVNULL)
        ctl = ["pg_ctl", "-D", str(data), "-w"]
        subprocess.run([*ctl, "-l", root / "postgres.log", "-o", f"-k {root} -p 5432 -c listen_addresses=''",
                        "start"], check=True, stdout=subprocess.DEVNULL)
        try:
            differences += compare(Postgres({"host": str(root), "port": "5432", "user": "removals"}), root)
        finally:
            subprocess.run([*ctl, "-m", "fast", "stop"], check=True, stdout=subprocess.DEVNULL)
    if differences:
        raise SystemExit(f"{differences} case(s) differ")
    print("Python and Rust agree on every removal case.")


if __name__ == "__main__":
    main()
