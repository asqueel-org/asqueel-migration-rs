//! The errors of the database drivers, as the Python drivers of the
//! reference raise them.
//!
//! Python has no module for this: the Python engine lets the exception of
//! the driver (psycopg, sqlite3, pymysql, pymssql, duckdb) go to the
//! caller, and `MigrationExecutionError.original_error` keeps that
//! exception. The Rust drivers have other error types. `DriverError` keeps
//! what the Python exception carries: the driver, the exception class, the
//! `str()` text, the SQLSTATE or error number and the diagnostic fields.
//! The callers raise the exception of the Python driver again from these
//! fields.

use crate::exceptions::Error;
use crate::python::python_repr_str;
use serde_json::{json, Map, Value};
use unicode_width::UnicodeWidthChar;

/// A driver error with the fields of the Python exception.
#[derive(Debug, Clone, PartialEq)]
pub struct DriverError {
    /// Python module of the driver: `psycopg`, `sqlite3`, `pymysql`,
    /// `pymssql`, `duckdb`; for a caller session, the driver of the caller.
    pub driver: String,
    /// Exception class of the driver. Empty for psycopg: the class follows
    /// from the SQLSTATE (`psycopg.errors.lookup`).
    pub class: String,
    /// Python `str()` of the exception.
    pub message: String,
    /// SQLSTATE of PostgreSQL and MySQL.
    pub sqlstate: Option<String>,
    /// Error number of MySQL and SQL Server; extended result code of SQLite.
    pub code: Option<i64>,
    /// The other diagnostic fields of the driver (detail, hint, position, ...).
    pub diag: Map<String, Value>,
}

impl DriverError {
    pub fn new(driver: &str, class: &str, message: String) -> Self {
        DriverError {
            driver: driver.to_string(),
            class: class.to_string(),
            message,
            sqlstate: None,
            code: None,
            diag: Map::new(),
        }
    }

    /// The `driver_error` object of the contracts.
    pub fn to_value(&self) -> Value {
        let mut value =
            json!({"driver": self.driver, "class": self.class, "message": self.message});
        if let Some(sqlstate) = &self.sqlstate {
            value["sqlstate"] = Value::from(sqlstate.clone());
        }
        if let Some(code) = self.code {
            value["code"] = Value::from(code);
        }
        if !self.diag.is_empty() {
            value["diag"] = Value::Object(self.diag.clone());
        }
        value
    }

    /// A `driver_error` object of a caller session.
    pub fn from_value(value: &Value) -> Option<Self> {
        let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_string);
        Some(DriverError {
            driver: text("driver")?,
            class: text("class").unwrap_or_default(),
            message: text("message")?,
            sqlstate: text("sqlstate"),
            code: value.get("code").and_then(Value::as_i64),
            diag: value
                .get("diag")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default(),
        })
    }
}

impl From<DriverError> for Error {
    fn from(error: DriverError) -> Self {
        Error::DriverError(Box::new(error))
    }
}

// ---------------------------------------------------------------- psycopg

/// libpq `DISPLAY_SIZE`: the screen width limit of the `LINE` context.
const DISPLAY_SIZE: usize = 60;
/// libpq `MIN_RIGHT_CUT`: the distance kept from the end of the line.
const MIN_RIGHT_CUT: usize = 10;

