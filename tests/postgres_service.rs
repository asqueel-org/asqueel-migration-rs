//! `migration_plan` and `migrate` on PostgreSQL, as the Python 0.6.1 tests
//! `test_conversion_plans.py` do. The tests need a server: set
//! `ASQUEEL_PG_HOST`, `ASQUEEL_PG_PORT` and `ASQUEEL_PG_USER`, or run
//! `tests/postgres_service.py`, which starts a disposable cluster. Without
//! these variables each test prints that it is skipped and passes.

use asqueel_migration::{database_for, Error, JsonStructureProducer, SqlMigrator};
use postgres::{Client, NoTls};
use serde_json::{json, Map, Value};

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

/// The server parameters, or `None` when the variables are not set.
fn server() -> Option<Map<String, Value>> {
    let host = std::env::var("ASQUEEL_PG_HOST").ok()?;
    let port = std::env::var("ASQUEEL_PG_PORT").ok()?;
    let user = std::env::var("ASQUEEL_PG_USER").ok()?;
    Some(
        json!({"host": host, "port": port, "user": user})
            .as_object()
            .unwrap()
            .clone(),
    )
}

fn client(params: &Map<String, Value>, dbname: &str) -> Client {
    let text = |key: &str| params[key].as_str().unwrap().to_string();
    Client::configure()
        .host(&text("host"))
        .port(text("port").parse().unwrap())
        .user(&text("user"))
        .dbname(dbname)
        .connect(NoTls)
        .unwrap()
}

/// Python fixture `pg`: a new database with `model()` applied.
struct Pg {
    server: Map<String, Value>,
    name: String,
}

impl Pg {
    fn new(test: &str) -> Option<Pg> {
        let Some(server) = server() else {
            eprintln!("{test}: skipped, ASQUEEL_PG_HOST/PORT/USER not set");
            return None;
        };
        let name = format!("test_checks_{test}_{}", std::process::id());
        client(&server, "postgres")
            .batch_execute(&format!("DROP DATABASE IF EXISTS {name}"))
            .unwrap();
        let pg = Pg { server, name };
        pg.database()
            .migrate(&model("T", &["items"]), None, false, false, false, true)
            .unwrap();
        Some(pg)
    }

    fn params(&self) -> Map<String, Value> {
        let mut params = self.server.clone();
        params.insert("dbname".into(), json!(self.name));
        params
    }

    fn database(&self) -> Box<dyn asqueel_migration::database::Database> {
        database_for(
            "postgres",
            self.params(),
            Some(vec!["app".into()]),
            None,
            None,
            None,
        )
        .unwrap()
    }

    /// Python `pg.adapter.connect(autocommit=True)`.
    fn other(&self) -> Client {
        client(&self.server, &self.name)
    }

    fn first_text(&self, sql: &str) -> Option<String> {
        self.other().query_one(sql, &[]).unwrap().get(0)
    }
}

impl Drop for Pg {
    fn drop(&mut self) {
        let _ = client(&self.server, "postgres").batch_execute(&format!(
            "DROP DATABASE IF EXISTS {} WITH (FORCE)",
            self.name
        ));
    }
}

fn lock_not_available(result: Result<u64, postgres::Error>) -> bool {
    result
        .err()
        .and_then(|error| error.code().cloned())
        .is_some_and(|code| code == postgres::error::SqlState::LOCK_NOT_AVAILABLE)
}

#[test]
fn grouped_analysis_and_review() {
    let Some(pg) = Pg::new("grouped") else { return };
    let mut db = pg.database();
    pg.other()
        .batch_execute("INSERT INTO app.items VALUES ('0042','1'), ('bad',NULL), ('5','7')")
        .unwrap();
    let target = model("I", &["items"]);
    let plan = db
        .migration_plan(&target, false, false, false, true, true)
        .unwrap();
    assert_eq!(plan["empty"], json!(false));
    let analysis = db
        .migration_plan(&target, true, false, false, true, true)
        .unwrap();
    assert_eq!(plan["plan_id"], analysis["plan_id"]);
    let table = &analysis["conversions"]["app.items"];
    assert_eq!(table["rows"], json!(3));
    assert_eq!(table["columns"]["b"]["nulls"], json!(1));
    assert_eq!(table["columns"]["a"]["incompatible"], json!(2));
    pg.other()
        .batch_execute("UPDATE app.items SET a='6' WHERE a='bad'")
        .unwrap();
    let stale = db.migrate(&target, Some(&analysis), false, false, true, true);
    assert!(
        matches!(stale, Err(Error::StaleMigrationPlan(_))),
        "{stale:?}"
    );
    let unchanged = db
        .migration_plan(&model("T", &["items"]), false, false, false, false, true)
        .unwrap();
    assert_eq!(unchanged["empty"], json!(true));
    let result = db
        .migrate(&target, Some(&plan), false, false, true, true)
        .unwrap();
    assert_eq!(result["verified"], json!(true));
    assert_eq!(result["backups"]["app.items.a"]["lost_values"], json!(1));
    assert_eq!(
        pg.first_text("SELECT a_bck FROM app.items WHERE a IS NULL"),
        Some("0042".into())
    );
    db.close_connection();
}

