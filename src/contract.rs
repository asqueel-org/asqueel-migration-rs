//! The versioned exchange contract `asqueel-migration/1`.
//!
//! A caller in another language sends one request and receives one
//! response, both JSON. The domain logic stays in the engine: the caller
//! sends the structure and the options, and gives the database connection
//! as a `Session`.
//!
//! Request:
//!
//! ```json
//! {"contract": "asqueel-migration/1", "op": "migration_plan",
//!  "structure": {...}, "options": {"analyze": true}, "expected_plan": null}
//! ```
//!
//! - `op`: `catalog` (the normalized structure of the live database),
//!   `migration_plan` or `migrate`.
//! - `options`: `analyze` (only `migration_plan`), `allow_removals`, `force`,
//!   `backup`, `ignore_constraint_name` (default true).
//! - `expected_plan` (only `migrate`): a plan identifier or a plan dict.
//!
//! Response: `{"contract": ..., "ok": true, "op": ..., "result": {...}}`.
//! The result of `migration_plan` and `migrate` is the plan or execution
//! dict of the service: SQL, warnings, skipped changes and conversion
//! analysis are its diagnosis. The result of `catalog` is `{"catalog": ...}`.
//!
//! Error: `{"contract": ..., "ok": false, "error": {"type": ..., "message": ...}}`.
//! `type` is the name of the Python exception class (`StaleMigrationPlan`,
//! `UnsupportedMigration`, `SqlValidationError`, `MigrationExecutionError`,
//! `SqlMigrationError`, ...) or `ContractError` for a request outside the
//! contract. Validation errors add `errors`; execution errors add `phase`,
//! `rolled_back` and `partial_state_possible`.

use crate::database::Database;
use crate::exceptions::Error;
use crate::service::{migrate, migration_plan};
use serde_json::{json, Value};

/// Version of the exchange contract.
pub const CONTRACT: &str = "asqueel-migration/1";

/// JSON Schema of the request and the response.
pub const EXCHANGE_SCHEMA: &str = include_str!("schemas/exchange-1.json");

/// The response of an error.
pub fn error_response(error: &Error) -> Value {
    let (kind, mut details) = match error {
        Error::SqlMigrationError(_) => ("SqlMigrationError", json!({})),
        Error::NonExistingDbException(_) => ("NonExistingDbException", json!({})),
        Error::SqlValidationError { errors } => ("SqlValidationError", json!({"errors": errors})),
        Error::SqlConnectionException { .. } => ("SqlConnectionException", json!({})),
        Error::MigrationExecutionError {
            phase,
            rolled_back,
            partial_state_possible,
            ..
        } => (
            "MigrationExecutionError",
            json!({"phase": phase, "rolled_back": rolled_back,
                   "partial_state_possible": partial_state_possible}),
        ),
        Error::StaleMigrationPlan(_) => ("StaleMigrationPlan", json!({})),
        Error::UnsupportedMigration(_) => ("UnsupportedMigration", json!({})),
        Error::ValueError(_) => ("ValueError", json!({})),
        Error::TypeError(_) => ("TypeError", json!({})),
    };
    details["type"] = Value::from(kind);
    details["message"] = Value::from(error.to_string());
    json!({"contract": CONTRACT, "ok": false, "error": details})
}

fn contract_error(message: String) -> Value {
    json!({"contract": CONTRACT, "ok": false,
           "error": {"type": "ContractError", "message": message}})
}

/// Run one request of the contract on `db` and return its response.
pub fn handle(db: &mut dyn Database, request: &Value) -> Value {
    let schema: Value = serde_json::from_str(EXCHANGE_SCHEMA).expect("valid bundled schema");
    let validator =
        jsonschema::draft202012::new(&schema["$defs"]["request"]).expect("valid bundled schema");
    if request.get("contract").and_then(Value::as_str) != Some(CONTRACT) {
        return contract_error(format!(
            "Unsupported contract {}; expected {CONTRACT}",
            request
                .get("contract")
                .map_or("None".to_string(), Value::to_string)
        ));
    }
    if let Some(error) = validator.iter_errors(request).next() {
        return contract_error(format!("Invalid request: {error}"));
    }
    let op = request["op"].as_str().unwrap_or_default();
    let options = request.get("options").cloned().unwrap_or(json!({}));
    let flag =
        |key: &str, default: bool| options.get(key).and_then(Value::as_bool).unwrap_or(default);
    let structure = request.get("structure").cloned().unwrap_or(Value::Null);
    let result = match op {
        "catalog" => {
            let dbname = db.get_dbname();
            let mut schemas = db.get_application_schemas();
            match db.get_tenant_schemas() {
                Ok(tenants) => schemas.extend(tenants),
                Err(error) => return error_response(&error),
            }
            db.adapter()
                .reader()
                .get_json_struct(&dbname, Some(&schemas))
                .map(|catalog| json!({"catalog": catalog}))
        }
        "migration_plan" => migration_plan(
            db,
            &structure,
            flag("analyze", false),
            flag("allow_removals", false),
            flag("force", false),
            flag("backup", false),
            flag("ignore_constraint_name", true),
        ),
        _ => migrate(
            db,
            &structure,
            request
                .get("expected_plan")
                .filter(|value| !value.is_null()),
            flag("allow_removals", false),
            flag("force", false),
            flag("backup", false),
            flag("ignore_constraint_name", true),
        ),
    };
    match result {
        Ok(result) => json!({"contract": CONTRACT, "ok": true, "op": op, "result": result}),
        Err(error) => error_response(&error),
    }
}
