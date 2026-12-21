//! Python `exceptions`: migration system exceptions.
//!
//! Each Python exception class is one variant. The `Display` text is the
//! Python `str()` of the exception. `ValueError` and `TypeError` are the
//! Python built-in exceptions that the reference raises.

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
    MigrationExecutionError {
        phase: String,
        original_error: String,
        rolled_back: bool,
        partial_state_possible: bool,
    },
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
        Error::MigrationExecutionError {
            phase: phase.to_string(),
            original_error: original_error.to_string(),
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
            Error::SqlConnectionException {
                dbname,
                original_error,
            } => write!(f, "Cannot connect to database '{dbname}': {original_error}"),
            Error::MigrationExecutionError {
                phase,
                original_error,
                rolled_back,
                partial_state_possible,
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

/// Python `str()` of a psycopg error: the server message, then the DETAIL
/// and HINT lines of libpq. The `LINE n:` context of libpq has no
/// counterpart in the Rust driver.
impl From<postgres::Error> for Error {
    fn from(error: postgres::Error) -> Self {
        let Some(db_error) = error.as_db_error() else {
            return Error::SqlMigrationError(error.to_string());
        };
        let mut text = db_error.message().to_string();
        if let Some(detail) = db_error.detail() {
            text.push_str(&format!("\nDETAIL:  {detail}"));
        }
        if let Some(hint) = db_error.hint() {
            text.push_str(&format!("\nHINT:  {hint}"));
        }
        Error::SqlMigrationError(text)
    }
}

impl From<rusqlite::Error> for Error {
    fn from(error: rusqlite::Error) -> Self {
        Error::SqlMigrationError(error.to_string())
    }
}

impl From<serde_json::Error> for Error {
    fn from(error: serde_json::Error) -> Self {
        Error::TypeError(error.to_string())
    }
}

pub type Result<T> = std::result::Result<T, Error>;
