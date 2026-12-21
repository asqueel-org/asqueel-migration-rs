//! Python `adapters`: one adapter and one database class per backend.

pub mod duckdb_adapter;
pub mod mssql_adapter;
pub mod mysql_adapter;
pub mod pg_adapter;
pub mod sqlite_adapter;

pub use duckdb_adapter::{DuckdbAdapter, DuckdbDatabase};
pub use mssql_adapter::{MssqlAdapter, MssqlDatabase};
pub use mysql_adapter::{MysqlAdapter, MysqlDatabase};
pub use pg_adapter::{PgAdapter, PgDatabase};
pub use sqlite_adapter::{SqliteAdapter, SqliteDatabase};

use crate::database::Database;
use crate::exceptions::{Error, Result};
use rusqlite::Connection;
use serde_json::{Map, Value};

/// Python `DATABASE_CLASSES`: the backend names.
pub const DATABASE_CLASSES: &[&str] = &[
    "duckdb",
    "mssql",
    "mysql",
    "postgres",
    "postgres3",
    "sqlite",
];

/// Python `database_for`: build the database object of one backend.
pub fn database_for<'a>(
    implementation: &str,
    connection_params: Map<String, Value>,
    application_schemas: Option<Vec<String>>,
    read_only_schemas: Option<Vec<String>>,
    tenant_schemas: Option<Vec<String>>,
    connection: Option<&'a Connection>,
) -> Result<Box<dyn Database + 'a>> {
    let name = implementation.split(':').next().unwrap_or_default();
    if !DATABASE_CLASSES.contains(&name) {
        return Err(Error::SqlMigrationError(format!(
            "Unsupported migration backend: {implementation}"
        )));
    }
    if connection.is_some() && name != "sqlite" {
        return Err(Error::SqlMigrationError(format!(
            "Only SQLite migrates through a caller connection, not {implementation}"
        )));
    }
    match name {
        "duckdb" => Ok(Box::new(DuckdbDatabase::new(
            connection_params,
            application_schemas,
            read_only_schemas,
            tenant_schemas,
        )?)),
        "mssql" => Ok(Box::new(MssqlDatabase::new(
            connection_params,
            application_schemas,
            read_only_schemas,
            tenant_schemas,
        )?)),
        "mysql" => Ok(Box::new(MysqlDatabase::new(
            connection_params,
            application_schemas,
            read_only_schemas,
            tenant_schemas,
        )?)),
        "sqlite" => Ok(Box::new(SqliteDatabase::new(
            connection_params,
            application_schemas,
            read_only_schemas,
            tenant_schemas,
            connection,
        )?)),
        _ => Ok(Box::new(PgDatabase::new(
            connection_params,
            application_schemas,
            read_only_schemas,
            tenant_schemas,
        )?)),
    }
}

/// The database facade of `implementation` on a caller session. Every read,
/// lock, check and DDL statement runs on `session`; the engine opens no
/// other connection. PostgreSQL and SQLite accept a session.
pub fn database_for_session(
    implementation: &str,
    connection_params: Map<String, Value>,
    application_schemas: Option<Vec<String>>,
    read_only_schemas: Option<Vec<String>>,
    tenant_schemas: Option<Vec<String>>,
    session: crate::session::SharedSession,
) -> Result<Box<dyn Database>> {
    let name = implementation.split(':').next().unwrap_or_default();
    match name {
        "postgres" | "postgres3" => Ok(Box::new(PgDatabase::with_session(
            connection_params,
            application_schemas,
            read_only_schemas,
            tenant_schemas,
            session,
        )?)),
        "sqlite" => Ok(Box::new(SqliteDatabase::with_session(
            connection_params,
            application_schemas,
            read_only_schemas,
            tenant_schemas,
            session,
        )?)),
        _ => Err(Error::SqlMigrationError(format!(
            "Only PostgreSQL and SQLite migrate through a caller session, not {implementation}"
        ))),
    }
}
