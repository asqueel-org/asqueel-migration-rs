//! Python `service`: transport-independent migration operations on
//! caller-owned databases.
//!
//! The caller owns connection cleanup. Plan identifiers detect changes
//! between review and execution; they are not authorization tokens and
//! cannot prevent concurrent external DDL.

use crate::conversion_checks::{ConversionChecks, TableKey};
use crate::database::Database;
use crate::exceptions::{Error, Result};
use crate::migrator::SqlMigrator;
use crate::python::{json_dumps, text};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::cell::RefCell;

/// Python `hashlib.sha256(text.encode()).hexdigest()`.
fn sha256_hex(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Python `_prepare`: return the prepared migrator and the plan dict.
#[allow(clippy::too_many_arguments)]
fn prepare<'d, 'a>(
    database: &'d mut (dyn Database + 'a),
    structure: &Value,
    allow_removals: bool,
    force: bool,
    backup: bool,
    ignore_constraint_name: bool,
    collect: bool,
) -> Result<(SqlMigrator<'d, 'a>, Value)> {
    // The legacy constructor permits deferred assignment; service operations
    // require an explicit desired schema before inspecting the database.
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
    if collect {
        migrator.conversion_checks = Some(ConversionChecks::new());
    }
    let plan = build_plan(&mut migrator, force)?;
    Ok((migrator, plan))
}

/// Python `_build_plan`. The plan records the caller's force flag, before
/// backup implies force.
fn build_plan(migrator: &mut SqlMigrator, force: bool) -> Result<Value> {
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
        "allow_removals": !migrator.remove_disabled,
        "force": force,
        "backup": migrator.backup,
        "ignore_constraint_name": migrator.ignore_constraint_name,
    });
    let plan_id = sha256_hex(&json_dumps(&snapshot));
    // A changed generated expression emits no SQL, yet the database differs.
    let empty = sql.trim().is_empty()
        && !skipped_changes
            .iter()
            .any(|change| change["capability"].as_str() == Some("alter_generated_expression"));
    Ok(json!({
        "plan_id": plan_id,
        "sql": sql,
        "warnings": warnings,
        "skipped": skipped,
        "skipped_changes": skipped_changes,
        "empty": empty,
    }))
}

/// Python `_structural_plan`.
fn structural_plan(migrator: &SqlMigrator, plan: &mut Value) {
    let Some(checks) = &migrator.conversion_checks else {
        return;
    };
    if !checks.tables.is_empty() {
        // Keep structural identifiers distinct from legacy execution fingerprints.
        plan["conversions"] = checks.report();
        plan["plan_id"] = Value::from(sha256_hex(&format!("structure:{}", text(&plan["plan_id"]))));
        plan["empty"] = Value::Bool(false);
    }
}

/// Python `_resolve`: measure once per table, then generate the actual
/// loss/backup handling. `connection` is Python `connection is not None`:
/// the adapter holds the connection of its open `conversion_transaction`.
fn resolve(
    migrator: &mut SqlMigrator,
    preview: &Value,
    force: bool,
    connection: bool,
) -> Result<(Value, String)> {
    let catalog = migrator.sql_structure.clone();
    if connection {
        migrator.conversion_connection = true;
    }
    let mut checks = migrator
        .conversion_checks
        .take()
        .expect("the service collects conversion checks");
    let measured = {
        let db = RefCell::new(&mut *migrator.db);
        let quote = |name: &str| db.borrow().adapter_ref().adapt_sql_name(name);
        let mut execute = |sql: &str| {
            let mut db = db.borrow_mut();
            if connection {
                db.adapter().conversion_execute(sql, &[])
            } else {
                db.execute(sql, &[])
            }
        };
        checks.measure(&mut execute, &quote)
    };
    migrator.conversion_checks = Some(checks);
    measured?;
    if !connection && !migrator.db.has_borrowed_connection() {
        migrator.db.commit()?;
    }
    let mut resolved = build_plan(migrator, force)?;
    if migrator.sql_structure != catalog {
        return Err(Error::StaleMigrationPlan(
            "The catalog changed during conversion planning".to_string(),
        ));
    }
    let analysis = migrator
        .conversion_checks
        .as_ref()
        .expect("the service collects conversion checks")
        .report();
    let legacy_id = text(&resolved["plan_id"]);
    let analysis_id = sha256_hex(&json_dumps(&json!([legacy_id, analysis])));
    resolved["plan_id"] = preview["plan_id"].clone();
    resolved["conversions"] = analysis;
    resolved["analysis_id"] = Value::from(analysis_id);
    Ok((resolved, legacy_id))
}