#[test]
fn conversion_transaction_locks_the_tables() {
    let Some(pg) = Pg::new("locks") else { return };
    let mut db = pg.database();
    pg.other()
        .batch_execute("INSERT INTO app.items VALUES ('1','2'); CREATE TABLE app.other(n int)")
        .unwrap();
    db.adapter()
        .conversion_transaction(&[("app".into(), "items".into())])
        .unwrap();
    let mut other = pg.other();
    other.batch_execute("SET lock_timeout='250ms'").unwrap();
    other
        .execute("INSERT INTO app.other VALUES (1)", &[])
        .unwrap();
    for value in ["0042", "bad"] {
        assert!(lock_not_available(
            other.execute("INSERT INTO app.items VALUES ($1, NULL)", &[&value])
        ));
    }
    let counts = db
        .adapter()
        .conversion_execute("SELECT count(*) FROM app.items", &[])
        .unwrap();
    assert_eq!(counts, vec![vec![json!(1)]]);
    db.adapter().end_conversion_transaction(true).unwrap();
    other
        .execute("INSERT INTO app.items VALUES ('3','4')", &[])
        .unwrap();
    db.close_connection();
}

#[test]
fn early_write_and_rollback() {
    let Some(pg) = Pg::new("rollback") else {
        return;
    };
    let mut db = pg.database();
    let mut target = model("I", &["items"]);
    let plan = db
        .migration_plan(&target, false, false, false, false, true)
        .unwrap();
    pg.other()
        .batch_execute("INSERT INTO app.items VALUES ('0042', NULL)")
        .unwrap();
    let refused = db.migrate(&target, Some(&plan), false, false, false, true);
    assert!(
        matches!(refused, Err(Error::UnsupportedMigration(_))),
        "{refused:?}"
    );
    let mut other = pg.other();
    other.batch_execute("SET lock_timeout='250ms'").unwrap();
    assert_eq!(
        pg.first_text("SELECT a FROM app.items"),
        Some("0042".into())
    );
    other.execute("UPDATE app.items SET a='1'", &[]).unwrap();
    target["root"]["schemas"]["app"]["tables"]["items"]["columns"]["b"]["attributes"]["notnull"] =
        json!(true);
    match db.migrate(&target, None, false, false, false, true) {
        Err(Error::MigrationExecutionError { rolled_back, .. }) => assert!(rolled_back),
        other => panic!("unexpected result: {other:?}"),
    }
    let unchanged = db
        .migration_plan(&model("T", &["items"]), false, false, false, false, true)
        .unwrap();
    assert_eq!(unchanged["empty"], json!(true));
    db.close_connection();
}

#[test]
fn empty_tables_and_no_locks_on_additions() {
    let Some(pg) = Pg::new("empty") else { return };
    let mut db = pg.database();
    let tables = ["items", "another"];
    let added = db
        .migrate(&model("T", &tables), None, false, false, false, true)
        .unwrap();
    assert!(added.get("conversions").is_none());
    let result = db
        .migrate(&model("I", &tables), None, false, false, false, true)
        .unwrap();
    assert_eq!(result["verified"], json!(true));
    assert_eq!(result["backups"], json!({}));
    let conversions = result["conversions"].as_object().unwrap();
    assert_eq!(conversions.len(), 2);
    assert!(conversions.values().all(|table| table["rows"] == json!(0)));
    db.close_connection();
}

#[test]
fn low_level_zero_loss_plan_rechecks_late_writes() {
    let Some(pg) = Pg::new("guards") else { return };
    let mut db = pg.database();
    pg.other()
        .batch_execute("INSERT INTO app.items VALUES ('42', '1')")
        .unwrap();
    {
        let mut job = SqlMigrator::new(
            &mut *db,
            None,
            true,
            true,
            true,
            false,
            false,
            Some(model("I", &["items"])),
        )
        .unwrap();
        job.prepare_migration_commands().unwrap();
        pg.other()
            .batch_execute("UPDATE app.items SET a='0042'")
            .unwrap();
        match job.apply_changes() {
            Err(Error::MigrationExecutionError {
                original_error,
                rolled_back,
                ..
            }) => {
                assert!(
                    original_error.contains("lost value count changed"),
                    "{original_error}"
                );
                assert!(rolled_back);
            }
            other => panic!("unexpected result: {other:?}"),
        }
    }
    assert_eq!(
        pg.first_text("SELECT a FROM app.items"),
        Some("0042".into())
    );
    db.close_connection();
}

