"""Migrate a SQLite file with the Rust engine, then on a connection of the caller.

Install:
    pip install 'asqueel-migration[rust]'
Run:
    python migrate_sqlite.py
"""
import sqlite3
import tempfile
from pathlib import Path

from asqueel_migration import JsonStructureProducer, database_for, migrate, migration_plan

STRUCTURE = JsonStructureProducer({"db": "example", "schemas": [{"name": "main", "tables": [
    {"name": "items", "pkey": "id", "columns": [{"name": "id", "dtype": "L"}, {"name": "label", "dtype": "T"}]},
]}]}).get_json_struct()


def main():
    folder = Path(tempfile.mkdtemp())
    path = folder / "example.db"
    sqlite3.connect(path).close()

    # 1. The engine opens its own connections.
    db = database_for("sqlite", {"dbname": str(path)}, application_schemas=["main"], engine="rust")
    plan = migration_plan(db, STRUCTURE, analyze=True)
    print(plan["sql"])
    result = migrate(db, STRUCTURE, expected_plan=plan)
    print("verified:", result["verified"], "remaining empty:", result["remaining"]["empty"])

    # 2. The engine works on the connection of the caller, inside its transaction.
    connection = sqlite3.connect(folder / "caller.db", isolation_level=None)
    connection.execute("BEGIN")
    db = database_for("sqlite", {"dbname": str(folder / "caller.db")}, application_schemas=["main"],
                      engine="rust", connection=connection)
    migrate(db, STRUCTURE)
    print("caller transaction still open:", connection.in_transaction)
    connection.execute("COMMIT")
    connection.close()


if __name__ == "__main__":
    main()
