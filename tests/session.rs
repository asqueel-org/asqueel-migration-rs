//! SQLite migration on a caller session: the engine uses the connection of
//! the caller and keeps the transaction of the caller.

use asqueel_migration::contract::{handle, CONTRACT};
use asqueel_migration::session::SqliteConnectionSession;
use asqueel_migration::{database_for_session, SharedSession};
use serde_json::{json, Value};
use std::cell::RefCell;
use std::rc::Rc;

fn fixture() -> Value {
    serde_json::from_str(include_str!("fixtures/customer_invoice.json")).unwrap()
}

fn open(name: &str) -> (std::path::PathBuf, Rc<RefCell<SqliteConnectionSession>>) {
    let directory = std::env::temp_dir().join(format!("asqueel-rs-session-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join(name);
    let _ = std::fs::remove_file(&path);
    let connection = rusqlite::Connection::open(&path).unwrap();
    (
        path,
        Rc::new(RefCell::new(SqliteConnectionSession { connection })),
    )
}

fn run(path: &std::path::Path, session: SharedSession, request: Value) -> Value {
    let params = json!({"dbname": path.to_str().unwrap()})
        .as_object()
        .unwrap()
        .clone();
    let mut database = database_for_session(
        "sqlite",
        params,
        Some(vec!["main".into()]),
        None,
        None,
        session,
    )
    .unwrap();
    handle(&mut *database, &request)
}

#[test]
fn migrate_on_an_idle_session() {
    let (path, session) = open("idle.db");
    let response = run(
        &path,
        session.clone(),
        json!({"contract": CONTRACT, "op": "migrate", "structure": fixture()}),
    );
    assert_eq!(response["ok"], json!(true), "{response}");
    assert_eq!(response["result"]["remaining"]["empty"], json!(true));
    assert!(session.borrow().connection.is_autocommit());
}

#[test]
fn migrate_inside_the_caller_transaction() {
    let (path, session) = open("caller.db");
    session
        .borrow()
        .connection
        .execute_batch(
            "BEGIN; CREATE TEMP TABLE scratch (v TEXT); INSERT INTO scratch VALUES ('kept');",
        )
        .unwrap();
    let response = run(
        &path,
        session.clone(),
        json!({"contract": CONTRACT, "op": "migrate", "structure": fixture()}),
    );
    assert_eq!(response["ok"], json!(true), "{response}");
    let caller = session.borrow();
    assert!(
        !caller.connection.is_autocommit(),
        "the caller transaction is open"
    );
    let kept: String = caller
        .connection
        .query_row("SELECT v FROM scratch", [], |row| row.get(0))
        .unwrap();
    assert_eq!(kept, "kept");
    caller.connection.execute_batch("ROLLBACK").unwrap();
    let tables: i64 = caller
        .connection
        .query_row(
            "SELECT count(*) FROM sqlite_schema WHERE type = 'table'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(tables, 0, "the caller rollback undoes the migration");
}

#[test]
fn reject_a_request_outside_the_contract() {
    let (path, session) = open("contract.db");
    let response = run(
        &path,
        session,
        json!({"contract": "asqueel-migration/0", "op": "catalog"}),
    );
    assert_eq!(response["error"]["type"], json!("ContractError"));
}
