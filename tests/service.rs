#![allow(deprecated)]
//! SQLite round trip through `plan_migration` and `apply_migration`.
//! The parity scripts compare the same calls with the Python reference.

use asqueel_migration::dictdiffer::{diff, Changes, PathKey};
use asqueel_migration::structures::hashed_name;
use asqueel_migration::{apply_migration, database_for, plan_migration, Error};
use serde_json::{json, Map, Value};

fn fixture() -> Value {
    serde_json::from_str(include_str!("fixtures/customer_invoice.json")).unwrap()
}

fn connection(path: &std::path::Path) -> Map<String, Value> {
    json!({"dbname": path.to_str().unwrap()})
        .as_object()
        .unwrap()
        .clone()
}

#[test]
fn plan_apply_and_verify_on_a_new_file() {
    let directory = std::env::temp_dir().join(format!("asqueel-rs-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("service.db");
    let _ = std::fs::remove_file(&path);
    let mut database = database_for(
        "sqlite",
        connection(&path),
        Some(vec!["main".into()]),
        None,
        None,
        None,
    )
    .unwrap();
    let structure = fixture();
    let plan = plan_migration(&mut *database, &structure, false, false, false, true).unwrap();
    assert!(plan["sql"]
        .as_str()
        .unwrap()
        .contains("CREATE TABLE \"main\".\"customer\""));
    assert!(!path.exists(), "planning does not create the database file");
    let stale = apply_migration(
        &mut *database,
        &structure,
        "other",
        false,
        false,
        false,
        true,
    );
    assert!(matches!(stale, Err(Error::StaleMigrationPlan(_))));
    let plan_id = plan["plan_id"].as_str().unwrap().to_string();
    let result = apply_migration(
        &mut *database,
        &structure,
        &plan_id,
        false,
        false,
        false,
        true,
    )
    .unwrap();
    assert_eq!(result["verified"], json!(true));
    assert_eq!(
        result["execution"]["phases_applied"],
        json!(["database_creation", "ddl"])
    );
    let next = plan_migration(&mut *database, &structure, false, false, false, true).unwrap();
    assert_eq!(next["empty"], json!(true));
    database.close_connection();
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn dictdiffer_orders_changes_then_additions_then_removals() {
    let events = diff(
        &json!({"a": 1, "b": {"x": 1}, "c": 3}),
        &json!({"a": 2, "b": {"x": 1}, "d": 4}),
    );
    let shape: Vec<(&str, Vec<PathKey>)> = events
        .iter()
        .map(|(event, path, _)| (*event, path.clone()))
        .collect();
    assert_eq!(
        shape,
        vec![
            ("change", vec![PathKey::Key("a".into())]),
            ("add", vec![]),
            ("remove", vec![]),
        ]
    );
    assert!(
        matches!(&events[1].2, Changes::Pairs(pairs) if pairs[0].0 == PathKey::Key("d".into()))
    );
    assert!(
        diff(&json!({"flag": true}), &json!({"flag": 1})).is_empty(),
        "Python True == 1"
    );
}

#[test]
fn hashed_name_matches_python() {
    // Python: hashed_name('main', 'invoice', ['customer_id'], 'fk')
    let name = hashed_name("main", "invoice", &["customer_id".to_string()], "fk");
    assert_eq!(name, "fk_26309938");
}

#[test]
fn calendar_repair_is_planned_and_idempotent() {
    let dir = std::env::temp_dir().join(format!("asqueel-calendar-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("days.db");
    let _ = std::fs::remove_file(&path);
    let mut db = database_for(
        "sqlite",
        connection(&path),
        Some(vec!["main".into()]),
        None,
        None,
        None,
    )
    .unwrap();
    let s: Value = serde_json::from_str(include_str!("fixtures/days.json")).unwrap();
    for repair in [false, true] {
        let plan = plan_migration(&mut *db, &s, false, false, false, true).unwrap();
        let sql = plan["sql"].as_str().unwrap();
        assert!(sql.contains("2020-02-29"));
        assert_eq!(sql.contains("2020-03-01"), !repair);
        let result = apply_migration(
            &mut *db,
            &s,
            plan["plan_id"].as_str().unwrap(),
            false,
            false,
            false,
            true,
        )
        .unwrap();
        assert_eq!(result["verified"], json!(true));
        db.close_connection();
        let conn = rusqlite::Connection::open(&path).unwrap();
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM _asql_days", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            366
        );
        if !repair {
            assert_eq!(
                conn.execute("DELETE FROM _asql_days WHERE date='2020-02-29'", [])
                    .unwrap(),
                1
            );
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}
