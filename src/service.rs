//! Python `service`: plan and apply a migration with a plan identifier.

use crate::database::Database;
use crate::exceptions::{Error, Result};
use crate::migrator::SqlMigrator;
use crate::python::{json_dumps, text};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

/// Python `_prepare`: return the prepared migrator and the plan dict.
fn prepare<'d, 'a>(
    database: &'d mut (dyn Database + 'a),
    structure: &Value,
    allow_removals: bool,
    force: bool,
    backup: bool,
    ignore_constraint_name: bool,
) -> Result<(SqlMigrator<'d, 'a>, Value)> {
    if structure.is_null() {
        return Err(Error::SqlValidationError {
            errors: vec![
                "structure must be a dict or a JSON document containing an object".to_string(),
            ],
        });
    }
    let mut migrator = SqlMigrator::new(
        database,
        None,
        ignore_constraint_name,
        true,
        !allow_removals,
        force,
        backup,
        Some(structure.clone()),
    )?;
    migrator.prepare_migration_commands()?;
    let sql = migrator.get_changes()?;
    let warnings = migrator.warnings.clone();
    let skipped_changes: Vec<Value> = migrator
        .skipped
        .iter()
        .cloned()
        .map(Value::Object)
        .collect();
    let skipped: Vec<String> = skipped_changes
        .iter()
        .map(|change| text(&change["warning"]))
        .collect();
    let target: Map<String, Value> = migrator
        .db
        .connection_params(false)
        .into_iter()
        .filter(|(key, _)| {
            ["host", "port", "user", "dbname", "database", "server"].contains(&key.as_str())
        })
        .collect();
    let snapshot = json!({
        "database": migrator.db.get_dbname(),
        "target": target,
        "adapter": migrator.db.adapter_ref().type_name(),
        "current": migrator.sql_structure,
        "desired": migrator.orm_structure(),
        "sql": sql,
        "warnings": warnings,
        "allow_removals": allow_removals,
        "force": force,
        "backup": backup,
        "ignore_constraint_name": ignore_constraint_name,
    });
    let digest = Sha256::digest(json_dumps(&snapshot).as_bytes());
    let plan_id: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    let empty = sql.trim().is_empty()
        && !skipped_changes
            .iter()
            .any(|change| change["capability"].as_str() == Some("alter_generated_expression"));
    let plan = json!({
        "plan_id": plan_id,
        "sql": sql,
        "warnings": warnings,
        "skipped": skipped,
        "skipped_changes": skipped_changes,
        "empty": empty,
    });
    Ok((migrator, plan))
}

/// Return the reviewable migration plan without changing the database.
pub fn plan_migration(
    database: &mut dyn Database,
    structure: &Value,
    allow_removals: bool,
    force: bool,
    backup: bool,
    ignore_constraint_name: bool,
) -> Result<Value> {
    Ok(prepare(
        database,
        structure,
        allow_removals,
        force,
        backup,
        ignore_constraint_name,
    )?
    .1)
}

/// Apply the migration if it still matches `expected_plan`.
#[allow(clippy::too_many_arguments)]
pub fn apply_migration(
    database: &mut dyn Database,
    structure: &Value,
    expected_plan: &str,
    allow_removals: bool,
    force: bool,
    backup: bool,
    ignore_constraint_name: bool,
) -> Result<Value> {
    let (execution, warnings, backups, plan) = {
        let (mut migrator, plan) = prepare(
            database,
            structure,
            allow_removals,
            force,
            backup,
            ignore_constraint_name,
        )?;
        if expected_plan.is_empty() || Some(expected_plan) != plan["plan_id"].as_str() {
            return Err(Error::StaleMigrationPlan(
                "The migration plan changed; request and review a new plan".to_string(),
            ));
        }
        let skipped: Vec<String> = plan["skipped"]
            .as_array()
            .map(|items| items.iter().map(text).collect())
            .unwrap_or_default();
        if !skipped.is_empty() {
            return Err(Error::UnsupportedMigration(skipped.join("; ")));
        }
        let execution = migrator.apply_changes()?;
        let backups = migrator.verify_conversion_backups();
        (execution, migrator.warnings.clone(), backups, plan)
    };
    let remaining = plan_migration(
        database,
        structure,
        allow_removals && backups.is_empty(),
        false,
        false,
        ignore_constraint_name,
    )?;
    let verified = remaining["empty"].as_bool() == Some(true)
        && remaining["skipped"].as_array().is_none_or(Vec::is_empty);
    let mut result = plan.as_object().cloned().unwrap_or_default();
    result.insert("execution".to_string(), execution);
    result.insert("warnings".to_string(), json!(warnings));
    result.insert("backups".to_string(), Value::Object(backups));
    result.insert("verified".to_string(), Value::Bool(verified));
    result.insert("remaining".to_string(), remaining);
    Ok(Value::Object(result))
}
