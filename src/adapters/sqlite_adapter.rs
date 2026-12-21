//! Python `adapters.sqlite_adapter`: SQLite adapter and database.

use crate::conversion_checks::TableKey;
use crate::database::{BaseAdapter, Database};
use crate::exceptions::{Error, Result};
use crate::readers::sqlite_reader::sqlite_fetchall;
use crate::readers::{BaseReader, SqliteReader};
use crate::sql::quote_identifier;
use crate::writers::{BaseWriter, SqliteWriter};
use fancy_regex::Regex;
use indexmap::IndexMap;
use rusqlite::Connection;
use serde_json::{Map, Value};
use std::ffi::CString;
use std::path::Path;

/// Python `_ADD_UNIQUE_RE`.
const ADD_UNIQUE_RE: &str = concat!(
    r#"(?is)^ALTER\s+TABLE\s+"(?P<schema>(?:[^"]|"")+)"\."(?P<table>(?:[^"]|"")+)"\s+"#,
    r#"ADD\s+CONSTRAINT\s+"(?P<name>(?:[^"]|"")+)"\s+UNIQUE\s*\((?P<cols>.+)\)$"#
);

/// Python `sqlite3.complete_statement(sql)`.
fn complete_statement(sql: &str) -> bool {
    let Ok(text) = CString::new(sql) else {
        return false;
    };
    // SAFETY: `text` is a valid NUL-terminated string for the whole call.
    unsafe { rusqlite::ffi::sqlite3_complete(text.as_ptr()) != 0 }
}

/// Python `connection.execute(statement)`: run one statement to its end.
fn run(connection: &Connection, statement: &str) -> rusqlite::Result<()> {
    let mut prepared = connection.prepare(statement)?;
    let mut rows = prepared.raw_query();
    while rows.next()?.is_some() {}
    Ok(())
}

/// Python `sqlite3.connect(dbname)` followed by the foreign key pragma and
/// the ATTACH of each schema file.
fn open_attached(
    dbname: &str,
    schema_files: &IndexMap<String, String>,
) -> rusqlite::Result<Connection> {
    let connection = Connection::open(dbname)?;
    run(&connection, "PRAGMA foreign_keys = ON")?;
    for (schema_name, path) in schema_files {
        connection.execute(
            &format!("ATTACH DATABASE ? AS {}", quote_identifier(schema_name)),
            [path],
        )?;
    }
    Ok(connection)
}

/// Python `SqliteDatabase.schema_files()`, which the adapter reads through
/// `self.database`.
fn schema_files(dbname: &str, schemas: &[String]) -> IndexMap<String, String> {
    let directory = Path::new(dbname).parent().unwrap_or(Path::new(""));
    schemas
        .iter()
        .filter(|schema_name| schema_name.as_str() != "main")
        .map(|schema_name| {
            (
                schema_name.clone(),
                directory
                    .join(format!("{schema_name}.db"))
                    .to_string_lossy()
                    .into_owned(),
            )
        })
        .collect()
}

pub struct SqliteAdapter<'a> {
    /// Python `self.database`: the values the adapter reads from it.
    connection_params: Map<String, Value>,
    dbname: String,
    schema_files: IndexMap<String, String>,
    borrowed_connection: Option<&'a Connection>,
    pub writer: SqliteWriter,
    reader: Option<SqliteReader<'a>>,
    /// Python: the connection that `conversion_transaction` yields.
    conversion: Option<SqliteTransaction<'a>>,
}

impl<'a> SqliteAdapter<'a> {
    /// Python `connect(manager=False, autocommit=False)`.
    pub fn connect(&self) -> Result<Connection> {
        let dbname = self.dbname.clone();
        if !Path::new(&dbname).exists() {
            return Err(Error::NonExistingDbException(dbname));
        }
        open_attached(&dbname, &self.schema_files).map_err(|error| Error::SqlConnectionException {
            dbname,
            original_error: error.to_string(),
        })
    }

