use asqueel_migration_rs::{apply, plan, Structure};
use rusqlite::Connection;
use serde_json::{json, Value};

fn fixture() -> Value {
    serde_json::from_str(include_str!("fixtures/customer_invoice.json")).unwrap()
}

fn parse(value: &Value) -> Structure {
    Structure::from_json(&value.to_string()).unwrap()
}

fn populated() -> Connection {
    let mut db = Connection::open_in_memory().unwrap();
    apply(&mut db, &parse(&fixture())).unwrap();
    db.execute("INSERT INTO customer(id,name) VALUES ('a','Ada')", [])
        .unwrap();
    db
}

fn add(value: &mut Value, name: &str, attributes: Value) {
    let cols = &mut value["root"]["schemas"]["main"]["tables"]["customer"]["columns"];
    cols[name] = json!({"entity":"column", "entity_name":name, "attributes":attributes});
}

#[test]
fn additive_changes_preserve_values_and_allow_quoted_identifiers() {
    let mut db = populated();
    db.execute("CREATE TABLE other(data TEXT)", []).unwrap();
    let mut desired = fixture();
    add(
        &mut desired,
        "owner\"s note",
        json!({"dtype":"T","notnull":true,"sqldefault":"'l''amico'"}),
    );
    let model = parse(&desired);
    assert_eq!(apply(&mut db, &model).unwrap().statements.len(), 1);
    assert!(plan(&db, &model).unwrap().aligned());
    let row: (String, String) = db
        .query_row("SELECT name, \"owner\"\"s note\" FROM customer", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!(row, ("Ada".into(), "l'amico".into()));
}

#[test]
fn blocked_addition_prevents_even_supported_ddl() {
    let mut db = populated();
    let original = parse(&fixture());
    let mut desired = fixture();
    add(&mut desired, "extra", json!({"dtype":"T"}));
    add(
        &mut desired,
        "required",
        json!({"dtype":"T","notnull":true}),
    );
    let wanted = parse(&desired);
    let p = plan(&db, &wanted).unwrap();
    assert_eq!(p.blocked.len(), 1);
    assert_eq!(p.statements.len(), 1);
    assert!(apply(&mut db, &wanted).is_err());
    assert!(plan(&db, &original).unwrap().aligned());
    assert_eq!(p, plan(&db, &wanted).unwrap());
}

#[test]
fn verification_failure_rolls_back_all_ddl() {
    let mut db = populated();
    db.execute_batch(
        "PRAGMA foreign_keys=OFF; INSERT INTO invoice(id,customer_id) VALUES(1,'missing');",
    )
    .unwrap();
    let mut desired = fixture();
    add(&mut desired, "extra", json!({"dtype":"T"}));
    let wanted = parse(&desired);
    assert!(apply(&mut db, &wanted)
        .unwrap_err()
        .to_string()
        .contains("foreign key violations"));
    assert_eq!(plan(&db, &wanted).unwrap().statements.len(), 1);
    assert_eq!(
        db.query_row("SELECT customer_id FROM invoice", [], |r| r
            .get::<_, String>(0))
            .unwrap(),
        "missing"
    );
}

#[test]
fn changed_types_and_unsupported_attributes_do_not_silently_align() {
    let db = populated();
    let mut desired = fixture();
    let attrs = &mut desired["root"]["schemas"]["main"]["tables"]["customer"]["columns"]["name"]
        ["attributes"];
    attrs["dtype"] = json!("I");
    assert_eq!(plan(&db, &parse(&desired)).unwrap().blocked.len(), 1);
    add(
        &mut desired,
        "extra",
        json!({"dtype":"T","comment":"unsupported"}),
    );
    assert!(Structure::from_json(&desired.to_string()).is_err());
}

#[test]
fn apply_does_not_take_over_the_callers_transaction() {
    let mut db = populated();
    db.execute_batch("BEGIN; UPDATE customer SET name='Bea'")
        .unwrap();
    assert!(apply(&mut db, &parse(&fixture())).is_err());
    assert!(!db.is_autocommit());
    db.execute_batch("ROLLBACK").unwrap();
}

#[test]
fn adoption_detects_extra_uniqueness_and_ignores_deferral_inside_a_literal() {
    let mut db = populated();
    let mut desired = fixture();
    add(
        &mut desired,
        "note",
        json!({"dtype":"T", "sqldefault":"'DEFERRABLE'"}),
    );
    // Put the quoted keyword on the table that actually declares a foreign key.
    desired["root"]["schemas"]["main"]["tables"]["invoice"]["columns"]["note"] = json!({"entity":"column","entity_name":"note","attributes":{"dtype":"T","sqldefault":"'DEFERRABLE'"}});
    apply(&mut db, &parse(&desired)).unwrap();
    db.execute(
        "CREATE UNIQUE INDEX unique_customer_name ON customer(name)",
        [],
    )
    .unwrap();
    assert!(!plan(&db, &parse(&desired)).unwrap().blocked.is_empty());
}

#[test]
fn conversion_preserves_signed_64_bit_values_and_refuses_float_rounding() {
    let mut db = populated();
    db.execute("UPDATE customer SET name='9223372036854775807'", [])
        .unwrap();
    let mut desired = fixture();
    desired["root"]["schemas"]["main"]["tables"]["customer"]["columns"]["name"]["attributes"]
        ["dtype"] = json!("I");
    apply(&mut db, &parse(&desired)).unwrap();
    let number = db
        .query_row("SELECT name FROM customer", [], |r| r.get::<_, i64>(0))
        .unwrap();
    assert_eq!(number, i64::MAX);
    desired["root"]["schemas"]["main"]["tables"]["customer"]["columns"]["name"]["attributes"]
        ["dtype"] = json!("R");
    assert!(apply(&mut db, &parse(&desired))
        .unwrap_err()
        .to_string()
        .contains("lose values"));
    let still_integer = db
        .query_row("SELECT name FROM customer", [], |r| r.get::<_, i64>(0))
        .unwrap();
    assert_eq!(still_integer, number);
}

#[test]
fn optional_backup_keeps_originals_and_only_nulls_failed_conversions() {
    use asqueel_migration_rs::{apply_with_mode, ConversionMode};
    let mut db = populated();
    db.execute_batch(
        "UPDATE customer SET name='001'; INSERT INTO customer(id,name) VALUES ('b','2');",
    )
    .unwrap();
    let mut desired = fixture();
    desired["root"]["schemas"]["main"]["tables"]["customer"]["columns"]["name"]["attributes"]
        ["dtype"] = json!("I");
    apply_with_mode(&mut db, &parse(&desired), ConversionMode::Backup, false).unwrap();
    let rows: Vec<(Option<i64>, String)> = db
        .prepare("SELECT name,name_bck FROM customer ORDER BY id")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(rows, vec![(None, "001".into()), (Some(2), "2".into())]);
    assert!(plan(&db, &parse(&desired)).unwrap().aligned());
}

#[test]
fn force_nulls_lost_values_without_a_backup_column() {
    use asqueel_migration_rs::{apply_with_mode, ConversionMode};
    let mut db = populated();
    db.execute_batch(
        "UPDATE customer SET name='0042'; INSERT INTO customer(id,name) VALUES ('b','42');",
    )
    .unwrap();
    let mut desired = fixture();
    desired["root"]["schemas"]["main"]["tables"]["customer"]["columns"]["name"]["attributes"]
        ["dtype"] = json!("I");
    apply_with_mode(&mut db, &parse(&desired), ConversionMode::Force, false).unwrap();
    let rows: Vec<Option<i64>> = db
        .prepare("SELECT name FROM customer ORDER BY id")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(rows, vec![None, Some(42)]);
    let backups: i64 = db
        .query_row(
            "SELECT count(*) FROM pragma_table_xinfo('customer') WHERE name='name_bck'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(backups, 0);
    assert!(plan(&db, &parse(&desired)).unwrap().aligned());
}

#[test]
fn force_blocks_lost_values_in_a_not_null_column() {
    use asqueel_migration_rs::{apply_with_mode, plan_with_mode, ConversionMode};
    let mut initial = fixture();
    initial["root"]["schemas"]["main"]["tables"]["customer"]["columns"]["name"]["attributes"] =
        json!({"dtype":"T","notnull":true});
    let mut db = Connection::open_in_memory().unwrap();
    apply(&mut db, &parse(&initial)).unwrap();
    db.execute("INSERT INTO customer(id,name) VALUES ('a','0042')", [])
        .unwrap();
    let mut desired = initial.clone();
    desired["root"]["schemas"]["main"]["tables"]["customer"]["columns"]["name"]["attributes"]
        ["dtype"] = json!("I");
    let blocked = plan_with_mode(&db, &parse(&desired), ConversionMode::Force, false)
        .unwrap()
        .blocked;
    assert!(
        blocked.iter().any(|reason| reason.contains("NOT NULL")),
        "{blocked:?}"
    );
    assert!(apply_with_mode(&mut db, &parse(&desired), ConversionMode::Force, false).is_err());
    let unchanged: String = db
        .query_row("SELECT name FROM customer", [], |r| r.get(0))
        .unwrap();
    assert_eq!(unchanged, "0042");
}
