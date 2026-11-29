"""Run the two native migrators against isolated databases in a disposable PostgreSQL cluster."""
import itertools
import json
import shutil
import subprocess
from contextlib import contextmanager
from decimal import Decimal
from pathlib import Path
from tempfile import TemporaryDirectory

import psycopg
from psycopg.conninfo import make_conninfo

from asqueel_migration import JsonStructureProducer, apply_migration, database_for, plan_migration

PROJECT = Path(__file__).resolve().parents[1]
RUST = PROJECT / "target/debug/asqueel-migration-rs"
ENGINES = ("python", "rust")


@contextmanager
def cluster(root):
    data = root / "cluster"
    subprocess.run(["initdb", "-D", data, "-A", "trust", "--no-locale", "-E", "UTF8", "-U", "parity"],
                   check=True, stdout=subprocess.DEVNULL)
    log = root / "postgres.log"
    ctl = ["pg_ctl", "-D", str(data), "-w"]
    # No TCP listener. The socket exists only inside the private temporary directory.
    start = subprocess.run([*ctl, "-l", log, "-o", f"-k {root} -p 5432 -c listen_addresses=''", "start"],
                           capture_output=True, text=True)
    if start.returncode:
        raise RuntimeError(start.stderr + (log.read_text() if log.exists() else ""))
    try:
        yield {"host": str(root), "port": "5432", "user": "parity"}
    finally:
        subprocess.run([*ctl, "-m", "fast", "stop"], check=True, stdout=subprocess.DEVNULL)


def rust(op, params, model):
    return subprocess.run([RUST, op, "--postgres", make_conninfo(**params), model],
                          capture_output=True, text=True)


def migrate(engine, op, params, model):
    if engine == "rust":
        process = rust(op, params, model)
        assert process.returncode == 0, process.stderr
        result = json.loads(process.stdout)
        assert result["blocked"] == [], result
        return result["statements"]
    desired = json.loads(model.read_text())
    db = database_for("postgres", params, application_schemas=list(desired["root"]["schemas"]))
    try:
        plan = plan_migration(db, desired)
        assert not plan["skipped"], plan
        if op == "apply":
            result = apply_migration(db, desired, expected_plan=plan["plan_id"])
            assert result["verified"], result
        return plan["sql"].strip()
    finally:
        db.closeConnection()


def state(params, upgraded=False):
    with psycopg.connect(**params) as db:
        projection = "id::text,name,status,note" if upgraded else "id::text,name"
        customers = db.execute(f"SELECT {projection} FROM app.customer ORDER BY id").fetchall()
        invoices = db.execute("SELECT id,customer_id::text,total FROM app.invoice ORDER BY id").fetchall()
        # Stable physical identities catch a rebuild even if all data were reinserted.
        objects = db.execute("""SELECT c.oid,c.relname,c.relfilenode FROM pg_class c
            JOIN pg_namespace n ON n.oid=c.relnamespace WHERE n.nspname='app' ORDER BY c.oid""").fetchall()
        return customers, invoices, objects


def check(root, server):
    initial = PROJECT / "tests/fixtures/customer_invoice_postgres.json"
    model = json.loads(initial.read_text())
    columns = model["root"]["schemas"]["app"]["tables"]["customer"]["columns"]
    for name, attrs in [("note", {}), ("status", {"notnull": True, "sqldefault": "'active'"})]:
        columns[name] = {**columns["name"], "entity_name": name, "column_name": name,
                         "attributes": {"dtype": "T", **attrs}}
    upgraded = root / "upgraded.json"
    upgraded.write_text(json.dumps(model))

    for creator, updater in itertools.product(ENGINES, repeat=2):
        name = f"parity_{creator}_{updater}"
        params = {**server, "dbname": name}
        for engine in ENGINES:
            assert migrate(engine, "plan", params, initial)
        with psycopg.connect(**server, dbname="postgres") as db:
            assert not db.execute("SELECT 1 FROM pg_database WHERE datname=%s", (name,)).fetchone()
        assert migrate(creator, "apply", params, initial)
        with psycopg.connect(**params) as db:
            db.execute("INSERT INTO app.customer(id,name) VALUES ('a','Èva'),('b',NULL)")
            db.execute("INSERT INTO app.invoice(id,customer_id,total) VALUES (7,'a',42.50)")
        before = state(params)
        assert before[0] == [('a', 'Èva'), ('b', None)] and before[1] == [(7,'a',Decimal('42.50'))]
        for observer in ENGINES:
            assert not migrate(observer, "plan", params, initial)
            assert not migrate(observer, "apply", params, initial)
        assert state(params) == before
        assert migrate(updater, "apply", params, upgraded)
        for observer in ENGINES:
            assert not migrate(observer, "plan", params, upgraded)
            assert not migrate(observer, "apply", params, upgraded)
        customers, invoices, objects = state(params, True)
        assert customers == [(*row,'active',None) for row in before[0]]
        assert invoices == before[1] and objects == before[2]
        with psycopg.connect(**params) as db:
            db.execute("UPDATE app.customer SET id='z' WHERE id='a'")
            assert db.execute("SELECT customer_id::text FROM app.invoice").fetchone() == ('z',)
            try:
                with db.transaction():
                    db.execute("INSERT INTO app.invoice(id,customer_id) VALUES(8,'missing')")
            except psycopg.errors.ForeignKeyViolation:
                pass
            else:
                raise AssertionError("missing foreign key enforcement")
        print(f"{creator} create / {updater} update: both live plans empty; rows, OIDs and FK verified")