/// libpq `reportErrorPosition` (fe-protocol3.c) for a UTF-8 client: the
/// `LINE n:` line and the cursor line of an error position. `loc` is the
/// 1-based character position in `query`.
fn report_error_position(msg: &mut String, query: &str, loc: usize) {
    if loc == 0 {
        return;
    }
    let loc = loc - 1;
    // Tabs become spaces in the copy of the query.
    let chars: Vec<char> = query
        .chars()
        .map(|ch| if ch == '\t' { ' ' } else { ch })
        .collect();
    let width = |ch: char| ch.width().filter(|width| *width > 0).unwrap_or(1);
    let mut scridx: Vec<usize> = Vec::with_capacity(chars.len() + 1);
    let mut scroffset = 0;
    let mut loc_line = 1;
    let mut ibeg = 0;
    let mut iend: Option<usize> = None;
    let mut cno = 0;
    while cno < chars.len() {
        let ch = chars[cno];
        scridx.push(scroffset);
        if ch == '\r' || ch == '\n' {
            if cno < loc {
                if ch == '\r' || cno == 0 || chars[cno - 1] != '\r' {
                    loc_line += 1;
                }
                ibeg = cno + 1;
            } else {
                iend = Some(cno);
                break;
            }
        }
        scroffset += width(ch);
        cno += 1;
    }
    let mut iend = match iend {
        Some(iend) => iend,
        None => {
            scridx.push(scroffset);
            cno
        }
    };
    if loc > cno {
        return;
    }
    let mut beg_trunc = false;
    let mut end_trunc = false;
    if scridx[iend] - scridx[ibeg] > DISPLAY_SIZE {
        if scridx[ibeg] + DISPLAY_SIZE >= scridx[loc] + MIN_RIGHT_CUT {
            while scridx[iend] - scridx[ibeg] > DISPLAY_SIZE {
                iend -= 1;
            }
            end_trunc = true;
        } else {
            while scridx[loc] + MIN_RIGHT_CUT < scridx[iend] {
                iend -= 1;
                end_trunc = true;
            }
            while scridx[iend] - scridx[ibeg] > DISPLAY_SIZE {
                ibeg += 1;
                beg_trunc = true;
            }
        }
    }
    let mut prefix = format!("LINE {loc_line}: ");
    if beg_trunc {
        prefix.push_str("...");
    }
    let mut scroffset: usize = prefix.chars().map(width).sum();
    msg.push_str(&prefix);
    msg.extend(&chars[ibeg..iend]);
    if end_trunc {
        msg.push_str("...");
    }
    msg.push('\n');
    scroffset += scridx[loc] - scridx[ibeg];
    msg.push_str(&" ".repeat(scroffset));
    msg.push_str("^\n");
}

/// Python psycopg error from a Rust postgres error. `query` is the text
/// sent to the server; libpq shows the error position in it.
///
/// The text is libpq `pqBuildErrorMessage3` with the default verbosity, and
/// psycopg `pq.error_message` removes the severity and the outer spaces.
pub fn pg_error(error: postgres::Error, query: &str) -> Error {
    let Some(db_error) = error.as_db_error() else {
        // psycopg raises OperationalError when the connection fails or closes.
        return DriverError::new("psycopg", "OperationalError", error.to_string()).into();
    };
    let mut text = format!("{}:  {}", db_error.severity(), db_error.message());
    let mut diag = Map::new();
    let (query_text, query_position) = match db_error.position() {
        Some(postgres::error::ErrorPosition::Original(position)) => {
            diag.insert("statement_position".into(), Value::from(*position));
            (query.to_string(), *position as usize)
        }
        Some(postgres::error::ErrorPosition::Internal { position, query }) => {
            diag.insert("internal_position".into(), Value::from(*position));
            (query.clone(), *position as usize)
        }
        None => (String::new(), 0),
    };
    text.push('\n');
    if !query_text.is_empty() && query_position > 0 {
        report_error_position(&mut text, &query_text, query_position);
    }
    if let Some(detail) = db_error.detail() {
        text.push_str(&format!("DETAIL:  {detail}\n"));
        diag.insert("message_detail".into(), Value::from(detail));
    }
    if let Some(hint) = db_error.hint() {
        text.push_str(&format!("HINT:  {hint}\n"));
        diag.insert("message_hint".into(), Value::from(hint));
    }
    if let Some(postgres::error::ErrorPosition::Internal { query, .. }) = db_error.position() {
        text.push_str(&format!("QUERY:  {query}\n"));
        diag.insert("internal_query".into(), Value::from(query.clone()));
    }
    if let Some(context) = db_error.where_() {
        text.push_str(&format!("CONTEXT:  {context}\n"));
        diag.insert("context".into(), Value::from(context));
    }
    diag.insert("severity".into(), Value::from(db_error.severity()));
    diag.insert("message_primary".into(), Value::from(db_error.message()));
    for (key, value) in [
        ("schema_name", db_error.schema()),
        ("table_name", db_error.table()),
        ("column_name", db_error.column()),
        ("datatype_name", db_error.datatype()),
        ("constraint_name", db_error.constraint()),
    ] {
        if let Some(value) = value {
            diag.insert(key.into(), Value::from(value));
        }
    }
    let message = text
        .split_once(':')
        .map_or(text.as_str(), |(_, rest)| rest)
        .trim()
        .to_string();
    DriverError {
        driver: "psycopg".to_string(),
        class: String::new(),
        message,
        sqlstate: Some(db_error.code().code().to_string()),
        code: None,
        diag,
    }
    .into()
}

// ---------------------------------------------------------------- sqlite3

