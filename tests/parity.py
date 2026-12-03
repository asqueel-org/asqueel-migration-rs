"""Run after `cargo build --example service` with asqueel-migration 0.4.0 and the sibling JS checkout."""
import itertools
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile

from asqueel_migration import apply_migration, database_for, plan_migration

PROJECT = Path(__file__).resolve().parents[1]
LANGUAGES = ("rust", "python", "js")


def run(language, op, dbfile, modelfile, *, backup=False):
    if language == "python":
        target = database_for("sqlite", {"dbname": str(dbfile)}, application_schemas=["main"])
        desired = json.loads(modelfile.read_text())
        try:
            plan = plan_migration(target, desired, backup=backup)
            if op == "apply":
                result = apply_migration(target, desired, expected_plan=plan["plan_id"], backup=backup)
                assert result["verified"], result
            return bool(plan["sql"].strip()), plan["skipped_changes"]
        finally:
            target.closeConnection()
    if language == "rust":
        job = {"backend": "sqlite", "connection": {"dbname": str(dbfile)}, "application_schemas": ["main"],
               "structure": json.loads(modelfile.read_text()), "op": op, "backup": backup}
        process = subprocess.run([PROJECT / "target/debug/examples/service"], input=json.dumps(job),
                                 text=True, capture_output=True)
        if process.returncode:
            raise subprocess.CalledProcessError(process.returncode, "service", process.stdout, process.stderr)
        result = json.loads(process.stdout)
        if op == "apply":
            assert result["verified"], result
        return bool(result["sql"].strip()), result["skipped_changes"]
    cmd = ["node", PROJECT / "tests/sqlite_js.mjs",
           os.environ.get("ASQUEEL_JS", PROJECT.parent / "asqueel-js")]
    result = json.loads(subprocess.run([*cmd, op, dbfile, modelfile, *(["--backup"] if backup else [])], text=True, capture_output=True, check=True).stdout)
    return bool(result["statements"]), result["blocked"]


def rows(path, extended=False):
    with sqlite3.connect(path) as db:
        projection = "id,name,status,note" if extended else "id,name"
        customers = db.execute(f"SELECT {projection} FROM customer ORDER BY id").fetchall()
        invoices = db.execute("SELECT id,customer_id,total FROM invoice ORDER BY id").fetchall()
        assert db.execute("PRAGMA foreign_key_check").fetchall() == []
        return customers, invoices


def verify(root):
    v1 = PROJECT / "tests/fixtures/customer_invoice.json"
    v2 = root / "extended.json"
    model = json.loads(v1.read_text())
    columns = model["root"]["schemas"]["main"]["tables"]["customer"]["columns"]
    for name, options in [("status", {"notnull": True, "sqldefault": "'attivo'"}), ("note", {})]:
        columns[name] = {**columns["name"], "entity_name": name, "column_name": name,
                         "attributes": {"dtype": "T", **options}}
    v2.write_text(json.dumps(model))

    for creator, upgrader in itertools.product(LANGUAGES, repeat=2):
        path = root / f"{creator}-{upgrader}.db"
        assert run(creator, "apply", path, v1) == (True, [])
        with sqlite3.connect(path) as db:
            db.execute("PRAGMA foreign_keys=ON")
            db.executemany("INSERT INTO customer(id,name) VALUES (?,?)", [("a", "Èva"), ("b", None)])
            db.execute("INSERT INTO invoice(id,customer_id,total) VALUES (7,'a',42.50)")
        before = rows(path)
        for observer in LANGUAGES:
            assert run(observer, "plan", path, v1) == (False, []), (creator, observer)
        assert rows(path) == before
        assert run(upgrader, "apply", path, v2) == (True, [])
        expected_customers = [(*row, "attivo", None) for row in before[0]]
        for observer in LANGUAGES:
            assert run(observer, "plan", path, v2) == (False, []), (upgrader, observer)
            assert run(observer, "apply", path, v2) == (False, []), (upgrader, observer)
        assert rows(path, True) == (expected_customers, before[1])
        with sqlite3.connect(path) as db:
            db.execute("INSERT INTO customer(id,name) VALUES ('c','nuovo')")
            assert db.execute("SELECT status,note FROM customer WHERE id='c'").fetchone() == ("attivo", None)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp:
        verify(Path(tmp))
    print("9 creator/upgrader combinations passed; all 3 engines recognize both populated schemas.")
