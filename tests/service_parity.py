"""Compare `migration_plan` and `migrate` of the Rust port with Python 0.6.1.

Run after `cargo build --example service`, with the Python reference
asqueel-migration 0.6.1 on the import path. PostgreSQL runs in a disposable
cluster: initdb and pg_ctl must be on PATH, and LC_ALL must name a valid
locale.

Each step runs twice on the same database: Python first, then Rust on a
restored copy. The results must be equal, including `plan_id`,
`analysis_id`, the conversion report, the execution result and the second
plan in `remaining`. The data after the step must be equal. Errors must
have the same type and message. A last group of steps exchanges plans: one
engine plans, the other engine migrates with that plan.
"""
import copy
import json
import subprocess
import warnings
from pathlib import Path
from tempfile import TemporaryDirectory

from asqueel_migration import JsonStructureProducer, database_for, migrate, migration_plan

from pipeline_parity import SERVICE, Postgres, Sqlite, cluster, same_error

warnings.simplefilter("ignore", DeprecationWarning)


def model(schema, dtype="T", tables=("items",), extra=None):
    """Two columns per table; `extra` adds columns to every table."""
    columns = [{"name": field, "dtype": dtype} for field in ("a", "b")] + (extra or [])
    return JsonStructureProducer({"db": "example", "schemas": [{"name": schema, "tables": [
        {"name": name, "columns": copy.deepcopy(columns)} for name in tables
    ]}]}).get_json_struct()


def python_run(backend, op, structure, flags):
    db = database_for(backend.name, backend.connection(), application_schemas=backend.schemas)
    flags = dict(flags)
    try:
        if op == "migration_plan":
            return migration_plan(db, structure, **flags)
        return migrate(db, structure, **flags)
    except Exception as error:  # noqa: BLE001 - the type and message are compared with Rust
        return {"error": str(error), "type": type(error).__name__}
    finally:
        db.closeConnection()


ERROR_TYPES = {
    "The migration plan changed": "StaleMigrationPlan",
    "A reviewed plan identifier is required": "StaleMigrationPlan",
    "The reviewed conversion analysis changed": "StaleMigrationPlan",
    "The catalog changed during conversion planning": "StaleMigrationPlan",
    "unsupported ": "UnsupportedMigration",
}


def rust_run(backend, op, structure, flags):
    job = {"backend": backend.name, "connection": backend.connection(),
           "application_schemas": backend.schemas, "structure": structure, "op": op, **flags}
    process = subprocess.run([SERVICE], input=json.dumps(job), capture_output=True, text=True)
    if process.returncode and not process.stdout:
        raise AssertionError(process.stderr)
    result = json.loads(process.stdout)
    if "error" in result:
        result["type"] = next((kind for prefix, kind in ERROR_TYPES.items()
                               if result["error"].startswith(prefix)), "other")
    return result


def python_type(result):
    """The Rust error text carries no class name; map the Python class."""
    kind = result.get("type")
    return kind if kind in ("StaleMigrationPlan", "UnsupportedMigration") else "other"


def twin(backend, label, op, structure, **flags):
    backend.save()
    python = json.loads(json.dumps(python_run(backend, op, structure, flags)))
    python_data = backend.dump()
    backend.restore()
    rust = rust_run(backend, op, structure, flags)
    rust_data = backend.dump()
    if "error" in python or "error" in rust:
        assert "error" in python and "error" in rust, (label, python, rust)
        assert same_error(python["error"], rust["error"]), (label, python["error"], rust["error"])
        assert python_type(python) == rust["type"], (label, python, rust)
    else:
        assert python == rust, (label, json.dumps(python, indent=1), json.dumps(rust, indent=1))
    assert python_data == rust_data, (label, python_data, rust_data)
    summary = rust.get("error") or (f"{len(rust['sql'].splitlines())} SQL lines, "
                                    f"{len(rust['skipped'])} skipped, "
                                    f"{len(rust.get('conversions', {}))} conversion tables")
    print(f"  {backend.name:8} {label:46} {op:14} {summary[:80]}")
    return rust


def cross(backend, label, planner, structure, **flags):
    """One engine plans, the other migrates with the plan dict."""
    plan_flags = {key: value for key, value in flags.items() if key != "analyze"}
    run_plan = python_run if planner == "python" else rust_run
    run_migrate = rust_run if planner == "python" else python_run
    plan = run_plan(backend, "migration_plan", structure, flags)
    result = run_migrate(backend, "migrate", structure, {**plan_flags, "expected_plan": plan})
    assert "error" not in result, (label, planner, result)
    assert result["verified"] and result["plan_id"] == plan["plan_id"], (label, planner, result)
    print(f"  {backend.name:8} {label:46} {planner + ' plan':14} verified by the other engine")