    fn connect_creating(&self) -> Result<Connection> {
        let dbname = &self.dbname;
        let absolute = std::path::absolute(dbname)
            .map_err(|error| Error::SqlMigrationError(error.to_string()))?;
        if let Some(directory) = absolute.parent() {
            std::fs::create_dir_all(directory)
                .map_err(|error| Error::SqlMigrationError(error.to_string()))?;
        }
        Ok(open_attached(dbname, &self.schema_files)?)
    }

    fn split_statements(&self, sql: &str) -> Vec<String> {
        let mut statements = Vec::new();
        let mut start = 0;
        for (end, character) in sql.char_indices() {
            if character != ';' || !complete_statement(&sql[start..=end]) {
                continue;
            }
            let statement = sql[start..end].trim();
            start = end + 1;
            if !statement.is_empty() && !statement.to_uppercase().starts_with("ATTACH DATABASE") {
                statements.push(self.adapt_statement(statement));
            }
        }
        let tail = sql[start..].trim();
        if !tail.is_empty() && !tail.to_uppercase().starts_with("ATTACH DATABASE") {
            statements.push(self.adapt_statement(tail));
        }
        statements
    }

    fn adapt_statement(&self, statement: &str) -> String {
        let pattern = Regex::new(ADD_UNIQUE_RE).expect("valid pattern");
        let Ok(Some(found)) = pattern.captures(statement) else {
            return statement.to_string();
        };
        format!(
            "CREATE UNIQUE INDEX \"{}\".\"{}\" ON \"{}\" ({})",
            &found["schema"], &found["name"], &found["table"], &found["cols"]
        )
    }
}

impl BaseAdapter for SqliteAdapter<'_> {
    fn type_name(&self) -> &'static str {
        "SqliteAdapter"
    }

    fn writer(&self) -> &dyn BaseWriter {
        &self.writer
    }

    fn supports_atomic_ddl(&self) -> bool {
        true
    }

    fn create_db_sql(&self, _dbname: &str, _encoding: &str) -> Result<String> {
        Ok("SELECT 1;".to_string())
    }

    fn create_schema_sql(&self, schema_name: &str) -> Result<String> {
        if schema_name == "main" {
            return Ok(String::new());
        }
        let path = &self.schema_files[schema_name];
        let path_literal = format!("'{}'", path.replace('\'', "''"));
        Ok(format!(
            "ATTACH DATABASE {path_literal} AS {};",
            self.writer.quote_identifier(schema_name)
        ))
    }

    fn reader(&mut self) -> &mut dyn BaseReader {
        let (params, files, borrowed) = (
            self.connection_params.clone(),
            self.schema_files.clone(),
            self.borrowed_connection,
        );
        self.reader
            .get_or_insert_with(|| SqliteReader::new(params, files, borrowed))
    }

    fn execute(&mut self, sql: &str, _auto_commit: bool, _manager: bool) -> Result<()> {
        let statements = self.split_statements(sql);
        let rebuild = statements
            .iter()
            .any(|stmt| stmt.starts_with("CREATE TEMP TABLE \"__asq_verify\" ("));
        let transaction = self.transaction(rebuild)?;
        let connection = transaction.reader.lent_connection()?;
        let result = (|| -> Result<()> {
            for statement in &statements {
                run(connection, statement)?;
            }
            Ok(())
        })();
        transaction.exit(&self.writer, result)
    }

    fn has_conversion_transaction(&self) -> bool {
        true
    }

    /// SQLite's write reservation applies to the database, not individual tables.
    fn conversion_transaction(&mut self, _tables: &[TableKey]) -> Result<()> {
        self.conversion = Some(self.transaction(true)?);
        Ok(())
    }

    fn end_conversion_transaction(&mut self, success: bool) -> Result<()> {
        let Some(transaction) = self.conversion.take() else {
            return Err(Error::SqlMigrationError(
                "no conversion transaction is open".to_string(),
            ));
        };
        let result = if success {
            Ok(())
        } else {
            Err(Error::SqlMigrationError("conversion aborted".to_string()))
        };
        match transaction.exit(&self.writer, result) {
            Err(_) if !success => Ok(()),
            other => other,
        }
    }

    fn conversion_execute(&mut self, sql: &str, parameters: &[Value]) -> Result<Vec<Vec<Value>>> {
        let transaction = self.conversion.as_ref().ok_or_else(no_conversion)?;
        sqlite_fetchall(transaction.reader.lent_connection()?, sql, parameters)
    }

    fn conversion_reader(&mut self) -> Result<&mut dyn BaseReader> {
        match self.conversion.as_mut() {
            Some(transaction) => Ok(&mut transaction.reader),
            None => Err(no_conversion()),
        }
    }

    fn execute_conversion_ddl(&mut self, sql: &str) -> Result<()> {
        let statements = self.split_statements(sql);
        let transaction = self.conversion.as_ref().ok_or_else(no_conversion)?;
        let connection = transaction.reader.lent_connection()?;
        for statement in &statements {
            run(connection, statement)?;
        }
        Ok(())
    }
}

