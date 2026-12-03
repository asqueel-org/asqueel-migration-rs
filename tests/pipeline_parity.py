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
import socket
import sqlite3
import subprocess
import time
from contextlib import contextmanager
from pathlib import Path
from tempfile import TemporaryDirectory

import duckdb
import psycopg
import pymssql
import pymysql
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


class Duckdb:
    name = "duckdb"
    schemas = ["alfa"]

    def __init__(self, root):
        self.path = root / "data" / "work.duckdb"
        self.copy = root / "copy.duckdb"
        self.existed = False

    def connection(self):
        return {"dbname": str(self.path)}

    def save(self):
        self.existed = self.path.exists()
        if self.existed:
            shutil.copyfile(self.path, self.copy)

    def restore(self):
        Path(f"{self.path}.wal").unlink(missing_ok=True)
        if self.existed:
            shutil.copyfile(self.copy, self.path)
        else:
            self.path.unlink(missing_ok=True)

    def reset(self):
        Path(f"{self.path}.wal").unlink(missing_ok=True)
        self.path.unlink(missing_ok=True)

    def execute(self, *statements):
        with duckdb.connect(str(self.path)) as db:
            for statement in statements:
                db.execute(statement)

    def dump(self):
        if not self.path.exists():
            return None
        with duckdb.connect(str(self.path)) as db:
            columns = db.execute("""SELECT schema_name, table_name, column_name, data_type, is_nullable,
                column_default, comment FROM duckdb_columns() WHERE schema_name = 'alfa'
                ORDER BY table_name, column_index""").fetchall()
            constraints = db.execute("""SELECT table_name, constraint_type, constraint_text
                FROM duckdb_constraints() WHERE schema_name = 'alfa' ORDER BY 1, 2, 3""").fetchall()
            indexes = db.execute("""SELECT table_name, index_name, sql FROM duckdb_indexes()
                WHERE schema_name = 'alfa' ORDER BY 1, 2""").fetchall()
            tables = db.execute("""SELECT table_name, comment FROM duckdb_tables()
                WHERE schema_name = 'alfa' ORDER BY 1""").fetchall()
            sequences = db.execute("SELECT schema_name, sequence_name, last_value FROM duckdb_sequences() ORDER BY 1, 2").fetchall()
            rows = {name: [tuple(map(str, row)) for row in db.execute(f'SELECT * FROM alfa."{name}" ORDER BY 1').fetchall()]
                    for name, _ in tables}
        return columns, constraints, indexes, tables, sequences, rows


@contextmanager
def mysql_server():
    """Start a disposable mysql:8 container on a free local port."""
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    password = "parity"
    container = subprocess.run(["docker", "run", "-d", "--rm", "-e", f"MYSQL_ROOT_PASSWORD={password}",
                                "-p", f"127.0.0.1:{port}:3306", "mysql:8"],
                               check=True, capture_output=True, text=True).stdout.strip()
    conf = {"host": "127.0.0.1", "port": port, "user": "root", "password": password}
    try:
        deadline = time.monotonic() + 180
        while True:
            try:
                pymysql.connect(**conf).close()
                break
            except pymysql.err.MySQLError:
                if time.monotonic() > deadline:
                    raise
                time.sleep(2)
        yield container, conf
    finally:
        subprocess.run(["docker", "rm", "-f", container], capture_output=True)