/// The caller session: the migration runs in a savepoint of the caller's
/// transaction, on the caller's connection, and the caller's rollback undoes it.
#[test]
fn migrate_inside_the_caller_transaction() {
    use asqueel_migration::session::PgClientSession;
    use asqueel_migration::{database_for_session, migrate, SharedSession};
    use std::cell::RefCell;
    use std::rc::Rc;
    let Some(pg) = Pg::new("session") else {
        return;
    };
    let session = Rc::new(RefCell::new(PgClientSession::new(pg.other())));
    session.borrow_mut().begin().unwrap();
    session
        .borrow_mut()
        .client
        .batch_execute("CREATE TEMP TABLE scratch (v text); INSERT INTO scratch VALUES ('kept')")
        .unwrap();
    let shared: SharedSession = session.clone();
    let mut database = database_for_session(
        "postgres",
        pg.params(),
        Some(vec!["app".into()]),
        None,
        None,
        shared,
    )
    .unwrap();
    let result = migrate(
        &mut *database,
        &model("T", &["items", "extra"]),
        None,
        false,
        false,
        false,
        true,
    )
    .unwrap();
    assert_eq!(result["remaining"]["empty"], json!(true));
    let kept: String = session
        .borrow_mut()
        .client
        .query_one("SELECT v FROM scratch", &[])
        .unwrap()
        .get(0);
    assert_eq!(kept, "kept");
    session.borrow_mut().rollback().unwrap();
    assert_eq!(
        pg.first_text("SELECT to_regclass('app.extra')::text"),
        None,
        "the caller rollback undoes the migration"
    );
}

#[test]
fn citext_relation_keys_are_rejected_before_ddl() {
    let Some(pg) = Pg::new("citext") else { return };
    let mut db = pg.database();
    pg.other()
        .batch_execute("CREATE EXTENSION citext; ALTER TABLE app.items ALTER COLUMN a TYPE citext")
        .unwrap();
    let mut target = model("T", &["items"]);
    assert_eq!(
        db.migration_plan(&target, false, false, false, false, true)
            .unwrap()["empty"],
        json!(true)
    );
    target["root"]["schemas"]["app"]["tables"]["items"]["attributes"]["relation_keys"] =
        json!(["a"]);
    for force in [true, false] {
        let err = db
            .migration_plan(&target, false, false, force, false, true)
            .unwrap_err();
        assert!(err.to_string().contains("app.items.a: citext"), "{err}");
    }
    pg.other()
        .batch_execute("ALTER TABLE app.items ALTER COLUMN a TYPE text")
        .unwrap();
    assert_eq!(
        db.migration_plan(&target, false, false, false, false, true)
            .unwrap()["empty"],
        json!(true)
    );
    pg.other().batch_execute("ALTER TABLE app.items ALTER COLUMN b TYPE citext; ALTER TABLE app.items ADD PRIMARY KEY(b)").unwrap();
    let err = db
        .migration_plan(&target, false, false, false, false, true)
        .unwrap_err();
    assert!(err.to_string().contains("app.items.b: citext"), "{err}");
}

#[test]
fn vector_extension_precedes_create_and_add() {
    for add in [false, true] {
        let Some(pg) = Pg::new(if add { "vec_add" } else { "vec_create" }) else {
            return;
        };
        let mut db = pg.database();
        let name = if add { "items" } else { "docs" };
        let mut columns = if add {
            vec![
                json!({"name":"a","dtype":"T"}),
                json!({"name":"b","dtype":"T"}),
            ]
        } else {
            vec![]
        };
        columns.push(json!({"name":"bounded","dtype":"VEC","size":"3"}));
        columns.push(json!({"name":"unbounded","dtype":"VEC"}));
        let mut tables = vec![json!({"name":name,"columns":columns})];
        if !add {
            tables.push(json!({"name":"items","columns":[{"name":"a","dtype":"T"},{"name":"b","dtype":"T"}]}));
        }
        let target = JsonStructureProducer::new(
            json!({"db":"example","schemas":[{"name":"app","tables":tables}]}),
        )
        .unwrap()
        .get_json_struct()
        .unwrap();
        let plan = db
            .migration_plan(&target, false, false, false, false, true)
            .unwrap();
        let sql = plan["sql"].as_str().unwrap();
        assert_eq!(sql.matches("CREATE EXTENSION").count(), 1, "{sql}");
        assert!(
            sql.find("CREATE EXTENSION").unwrap()
                < sql
                    .find(if add { "ALTER TABLE" } else { "CREATE TABLE" })
                    .unwrap()
        );
        let result = db
            .migrate(&target, Some(&plan), false, false, false, true)
            .unwrap();
        assert_eq!(result["remaining"]["empty"], json!(true), "{result}");
        assert_eq!(pg.first_text(&format!("SELECT format_type(atttypid, atttypmod) FROM pg_attribute WHERE attrelid='app.{name}'::regclass AND attname='bounded'")).as_deref(),Some("vector(3)"));
    }
}
