"""Check that the plugin asqueel_rust_engine lets failures reach pytest.

Arguments: the Python of an environment with Asqueel and the engine. The
script writes three tests in a temporary folder and runs pytest on them
with the plugin: an engine error caught with pytest.raises passes, an engine
error not caught fails the test, a failed assertion fails the test. pytest
must report 1 passed, 2 failed and exit with code 1.
"""
import os
import subprocess
import sys
import textwrap
from pathlib import Path
from tempfile import TemporaryDirectory

HERE = Path(__file__).resolve().parent

TESTS = textwrap.dedent('''
    import pytest
    from asqueel import AsqueelDb, MigrationError, SqlDatabaseConfig


    def recipe(path):
        class Recipe(SqlDatabaseConfig):
            def main(self, root):
                db = root.db(implementation='sqlite', conninfo=str(path))
                columns = db.packages().package('app', sqlschema='main', sqlprefix=False).tables().table(
                    'items', pkey='id').columns()
                columns.column('id', dtype='L')
        return Recipe


    def stale(tmp_path):
        db = AsqueelDb(recipe(tmp_path / 'x.db'))
        try:
            db.migrate(expected_plan='0' * 64)
        finally:
            db.closeConnection()


    def test_engine_error_caught(tmp_path):
        with pytest.raises(MigrationError, match='The migration plan changed'):
            stale(tmp_path)


    def test_engine_error_not_caught(tmp_path):
        stale(tmp_path)


    def test_assertion(tmp_path):
        db = AsqueelDb(recipe(tmp_path / 'y.db'))
        try:
            assert db.migration_plan()['empty']
        finally:
            db.closeConnection()
''')


def main():
    python = sys.argv[1]
    with TemporaryDirectory() as folder:
        Path(folder, "test_plugin_failures.py").write_text(TESTS)
        env = dict(os.environ, PYTHONPATH=str(HERE))
        process = subprocess.run([python, "-m", "pytest", "-q", "-p", "no:cacheprovider", "-p",
                                  "asqueel_rust_engine", "test_plugin_failures.py"],
                                 cwd=folder, env=env, capture_output=True, text=True)
    output = process.stdout
    print(output[-2500:])
    checks = {
        "exit code 1": process.returncode == 1,
        "1 passed, 2 failed": "2 failed, 1 passed" in output,
        "engine error shown": "StaleMigrationPlan" in output and "The migration plan changed" in output,
        "all calls on the Rust engine": "on the Rust engine" in output
        and output.split("asqueel_rust_engine: ")[1].split(" database_for")[0]
        == output.split("calls, ")[1].split(" on the")[0],
    }
    for label, ok in checks.items():
        print(("ok   " if ok else "FAIL ") + label)
    raise SystemExit(0 if all(checks.values()) else 1)


if __name__ == "__main__":
    main()