def creation(backend, schema):
    backend.reset()
    initial = model(schema)
    twin(backend, "plan on a missing database", "migration_plan", initial)
    twin(backend, "migrate now on a missing database", "migrate", initial)
    twin(backend, "aligned", "migration_plan", initial)
    twin(backend, "aligned, migrate now", "migrate", initial)
    for options in ({"force": True}, {"backup": True}, {"allow_removals": True}):
        twin(backend, f"aligned, {next(iter(options))}", "migrate", initial, **options)
    added = model(schema, extra=[{"name": "note", "dtype": "A", "size": ":20"}])
    plan = rust_run(backend, "migration_plan", added, {})
    twin(backend, "add a column, reviewed plan dict", "migrate", added,
         expected_plan=dict(plan, sql="INVALID SQL"))
    twin(backend, "add again, plan id of the older model", "migrate", initial,
         expected_plan=plan["plan_id"], allow_removals=True)
    for bad in ("", {}, {"plan_id": None}, {"plan_id": "expired"}):
        twin(backend, f"invalid review {bad!r}", "migrate", initial, expected_plan=bad, allow_removals=True)


def conversions(backend, schema):
    initial = model(schema)
    target = model(schema, "I")
    rows = (f"INSERT INTO {schema}.items(a, b) VALUES ('42', '1'), ('0042', NULL), "
            f"('città', '7'), (NULL, NULL)")

    def fresh():
        backend.reset()
        twin(backend, "conversion base", "migrate", initial)
        backend.execute(rows)

    for mode in ({}, {"force": True}, {"backup": True}):
        name = next(iter(mode)) if mode else "strict"
        fresh()
        twin(backend, f"T -> I structural, {name}", "migration_plan", target, **mode)
        twin(backend, f"T -> I analysis, {name}", "migration_plan", target, analyze=True, **mode)
        for review in ("structural plan", "analysis plan", "execution id"):
            fresh()
            if review == "execution id":
                # The identifier of the deprecated plan_migration, with measured counts.
                expected = rust_run(backend, "plan", target, mode)["plan_id"]
            else:
                expected = rust_run(backend, "migration_plan", target,
                                    {"analyze": review == "analysis plan", **mode})
            twin(backend, f"T -> I with the {review}, {name}", "migrate", target,
                 expected_plan=expected, **mode)
        fresh()
        analysis = rust_run(backend, "migration_plan", target, {"analyze": True, **mode})
        backend.execute(f"UPDATE {schema}.items SET a = '5' WHERE a = '0042'")
        twin(backend, f"T -> I after a write, old analysis, {name}", "migrate", target,
             expected_plan=analysis, **mode)
        twin(backend, f"T -> I now, {name}", "migrate", target, **mode)
        twin(backend, f"T -> I next plan, {name}", "migration_plan", target, analyze=True)


def grouped(backend, schema):
    tables = ("items", "another")
    backend.reset()
    twin(backend, "two tables", "migrate", model(schema, tables=tables))
    twin(backend, "two empty tables T -> I", "migration_plan", model(schema, "I", tables), analyze=True)
    twin(backend, "two empty tables T -> I", "migrate", model(schema, "I", tables))
    twin(backend, "two tables I -> T", "migrate", model(schema, "T", tables))
    backend.execute(f"INSERT INTO {schema}.items(a, b) VALUES ('1', '2')",
                    f"INSERT INTO {schema}.another(a, b) VALUES ('x', '3')")
    twin(backend, "two filled tables T -> I", "migration_plan", model(schema, "I", tables), analyze=True)
    twin(backend, "two filled tables T -> I backup", "migrate", model(schema, "I", tables), backup=True)


def exchange(backend, schema):
    initial = model(schema)
    target = model(schema, "I")
    for planner in ("python", "rust"):
        for analyze in (False, True):
            backend.reset()
            backend.save()
            cross(backend, f"create, analyze={analyze}", planner, initial, analyze=analyze)
            backend.execute(f"INSERT INTO {schema}.items(a, b) VALUES ('42', '1'), ('x', NULL)")
            cross(backend, f"T -> I backup, analyze={analyze}", planner, target, analyze=analyze, backup=True)


def main():
    with TemporaryDirectory(prefix="asqsp-", dir="/tmp") as tmp:
        root = Path(tmp)
        sqlite = Sqlite(root)
        for steps in (creation, conversions, grouped, exchange):
            steps(sqlite, "main")
        with cluster(root) as server:
            postgres = Postgres(server, "app")
            for steps in (creation, conversions, grouped, exchange):
                steps(postgres, "app")
    print("Python and Rust agree on migration_plan and migrate.")


if __name__ == "__main__":
    main()
