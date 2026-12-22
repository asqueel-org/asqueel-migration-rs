//! Caller sessions: the migration runs on the database connection of the caller.
//!
//! A `Session` is the bridge to the driver of the caller. Every read, lock,
//! check and DDL statement of a database built on a session goes through
//! that one session. The engine opens no other connection.
//!
//! Value encoding (contract `asqueel-migration-session/1`):
//!
//! - SQL NULL is `null`; booleans, integers and floats are JSON values.
//! - Text and every type without a JSON form (`regrole`, `regprocedure`,
//!   `name`, `"char"`) are JSON strings, in the PostgreSQL text format.
//! - Arrays are JSON arrays. `bytea` is a JSON array of byte values.
//! - Parameters use the same encoding. PostgreSQL statements use `$1`
//!   placeholders, SQLite statements use `?` placeholders.
//!
//! Replies: `{"rows": [...]}`, `{"done": true}`, `{"in_transaction": bool}`,
//! or `{"error": text, "driver_error": {...}}` when the statement fails.
//! `driver_error` is optional and has the fields of `DriverError::to_value`.
//!
//! Transactions: the engine never ends a transaction of the caller. When the
//! session is inside a transaction, the engine works in the savepoint
//! `asqueel_migration` and releases it, or rolls back to it on an error.
//! When the session is idle, the engine opens and ends its own transaction.

use crate::exceptions::{Error, Result};
use serde_json::Value;
use std::cell::RefCell;
use std::rc::Rc;

/// Version of the session contract.
pub const SESSION_CONTRACT: &str = "asqueel-migration-session/1";

/// Name of the savepoint inside a transaction of the caller.
pub const SAVEPOINT: &str = "asqueel_migration";

/// The database connection of the caller.
pub trait Session {
    /// Run one statement and return its rows, encoded as the module says.
    fn query(&mut self, sql: &str, parameters: &[Value]) -> Result<Vec<Vec<Value>>>;

    /// Run a script of statements without rows.
    fn batch(&mut self, sql: &str) -> Result<()>;

    /// True when the session is inside a transaction.
    fn in_transaction(&mut self) -> Result<bool>;
}

/// One session shared by the database, its adapter and its readers.
pub type SharedSession = Rc<RefCell<dyn Session>>;

/// A transaction of the engine on a session: its own transaction, or a
/// savepoint inside the transaction of the caller.
pub struct SessionScope {
    savepoint: bool,
}

impl SessionScope {
    /// Open the scope. `begin` is the statement that opens a transaction of
    /// the engine (`BEGIN`, or `BEGIN IMMEDIATE` for a SQLite write reservation).
    pub fn begin(session: &SharedSession, begin: &str) -> Result<Self> {
        let mut session = session.borrow_mut();
        if session.in_transaction()? {
            session.batch(&format!("SAVEPOINT {SAVEPOINT}"))?;
            Ok(SessionScope { savepoint: true })
        } else {
            session.batch(begin)?;
            Ok(SessionScope { savepoint: false })
        }
    }

    /// True when the scope is a savepoint in a transaction of the caller.
    pub fn is_savepoint(&self) -> bool {
        self.savepoint
    }

    /// Close the scope: keep the work on success, undo it on failure.
    pub fn end(self, session: &SharedSession, success: bool) -> Result<()> {
        let mut session = session.borrow_mut();
        match (self.savepoint, success) {
            (true, true) => session.batch(&format!("RELEASE SAVEPOINT {SAVEPOINT}")),
            (true, false) => {
                // One statement per call: some drivers run one statement only.
                session.batch(&format!("ROLLBACK TO SAVEPOINT {SAVEPOINT}"))?;
                session.batch(&format!("RELEASE SAVEPOINT {SAVEPOINT}"))
            }
            (false, true) => session.batch("COMMIT"),
            (false, false) => session.batch("ROLLBACK"),
        }
    }
}

/// Run `body` in a scope; close the scope with the result of `body`.
pub fn in_scope<T>(
    session: &SharedSession,
    begin: &str,
    body: impl FnOnce() -> Result<T>,
) -> Result<T> {
    let scope = SessionScope::begin(session, begin)?;
    let result = body();
    let end = scope.end(session, result.is_ok());
    match (result, end) {
        (Ok(value), Ok(())) => Ok(value),
        (Err(error), _) | (Ok(_), Err(error)) => Err(error),
    }
}

/// Error of an operation that a caller session cannot run.
pub fn not_on_session(operation: &str) -> Error {
    Error::SqlMigrationError(format!("A caller session cannot {operation}"))
}