/// CPython `_sqlite/util.c` `get_exception_class`: the sqlite3 exception
/// class of a primary result code.
fn sqlite_class(primary: i32) -> &'static str {
    use rusqlite::ffi;
    match primary {
        ffi::SQLITE_INTERNAL | ffi::SQLITE_NOTFOUND => "InternalError",
        ffi::SQLITE_NOMEM => "MemoryError",
        ffi::SQLITE_ERROR
        | ffi::SQLITE_PERM
        | ffi::SQLITE_ABORT
        | ffi::SQLITE_BUSY
        | ffi::SQLITE_LOCKED
        | ffi::SQLITE_READONLY
        | ffi::SQLITE_INTERRUPT
        | ffi::SQLITE_IOERR
        | ffi::SQLITE_FULL
        | ffi::SQLITE_CANTOPEN
        | ffi::SQLITE_PROTOCOL
        | ffi::SQLITE_EMPTY
        | ffi::SQLITE_SCHEMA => "OperationalError",
        ffi::SQLITE_CORRUPT => "DatabaseError",
        ffi::SQLITE_TOOBIG => "DataError",
        ffi::SQLITE_CONSTRAINT | ffi::SQLITE_MISMATCH => "IntegrityError",
        ffi::SQLITE_MISUSE | ffi::SQLITE_RANGE => "InterfaceError",
        _ => "DatabaseError",
    }
}

/// Python sqlite3 error from a rusqlite error: the class of the result
/// code, the text of `sqlite3_errmsg`, the extended code as `sqlite_errorcode`.
pub fn sqlite_error(error: rusqlite::Error) -> Error {
    match &error {
        rusqlite::Error::SqliteFailure(failure, message) => {
            let extended = failure.extended_code.get();
            let primary = extended & 0xff;
            let text = message.clone().unwrap_or_else(|| failure.to_string());
            let mut driver_error = DriverError::new("sqlite3", sqlite_class(primary), text);
            driver_error.code = Some(i64::from(extended));
            driver_error.into()
        }
        // An error of the rusqlite API, before SQLite: sqlite3 raises ProgrammingError.
        other => DriverError::new("sqlite3", "ProgrammingError", other.to_string()).into(),
    }
}

// ---------------------------------------------------------------- pymysql

/// pymysql `err.error_map` and `raise_mysql_exception`: the exception class
/// of a MySQL error number.
fn mysql_class(code: u16) -> &'static str {
    match code {
        1007 | 1064 | 1102 | 1103 | 1110 | 1111 | 1112 | 1113 | 1146 | 1149 | 1166 | 1179 => {
            "ProgrammingError"
        }
        1040 | 1044 | 1045 | 1142 | 1143 | 1213 | 4025 => "OperationalError",
        1048 | 1062 | 1215 | 1216 | 1217 | 1451 | 1452 => "IntegrityError",
        1171 | 1230 | 1263 | 1264 | 1265 | 1366 | 1367 | 1406 | 1441 => "DataError",
        1196 | 1235 | 1286 | 1289 => "NotSupportedError",
        code if code < 1000 => "InternalError",
        _ => "OperationalError",
    }
}

/// Python pymysql error from a server error: `str()` is the tuple
/// `(code, message)`.
pub fn mysql_server_error(code: u16, message: &str, sqlstate: &str) -> Error {
    let mut driver_error = DriverError::new(
        "pymysql",
        mysql_class(code),
        format!("({code}, {})", python_repr_str(message)),
    );
    driver_error.code = Some(i64::from(code));
    driver_error.sqlstate = Some(sqlstate.to_string());
    driver_error
        .diag
        .insert("message".into(), Value::from(message));
    driver_error.into()
}

// ---------------------------------------------------------------- pymssql

/// pymssql `prog_errors` and `integrity_errors`: the exception class of a
/// SQL Server error number.
fn mssql_class(number: u32) -> &'static str {
    match number {
        102 | 207 | 208 | 2812 | 4104 => "ProgrammingError",
        515 | 547 | 2601 | 2627 => "IntegrityError",
        _ => "OperationalError",
    }
}

