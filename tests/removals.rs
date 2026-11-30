//! Removal of tables, columns, indexes and foreign keys on SQLite with
//! `allow_removals`. Translation of Python tests/test_removals.py (v0.4.0) on
//! the `main` schema.
use asqueel_migration_rs::{
    apply, apply_with_mode, plan_with_mode, ConversionMode, Plan, Structure,
};
use rusqlite::Connection;
use serde_json::Value;

fn model() -> Value {
    serde_json::from_str(include_str!("fixtures/removals.json")).unwrap()
}

fn tables(value: &mut Value) -> &mut serde_json::Map<String, Value> {
    value["root"]["schemas"]["main"]["tables"]
        .as_object_mut()
        .unwrap()
}

fn only(names: &[&str]) -> Value {
    let mut value = model();
    tables(&mut value).retain(|name, _| names.contains(&name.as_str()));
    value
}

fn without_customer(value: &mut Value, key: &str) {
    tables(value)["customer"][key] = serde_json::json!({});
}

fn parse(value: &Value) -> Structure {
    Structure::from_json(&value.to_string()).unwrap()
}

fn populate() -> Connection {
    let mut db = Connection::open_in_memory().unwrap();
    apply(&mut db, &parse(&model())).unwrap();
    db.execute_batch(
        "INSERT INTO region (id, name) VALUES (1, 'north');
         INSERT INTO customer (id, region_id, name) VALUES (10, 1, 'acme');
         INSERT INTO note (id, customer_id) VALUES (100, 10);",
    )
    .unwrap();
    db
}

fn plan(db: &Connection, desired: &Value, allow_removals: bool) -> Plan {
    plan_with_mode(db, &parse(desired), ConversionMode::Strict, allow_removals).unwrap()
}

fn migrate(db: &mut Connection, desired: &Value) {
    apply_with_mode(db, &parse(desired), ConversionMode::Strict, true).unwrap();
}

fn capabilities(plan: &Plan) -> Vec<&str> {
    plan.blocked
        .iter()
        .map(|warning| warning.split('\'').nth(1).unwrap())
        .collect()
}

#[test]
fn removals_need_allow_removals() {
    let db = populate();
    let result = plan(&db, &only(&["region"]), false);
    assert!(result.statements.iter().all(|sql| !sql.contains("DROP")));
}

#[test]
fn removed_index_is_dropped() {
    let mut db = populate();
    let mut desired = model();
    without_customer(&mut desired, "indexes");
    let result = plan(&db, &desired, true);
    assert_eq!(
        result.statements,
        ["DROP INDEX IF EXISTS \"main\".\"customer_name\""]
    );
    migrate(&mut db, &desired);
    assert!(plan(&db, &desired, true).aligned());
}

#[test]
fn removed_foreign_key_is_skipped_as_drop_constraint() {
    let db = populate();
    let mut desired = model();
    without_customer(&mut desired, "relations");
    assert_eq!(
        capabilities(&plan(&db, &desired, true)),
        ["drop_constraint"]
    );
}

#[test]
fn removed_tables_drop_in_dependency_order() {
    let mut db = populate();
    let desired = only(&["region"]);
    let result = plan(&db, &desired, true);
    assert_eq!(
        result.statements,
        [
            "DROP TABLE \"main\".\"note\"",
            "DROP TABLE \"main\".\"customer\""
        ]
    );
    migrate(&mut db, &desired);
    assert!(plan(&db, &desired, true).aligned());
    let count: i64 = db
        .query_row("SELECT count(*) FROM region", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 1);
}

#[test]
fn removed_table_referenced_by_a_kept_table_is_skipped() {
    let db = populate();
    db.execute_batch("DELETE FROM note; DELETE FROM customer;")
        .unwrap();
    let mut desired = only(&["customer", "note"]);
    without_customer(&mut desired, "relations");
    let result = plan(&db, &desired, true);
    assert_eq!(
        capabilities(&result),
        ["drop_constraint", "drop_constraint"]
    );
    assert!(result
        .statements
        .iter()
        .all(|sql| !sql.contains("DROP TABLE")));
}

#[test]
fn removed_column_is_dropped_and_backup_column_is_kept() {
    let mut db = populate();
    db.execute_batch(
        "ALTER TABLE region ADD COLUMN code TEXT;
         ALTER TABLE region ADD COLUMN name_bck TEXT DEFAULT (NULL /* asqueel:conversion-backup */);",
    )
    .unwrap();
    let desired = model();
    let result = plan(&db, &desired, true);
    assert_eq!(
        result.statements,
        ["ALTER TABLE \"main\".\"region\"\nDROP COLUMN \"code\""]
    );
    migrate(&mut db, &desired);
    assert!(plan(&db, &desired, true).aligned());
}
