"""Rust engine of asqueel-migration.

Do not call this package directly: select it with
``asqueel_migration.database_for(..., engine="rust")``.
"""
from ._engine import CONTRACT, SESSION_CONTRACT, __version__, run

__all__ = ["CONTRACT", "SESSION_CONTRACT", "__version__", "run"]
