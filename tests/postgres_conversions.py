"""Record how the Python migrator converts a populated PostgreSQL column.

The test runs in a disposable PostgreSQL cluster. It records the current
Python behaviour as the reference for the Rust port. Comments mark each
result that differs from the SQLite behaviour of the three engines.
"""
import shutil
from pathlib import Path
from tempfile import TemporaryDirectory

import psycopg
from psycopg import sql

from asqueel_migration import JsonStructureProducer, apply_migration, database_for, plan_migration
from postgres_parity import cluster

MODES = ("default", "force", "backup")
BLOCKED = "blocked"
USING_T_I = ("ALTER COLUMN \"value\" TYPE integer USING CASE WHEN \"value\" IS NULL THEN NULL "
             "WHEN \"value\" ~ '^-?[0-9]+$' THEN \"value\"::integer ELSE NULL END;")
BACKUP_T = 'ADD COLUMN "value__T" text;'

# Each case: source column, target column, stored literal, and the result per mode.
# A result is BLOCKED or (fragment of the planned SQL, row 1 after apply, backup column kept).
CASES = {
    "exact": (("T", None), ("I", None), "'42'", {
        # SQLite converts a reversible value without any option.
        "default": BLOCKED,
        "force": (USING_T_I, ("42",), None),
        "backup": (BACKUP_T, ("42",), None),
    }),
    "leading_zeros": (("T", None), ("I", None), "'0042'", {
        "default": BLOCKED,
        # SQLite counts '0042' -> 42 as a loss. Here no option keeps '0042'.
        "force": (USING_T_I, ("42",), None),
        "backup": (BACKUP_T, ("42",), None),
    }),
    "rounding": (("N", "10,2"), ("I", None), "42.50", {
        # A direct ALTER TYPE rounds 42.50 to 43 in every mode, without a block or a backup.
        "default": ('ALTER COLUMN "value" TYPE integer;', ("43",), None),
        "force": ('ALTER COLUMN "value" TYPE integer;', ("43",), None),
        "backup": ('ALTER COLUMN "value" TYPE integer;', ("43",), None),
    }),
    "invalid": (("T", None), ("I", None), "'abc'", {
        "default": BLOCKED,
        "force": (USING_T_I, (None,), None),
        # SQLite names the backup value_bck and creates it only on loss.
        "backup": (BACKUP_T, (None, "abc"), "value__T"),
    }),
}


def structure(dbname, dtype, size):
    column = {"name": "value", "dtype": dtype, **({"size": size} if size else {})}
    return JsonStructureProducer({"db": dbname, "schemas": [{"name": "app", "tables": [{
        "name": "item", "pkey": "id",
        "columns": [{"name": "id", "dtype": "I", "notnull": True}, column]}]}]}).get_json_struct()


def migrate(params, model, **options):
    db = database_for("postgres", params, application_schemas=["app"])
    try:
        plan = plan_migration(db, model, **options)
        result = apply_migration(db, model, expected_plan=plan["plan_id"], **options)
        assert result["verified"], result
        return plan["sql"], result["backups"]
    finally:
        db.closeConnection()


def columns(db):
    return [name for (name,) in db.execute("""SELECT column_name FROM information_schema.columns
        WHERE table_schema='app' AND table_name='item' ORDER BY ordinal_position""")]


def check(server, case, mode):
    source, target, literal, expected = CASES[case]
    dbname = f"conv_{case}_{mode}"
    params = {**server, "dbname": dbname}
    migrate(params, structure(dbname, *source))
    with psycopg.connect(**params) as db:
        db.execute(sql.SQL("INSERT INTO app.item VALUES (1, {}), (2, NULL)").format(sql.SQL(literal)))
    options = {"force": mode == "force", "backup": mode == "backup"}
    outcome = expected[mode]
    if outcome == BLOCKED:
        try:
            migrate(params, structure(dbname, *target), **options)
        except Exception as error:
            assert "non-empty column" in str(error), error
        else:
            raise AssertionError(f"{case}/{mode}: conversion was not blocked")
        with psycopg.connect(**params) as db:
            assert columns(db) == ["id", "value"]
            assert db.execute("SELECT data_type FROM information_schema.columns "
                              "WHERE table_schema='app' AND column_name='value'").fetchone() == ("text",)
        return "blocked"
    fragment, row, backup = outcome
    statements, backups = migrate(params, structure(dbname, *target), **options)
    assert fragment in statements, statements
    assert list(backups) == (["app.item.value"] if backup else []), backups
    with psycopg.connect(**params) as db:
        names = columns(db)
        assert names == ["id", "value", *([backup] if backup else [])], names
        projection = sql.SQL(",").join(sql.SQL("{}::text").format(sql.Identifier(n)) for n in names[1:])
        rows = db.execute(sql.SQL("SELECT {} FROM app.item ORDER BY id").format(projection)).fetchall()
        assert rows == [row, (None,) * len(row)], rows
    return f"row 1 = {row}" + (f", backup {backup} kept" if backup else "")


if __name__ == "__main__":
    if not all(shutil.which(cmd) for cmd in ("initdb", "pg_ctl")):
        raise SystemExit("PostgreSQL initdb and pg_ctl must be on PATH")
    with TemporaryDirectory(prefix="asqpg-", dir="/tmp") as tmp:
        with cluster(Path(tmp)) as server:
            for case in CASES:
                for mode in MODES:
                    print(f"{case:14} {mode:8} {check(server, case, mode)}")
