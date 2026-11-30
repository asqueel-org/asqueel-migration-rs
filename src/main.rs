use asqueel_migration_rs::{apply_with_mode, plan_with_mode, ConversionMode, Structure};
use rusqlite::{Connection, OpenFlags};
use std::{env, fs, path::Path};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args: Vec<_> = env::args().skip(1).collect();
    let pg = args
        .iter()
        .position(|a| a == "--postgres")
        .map(|i| args.remove(i))
        .is_some();
    let mut flag = |name: &str| {
        args.iter()
            .position(|arg| arg == name)
            .map(|i| args.remove(i))
            .is_some()
    };
    let force = flag("--force");
    let allow_removals = flag("--allow-removals");
    // Backup implies force.
    let mode = match (flag("--backup"), force) {
        (true, _) => ConversionMode::Backup,
        (false, true) => ConversionMode::Force,
        (false, false) => ConversionMode::Strict,
    };
    let [operation, database, model] = args.as_slice() else {
        return Err(
            "usage: asqueel-migration-rs plan|apply [--postgres] [--force] [--backup] [--allow-removals] DATABASE_OR_DSN STRUCTURE.json".into(),
        );
    };
    let json = fs::read_to_string(model)?;
    if pg {
        let execute = match operation.as_str() {
            "apply" => true,
            "plan" => false,
            _ => return Err("expected plan or apply".into()),
        };
        let plan = asqueel_migration_rs::pg::migrate_target(
            &database.parse()?,
            &Structure::from_postgres_json(&json)?,
            execute,
            mode,
            allow_removals,
        )?;
        println!("{}", serde_json::to_string_pretty(&plan)?);
        return Ok(());
    }
    let desired = Structure::from_json(&json)?;
    let result = match operation.as_str() {
        "plan" => {
            let db = if Path::new(database).try_exists()? {
                Connection::open_with_flags(database, OpenFlags::SQLITE_OPEN_READ_ONLY)?
            } else {
                Connection::open_in_memory()?
            };
            plan_with_mode(&db, &desired, mode, allow_removals)?
        }
        "apply" => apply_with_mode(
            &mut Connection::open(database)?,
            &desired,
            mode,
            allow_removals,
        )?,
        _ => return Err("expected plan or apply".into()),
    };
    println!("{}", serde_json::to_string_pretty(&result)?);
    Ok(())
}