fn no_conversion() -> Error {
    Error::SqlMigrationError("no conversion transaction is open".to_string())
}

/// Python `SqliteAdapter._transaction(rebuild)`, a context manager. Rust
/// splits it: `SqliteAdapter::transaction` runs the code before `yield`,
/// `SqliteTransaction::exit` runs the code after it. The reader holds the
/// connection, so that `conversion_reader` reads through it.
pub struct SqliteTransaction<'a> {
    reader: SqliteReader<'a>,
    rebuild: bool,
    foreign_keys: i64,
}

impl<'a> SqliteAdapter<'a> {
    fn transaction(&self, rebuild: bool) -> Result<SqliteTransaction<'a>> {
        let borrowed = self.borrowed_connection;
        if borrowed.is_some_and(|connection| !connection.is_autocommit()) {
            return Err(Error::SqlMigrationError(
                "Commit or rollback before applying a migration".to_string(),
            ));
        }
        let reader = match borrowed {
            Some(connection) => SqliteReader::new(
                self.connection_params.clone(),
                self.schema_files.clone(),
                Some(connection),
            ),
            None => SqliteReader::with_lent_connection(
                self.connection_params.clone(),
                self.schema_files.clone(),
                self.connect_creating()?,
            ),
        };
        let connection = reader.lent_connection()?;
        let foreign_keys = sqlite_fetchall(connection, "PRAGMA foreign_keys", &[])?[0][0]
            .as_i64()
            .unwrap_or_default();
        let entered = (|| -> Result<()> {
            if rebuild {
                // Dropping a parent must never fire ON DELETE CASCADE while
                // replacing its schema. Check every attached database before commit.
                run(connection, "PRAGMA foreign_keys=OFF")?;
            }
            run(
                connection,
                if rebuild { "BEGIN IMMEDIATE" } else { "BEGIN" },
            )?;
            Ok(())
        })();
        let transaction = SqliteTransaction {
            reader,
            rebuild,
            foreign_keys,
        };
        match entered {
            Ok(()) => Ok(transaction),
            Err(error) => Err(transaction.exit(&self.writer, Err(error)).unwrap_err()),
        }
    }
}

impl SqliteTransaction<'_> {
    /// Python code after `yield`: commit on success, roll back on error,
    /// then restore the foreign key pragma.
    fn exit(self, writer: &SqliteWriter, body: Result<()>) -> Result<()> {
        let connection = self.reader.lent_connection()?;
        let result = body.and_then(|()| {
            if self.rebuild {
                for row in sqlite_fetchall(connection, "PRAGMA database_list", &[])? {
                    let schema = row[1].as_str().unwrap_or_default().to_string();
                    let name = writer.quote_identifier(&schema);
                    if !sqlite_fetchall(
                        connection,
                        &format!("PRAGMA {name}.foreign_key_check"),
                        &[],
                    )?
                    .is_empty()
                    {
                        return Err(Error::SqlMigrationError(format!(
                            "Foreign key violation after conversion in {schema}"
                        )));
                    }
                }
            }
            run(connection, "COMMIT")?;
            Ok(())
        });
        if result.is_err() && !connection.is_autocommit() {
            let _ = run(connection, "ROLLBACK");
        }
        if self.rebuild {
            run(
                connection,
                &format!("PRAGMA foreign_keys={}", self.foreign_keys),
            )?;
        }
        result
    }
}

