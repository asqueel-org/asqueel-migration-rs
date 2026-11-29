"""Compare how Python and Rust convert a populated PostgreSQL column.

The test runs in a disposable PostgreSQL cluster. A value is lost when the
inverse conversion does not give back the original value. On loss, the
default mode blocks, force writes NULL, and backup writes NULL and keeps the
original value in <column>_bck. A NOT NULL column blocks a loss in every mode.
"""
import json
import re
import shutil
import subprocess
from pathlib import Path
from tempfile import TemporaryDirectory

import psycopg
from psycopg import sql
from psycopg.conninfo import make_conninfo

from asqueel_migration import JsonStructureProducer, apply_migration, database_for, plan_migration
from postgres_parity import RUST, cluster

MODES = ("default", "force", "backup")
ENGINES = ("python", "rust")
LOSS = "conversion would lose values"
NOT_NULL = "value: NOT NULL prevents replacing incompatible values"
COLLISION = "value: backup column name already in use"
# information_schema.columns.data_type of the converted column, per target dtype.
DATA_TYPE = {"I": "integer", "N": "numeric", "A": "character varying"}

# Each case: source column, target column, stored rows, and the result per mode.
# A result is a blocking reason, or (row 1 after apply, type of the backup column or None).
CASES = {
    "exact": (("T", None), ("I", None), ["'42'"], {
        "default": (("42",), None),
        "force": (("42",), None),
        "backup": (("42",), None),
    }),
    "leading_zeros": (("T", None), ("I", None), ["'0042'"], {
        "default": LOSS,
        "force": ((None,), None),
        "backup": ((None, "0042"), "text"),
    }),
    "rounding": (("N", "10,2"), ("I", None), ["42.50"], {
        "default": LOSS,
        "force": ((None,), None),
        "backup": ((None, "42.50"), "numeric"),
    }),
    "invalid": (("T", None), ("I", None), ["'abc'"], {
        "default": LOSS,
        "force": ((None,), None),
        "backup": ((None, "abc"), "text"),
    }),
    "not_null": (("T", None, True), ("I", None, True), ["'0042'"], {
        "default": NOT_NULL,
        "force": NOT_NULL,
        "backup": NOT_NULL,
    }),
    "numeric_scale": (("N", "10,2"), ("N", "10,0"), ["42.50"], {
        "default": LOSS,
        "force": ((None,), None),
        "backup": ((None, "42.50"), "numeric"),
    }),
    "varchar_shrink": (("A", "0:10"), ("A", "0:3"), ["'abcdef'"], {
        "default": LOSS,
        "force": ((None,), None),
        "backup": ((None, "abcdef"), "character varying"),
    }),
    "varchar_widening": (("A", "0:3"), ("A", "0:10"), ["'abc'"], {
        "default": (("abc",), None),
        "force": (("abc",), None),
        "backup": (("abc",), None),
    }),
    "collision": (("T", None), ("I", None), ["'0042'"], {
        "default": LOSS,
        # The declared value_bck column stays NULL.
        "force": ((None, None), None),
        "backup": COLLISION,
    }),
}


def structure(dbname, dtype, size, notnull=False, extra=()):
    column = {"name": "value", "dtype": dtype, **({"size": size} if size else {}),
              **({"notnull": True} if notnull else {})}
    return JsonStructureProducer({"db": dbname, "schemas": [{"name": "app", "tables": [{
        "name": "item", "pkey": "id",
        "columns": [{"name": "id", "dtype": "I", "notnull": True}, column, *extra]}]}]}).get_json_struct()


def normalized(text):
    return re.sub(r"\s+", " ", text).strip().rstrip(";")


def python(params, model, mode):
    """Return (planned SQL, blocking reason) after the Python migrator runs."""
    options = {"force": mode == "force", "backup": mode == "backup"}
    db = database_for("postgres", params, application_schemas=["app"])
    try:
        plan = plan_migration(db, model, **options)
        if plan["skipped"]:
            try:
                apply_migration(db, model, expected_plan=plan["plan_id"], **options)
            except Exception:
                pass
            else:
                raise AssertionError("Python applied a skipped change")
            [reason] = plan["skipped"]
            return None, reason.split("): ", 1)[1]
        result = apply_migration(db, model, expected_plan=plan["plan_id"], **options)
        assert result["verified"], result
        return normalized(plan["sql"]), None
    finally:
        db.closeConnection()