/// Preview structural changes. With `analyze` also fingerprint the
/// conversion counts.
pub fn migration_plan(
    database: &mut dyn Database,
    structure: &Value,
    analyze: bool,
    allow_removals: bool,
    force: bool,
    backup: bool,
    ignore_constraint_name: bool,
) -> Result<Value> {
    let (mut migrator, mut plan) = prepare(
        database,
        structure,
        allow_removals,
        force,
        backup,
        ignore_constraint_name,
        true,
    )?;
    structural_plan(&migrator, &mut plan);
    let tables = migrator
        .conversion_checks
        .as_ref()
        .is_some_and(|checks| !checks.tables.is_empty());
    if analyze && tables {
        return Ok(resolve(&mut migrator, &plan, force, false)?.0);
    }
    Ok(plan)
}

/// Validate and plan a normalized dict/JSON document without executing DDL.
///
/// `force` converts a filled column whose values may not convert (they
/// become NULL); `backup` keeps the old values in a backup column and
/// implies `force`; `ignore_constraint_name` ignores constraint and index
/// name differences (see [`SqlMigrator`]). `empty` is false when SQL is
/// planned or a generated expression changed.
#[deprecated(note = "plan_migration is deprecated; use migration_plan(..., analyze=true)")]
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
        false,
    )?
    .1)
}

/// Replan, require the reviewed identifier, apply and verify convergence.
///
/// The options are those of [`plan_migration`]. Unsupported operations
/// prevent execution. Database creation is a separate operation; atomicity
/// and failures follow the underlying adapter contract. `backups` is the
/// report of `SqlMigrator::verify_conversion_backups`: the backup columns
/// kept because values were lost or could not be verified. With a backup
/// column kept, the post-apply comparison runs without removals, which
/// would drop it. `verified` reports that comparison, not transactional
/// rollback.
#[deprecated(note = "apply_migration is deprecated; use migrate(..., expected_plan=plan)")]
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
    if expected_plan.is_empty() {
        return Err(Error::StaleMigrationPlan(
            "A reviewed plan identifier is required".to_string(),
        ));
    }
    let expected_plan = Value::from(expected_plan);
    migrate_inner(
        database,
        structure,
        Some(&expected_plan),
        allow_removals,
        force,
        backup,
        ignore_constraint_name,
        true,
    )
}

/// Plan and execute now, optionally requiring a previously reviewed plan.
///
/// Pass a plan dict or its identifier as `expected_plan`. Only freshly
/// generated SQL is executed. The result has the same fields as
/// [`apply_migration`].
#[allow(clippy::too_many_arguments)]
pub fn migrate(
    database: &mut dyn Database,
    structure: &Value,
    expected_plan: Option<&Value>,
    allow_removals: bool,
    force: bool,
    backup: bool,
    ignore_constraint_name: bool,
) -> Result<Value> {
    migrate_inner(
        database,
        structure,
        expected_plan,
        allow_removals,
        force,
        backup,
        ignore_constraint_name,
        false,
    )
}

