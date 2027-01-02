//! Rust port of the Asqueel migrator asqueel-migration 0.4.0.
//!
//! Each module translates the Python module of the same name, with the same
//! functions, steps and names. A name changes only for the Rust convention.

pub mod adapters;
mod calendar;
pub mod cli;
pub mod command_builder;
pub mod contract;
pub mod conversion_checks;
pub mod database;
pub mod dictdiffer;
pub mod diff_engine;
pub mod driver_error;
pub mod exceptions;
pub mod executor;
pub mod json_producer;
mod key_types;
pub mod migrator;
pub mod python;
pub mod readers;
pub mod service;
pub mod session;
mod sql;
pub mod sqlite_conversion;
pub mod structures;
pub mod validation;
pub mod writers;

pub use adapters::{
    database_for, database_for_session, DuckdbAdapter, DuckdbDatabase, MssqlAdapter, MssqlDatabase,
    MysqlAdapter, MysqlDatabase, PgAdapter, PgDatabase, SqliteAdapter, SqliteDatabase,
};
pub use exceptions::{Error, Result};
pub use json_producer::JsonStructureProducer;
pub use migrator::SqlMigrator;
#[allow(deprecated)]
pub use service::{apply_migration, plan_migration};
pub use service::{migrate, migration_plan};
pub use session::{Session, SharedSession, StepSession, SESSION_CONTRACT};
pub use structures::{
    new_column_item, new_constraint_item, new_event_trigger_item, new_extension_item,
    new_function_item, new_index_item, new_relation_item, new_schema_item, new_structure_root,
    new_table_item, new_trigger_item, FORMAT_VERSION,
};
pub use validation::StructureValidator;
