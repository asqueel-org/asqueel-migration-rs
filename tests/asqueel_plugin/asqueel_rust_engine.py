"""pytest plugin: run the Asqueel test suite with the Rust migration engine.

Use: `pytest -p asqueel_rust_engine` with this folder on PYTHONPATH. Every
`database_for` call of `asqueel.migration` gets `engine="rust"`, as the
configuration `migration_engine="rust"` gives it. The plugin records the
calls, so a run that never reached the engine is visible.
"""
import atexit

import asqueel.migration as migration

CALLS = []
_database_for = migration.database_for


def database_for(*args, **kwargs):
    kwargs.setdefault("engine", "rust")
    database = _database_for(*args, **kwargs)
    CALLS.append(type(database).__name__)
    return database


migration.database_for = database_for
atexit.register(lambda: print(f"\nasqueel_rust_engine: {len(CALLS)} database_for calls, "
                              f"{CALLS.count('RustDatabase')} on the Rust engine"))
