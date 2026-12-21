"""The same migration through Python, the Rust engine from Python, Node.js and Bun.

Run with the asqueel-migration branch `feat/rust-engine` on the import path,
the Python binding installed, and an asqueel-js checkout (environment
variable ASQUEEL_JS) with `@asqueel/asqueel-migration-engine` in its node_modules.

Each step runs once per caller, each time on a restored copy of the same
database. The reference is the Python engine. Every other caller must give
the same result (or the same exception class and message) and the same
data after the step:

- `rust-python`: `database_for(..., engine="rust")`, engine connections;
- `rust-python-session`: the same, on a caller's sqlite3/psycopg connection;
- `node`: asqueel-js `databaseFor(..., {engine: 'rust'})`, engine connections;
- `node-session`: the same, on a node:sqlite or pg connection (step protocol);
- `bun-session`: the same in Bun, on a bun:sqlite or pg connection.

Exception classes: Node raises the classes of asqueel-js with the same names.
"""
import json
import os
import sqlite3
import subprocess
import sys
import warnings
from pathlib import Path
from tempfile import TemporaryDirectory

import psycopg

from engine_parity import check, model, outcome, run, table, FAILURES, STEPS
from pipeline_parity import Postgres, Sqlite, cluster

warnings.simplefilter("ignore", DeprecationWarning)

HERE = Path(__file__).resolve().parent
ASQUEEL_JS = Path(os.environ.get("ASQUEEL_JS", HERE.parents[1] / "asqueel-js-engine"))


def script(runtime, backend, mode, op, structure, flags):
    job = {"backend": backend.name, "connection": backend.connection(), "schemas": backend.schemas,
           "op": op, "structure": structure, "flags": flags, "mode": mode}
    process = subprocess.run([runtime, str(HERE / "node_engine.mjs"), str(ASQUEEL_JS)], input=json.dumps(job),
                             capture_output=True, text=True)
    if process.returncode or not process.stdout:
        return {"error": process.stderr.strip()[-2000:], "type": "process", "attributes": {}}
    return json.loads(process.stdout)


def session(backend, op, structure, flags):
    if backend.name == "sqlite":
        connection = sqlite3.connect(backend.path, isolation_level=None)
    else:
        connection = psycopg.connect(**backend.connection(), autocommit=True)
    try:
        return run(backend, "rust", op, structure, flags, connection=connection)
    finally:
        connection.close()


CALLERS = {
    "rust-python": lambda backend, op, structure, flags: run(backend, "rust", op, structure, flags),
    "rust-python-session": session,
    "node": lambda backend, *args: script("node", backend, "native", *args),
    "node-session": lambda backend, *args: script("node", backend, "session", *args),
    "bun-session": lambda backend, *args: script("bun", backend, "session", *args),
}


def normal(result):
    """Results as JSON; Python's `attributes` keep only keys the error has, driver errors drop `args`."""
    result = json.loads(json.dumps(result))
    if "error" in result:
        result["attributes"] = {key: value for key, value in result.get("attributes", {}).items()
                                if value is not None}
        # The Python args tuple has no JavaScript counterpart.
        for key in ("driver", "original_error"):
            if isinstance(result.get(key), dict):
                result[key].pop("args")
    return result


def every(backend, label, op, structure, *, expect="ok", **flags):
    backend.save()
    reference = normal(run(backend, "python", op, structure, flags))
    reference_dump = backend.dump()
    check(f"{backend.name} {label} outcome {expect}", outcome(reference) == expect, json.dumps(reference)[:800])
    for name, caller in CALLERS.items():
        backend.restore()
        result = normal(caller(backend, op, structure, flags))
        check(f"{backend.name} {label} {name}", result == reference,
              f"\npython={json.dumps(reference, sort_keys=True)[:1500]}\n{name}={json.dumps(result, sort_keys=True)[:1500]}")
        check(f"{backend.name} {label} {name} data", backend.dump() == reference_dump, "data differs")
    return reference


def steps(backend):
    schema = backend.schemas[0]
    if backend.name == "sqlite":
        # A caller connection opens (and creates) the file: every caller starts from an empty file.
        sqlite3.connect(backend.path).close()
    base = model(schema)
    every(backend, "create plan", "migration_plan", base)
    every(backend, "create", "migrate", base)
    backend.execute(
        f"INSERT INTO {table(backend, 'region')} (country, code, label) VALUES "
        f"('IT', 'MI', 'Milano'), ('JP', 'TYO', '東京')",
        f"INSERT INTO {table(backend, 'site')} (id, name, country, code, population) VALUES "
        f"(1, 'Duomo', 'IT', 'MI', '1350000'), (2, 'Zürich ohne Region', NULL, NULL, NULL), "
        f"(3, '浅草', 'JP', 'TYO', 'abc')")
    extended = model(schema, site_extra=[{"name": "note", "dtype": "T"}])
    every(backend, "add column", "migrate", extended)
    lossy = model(schema, site_extra=[{"name": "note", "dtype": "T"}], population="L")
    every(backend, "lossy plan", "migration_plan", lossy, analyze=True, expect="skipped")
    every(backend, "lossy refused", "migrate", lossy, expect="UnsupportedMigration")
    plan = run(backend, "python", "migration_plan", lossy, {"analyze": True, "force": True})
    every(backend, "force with reviewed plan", "migrate", lossy, force=True, expected_plan=plan["plan_id"])
    stale = run(backend, "python", "migration_plan", extended, {"analyze": True, "allow_removals": True})
    # A column added after the review changes the catalog: the plan with removals changes.
    backend.execute(f"ALTER TABLE {table(backend, 'site')} ADD COLUMN extra TEXT")
    every(backend, "stale plan", "migrate", extended, allow_removals=True, expected_plan=stale,
          expect="StaleMigrationPlan")
    every(backend, "second plan", "migration_plan", lossy, analyze=True, expect="empty")


def main():
    only = set(sys.argv[1:])
    with TemporaryDirectory(prefix="asqbp-", dir="/tmp") as tmp:
        root = Path(tmp)
        if not only or "sqlite" in only:
            steps(Sqlite(root))
        if not only or "postgres" in only:
            with cluster(root) as server:
                postgres = Postgres(server, "geo")
                postgres.admin("CREATE DATABASE work")
                steps(postgres)
    print(f"{len(STEPS)} checks, {len(FAILURES)} failures")
    if FAILURES:
        raise SystemExit(1)


if __name__ == "__main__":
    main()