class Mysql:
    name = "mysql"
    schemas = ["alfa"]
    databases = ("work", "alfa")

    def __init__(self, container, conf):
        self.container = container
        self.conf = conf
        self.copy = None

    def connection(self):
        return {**self.conf, "dbname": "work"}

    def client(self, *args, stdin=None):
        return subprocess.run(["docker", "exec", "-i", self.container, *args, "-uroot", f"-p{self.conf['password']}"],
                              input=stdin, capture_output=True, text=True, check=True).stdout

    def existing(self):
        with pymysql.connect(**self.conf) as db, db.cursor() as cursor:
            cursor.execute("SHOW DATABASES")
            return [name for (name,) in cursor.fetchall() if name in self.databases]

    def save(self):
        names = self.existing()
        self.copy = self.client("mysqldump", "--routines", "--databases", *names) if names else ""

    def reset(self):
        with pymysql.connect(**self.conf, autocommit=True) as db, db.cursor() as cursor:
            cursor.execute("SET FOREIGN_KEY_CHECKS = 0")
            for name in self.databases:
                cursor.execute(f"DROP DATABASE IF EXISTS `{name}`")

    def restore(self):
        self.reset()
        if self.copy:
            self.client("mysql", stdin=self.copy)

    def execute(self, *statements):
        with pymysql.connect(**self.conf, autocommit=True) as db, db.cursor() as cursor:
            for statement in statements:
                cursor.execute(statement)

    def dump(self):
        names = self.existing()
        if not names:
            return None
        with pymysql.connect(**self.conf) as db, db.cursor() as cursor:
            result = {}
            for name in names:
                cursor.execute(f"SHOW TABLES FROM `{name}`")
                for (table,) in cursor.fetchall():
                    cursor.execute(f"SHOW CREATE TABLE `{name}`.`{table}`")
                    create = cursor.fetchone()[1]
                    cursor.execute(f"SELECT * FROM `{name}`.`{table}` ORDER BY 1")
                    result[f"{name}.{table}"] = (create, [tuple(map(str, row)) for row in cursor.fetchall()])
        return result


@contextmanager
def mssql_server():
    """Start a disposable SQL Server 2022 container on a free local port."""
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    password = "Parity!Passw0rd"
    container = subprocess.run(["docker", "run", "-d", "--rm", "-e", "ACCEPT_EULA=Y",
                                "-e", f"MSSQL_SA_PASSWORD={password}", "-p", f"127.0.0.1:{port}:1433",
                                "mcr.microsoft.com/mssql/server:2022-latest"],
                               check=True, capture_output=True, text=True).stdout.strip()
    conf = {"server": "127.0.0.1", "port": str(port), "user": "sa", "password": password}
    try:
        deadline = time.monotonic() + 240
        while True:
            try:
                pymssql.connect(**conf, database="master").close()
                break
            except pymssql.Error:
                if time.monotonic() > deadline:
                    raise
                time.sleep(3)
        yield conf
    finally:
        subprocess.run(["docker", "rm", "-f", container], capture_output=True)


