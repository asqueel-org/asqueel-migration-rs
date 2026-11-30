//! Test harness for the parity scripts: run `plan_migration` or
//! `apply_migration` from a JSON job on stdin and print the result as JSON.
//!
//! Job keys: `backend` (`sqlite` or `postgres`), `connection`,
//! `application_schemas`, `structure`, `op` (`plan` or `apply`) and the
//! optional flags `allow_removals`, `force`, `backup`.
//! `apply` plans first and passes the plan identifier, as the Python tests do.

use asqueel_migration_rs::{apply_migration, database_for, plan_migration};
use serde_json::{json, Value};
use std::io::Read;

fn run(job: &Value) -> asqueel_migration_rs::Result<Value> {
    let flag = |key: &str| job.get(key).and_then(Value::as_bool).unwrap_or(false);
    let schemas = job["application_schemas"].as_array().map(|items| {
        items
            .iter()
            .map(|item| item.as_str().unwrap_or_default().to_string())
            .collect()
    });
    let mut database = database_for(
        job["backend"].as_str().unwrap_or_default(),
        job["connection"].as_object().cloned().unwrap_or_default(),
        schemas,
        None,
        None,
        None,
    )?;
    let structure = &job["structure"];
    let (allow_removals, force, backup) = (flag("allow_removals"), flag("force"), flag("backup"));
    let plan = plan_migration(
        &mut *database,
        structure,
        allow_removals,
        force,
        backup,
        true,
    )?;
    if job["op"] == "plan" {
        return Ok(plan);
    }
    let plan_id = plan["plan_id"].as_str().unwrap_or_default().to_string();
    let result = apply_migration(
        &mut *database,
        structure,
        &plan_id,
        allow_removals,
        force,
        backup,
        true,
    );
    database.close_connection();
    result
}

fn main() {
    let mut text = String::new();
    std::io::stdin()
        .read_to_string(&mut text)
        .expect("job on stdin");
    let job: Value = serde_json::from_str(&text).expect("JSON job");
    match run(&job) {
        Ok(result) => println!("{result}"),
        Err(error) => {
            println!("{}", json!({"error": error.to_string()}));
            std::process::exit(1);
        }
    }
}
