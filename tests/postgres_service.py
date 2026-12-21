"""Run `tests/postgres_service.rs` on a disposable PostgreSQL cluster.

initdb and pg_ctl must be on PATH, and LC_ALL must name a valid locale.
The cluster listens on a private Unix socket only.
"""
import os
import subprocess
import sys
from pathlib import Path
from tempfile import TemporaryDirectory

from pipeline_parity import PROJECT, cluster


def main():
    with TemporaryDirectory(prefix="asqpg-", dir="/tmp") as tmp, cluster(Path(tmp)) as server:
        env = dict(os.environ, ASQUEEL_PG_HOST=server["host"], ASQUEEL_PG_PORT=server["port"],
                   ASQUEEL_PG_USER=server["user"])
        command = ["cargo", "test", "--offline", "--test", "postgres_service", "--", "--test-threads=1"]
        sys.exit(subprocess.run(command, cwd=PROJECT, env=env).returncode)


if __name__ == "__main__":
    main()