class Mssql:
    name = "mssql"
    schemas = ["alfa"]

    def __init__(self, conf):
        self.conf = conf
        self.existed = False

    def connection(self):
        return {**self.conf, "dbname": "work"}

    def admin(self, *statements):
        with pymssql.connect(**self.conf, database="master", autocommit=True) as db, db.cursor() as cursor:
            for statement in statements:
                cursor.execute(statement)

    def exists(self):
        with pymssql.connect(**self.conf, database="master") as db, db.cursor() as cursor:
            cursor.execute("SELECT count(*) FROM sys.databases WHERE name = 'work'")
            return bool(cursor.fetchone()[0])

    def save(self):
        self.existed = self.exists()
        if self.existed:
            self.admin("BACKUP DATABASE [work] TO DISK = '/tmp/parity.bak' WITH INIT, COPY_ONLY")

    def reset(self):
        self.admin("IF DB_ID('work') IS NOT NULL ALTER DATABASE [work] SET SINGLE_USER WITH ROLLBACK IMMEDIATE",
                   "DROP DATABASE IF EXISTS [work]")

    def restore(self):
        self.reset()
        if self.existed:
            self.admin("RESTORE DATABASE [work] FROM DISK = '/tmp/parity.bak' WITH REPLACE")

    def execute(self, *statements):
        with pymssql.connect(**self.conf, database="work", autocommit=True) as db, db.cursor() as cursor:
            for statement in statements:
                cursor.execute(statement)

    def dump(self):
        if not self.exists():
            return None
        with pymssql.connect(**self.conf, database="work") as db, db.cursor() as cursor:
            cursor.execute("""SELECT s.name, t.name, c.name, ty.name, c.max_length, c.precision, c.scale,
                c.is_nullable, c.is_identity, dc.definition FROM sys.tables t
                JOIN sys.schemas s ON s.schema_id = t.schema_id JOIN sys.columns c ON c.object_id = t.object_id
                JOIN sys.types ty ON ty.user_type_id = c.user_type_id
                LEFT JOIN sys.default_constraints dc ON dc.parent_object_id = c.object_id
                AND dc.parent_column_id = c.column_id ORDER BY 1, 2, c.column_id""")
            columns = cursor.fetchall()
            cursor.execute("""SELECT OBJECT_NAME(parent_object_id), name, type FROM sys.objects
                WHERE parent_object_id <> 0 AND type IN ('PK', 'UQ', 'F', 'C') ORDER BY 1, 2""")
            constraints = cursor.fetchall()
            cursor.execute("""SELECT OBJECT_NAME(object_id), name, is_unique FROM sys.indexes
                WHERE name IS NOT NULL AND OBJECTPROPERTY(object_id, 'IsUserTable') = 1 ORDER BY 1, 2""")
            indexes = cursor.fetchall()
            cursor.execute("""SELECT s.name, t.name FROM sys.tables t JOIN sys.schemas s
                ON s.schema_id = t.schema_id ORDER BY 1, 2""")
            rows = {}
            for schema, table in cursor.fetchall():
                cursor.execute(f"SELECT * FROM [{schema}].[{table}] ORDER BY 1")
                rows[f"{schema}.{table}"] = [tuple(map(str, row)) for row in cursor.fetchall()]
        # SQL Server names a primary key PK__<table>__<random suffix>.
        generated = lambda name: "PK__" if name.startswith("PK__") else name  # noqa: E731
        constraints = [(table, generated(name), kind) for table, name, kind in constraints]
        indexes = [(table, generated(name), unique) for table, name, unique in indexes]
        return columns, constraints, indexes, rows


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


def duckdb_model(happened="T", qty_index=True, loose_extra=(), drop_line=False):
    event = {"name": "event", "pkey": "id", "comment": "events", "columns": [
        {"name": "id", "dtype": "L", "notnull": True},
        {"name": "name", "dtype": "A", "size": ":40", "unique": True},
        {"name": "price", "dtype": "N", "size": "10,2", "comment": "unit price"},
        {"name": "happened", "dtype": happened},
        {"name": "day", "dtype": "D"},
        {"name": "moment", "dtype": "DH"},
        {"name": "active", "dtype": "B", "sqldefault": "true"},
        {"name": "ratio", "dtype": "R"},
        {"name": "serial_no", "dtype": "serial"},
    ]}
    line = {"name": "line", "pkey": "id", "columns": [
        {"name": "id", "dtype": "I", "notnull": True},
        {"name": "event_id", "dtype": "L"},
        {"name": "qty", "dtype": "N"},
    ], "relations": [
        {"columns": ["event_id"], "related_schema": "alfa", "related_table": "event", "related_columns": ["id"]},
    ], "indexes": [{"name": "line_qty", "columns": ["qty"]}] if qty_index else []}
    loose = {"name": "loose", "pkey": "id", "columns": [
        {"name": "id", "dtype": "I", "notnull": True},
        {"name": "value", "dtype": "T"},
        *loose_extra,
    ]}
    tables = [event, loose] if drop_line else [event, line, loose]
    return JsonStructureProducer({"db": "demo", "schemas": [{"name": "alfa", "tables": tables}]}).get_json_struct()


def loose_value(dtype, size=None):
    structure = duckdb_model()
    attributes = structure["root"]["schemas"]["alfa"]["tables"]["loose"]["columns"]["value"]["attributes"]
    attributes["dtype"] = dtype
    if size:
        attributes["size"] = size
    return structure


