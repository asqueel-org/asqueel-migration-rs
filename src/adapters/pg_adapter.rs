//! Python `adapters.pg_adapter`: PostgreSQL adapter and database.

use crate::conversion_checks::TableKey;
use crate::database::{BaseAdapter, ConversionGuards, Database};
use crate::exceptions::{Error, Result};
use crate::python::python_str;
use crate::readers::pg_reader::{psycopg_connect, row_values};
use crate::readers::{BaseReader, PgReader};
use crate::session::{in_scope, not_on_session, SessionScope, SharedSession};
use crate::writers::{BaseWriter, PgWriter};
use postgres::Client;
use serde_json::{Map, Value};

/// Python `psycopg.conninfo.make_conninfo(**kwargs)`.
pub fn make_conninfo(params: &Map<String, Value>) -> String {
    params
        .iter()
        .filter(|(_, value)| !value.is_null())
        .map(|(key, value)| {
            let text = python_str(value);
            // Python `_param_escape`.
            let escaped = if text.is_empty() {
                "''".to_string()
            } else {
                let escaped = text.replace('\\', "\\\\").replace('\'', "\\'");
                if escaped.chars().any(char::is_whitespace) {
                    format!("'{escaped}'")
                } else {
                    escaped
                }
            };
            format!("{key}={escaped}")
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Python `PgDatabase.connection_params(manager)`, which the adapter reads
/// through `self.database`.
fn database_connection_params(
    connection_params: &Map<String, Value>,
    manager: bool,
) -> Map<String, Value> {
    let mut params = connection_params.clone();
    if manager {
        params.insert("dbname".to_string(), Value::from("postgres"));
    }
    params
}

pub struct PgAdapter {
    /// Python `self.database`: the parameters the adapter reads from it.
    database_params: Map<String, Value>,
    dbname: String,
    pub writer: PgWriter,
    reader: Option<PgReader>,
    /// Python: the connection that `conversion_transaction` yields, inside
    /// the reader that `conversion_reader` returns for it.
    conversion: Option<PgReader>,
    /// The caller session. With a session the adapter opens no connection.
    session: Option<SharedSession>,
    /// The scope of the open conversion transaction on the session.
    scope: Option<SessionScope>,
}

impl PgAdapter {
    fn new(database_params: Map<String, Value>, dbname: String) -> Self {
        PgAdapter {
            database_params,
            dbname,
            writer: PgWriter,
            reader: None,
            conversion: None,
            session: None,
            scope: None,
        }
    }

    /// The caller session, or the error of an operation it cannot run.
    fn session(&self) -> Option<SharedSession> {
        self.session.clone()
    }

    fn conversion_connection(&mut self) -> Result<&mut Client> {
        self.conversion
            .as_mut()
            .ok_or_else(|| {
                Error::SqlMigrationError("no conversion transaction is open".to_string())
            })?
            .connection_mut()
    }

    /// Python `connect(manager=False, autocommit=False)`. The Rust driver
    /// runs in autocommit mode; `execute` opens the transaction itself.
    pub fn connect(&self, manager: bool) -> Result<Client> {
        let params = database_connection_params(&self.database_params, manager);
        psycopg_connect(&params, &self.dbname)
    }
}

impl BaseAdapter for PgAdapter {
    fn type_name(&self) -> &'static str {
        "PgAdapter"
    }

    fn writer(&self) -> &dyn BaseWriter {
        &self.writer
    }

    fn type_compatibility(&self) -> &'static [(&'static str, &'static str)] {
        &[("serial4", "I")]
    }

    fn supports_atomic_ddl(&self) -> bool {
        true
    }

    fn reader(&mut self) -> &mut dyn BaseReader {
        let params = database_connection_params(&self.database_params, false);
        let session = self.session();
        self.reader.get_or_insert_with(|| match session {
            Some(session) => PgReader::with_session(params, session),
            None => PgReader::new(params),
        })
    }

    fn has_conversion_transaction(&self) -> bool {
        true
    }

    /// Keep the conversion checks and DDL in one transaction on a private connection.
    fn conversion_transaction(&mut self, tables: &[TableKey]) -> Result<()> {
        let mut sorted: Vec<&TableKey> = tables.iter().collect();
        sorted.sort();
        if let Some(session) = self.session() {
            // The same session: a savepoint inside a transaction of the caller.
            let scope = SessionScope::begin(&session, "BEGIN")?;
            let locked = (|| -> Result<()> {
                for (schema, table) in &sorted {
                    session.borrow_mut().batch(&format!(
                        "LOCK TABLE {}.{} IN ACCESS EXCLUSIVE MODE",
                        self.adapt_sql_name(schema),
                        self.adapt_sql_name(table)
                    ))?;
                }
                Ok(())
            })();
            if let Err(error) = locked {
                let _ = scope.end(&session, false);
                return Err(error);
            }
            let params = database_connection_params(&self.database_params, false);
            self.conversion = Some(PgReader::with_session(params, session));
            self.scope = Some(scope);
            return Ok(());
        }
        let mut conn = self.connect(false)?;
        let locked = (|| -> Result<()> {
            // psycopg opens the transaction at the first statement.
            conn.batch_execute("BEGIN")?;
            for (schema, table) in sorted {
                conn.batch_execute(&format!(
                    "LOCK TABLE {}.{} IN ACCESS EXCLUSIVE MODE",
                    self.adapt_sql_name(schema),
                    self.adapt_sql_name(table)
                ))?;
            }
            Ok(())
        })();
        if let Err(error) = locked {
            let _ = conn.batch_execute("ROLLBACK");
            let _ = conn.close();
            return Err(error);
        }
        let params = database_connection_params(&self.database_params, false);
        self.conversion = Some(PgReader::with_connection(params, conn));
        Ok(())
    }

    fn end_conversion_transaction(&mut self, success: bool) -> Result<()> {
        if let Some(session) = self.session() {
            self.conversion = None;
            let Some(scope) = self.scope.take() else {
                return Err(Error::SqlMigrationError(
                    "no conversion transaction is open".to_string(),
                ));
            };
            return scope.end(&session, success);
        }
        let Some(mut conn) = self.conversion.take().and_then(PgReader::into_connection) else {
            return Err(Error::SqlMigrationError(
                "no conversion transaction is open".to_string(),
            ));
        };
        let result = conn
            .batch_execute(if success { "COMMIT" } else { "ROLLBACK" })
            .map_err(Error::from);
        let _ = conn.close();
        result
    }

    fn conversion_execute(&mut self, sql: &str, parameters: &[Value]) -> Result<Vec<Vec<Value>>> {
        if let Some(session) = self.session() {
            return session.borrow_mut().query(sql, parameters);
        }
        let rows = self
            .conversion_connection()?
            .query(sql, &[])
            .map_err(|error| crate::driver_error::pg_error(error, sql))?;
        rows.iter().map(row_values).collect()
    }

    fn conversion_reader(&mut self) -> Result<&mut dyn BaseReader> {
        match self.conversion.as_mut() {
            Some(reader) => Ok(reader),
            None => Err(Error::SqlMigrationError(
                "no conversion transaction is open".to_string(),
            )),
        }
    }

    fn execute_conversion_ddl(&mut self, sql: &str) -> Result<()> {
        if let Some(session) = self.session() {
            return session.borrow_mut().batch(sql);
        }
        self.conversion_connection()?
            .batch_execute(sql)
            .map_err(|error| crate::driver_error::pg_error(error, sql))?;
        Ok(())
    }

    fn has_execute_guarded_ddl(&self) -> bool {
        true
    }

    /// Protect separately prepared SqlMigrator/CLI commands from intervening writes.
    fn execute_guarded_ddl(&mut self, guards: &ConversionGuards, sql: &str) -> Result<()> {
        let tables: Vec<TableKey> = guards.keys().cloned().collect();
        self.conversion_transaction(&tables)?;
        let result = (|| -> Result<()> {
            let mut sorted: Vec<(&TableKey, &Vec<(String, i64)>)> = guards.iter().collect();
            sorted.sort_by(|a, b| a.0.cmp(b.0));
            for (key, checks) in sorted {
                let fields = checks
                    .iter()
                    .map(|(predicate, _)| format!("count(*) FILTER (WHERE {predicate})"))
                    .collect::<Vec<_>>()
                    .join(", ");
                let table = format!(
                    "{}.{}",
                    self.adapt_sql_name(&key.0),
                    self.adapt_sql_name(&key.1)
                );
                let rows =
                    self.conversion_execute(&format!("SELECT {fields} FROM {table}"), &[])?;
                let counts: Vec<i64> = rows
                    .first()
                    .map(|row| {
                        row.iter()
                            .map(|value| value.as_i64().unwrap_or_default())
                            .collect()
                    })
                    .unwrap_or_default();
                let expected: Vec<i64> = checks.iter().map(|(_, expected)| *expected).collect();
                if counts != expected {
                    return Err(Error::SqlMigrationError(format!(
                        "lost value count changed for {table}"
                    )));
                }
            }
            self.execute_conversion_ddl(sql)
        })();
        let end = self.end_conversion_transaction(result.is_ok());
        result.and(end)
    }

    fn execute(&mut self, sql: &str, auto_commit: bool, manager: bool) -> Result<()> {
        if let Some(session) = self.session() {
            if manager {
                return Err(not_on_session("create the database"));
            }
            // Without atomic DDL the caller asks for autocommit; PostgreSQL
            // DDL is transactional, so the session runs it in a scope too.
            return in_scope(&session, "BEGIN", || session.borrow_mut().batch(sql));
        }
        let mut connection = self.connect(manager)?;
        let autocommit = auto_commit || manager;
        let result = if autocommit {
            connection
                .batch_execute(sql)
                .map_err(|error| crate::driver_error::pg_error(error, sql))
        } else {
            (|| -> Result<()> {
                let mut transaction = connection.transaction()?;
                transaction
                    .batch_execute(sql)
                    .map_err(|error| crate::driver_error::pg_error(error, sql))?;
                transaction.commit()?;
                Ok(())
            })()
        };
        let _ = connection.close();
        result
    }
}

pub struct PgDatabase {
    connection_params: Map<String, Value>,
    application_schemas: Vec<String>,
    read_only_schemas: Vec<String>,
    tenant_schemas: Vec<String>,
    adapter: PgAdapter,
    connection: Option<Client>,
    /// psycopg opens a transaction at the first statement of a connection
    /// that is not in autocommit mode; `commit` ends it.
    in_transaction: bool,
    /// The caller session: `execute` runs on it, `commit` leaves its
    /// transaction to the caller.
    session: Option<SharedSession>,
}

impl PgDatabase {
    pub fn new(
        connection_params: Map<String, Value>,
        application_schemas: Option<Vec<String>>,
        read_only_schemas: Option<Vec<String>>,
        tenant_schemas: Option<Vec<String>>,
    ) -> Result<Self> {
        let Some(dbname) = connection_params.get("dbname") else {
            return Err(Error::SqlMigrationError(
                "connection_params must include 'dbname'".to_string(),
            ));
        };
        let dbname = python_str(dbname);
        let adapter = PgAdapter::new(connection_params.clone(), dbname);
        Ok(PgDatabase {
            connection_params,
            application_schemas: application_schemas.unwrap_or_default(),
            read_only_schemas: read_only_schemas.unwrap_or_default(),
            tenant_schemas: tenant_schemas.unwrap_or_default(),
            adapter,
            connection: None,
            in_transaction: false,
            session: None,
        })
    }

    /// A database on the caller session. Every read, lock, check and DDL
    /// statement runs on `session`; no other connection opens.
    pub fn with_session(
        connection_params: Map<String, Value>,
        application_schemas: Option<Vec<String>>,
        read_only_schemas: Option<Vec<String>>,
        tenant_schemas: Option<Vec<String>>,
        session: SharedSession,
    ) -> Result<Self> {
        let mut database = Self::new(
            connection_params,
            application_schemas,
            read_only_schemas,
            tenant_schemas,
        )?;
        database.adapter.session = Some(session.clone());
        database.session = Some(session);
        Ok(database)
    }

    pub fn startup(&mut self) -> Result<()> {
        if self.connection.as_ref().is_none_or(Client::is_closed) {
            self.connection = Some(self.adapter.connect(false)?);
            self.in_transaction = false;
        }
        Ok(())
    }
}

impl Database for PgDatabase {
    fn adapter(&mut self) -> &mut dyn BaseAdapter {
        &mut self.adapter
    }

    fn adapter_ref(&self) -> &dyn BaseAdapter {
        &self.adapter
    }

    fn get_dbname(&self) -> String {
        python_str(&self.connection_params["dbname"])
    }

    fn connection_params(&self, manager: bool) -> Map<String, Value> {
        database_connection_params(&self.connection_params, manager)
    }

    fn execute(&mut self, sql: &str, parameters: &[Value]) -> Result<Vec<Vec<Value>>> {
        if let Some(session) = &self.session {
            return session.borrow_mut().query(sql, parameters);
        }
        self.startup()?;
        let connection = self.connection.as_mut().expect("startup connected");
        if !self.in_transaction {
            connection.batch_execute("BEGIN")?;
            self.in_transaction = true;
        }
        let rows = connection
            .query(sql, &[])
            .map_err(|error| crate::driver_error::pg_error(error, sql))?;
        rows.iter().map(row_values).collect()
    }

    fn commit(&mut self) -> Result<()> {
        if self.session.is_some() {
            return Ok(());
        }
        if let Some(connection) = self
            .connection
            .as_mut()
            .filter(|connection| !connection.is_closed())
        {
            if self.in_transaction {
                connection.batch_execute("COMMIT")?;
                self.in_transaction = false;
            }
        }
        Ok(())
    }

    fn has_borrowed_connection(&self) -> bool {
        self.session.is_some()
    }

    fn close_connection(&mut self) {
        if let Some(connection) = self.connection.take() {
            let _ = connection.close();
        }
        self.in_transaction = false;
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