/// A native PostgreSQL client used as a session, for tests and for callers
/// that hold a `postgres::Client`.
///
/// The Rust driver does not report the transaction status. The session
/// keeps it: the caller opens and ends its transactions with `begin`,
/// `commit` and `rollback`.
pub struct PgClientSession {
    pub client: postgres::Client,
    in_transaction: bool,
}

impl PgClientSession {
    pub fn new(client: postgres::Client) -> Self {
        PgClientSession {
            client,
            in_transaction: false,
        }
    }

    /// Open a transaction of the caller.
    pub fn begin(&mut self) -> Result<()> {
        self.client.batch_execute("BEGIN")?;
        self.in_transaction = true;
        Ok(())
    }

    /// Commit the transaction of the caller.
    pub fn commit(&mut self) -> Result<()> {
        self.client.batch_execute("COMMIT")?;
        self.in_transaction = false;
        Ok(())
    }

    /// Roll back the transaction of the caller.
    pub fn rollback(&mut self) -> Result<()> {
        self.client.batch_execute("ROLLBACK")?;
        self.in_transaction = false;
        Ok(())
    }
}

impl Session for PgClientSession {
    fn query(&mut self, sql: &str, parameters: &[Value]) -> Result<Vec<Vec<Value>>> {
        use postgres::types::{ToSql, Type};
        let mut owned: Vec<(Box<dyn ToSql + Sync>, Type)> = Vec::new();
        for parameter in parameters {
            owned.push(match parameter {
                Value::Null => (Box::new(None::<String>), Type::TEXT),
                Value::Bool(flag) => (Box::new(*flag), Type::BOOL),
                Value::Number(number) if number.is_i64() => {
                    (Box::new(number.as_i64().expect("i64")), Type::INT8)
                }
                Value::Number(number) => {
                    (Box::new(number.as_f64().unwrap_or_default()), Type::FLOAT8)
                }
                Value::String(text) => (Box::new(text.clone()), Type::TEXT),
                Value::Array(items) => (
                    Box::new(
                        items
                            .iter()
                            .map(crate::python::python_str)
                            .collect::<Vec<String>>(),
                    ),
                    Type::TEXT_ARRAY,
                ),
                Value::Object(_) => (Box::new(parameter.to_string()), Type::TEXT),
            });
        }
        let typed: Vec<(&(dyn ToSql + Sync), Type)> = owned
            .iter()
            .map(|(value, kind)| (value.as_ref(), kind.clone()))
            .collect();
        let rows = self
            .client
            .query_typed(sql, &typed)
            .map_err(|error| crate::driver_error::pg_error(error, sql))?;
        rows.iter()
            .map(crate::readers::pg_reader::row_values)
            .collect()
    }

    fn batch(&mut self, sql: &str) -> Result<()> {
        self.client
            .batch_execute(sql)
            .map_err(|error| crate::driver_error::pg_error(error, sql))?;
        Ok(())
    }

    fn in_transaction(&mut self) -> Result<bool> {
        Ok(self.in_transaction)
    }
}

/// A native SQLite connection used as a session.
pub struct SqliteConnectionSession {
    pub connection: rusqlite::Connection,
}

impl Session for SqliteConnectionSession {
    fn query(&mut self, sql: &str, parameters: &[Value]) -> Result<Vec<Vec<Value>>> {
        crate::readers::sqlite_reader::sqlite_fetchall(&self.connection, sql, parameters)
    }

    fn batch(&mut self, sql: &str) -> Result<()> {
        self.connection.execute_batch(sql)?;
        Ok(())
    }

    fn in_transaction(&mut self) -> Result<bool> {
        Ok(!self.connection.is_autocommit())
    }
}

/// The step protocol: a session whose driver runs in another process.
///
/// Each statement is one JSON line written to `output`; the caller runs it
/// on its own connection and writes one JSON line to `input`.
///
/// | Engine line | Caller reply |
/// |---|---|
/// | `{"step": "query", "sql": ..., "parameters": [...]}` | `{"rows": [[...], ...]}` |
/// | `{"step": "batch", "sql": ...}` | `{"done": true}` |
/// | `{"step": "in_transaction"}` | `{"in_transaction": true}` |
///
/// Any reply may be `{"error": "message"}`: the statement failed on the
/// caller side, and the engine raises the message.
pub struct StepSession<R, W> {
    input: R,
    output: W,
}

impl<R: std::io::BufRead, W: std::io::Write> StepSession<R, W> {
    pub fn new(input: R, output: W) -> Self {
        StepSession { input, output }
    }

    /// Write one line and read the reply; return the value of `key`.
    fn step(&mut self, request: Value, key: &str) -> Result<Value> {
        let io =
            |error: std::io::Error| Error::SqlMigrationError(format!("step protocol: {error}"));
        writeln!(self.output, "{request}").map_err(io)?;
        self.output.flush().map_err(io)?;
        let mut line = String::new();
        if self.input.read_line(&mut line).map_err(io)? == 0 {
            return Err(Error::SqlMigrationError(
                "step protocol: the caller closed the session".to_string(),
            ));
        }
        let reply: Value = serde_json::from_str(&line)?;
        reply_value(&reply, key)
    }