def duckdb_steps(backend):
    backend.reset()
    initial = duckdb_model()
    twin(backend, "create on a missing file", "plan", initial)
    twin(backend, "create on a missing file", "apply", initial)
    backend.execute("INSERT INTO alfa.event(id, name, price, happened) VALUES (1, 'a', 9.5, 'x')",
                    "INSERT INTO alfa.line(id, event_id, qty) VALUES (1, 1, 2)",
                    "INSERT INTO alfa.loose(id, value) VALUES (1, '42'), (2, NULL), (3, '0042')")
    twin(backend, "aligned", "plan", initial)
    extra = duckdb_model(loose_extra=[{"name": "note", "dtype": "T", "comment": "free text"}])
    twin(backend, "add a column with a comment", "apply", extra)
    for mode in ({}, {"force": True}, {"backup": True}):
        label = "T -> I with a lost value " + (next(iter(mode)) if mode else "strict")
        twin(backend, label, "plan", loose_value("I"), **mode)
    twin(backend, "T -> I backup", "apply", loose_value("I"), backup=True)
    twin(backend, "T -> I backup, next plan", "plan", loose_value("I"))
    twin(backend, "N -> R on an indexed table", "plan", _qty_real())
    twin(backend, "removed table and its sequence", "plan", duckdb_model(drop_line=True), allow_removals=True)
    twin(backend, "removed index", "apply", duckdb_model(qty_index=False), allow_removals=True)


def _qty_real():
    structure = duckdb_model()
    structure["root"]["schemas"]["alfa"]["tables"]["line"]["columns"]["qty"]["attributes"]["dtype"] = "R"
    return structure


def mysql_model(loose_dtype="T", qty_index=True, relations=True, line=True, extra=()):
    event = {"name": "event", "pkey": "id", "columns": [
        {"name": "id", "dtype": "L", "notnull": True},
        {"name": "name", "dtype": "A", "size": ":40", "unique": True},
        {"name": "price", "dtype": "N", "size": "10,2"},
        {"name": "day", "dtype": "D"},
        {"name": "moment", "dtype": "DH"},
        {"name": "active", "dtype": "B"},
        {"name": "ratio", "dtype": "R"},
    ]}
    line_table = {"name": "line", "pkey": "id", "columns": [
        {"name": "id", "dtype": "serial"},
        {"name": "event_id", "dtype": "L"},
        {"name": "qty", "dtype": "N"},
    ], "relations": [
        {"columns": ["event_id"], "related_schema": "alfa", "related_table": "event",
         "related_columns": ["id"], "on_delete": "CASCADE"},
    ] if relations else [], "indexes": [{"name": "line_qty", "columns": ["qty"]}] if qty_index else []}
    loose = {"name": "loose", "pkey": "id", "columns": [
        {"name": "id", "dtype": "I", "notnull": True},
        {"name": "value", "dtype": loose_dtype},
        *extra,
    ]}
    tables = [event, line_table, loose] if line else [event, loose]
    return JsonStructureProducer({"db": "work", "schemas": [{"name": "alfa", "tables": tables}]}).get_json_struct()


def mysql_steps(backend):
    backend.reset()
    initial = mysql_model()
    twin(backend, "create on a missing database", "plan", initial)
    twin(backend, "create on a missing database", "apply", initial)
    backend.execute("INSERT INTO alfa.event(id, name, price, active) VALUES (1, 'a', 9.5, 1)",
                    "INSERT INTO alfa.line(event_id, qty) VALUES (1, 2)",
                    "INSERT INTO alfa.loose(id, value) VALUES (1, '42'), (2, NULL), (3, '0042')")
    twin(backend, "aligned", "plan", initial)
    # MySQL refuses a DEFAULT on a text column (error 1101): both engines fail.
    twin(backend, "add a text column with a default", "apply", mysql_model(extra=[
        {"name": "status", "dtype": "T", "notnull": True, "sqldefault": "'active'"}]))
    twin(backend, "add varchar columns", "apply", mysql_model(extra=[
        {"name": "note", "dtype": "A", "size": ":20"},
        {"name": "status", "dtype": "A", "size": ":10", "notnull": True, "sqldefault": "'active'"}]))
    for mode in ({}, {"force": True}, {"backup": True}):
        label = "T -> I with a lost value " + (next(iter(mode)) if mode else "strict")
        twin(backend, label, "plan", mysql_model("I"), **mode)
    twin(backend, "T -> I backup", "apply", mysql_model("I"), backup=True)
    twin(backend, "T -> I backup, next plan", "plan", mysql_model("I"))
    twin(backend, "removed index", "apply", mysql_model("I", qty_index=False), allow_removals=True)
    twin(backend, "removed foreign key", "apply", mysql_model("I", qty_index=False, relations=False),
         allow_removals=True)
    twin(backend, "removed table", "apply", mysql_model("I", line=False), allow_removals=True)


