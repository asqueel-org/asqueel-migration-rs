"""Run the PostgreSQL tests of Asqueel on a disposable cluster, with each engine.

Arguments: the Asqueel checkout and its Python. The run without the plugin
uses the Python engine; the run with `-p asqueel_rust_engine` uses the
Rust engine for every `database_for` call of `asqueel.migration`.
"""
import os
import subprocess
import sys
from pathlib import Path
from tempfile import TemporaryDirectory

from psycopg.conninfo import make_conninfo

from pipeline_parity import cluster

HERE = Path(__file__).resolve().parent


def main():
    checkout, python = sys.argv[1], sys.argv[2]
    results = {}
    with TemporaryDirectory(prefix="asqap-", dir="/tmp") as tmp, cluster(Path(tmp)) as server:
        env = dict(os.environ, ASQUEEL_TEST_DSN=make_conninfo(**server, dbname="postgres"),
                   PYTHONPATH=str(HERE / "asqueel_plugin"))
        for engine, plugin in (("python", []), ("rust", ["-p", "asqueel_rust_engine"])):
            command = [python, "-m", "pytest", "-q", "-p", "no:cacheprovider", "--no-cov", "-m", "postgresql",
                       *plugin]
            process = subprocess.run(command, cwd=checkout, env=env, capture_output=True, text=True)
            tail = process.stdout.strip().splitlines()[-25:]
            results[engine] = process.returncode
            print(f"== {engine} engine (rc={process.returncode})")
            print("\n".join(tail))
    raise SystemExit(max(results.values()))


if __name__ == "__main__":
    main()
