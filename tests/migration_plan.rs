//! `migration_plan` and `migrate` on SQLite, as the Python 0.6.1 tests
//! `test_conversion_plans.py` and `test_service.py` do.
#![allow(deprecated)]

use asqueel_migration::conversion_checks::ConversionChecks;
use asqueel_migration::{
    apply_migration, database_for, migrate, migration_plan, plan_migration, Error,
    JsonStructureProducer,
};
use rusqlite::Connection;
use serde_json::{json, Map, Value};
use std::path::PathBuf;

/// Python `model(dtype='T', tables=('items',))`.
fn model(dtype: &str, tables: &[&str]) -> Value {
    let tables: Vec<Value> = tables
        .iter()
        .map(|name| {
            json!({"name": name, "columns": [
                {"name": "a", "dtype": dtype}, {"name": "b", "dtype": dtype}]})
        })
        .collect();
    JsonStructureProducer::new(
        json!({"db": "example", "schemas": [{"name": "app", "tables": tables}]}),
    )
    .unwrap()
    .get_json_struct()
    .unwrap()
}

fn directory(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("asqueel-rs-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).unwrap();
    path
}

fn connection(path: &std::path::Path) -> Map<String, Value> {
    json!({"dbname": path.to_str().unwrap()})
        .as_object()
        .unwrap()
        .clone()
}

#[test]
fn sqlite_analysis_and_deprecation() {
    let tmp = directory("analysis");
    let mut db = database_for(
        "sqlite",
        connection(&tmp.join("demo.db")),
        Some(vec!["app".into()]),
        None,
        None,
        None,
    )
    .unwrap();
    db.migrate(&model("T", &["items"]), None, false, false, false, true)
        .unwrap();
    db.adapter()
        .execute(
            "INSERT INTO app.items VALUES ('001', '5'), ('x', NULL)",
            false,
            false,
        )
        .unwrap();
    let target = model("I", &["items"]);
    let structural = db
        .migration_plan(&target, false, false, false, false, true)
        .unwrap();
    assert_eq!(structural["skipped"], json!([]));
    assert!(structural["conversions"]["app.items"].get("rows").is_none());
    let analysis = migration_plan(&mut *db, &target, true, false, false, false, true).unwrap();
    assert_eq!(analysis["plan_id"], structural["plan_id"]);
    assert_eq!(
        analysis["conversions"]["app.items"]["columns"]["a"]["incompatible"],
        json!(2)
    );
    let refused = db.migrate(&target, Some(&structural), false, false, false, true);
    assert!(matches!(refused, Err(Error::UnsupportedMigration(_))));
    let old = plan_migration(&mut *db, &target, false, false, true, true).unwrap();
    let result = apply_migration(
        &mut *db,
        &target,
        old["plan_id"].as_str().unwrap(),
        false,
        false,
        true,
        true,
    )
    .unwrap();
    assert_eq!(result["verified"], json!(true));
    assert_eq!(result["plan_id"], old["plan_id"]);
    assert_eq!(result["backups"]["app.items.a"]["lost_values"], json!(2));
    db.close_connection();
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn analysis_does_not_commit_borrowed_sqlite_transaction() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch("ATTACH ':memory:' AS app").unwrap();
    let mut db = database_for(
        "sqlite",
        json!({"dbname": ":memory:"}).as_object().unwrap().clone(),
        Some(vec!["app".into()]),
        None,
        None,
        Some(&conn),
    )
    .unwrap();
    db.migrate(&model("T", &["items"]), None, false, false, false, true)
        .unwrap();
    // Python sqlite3 opens a transaction before an INSERT; rusqlite does not.
    conn.execute_batch("BEGIN; INSERT INTO app.items VALUES ('1','2')")
        .unwrap();
    let plan = db
        .migration_plan(&model("I", &["items"]), true, false, false, false, true)
        .unwrap();
    assert_eq!(plan["conversions"]["app.items"]["rows"], json!(1));
    assert!(!conn.is_autocommit());
    let refused = db.migrate(&model("I", &["items"]), None, false, false, false, true);
    match refused {
        Err(Error::SqlMigrationError(message)) => assert!(message.contains("Commit or rollback")),
        other => panic!("unexpected result: {other:?}"),
    }
    conn.execute_batch("ROLLBACK").unwrap();
    let count: i64 = conn
        .query_row("SELECT count(*) FROM app.items", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 0);
}

#[test]
fn missing_or_invalid_review_never_applies() {
    let tmp = directory("review");
    let mut db = database_for(
        "sqlite",
        connection(&tmp.join("demo.db")),
        Some(vec!["app".into()]),
        None,
        None,
        None,
    )
    .unwrap();
    let desired = model("T", &["items"]);
    let stale = apply_migration(&mut *db, &desired, "", false, false, false, true);
    assert!(matches!(stale, Err(Error::StaleMigrationPlan(_))));
    for bad in [
        json!(""),
        json!({}),
        json!({"plan_id": null}),
        json!({"plan_id": "expired"}),
        json!(42),
    ] {
        let result = migrate(&mut *db, &desired, Some(&bad), false, false, false, true);
        assert!(
            matches!(result, Err(Error::StaleMigrationPlan(_))),
            "{bad}: {result:?}"
        );
    }
    let plan = db
        .migration_plan(&desired, false, false, false, false, true)
        .unwrap();
    assert!(plan["sql"].as_str().unwrap().contains("CREATE TABLE"));
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn reviewed_plan_runs_fresh_sql_and_checks_drift() {
    let tmp = directory("drift");
    let mut db = database_for(
        "sqlite",
        connection(&tmp.join("demo.db")),
        Some(vec!["app".into()]),
        None,
        None,
        None,
    )
    .unwrap();
    let desired = model("T", &["items"]);
    let plan = db
        .migration_plan(&desired, false, false, false, false, true)
        .unwrap();
    // Only the reviewed identifier is used, never externally supplied SQL.
    let mut reviewed = plan.clone();
    reviewed["sql"] = json!("INVALID SQL");
    let result = db
        .migrate(&desired, Some(&reviewed), false, false, false, true)
        .unwrap();
    assert_eq!(result["verified"], json!(true));
    assert_eq!(result["plan_id"], plan["plan_id"]);
    assert_eq!(result["sql"], plan["sql"]);
    let next = db
        .migration_plan(&desired, false, false, false, false, true)
        .unwrap();
    assert_eq!(result["remaining"], next);
    assert_eq!(next["empty"], json!(true));
    db.adapter()
        .execute(
            "CREATE TABLE app.external_change (id integer)",
            false,
            false,
        )
        .unwrap();
    let stale = db.migrate(&desired, Some(&next), false, false, false, true);
    assert!(matches!(stale, Err(Error::StaleMigrationPlan(_))));
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn checks_measure_one_query_per_table() {
    let mut checks = ConversionChecks::new();
    let (t, i) = (json!("T"), json!("I"));
    for (table, column) in [("items", "a"), ("another", "a"), ("items", "b")] {
        assert_eq!(
            checks
                .add("app", table, column, &format!("{column} <> 1"), &t, &i)
                .unwrap(),
            (0, 0)
        );
    }
    let mut queries = Vec::new();
    let mut execute = |sql: &str| {
        queries.push(sql.to_string());
        Ok(vec![vec![json!(5), json!(2), json!(4), json!(1), json!(3)]])
    };
    let quote = |name: &str| format!("\"{name}\"");
    checks.measure(&mut execute, &quote).unwrap();
    assert_eq!(
        queries,
        [
            "SELECT count(*), count(CASE WHEN a <> 1 THEN 1 END), count(\"a\") FROM \"app\".\"another\"",
            "SELECT count(*), count(CASE WHEN a <> 1 THEN 1 END), count(\"a\"), count(CASE WHEN b <> 1 THEN 1 END), count(\"b\") FROM \"app\".\"items\"",
        ]
    );
    assert_eq!(
        checks.add("app", "items", "b", "b <> 1", &t, &i).unwrap(),
        (1, 2)
    );
    let changed = checks.add("app", "items", "b", "b <> 2", &t, &i);
    assert!(matches!(changed, Err(Error::SqlMigrationError(_))));
    assert_eq!(
        checks.report()["app.items"],
        json!({"columns": {
            "a": {"from": "T", "to": "I", "incompatible": 2, "nulls": 1},
            "b": {"from": "T", "to": "I", "incompatible": 1, "nulls": 2}}, "rows": 5})
    );
}
