# Changelog

All notable changes to asqueel-migration-rs are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versions follow
[Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.4.0] — 2026-12-03

First release on crates.io. The version number follows the minor version of
Python asqueel-migration. The crate is a translation of asqueel-migration 0.4.0:
each Rust module translates the Python module of the same name.

### Added

- `plan_migration` and `apply_migration`, with the arguments and the results of
  the Python service functions. The results are the same JSON, with the same
  `plan_id`.
- `database_for` and the backends `PgDatabase`, `SqliteDatabase`,
  `DuckdbDatabase`, `MysqlDatabase` and `MssqlDatabase`.
- The options `allow_removals`, `force`, `backup` and `ignore_constraint_name`.
- Validation of a `structure-1.0` document against its JSON schema.
- The command `asqueel-migration-rs` with `migrate`, `migrate --apply` and
  `check`. It reads a JSON job on stdin and migrates a PostgreSQL database.