pub struct SqliteDatabase<'a> {
    connection_params: Map<String, Value>,
    application_schemas: Vec<String>,
    read_only_schemas: Vec<String>,
    tenant_schemas: Vec<String>,
    borrowed_connection: Option<&'a Connection>,
    adapter: SqliteAdapter<'a>,
    connection: Option<Connection>,
}

impl<'a> SqliteDatabase<'a> {
    pub fn new(
        connection_params: Map<String, Value>,
        application_schemas: Option<Vec<String>>,
        read_only_schemas: Option<Vec<String>>,
        tenant_schemas: Option<Vec<String>>,
        connection: Option<&'a Connection>,
    ) -> Result<Self> {
        let Some(dbname) = connection_params.get("dbname").and_then(Value::as_str) else {
            return Err(Error::SqlMigrationError(
                "connection_params must include 'dbname'".to_string(),
            ));
        };
        let dbname = dbname.to_string();
        let application_schemas = application_schemas.unwrap_or_default();
        let read_only_schemas = read_only_schemas.unwrap_or_default();
        let tenant_schemas = tenant_schemas.unwrap_or_default();
        let all_schemas: Vec<String> = application_schemas
            .iter()
            .chain(&read_only_schemas)
            .chain(&tenant_schemas)
            .cloned()
            .collect();
        let adapter = SqliteAdapter {
            connection_params: connection_params.clone(),
            schema_files: schema_files(&dbname, &all_schemas),
            dbname,
            borrowed_connection: connection,
            writer: SqliteWriter,
            reader: None,
            conversion: None,
        };
        Ok(SqliteDatabase {
            connection_params,
            application_schemas,
            read_only_schemas,
            tenant_schemas,
            borrowed_connection: connection,
            adapter,
            connection: None,
        })
    }

    pub fn borrowed_connection(&self) -> Option<&'a Connection> {
        self.borrowed_connection
    }

    pub fn schema_files(&self) -> IndexMap<String, String> {
        self.adapter.schema_files.clone()
    }

    pub fn startup(&mut self) -> Result<()> {
        if self.borrowed_connection.is_none() && self.connection.is_none() {
            self.connection = Some(self.adapter.connect()?);
        }
        Ok(())
    }

    fn connection(&self) -> Option<&Connection> {
        self.borrowed_connection.or(self.connection.as_ref())
    }
}

impl Database for SqliteDatabase<'_> {
    fn adapter(&mut self) -> &mut dyn BaseAdapter {
        &mut self.adapter
    }

    fn adapter_ref(&self) -> &dyn BaseAdapter {
        &self.adapter
    }

    fn get_dbname(&self) -> String {
        self.connection_params["dbname"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    }

    fn connection_params(&self, _manager: bool) -> Map<String, Value> {
        self.connection_params.clone()
    }

    fn execute(&mut self, sql: &str, parameters: &[Value]) -> Result<Vec<Vec<Value>>> {
        self.startup()?;
        sqlite_fetchall(
            self.connection().expect("startup connected"),
            sql,
            parameters,
        )
    }

    fn commit(&mut self) -> Result<()> {
        if let Some(connection) = self.connection() {
            if !connection.is_autocommit() {
                run(connection, "COMMIT")?;
            }
        }
        Ok(())
    }

    fn close_connection(&mut self) {
        if self.borrowed_connection.is_some() {
            return;
        }
        self.connection = None;
    }

    fn has_borrowed_connection(&self) -> bool {
        self.borrowed_connection.is_some()
    }

    fn get_application_schemas(&self) -> Vec<String> {
        self.application_schemas.clone()
    }

    fn read_only_schemas(&self) -> Vec<String> {
        self.read_only_schemas.clone()
    }

    fn get_tenant_schemas(&self) -> Result<Vec<String>> {
        Ok(self.tenant_schemas.clone())
    }
}