def rust(params, model, mode, root):
    """Return (planned SQL, blocking reason) after the Rust migrator runs."""
    path = root / f"{params['dbname']}.json"
    path.write_text(json.dumps(model))
    flags = {"default": [], "force": ["--force"], "backup": ["--backup"]}[mode]

    def run(op):
        return subprocess.run([RUST, op, "--postgres", *flags, make_conninfo(**params), str(path)],
                              capture_output=True, text=True)
    planned = run("plan")
    assert planned.returncode == 0, planned.stderr
    plan = json.loads(planned.stdout)
    if plan["blocked"]:
        assert run("apply").returncode, "Rust applied a blocked plan"
        [reason] = plan["blocked"]
        return None, reason.split("): ", 1)[1]
    applied = run("apply")
    assert applied.returncode == 0, applied.stderr
    return normalized(";\n".join(plan["statements"])), None


def state(params):
    with psycopg.connect(**params) as db:
        names = db.execute("""SELECT column_name, data_type FROM information_schema.columns
            WHERE table_schema='app' AND table_name='item' ORDER BY ordinal_position""").fetchall()
        projection = sql.SQL(",").join(sql.SQL("{}::text").format(sql.Identifier(n)) for n, _ in names[1:])
        rows = db.execute(sql.SQL("SELECT {} FROM app.item ORDER BY id").format(projection)).fetchall()
    return names, rows


def check(server, root, case, mode, engine):
    source, target, literals, expected = CASES[case]
    dbname = f"conv_{case}_{mode}_{engine}"
    params = {**server, "dbname": dbname}
    extra = [{"name": "value_bck", "dtype": "T"}] if case == "collision" else []
    python(params, structure(dbname, *source, extra=extra), "default")
    nullable = len(source) < 3
    with psycopg.connect(**params) as db:
        values = [f"({i}, {literal})" for i, literal in enumerate(literals, 1)]
        if nullable:
            values.append(f"({len(values) + 1}, NULL)")
        db.execute(sql.SQL("INSERT INTO app.item VALUES " + ", ".join(values)))
    before = state(params)
    model = structure(dbname, *target, extra=extra)
    statements, reason = python(params, model, mode) if engine == "python" else rust(params, model, mode, root)
    outcome = expected[mode]
    after = state(params)
    if isinstance(outcome, str):
        assert reason == outcome, (case, mode, engine, reason)
        assert after == before, (case, mode, engine, after)
        return statements, after, f"blocked: {reason}"
    assert reason is None, (case, mode, engine, reason)
    row, backup = outcome
    names, rows = after
    expected_names = [("id", "integer"), ("value", DATA_TYPE[target[0]])]
    if extra:
        expected_names.append(("value_bck", "text"))
    if backup:
        expected_names.append(("value_bck", backup))
    assert names == expected_names, (case, mode, engine, names)
    assert rows[0] == row, (case, mode, engine, rows)
    if nullable:
        assert rows[-1] == (None,) * len(row), (case, mode, engine, rows)
    return statements, after, f"row 1 = {row}" + (f", value_bck {backup}" if backup else "")


if __name__ == "__main__":
    if not all(shutil.which(cmd) for cmd in ("initdb", "pg_ctl")):
        raise SystemExit("PostgreSQL initdb and pg_ctl must be on PATH")
    with TemporaryDirectory(prefix="asqpg-", dir="/tmp") as tmp:
        root = Path(tmp)
        with cluster(root) as server:
            for case in CASES:
                for mode in MODES:
                    py_sql, py_state, summary = check(server, root, case, mode, "python")
                    rs_sql, rs_state, _ = check(server, root, case, mode, "rust")
                    assert rs_sql == py_sql, (case, mode, py_sql, rs_sql)
                    assert rs_state == py_state, (case, mode, py_state, rs_state)
                    print(f"{case:14} {mode:8} {summary}")
    print(f"Python and Rust agree on {len(CASES) * len(MODES)} PostgreSQL conversions.")
