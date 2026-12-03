//! Python `cli`: the `asqueel-migrate` command.
//!
//! The job is a JSON document on stdin with `connection`, `structure` and
//! optional `options`. The connection holds the psycopg parameters and the
//! optional schema lists.

use crate::adapters::PgDatabase;
use crate::database::Database;
use crate::exceptions::{Error, Result};
use crate::migrator::SqlMigrator;
use crate::python::{get_bool, get_str};
use serde_json::{Map, Value};
use std::io::{Read, Write};

const SCHEMA_KEYS: [&str; 3] = ["application_schemas", "read_only_schemas", "tenant_schemas"];

const USAGE: &str = "usage: asqueel-migrate [-h] {migrate,check} ...";

fn read_job(stream: &mut dyn Read) -> Result<Value> {
    let mut text = String::new();
    stream
        .read_to_string(&mut text)
        .map_err(|error| Error::ValueError(error.to_string()))?;
    let job: Value = serde_json::from_str(&text)?;
    if job.get("connection").is_none() || job.get("structure").is_none() {
        return Err(Error::ValueError(
            "job must contain 'connection' and 'structure'".to_string(),
        ));
    }
    Ok(job)
}

fn build_database(job: &Value) -> Result<PgDatabase> {
    let mut connection = job["connection"].as_object().cloned().unwrap_or_default();
    let mut schema_lists: Map<String, Value> = Map::new();
    for key in SCHEMA_KEYS {
        schema_lists.insert(
            key.to_string(),
            connection.shift_remove(key).unwrap_or(Value::Null),
        );
    }
    let list = |key: &str| -> Option<Vec<String>> {
        schema_lists[key].as_array().map(|items| {
            items
                .iter()
                .map(|item| item.as_str().unwrap_or_default().to_string())
                .collect()
        })
    };
    PgDatabase::new(
        connection,
        list("application_schemas"),
        list("read_only_schemas"),
        list("tenant_schemas"),
    )
}

/// Python `_build_migrator`: `SqlMigrator(db, **job.get('options'))`.
fn build_migrator<'d, 'a>(
    db: &'d mut (dyn Database + 'a),
    job: &Value,
) -> Result<SqlMigrator<'d, 'a>> {
    let empty = Value::Object(Map::new());
    let options = job
        .get("options")
        .filter(|value| !value.is_null())
        .unwrap_or(&empty);
    let flag =
        |key: &str, default: bool| options.get(key).map_or(default, |_| get_bool(options, key));
    let mut migrator = SqlMigrator::new(
        db,
        get_str(options, "extensions"),
        flag("ignore_constraint_name", true),
        flag("excludeReadOnly", true),
        flag("removeDisabled", true),
        flag("force", false),
        flag("backup", false),
        None,
    )?;
    migrator.set_orm_structure(job["structure"].clone())?;
    Ok(migrator)
}

fn cmd_migrate(job: &Value, apply: bool) -> Result<String> {
    let mut db = build_database(job)?;
    let mut migrator = build_migrator(&mut db, job)?;
    migrator.prepare_migration_commands()?;
    let sql = migrator.get_changes()?;
    if apply {
        migrator.apply_changes()?;
    }
    Ok(sql)
}

fn cmd_check(job: &Value) -> Result<String> {
    let mut db = build_database(job)?;
    let mut migrator = build_migrator(&mut db, job)?;
    migrator.prepare_migration_commands()?;
    migrator.get_changes()
}

fn write_sql(sql: &str) {
    let mut stdout = std::io::stdout();
    let _ = stdout.write_all(sql.as_bytes());
    if !sql.ends_with('\n') {
        let _ = stdout.write_all(b"\n");
    }
}

/// Python `main(argv)`: return the exit code.
pub fn main(argv: &[String]) -> Result<i32> {
    let Some(command) = argv.first() else {
        eprintln!("{USAGE}");
        return Ok(2);
    };
    match command.as_str() {
        "migrate" => {
            let apply = argv[1..].iter().any(|arg| arg == "--apply");
            let job = read_job(&mut std::io::stdin())?;
            let sql = cmd_migrate(&job, apply)?;
            if !sql.is_empty() {
                write_sql(&sql);
            }
            Ok(0)
        }
        "check" => {
            let job = read_job(&mut std::io::stdin())?;
            let sql = cmd_check(&job)?;
            if !sql.is_empty() {
                write_sql(&sql);
                return Ok(1);
            }
            Ok(0)
        }
        other => {
            eprintln!("{USAGE}\nasqueel-migrate: error: unknown command: {other}");
            Ok(2)
        }
    }
}
