# Changelog

All notable changes to asqueel-migration (Rust) are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versions follow
[Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.5.4] — 2027-01-02

### Fixed

- Infer the PostgreSQL vector extension for writable tables with VEC
  columns, including ADD COLUMN and unbounded vectors. Preserve explicit
  extension declarations and activate the extension before table DDL.

## [0.5.3] — 2027-01-02

### Added

- Plan civil calendar data with `root.days`. Fill missing dates in batches,
  including leap days and ISO week boundaries. Verify the reviewed plan
  and check physical date bounds on all five backends.
- Read fresh MySQL snapshots when verifying calendar repairs. SQLite and
  DuckDB reject changes to existing calendar checks that need a table rebuild.

## [0.5.2] — 2026-12-31

### Fixed

- Preserve the unique flag when reading SQLite indexes.
- Match explicitly declared MySQL unique indexes by name and ordered
  columns without counting the same object again as a constraint.
- Avoid redundant index recreation after a successful migration or retry.

## [0.5.1] — 2026-12-23

### Fixed

- Reject declared and physical PostgreSQL `citext` keys before planning DDL.
  Check both ends of relations, including logical and virtual keys listed in
  `relation_keys`. Descriptive columns remain supported.

## [0.5.0] — 2026-12-22

- Use `migration_plan` and `migrate` to review and execute schema changes.
  The engine checks reviewed plans and conversion analyses before applying changes.
  The older `plan_migration` and `apply_migration` entry points are deprecated.
- PostgreSQL supports functions, triggers, vector columns and vector indexes.
  PostgreSQL and SQLite support caller-owned sessions.
- The versioned `asqueel-migration/1` contract connects Rust to Python and Node.js/Bun.
  Native packages target Linux x86-64 (glibc) and macOS arm64.
- Python users can install `asqueel-migration` and `asqueel-migration-engine==0.5.0`
  and choose `engine="rust"`. Python remains the default.
- The npm package `@asqueel/asqueel-migration-engine@0.5.0` loads its matching
  platform package. Integration in the JS client ships separately.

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
- The command `asqueel-migrate` with `migrate`, `migrate --apply` and
  `check`. It reads a JSON job on stdin and migrates a PostgreSQL database.