/// Python `repr()` of a bytes value.
fn python_repr_bytes(bytes: &[u8]) -> String {
    let quote = if bytes.contains(&b'\'') && !bytes.contains(&b'"') {
        b'"'
    } else {
        b'\''
    };
    let mut out = String::from("b");
    out.push(quote as char);
    for &byte in bytes {
        match byte {
            b'\\' => out.push_str("\\\\"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b'\t' => out.push_str("\\t"),
            byte if byte == quote => {
                out.push('\\');
                out.push(byte as char);
            }
            0x20..=0x7e => out.push(byte as char),
            byte => out.push_str(&format!("\\x{byte:02x}")),
        }
    }
    out.push(quote as char);
    out
}

/// Python pymssql error from a SQL Server error: `str()` is the tuple
/// `(number, text)`. FreeTDS adds its message 20018 to the server text.
pub fn mssql_server_error(number: u32, severity: u8, state: u8, line: u32, message: &str) -> Error {
    let text = format!(
        "{message}DB-Lib error message 20018, severity {severity}:\nGeneral SQL Server error: Check messages from the SQL Server\n"
    );
    let mut driver_error = DriverError::new(
        "pymssql",
        mssql_class(number),
        format!("({number}, {})", python_repr_bytes(text.as_bytes())),
    );
    driver_error.code = Some(i64::from(number));
    driver_error
        .diag
        .insert("severity".into(), Value::from(severity));
    driver_error.diag.insert("state".into(), Value::from(state));
    driver_error.diag.insert("line".into(), Value::from(line));
    driver_error.diag.insert("text".into(), Value::from(text));
    driver_error.into()
}

// ---------------------------------------------------------------- duckdb

/// DuckDB `ExceptionTypeToString` prefixes and the Python duckdb exception
/// class of each type (`PyThrowException`).
const DUCKDB_CLASSES: &[(&str, &str)] = &[
    ("HTTP", "HTTPException"),
    ("Catalog", "CatalogException"),
    ("FATAL", "FatalException"),
    ("INTERRUPT", "InterruptException"),
    ("Permission", "PermissionException"),
    ("Sequence", "SequenceException"),
    ("Dependency", "DependencyException"),
    ("Constraint", "ConstraintException"),
    ("Conversion", "ConversionException"),
    ("Out of Range", "OutOfRangeException"),
    ("Mismatch Type", "TypeMismatchException"),
    ("Invalid type", "InvalidTypeException"),
    ("Serialization", "SerializationException"),
    ("TransactionContext", "TransactionException"),
    ("Not implemented", "NotImplementedException"),
    ("Parser", "ParserException"),
    ("Syntax", "SyntaxException"),
    ("Binder", "BinderException"),
    ("Invalid Input", "InvalidInputException"),
    ("IO", "IOException"),
    ("Out of Memory", "OutOfMemoryException"),
    ("Connection", "ConnectionException"),
    ("INTERNAL", "InternalException"),
];

/// Python duckdb error from a Rust duckdb error: the class of the type
/// prefix of the message (`Constraint Error: ...`).
pub fn duckdb_driver_error(message: String) -> Error {
    let kind = message.split_once(" Error: ").map(|(kind, _)| kind);
    let class = DUCKDB_CLASSES
        .iter()
        .find(|(prefix, _)| Some(*prefix) == kind)
        .map_or("Error", |(_, class)| class);
    DriverError::new("duckdb", class, message).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sqlite_unique_constraint_preserves_extended_code() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE t(x INTEGER UNIQUE); INSERT INTO t VALUES (1)")
            .unwrap();
        let err = db.execute("INSERT INTO t VALUES (1)", []).unwrap_err();
        let Error::DriverError(driver) = sqlite_error(err) else {
            panic!("expected a SQLite driver error");
        };
        assert_eq!(driver.class, "IntegrityError");
        let code = rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE;
        assert_eq!(driver.code, Some(i64::from(code)));
    }

    fn position(query: &str, loc: usize) -> String {
        let mut text = String::new();
        report_error_position(&mut text, query, loc);
        text
    }

    #[test]
    fn libpq_position_short_line() {
        assert_eq!(
            position("SELECT nope FROM t", 8),
            "LINE 1: SELECT nope FROM t\n               ^\n"
        );
    }

    #[test]
    fn libpq_position_second_line() {
        assert_eq!(
            position("SELECT 1;\nSELECT nope", 18),
            "LINE 2: SELECT nope\n               ^\n"
        );
    }

    #[test]
    fn libpq_position_truncated_both_sides() {
        let query = format!("{}x{}", "a".repeat(100), "b".repeat(100));
        let text = position(&query, 101);
        let lines: Vec<&str> = text.lines().collect();
        assert!(lines[0].starts_with("LINE 1: ...") && lines[0].ends_with("..."));
        assert_eq!(lines[1].find('^'), lines[0].find('x'));
    }

    #[test]
    fn python_bytes_repr() {
        assert_eq!(python_repr_bytes(b"it's\n"), "b\"it's\\n\"");
        assert_eq!(python_repr_bytes(b"a\x01'\""), "b'a\\x01\\'\"'");
    }
}
