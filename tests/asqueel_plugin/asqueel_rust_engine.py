"""pytest plugin: run the Asqueel test suite with the Rust migration engine.

Use: `pytest -p asqueel_rust_engine` with this folder on PYTHONPATH. Every
`database_for` call of `asqueel.migration` gets `engine="rust"`, as the
configuration `migration_engine="rust"` gives it.

- A test marked `migration_engine(...)` chooses its engines itself (the
  internals of the Python engine, or both engines side by side): the
  plugin leaves its calls as they are.
- A call that names its engine keeps it.
- The plugin counts the calls, so a run that never reached the engine is
  visible. An exception of the engine goes to the test unchanged.
"""
import pytest

import asqueel.migration as migration

CALLS = []
_database_for = migration.database_for
_forced = {"engine": "rust"}


def database_for(*args, **kwargs):
    if _forced["engine"] is not None:
        kwargs.setdefault("engine", _forced["engine"])
    database = _database_for(*args, **kwargs)
    CALLS.append(type(database).__name__)
    return database


migration.database_for = database_for


@pytest.hookimpl(wrapper=True)
def pytest_runtest_call(item):
    marker = item.get_closest_marker("migration_engine")
    _forced["engine"] = None if marker is not None else "rust"
    try:
        return (yield)
    finally:
        _forced["engine"] = "rust"


def pytest_terminal_summary(terminalreporter):
    terminalreporter.write_line(f"asqueel_rust_engine: {len(CALLS)} database_for calls, "
                                f"{CALLS.count('RustDatabase')} on the Rust engine")
