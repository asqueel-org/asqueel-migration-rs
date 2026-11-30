//! Python `writers`: one SQL writer per dialect.

pub mod base_writer;
pub mod duckdb_writer;
pub mod pg_writer;
pub mod sqlite_writer;

pub use base_writer::BaseWriter;
pub use duckdb_writer::DuckdbWriter;
pub use pg_writer::PgWriter;
pub use sqlite_writer::SqliteWriter;