    /// Write the final line of the protocol.
    pub fn finish(&mut self, response: &Value) -> Result<()> {
        let io =
            |error: std::io::Error| Error::SqlMigrationError(format!("step protocol: {error}"));
        writeln!(
            self.output,
            "{}",
            serde_json::json!({"step": "result", "response": response})
        )
        .map_err(io)?;
        self.output.flush().map_err(io)
    }
}

/// The steps of the protocol on one transport: send one step, return the
/// value of `key` in the reply.
trait Steps {
    fn step(&mut self, request: Value, key: &str) -> Result<Value>;
}

/// The value of `key` in one reply of the caller.
fn reply_value(reply: &Value, key: &str) -> Result<Value> {
    if let Some(message) = reply.get("error") {
        // The caller adds `driver_error` with the fields of its driver exception.
        if let Some(driver_error) = reply
            .get("driver_error")
            .and_then(crate::driver_error::DriverError::from_value)
        {
            return Err(driver_error.into());
        }
        return Err(Error::SqlMigrationError(crate::python::python_str(message)));
    }
    reply.get(key).cloned().ok_or_else(|| {
        Error::SqlMigrationError(format!("step protocol: the reply has no '{key}': {reply}"))
    })
}

fn step_query(steps: &mut impl Steps, sql: &str, parameters: &[Value]) -> Result<Vec<Vec<Value>>> {
    let rows = steps.step(
        serde_json::json!({"step": "query", "sql": sql, "parameters": parameters}),
        "rows",
    )?;
    let Value::Array(rows) = rows else {
        return Err(Error::SqlMigrationError(
            "step protocol: 'rows' must be a list".to_string(),
        ));
    };
    rows.into_iter()
        .map(|row| match row {
            Value::Array(values) => Ok(values),
            _ => Err(Error::SqlMigrationError(
                "step protocol: each row must be a list".to_string(),
            )),
        })
        .collect()
}

fn step_batch(steps: &mut impl Steps, sql: &str) -> Result<()> {
    steps
        .step(serde_json::json!({"step": "batch", "sql": sql}), "done")
        .map(|_| ())
}

fn step_in_transaction(steps: &mut impl Steps) -> Result<bool> {
    let value = steps.step(
        serde_json::json!({"step": "in_transaction"}),
        "in_transaction",
    )?;
    Ok(crate::python::python_bool(&value))
}

impl<R: std::io::BufRead, W: std::io::Write> Steps for StepSession<R, W> {
    fn step(&mut self, request: Value, key: &str) -> Result<Value> {
        StepSession::step(self, request, key)
    }
}

impl<R: std::io::BufRead, W: std::io::Write> Session for StepSession<R, W> {
    fn query(&mut self, sql: &str, parameters: &[Value]) -> Result<Vec<Vec<Value>>> {
        step_query(self, sql, parameters)
    }

    fn batch(&mut self, sql: &str) -> Result<()> {
        step_batch(self, sql)
    }

    fn in_transaction(&mut self) -> Result<bool> {
        step_in_transaction(self)
    }
}

/// The step protocol on channels: the caller runs in the same process, on
/// another thread (the Node.js binding).
///
/// The engine sends each step on `steps` and waits for the reply on
/// `replies`. The steps and replies are those of `StepSession`.
pub struct ChannelSession {
    steps: std::sync::mpsc::Sender<Value>,
    replies: std::sync::mpsc::Receiver<Value>,
}

impl ChannelSession {
    pub fn new(
        steps: std::sync::mpsc::Sender<Value>,
        replies: std::sync::mpsc::Receiver<Value>,
    ) -> Self {
        ChannelSession { steps, replies }
    }
}

impl Steps for ChannelSession {
    fn step(&mut self, request: Value, key: &str) -> Result<Value> {
        let closed =
            || Error::SqlMigrationError("step protocol: the caller closed the session".to_string());
        self.steps.send(request).map_err(|_| closed())?;
        let reply = self.replies.recv().map_err(|_| closed())?;
        reply_value(&reply, key)
    }
}

impl Session for ChannelSession {
    fn query(&mut self, sql: &str, parameters: &[Value]) -> Result<Vec<Vec<Value>>> {
        step_query(self, sql, parameters)
    }

    fn batch(&mut self, sql: &str) -> Result<()> {
        step_batch(self, sql)
    }

    fn in_transaction(&mut self) -> Result<bool> {
        step_in_transaction(self)
    }
}