/// Python `_migrate`.
#[allow(clippy::too_many_arguments)]
fn migrate_inner(
    database: &mut dyn Database,
    structure: &Value,
    expected_plan: Option<&Value>,
    allow_removals: bool,
    force: bool,
    backup: bool,
    ignore_constraint_name: bool,
    legacy: bool,
) -> Result<Value> {
    let (plan, execution, warnings, backups, source_structure) = {
        let (mut migrator, mut preview) = prepare(
            database,
            structure,
            allow_removals,
            force,
            backup,
            ignore_constraint_name,
            true,
        )?;
        structural_plan(&migrator, &mut preview);
        let reviewed = match expected_plan {
            Some(Value::Object(map)) => map.get("plan_id").cloned(),
            other => other.cloned(),
        };
        let tables: Vec<TableKey> = migrator
            .conversion_checks
            .as_ref()
            .map(|checks| checks.tables.keys().cloned().collect())
            .unwrap_or_default();
        let transaction = migrator.db.adapter_ref().has_conversion_transaction();
        if expected_plan.is_some()
            && reviewed
                .as_ref()
                .and_then(Value::as_str)
                .is_none_or(str::is_empty)
        {
            return Err(Error::StaleMigrationPlan(
                "A reviewed plan identifier is required".to_string(),
            ));
        }
        // Python `scope = transaction(checks.tables) if transaction and checks.tables else nullcontext()`.
        let scope = transaction && !tables.is_empty();
        if scope {
            migrator.db.adapter().conversion_transaction(&tables)?;
        }
        let body = (|| -> Result<(Value, Value, Map<String, Value>)> {
            let mut plan = preview.clone();
            let mut legacy_id = text(&plan["plan_id"]);
            if !tables.is_empty() {
                (plan, legacy_id) = resolve(&mut migrator, &preview, force, scope)?;
            }
            if let Some(expected) = expected_plan {
                let reviewed = reviewed
                    .as_ref()
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let plan_id = text(&plan["plan_id"]);
                let accepted = if legacy {
                    reviewed == legacy_id
                } else {
                    reviewed == plan_id || reviewed == legacy_id
                };
                if !accepted {
                    return Err(Error::StaleMigrationPlan(
                        "The migration plan changed; request and review a new plan".to_string(),
                    ));
                }
                if let Some(analysis_id) =
                    expected.as_object().and_then(|map| map.get("analysis_id"))
                {
                    if Some(analysis_id) != plan.get("analysis_id") {
                        return Err(Error::StaleMigrationPlan(
                            "The reviewed conversion analysis changed".to_string(),
                        ));
                    }
                }
            }
            if legacy {
                let map = plan.as_object_mut().expect("a plan is a dict");
                map.shift_remove("conversions");
                map.shift_remove("analysis_id");
                plan["plan_id"] = Value::from(legacy_id);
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
            Ok((plan, execution, backups))
        })();
        if scope {
            let end = migrator
                .db
                .adapter()
                .end_conversion_transaction(body.is_ok());
            if body.is_ok() {
                end?;
            }
        }
        let (plan, execution, backups) = body?;
        (
            plan,
            execution,
            migrator.warnings.clone(),
            backups,
            migrator.source_structure.clone(),
        )
    };

    let phases_applied = execution["phases_applied"]
        .as_array()
        .is_some_and(|phases| !phases.is_empty());
    let remaining =
        if plan["empty"].as_bool() == Some(true) && !phases_applied && !(force || backup) {
            plan.clone()
        } else {
            let mut verifier = SqlMigrator::new(
                database,
                None,
                ignore_constraint_name,
                true,
                !allow_removals || !backups.is_empty(),
                false,
                false,
                None,
            )?;
            verifier.set_orm_structure(source_structure)?;
            if !legacy {
                verifier.conversion_checks = Some(ConversionChecks::new());
            }
            let mut remaining = build_plan(&mut verifier, false)?;
            if !legacy {
                structural_plan(&verifier, &mut remaining);
            }
            remaining
        };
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

/// Python `Database.migrationPlan` and `Database.migrate`.
impl dyn Database + '_ {
    /// Return the proposed changes for a normalized structure.
    pub fn migration_plan(
        &mut self,
        structure: &Value,
        analyze: bool,
        allow_removals: bool,
        force: bool,
        backup: bool,
        ignore_constraint_name: bool,
    ) -> Result<Value> {
        migration_plan(
            self,
            structure,
            analyze,
            allow_removals,
            force,
            backup,
            ignore_constraint_name,
        )
    }

    /// Apply immediately or check a reviewed plan before execution.
    pub fn migrate(
        &mut self,
        structure: &Value,
        expected_plan: Option<&Value>,
        allow_removals: bool,
        force: bool,
        backup: bool,
        ignore_constraint_name: bool,
    ) -> Result<Value> {
        migrate(
            self,
            structure,
            expected_plan,
            allow_removals,
            force,
            backup,
            ignore_constraint_name,
        )
    }
}
