//! Python `exceptions`: migration system exceptions.
//!
//! Each Python exception class is one variant. The `Display` text is the
//! Python `str()` of the exception. `ValueError` and `TypeError` are the
//! Python built-in exceptions that the reference raises.

use crate::driver_error::{pg_error, sqlite_error, DriverError};
use std::fmt;

#[derive(Debug)]
pub enum Error {
    /// Python `SqlMigrationError`: base exception for the SQL migration system.
    SqlMigrationError(String),
    /// Python `NonExistingDbException`: the target database does not exist yet.
    NonExistingDbException(String),
    /// Python `SqlValidationError`: the structure violates the contract.
    SqlValidationError { errors: Vec<String> },
    /// Python `SqlConnectionException`: the connection failed for another reason.
    SqlConnectionException {
        dbname: String,
        original_error: String,
    },
    /// Python `MigrationExecutionError`: a migration phase failed.
    /// `original` keeps the driver error that Python keeps in `original_error`.
    MigrationExecutionError {
        phase: String,
        original_error: String,
        original: Option<Box<DriverError>>,
        rolled_back: bool,
        partial_state_possible: bool,
    },
    /// The exception of a Python database driver (see `driver_error`).
    DriverError(Box<DriverError>),
    /// Python `service.StaleMigrationPlan`.
    StaleMigrationPlan(String),
    /// Python `service.UnsupportedMigration`.
    UnsupportedMigration(String),
    /// Python built-in `ValueError`.
    ValueError(String),
    /// Python built-in `TypeError`.
    TypeError(String),
}

impl Error {
    /// Python `MigrationExecutionError.__init__`.
    pub fn migration_execution_error(
        phase: &str,
        original_error: &Error,
        rolled_back: bool,
        partial_state_possible: bool,
    ) -> Error {
        let original = match original_error {
            Error::DriverError(driver_error) => Some(driver_error.clone()),
            _ => None,
        };
        Error::MigrationExecutionError {
            phase: phase.to_string(),
            original_error: original_error.to_string(),
            original,
            rolled_back,
            partial_state_possible,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::SqlMigrationError(message)
            | Error::NonExistingDbException(message)
            | Error::StaleMigrationPlan(message)
            | Error::UnsupportedMigration(message)
            | Error::ValueError(message)
            | Error::TypeError(message) => write!(f, "{message}"),
            Error::SqlValidationError { errors } => write!(f, "{}", errors.join("\n")),
            Error::DriverError(driver_error) => write!(f, "{}", driver_error.message),
            Error::SqlConnectionException {
                dbname,
                original_error,
            } => write!(f, "Cannot connect to database '{dbname}': {original_error}"),
            Error::MigrationExecutionError {
                phase,
                original_error,
                rolled_back,
                partial_state_possible,
                ..
            } => {
                let outcome = if *rolled_back && *partial_state_possible {
                    "DDL rolled back; separately created database remains"
                } else if *rolled_back {
                    "DDL rolled back"
                } else if *partial_state_possible {
                    "migration may be partially applied"
                } else {
                    "no migration DDL applied"
                };
                write!(
                    f,
                    "migration phase '{phase}' failed ({outcome}): {original_error}"
                )
            }
        }
    }
}

impl std::error::Error for Error {}

/// Python psycopg error (see `driver_error::pg_error`); without the query
/// text the message has no `LINE` context.
impl From<postgres::Error> for Error {
    fn from(error: postgres::Error) -> Self {
        pg_error(error, "")
    }
}

/// Python sqlite3 error (see `driver_error::sqlite_error`).
impl From<rusqlite::Error> for Error {
    fn from(error: rusqlite::Error) -> Self {
        sqlite_error(error)
    }
}

impl From<serde_json::Error> for Error {
    fn from(error: serde_json::Error) -> Self {
        Error::TypeError(error.to_string())
    }
}

pub type Result<T> = std::result::Result<T, Error>;
