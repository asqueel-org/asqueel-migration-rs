//! Python `readers`: one database reader per dialect.

pub mod base_reader;
pub mod duckdb_reader;
pub mod mssql_reader;
pub mod mysql_reader;
pub mod pg_reader;
pub mod sqlite_reader;

pub use base_reader::BaseReader;
pub use duckdb_reader::DuckdbReader;
pub use mssql_reader::MssqlReader;
pub use mysql_reader::MysqlReader;
pub use pg_reader::PgReader;
pub use sqlite_reader::SqliteReader;