def mssql_steps(backend):
    backend.reset()
    initial = mysql_model()
    twin(backend, "create on a missing database", "plan", initial)
    twin(backend, "create on a missing database", "apply", initial)
    backend.execute("INSERT INTO alfa.event(id, name, price, active) VALUES (1, 'a', 9.5, 1)",
                    "INSERT INTO alfa.line(event_id, qty) VALUES (1, 2)",
                    "INSERT INTO alfa.loose(id, value) VALUES (1, '42'), (2, NULL), (3, '0042')")
    twin(backend, "aligned", "plan", initial)
    twin(backend, "add columns", "apply", mysql_model(extra=[
        {"name": "note", "dtype": "A", "size": ":20"},
        {"name": "status", "dtype": "T", "notnull": True, "sqldefault": "'active'"}]))
    for mode in ({}, {"force": True}, {"backup": True}):
        label = "T -> I with a lost value " + (next(iter(mode)) if mode else "strict")
        twin(backend, label, "plan", mysql_model("I"), **mode)
    twin(backend, "T -> I backup", "apply", mysql_model("I"), backup=True)
    twin(backend, "T -> I backup, next plan", "plan", mysql_model("I"))
    twin(backend, "N -> R on an indexed column", "plan", _line_qty_real())
    # A column with a DEFAULT constraint cannot be dropped: both engines fail.
    twin(backend, "removed column with a default", "apply", mysql_model("I"), allow_removals=True)
    kept = [{"name": "note", "dtype": "A", "size": ":20"},
            {"name": "status", "dtype": "T", "notnull": True, "sqldefault": "'active'"},
            {"name": "value_bck", "dtype": "T"}]
    twin(backend, "removed index", "apply", mysql_model("I", qty_index=False, extra=kept), allow_removals=True)
    twin(backend, "removed foreign key", "apply",
         mysql_model("I", qty_index=False, relations=False, extra=kept), allow_removals=True)
    twin(backend, "removed table", "apply", mysql_model("I", line=False, extra=kept), allow_removals=True)


def _line_qty_real():
    structure = mysql_model("I")
    structure["root"]["schemas"]["alfa"]["tables"]["line"]["columns"]["qty"]["attributes"]["dtype"] = "R"
    return structure


def main():
    with TemporaryDirectory(prefix="asqpp-", dir="/tmp") as tmp:
        root = Path(tmp)
        sqlite = Sqlite(root)
        customer_invoice(sqlite, "customer_invoice.json", "main")
        conversions(sqlite, "customer_invoice.json", "main")
        removals(sqlite, "removals.json", "main")
        duckdb_steps(Duckdb(root))
        with cluster(root) as server:
            postgres = Postgres(server, "app")
            customer_invoice(postgres, "customer_invoice_postgres.json", "app")
            conversions(postgres, "customer_invoice_postgres.json", "app")
            removals(Postgres(server, "alfa"), "removals_postgres.json", "alfa")
            postgres.schemas = ["billing", "people"]
            sequences(postgres)
        with mysql_server() as (container, conf):
            mysql_steps(Mysql(container, conf))
        with mssql_server() as conf:
            mssql_steps(Mssql(conf))
    print("Python and Rust agree on every step.")


if __name__ == "__main__":
    main()