def sequence_state(db):
    return db.execute("""SELECT schemaname,sequencename,data_type,last_value
        FROM pg_sequences ORDER BY schemaname""").fetchall()


def check_sequences(root, server):
    # The child sorts before its parent, exercising deferred DDL ordering.
    source = {"db":"sequence_test", "schemas":[
        {"name":"billing","tables":[{"name":"invoice","pkey":"id",
            "columns":[{"name":"id","dtype":"serial"}, {"name":"owner","dtype":"I"}],
            "relations":[{"columns":["owner"],"related_schema":"people","related_table":"customer",
                          "related_columns":["id"],"deferrable":True,"initially_deferred":True}]}]},
        {"name":"people","tables":[{"name":"customer","pkey":"id","columns":[{"name":"id","dtype":"serial4"}]}]}
    ]}
    path = root / "sequences.json"
    path.write_text(json.dumps(JsonStructureProducer(source).get_json_struct()))
    for creator in ENGINES:
        params = {**server, "dbname":f"seq_{creator}"}
        assert migrate(creator,"apply",params,path)
        with psycopg.connect(**params) as db:
            db.execute("INSERT INTO billing.invoice(owner) VALUES(1)")
            db.execute("INSERT INTO people.customer DEFAULT VALUES")
            before = sequence_state(db)
        for observer in ENGINES:
            assert not migrate(observer,"plan",params,path)
            assert not migrate(observer,"apply",params,path)
        with psycopg.connect(**params) as db:
            assert sequence_state(db) == before
            assert db.execute("INSERT INTO people.customer DEFAULT VALUES RETURNING id").fetchone() == (2,)
            assert db.execute("INSERT INTO billing.invoice(owner) VALUES (2) RETURNING id").fetchone() == (2,)
    print("SERIAL4 / BIGSERIAL and deferred cross-schema FK: both engines preserve sequence position")


def check_refusals(root, server):
    initial = PROJECT / "tests/fixtures/customer_invoice_postgres.json"
    stripped = json.loads(initial.read_text())
    stripped["root"]["schemas"]["app"]["tables"]["invoice"]["relations"] = {}
    unlinked = root / "unlinked.json"
    unlinked.write_text(json.dumps(stripped))
    params = {**server, "dbname":"rollback_test"}
    migrate("python","apply",params,unlinked)
    with psycopg.connect(**params) as db:
        db.execute("INSERT INTO app.invoice VALUES ('missing',7,12.50)")
    before = state(params)
    attempt = rust("apply",params,root / "upgraded.json")
    assert attempt.returncode and "foreign key" in attempt.stderr.lower(), attempt.stderr
    assert not migrate("python","plan",params,unlinked)
    with psycopg.connect(**params) as db:
        assert not db.execute("""SELECT 1 FROM information_schema.columns WHERE table_schema='app'
            AND table_name='customer' AND column_name IN ('note','status')""").fetchone()
    assert state(params)[:2] == before[:2]
    with psycopg.connect(**params) as db:
        # boolean -> numeric has no conversion; the populated column refuses the plan.
        db.execute("ALTER TABLE app.invoice ALTER COLUMN total TYPE boolean USING total > 0")
    refused = rust("plan",params,unlinked)
    assert refused.returncode and "Incompatible data type change" in refused.stderr, refused.stderr
    assert rust("apply",params,unlinked).returncode
    print("Existing orphan: DDL rolled back; incompatible type: plan refused")


if __name__ == "__main__":
    if not all(shutil.which(cmd) for cmd in ("initdb", "pg_ctl")):
        raise SystemExit("PostgreSQL initdb and pg_ctl must be on PATH")
    with TemporaryDirectory(prefix="asqpg-", dir="/tmp") as tmp:
        root = Path(tmp)
        with cluster(root) as server:
            check(root, server)
            check_sequences(root, server)
            check_refusals(root, server)
