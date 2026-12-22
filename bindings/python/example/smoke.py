"""Check an installed asqueel-migration-engine wheel without asqueel-migration.

The script loads the module, checks its version and contracts, then runs a
migration on a new SQLite file and on a caller connection inside a
transaction. CI runs it on every wheel it builds.

Run:
    python smoke.py
"""
import json
import sqlite3
import tempfile
from pathlib import Path

import asqueel_migration_engine as engine

STRUCTURE = {"root": {"entity": "db", "entity_name": "example", "extensions": {}, "event_triggers": {},
                      "schemas": {"main": {"entity": "schema", "entity_name": "main", "schema_name": "main",
                                           "tables": {"items": {
    "entity": "table", "entity_name": "items", "schema_name": "main", "table_name": "items",
    "attributes": {"pkeys": "id"}, "constraints": {}, "indexes": {}, "relations": {}, "columns": {
        "id": {"entity": "column", "entity_name": "id", "schema_name": "main", "table_name": "items",
               "column_name": "id", "attributes": {"dtype": "L", "notnull": "_auto_"}},
        "big": {"entity": "column", "entity_name": "big", "schema_name": "main", "table_name": "items",
                "column_name": "big", "attributes": {"dtype": "L"}}}}}}}}}


class Session:
    def __init__(self, connection):
        self.connection = connection

    def query(self, sql, parameters):
        return json.dumps([list(row) for row in self.connection.execute(sql, json.loads(parameters))])

    def batch(self, sql):
        self.connection.execute(sql)

    def in_transaction(self):
        return self.connection.in_transaction


def job(path, op):
    return json.dumps({"backend": "sqlite", "connection": {"dbname": str(path)}, "application_schemas": ["main"],
                       "request": {"contract": engine.CONTRACT, "op": op, "structure": STRUCTURE, "options": {}}})


def main():
    assert engine.__version__.startswith("0.5."), engine.__version__
    assert engine.CONTRACT == "asqueel-migration/1"
    assert engine.SESSION_CONTRACT == "asqueel-migration-session/1"
    folder = Path(tempfile.mkdtemp())
    own = folder / "own.db"
    sqlite3.connect(own).close()
    response = json.loads(engine.run(job(own, "migrate")))
    assert response["ok"] and response["result"]["remaining"]["empty"], response
    connection = sqlite3.connect(folder / "caller.db", isolation_level=None)
    connection.execute("BEGIN")
    response = json.loads(engine.run(job(folder / "caller.db", "migrate"), Session(connection)))
    assert response["ok"] and connection.in_transaction, response
    connection.execute("INSERT INTO items (id, big) VALUES (1, 9223372036854775807)")
    connection.execute("COMMIT")
    response = json.loads(engine.run(job(folder / "caller.db", "migrate"), Session(connection)))
    assert response["ok"] and response["result"]["empty"], response
    failed = json.loads(engine.run(json.dumps({"backend": "sqlite", "connection": {"dbname": str(own)},
                                               "request": {"contract": "asqueel-migration/0", "op": "catalog"}})))
    assert failed["error"]["type"] == "ContractError", failed
    print(f"asqueel-migration-engine {engine.__version__}: ok")


if __name__ == "__main__":
    main()
