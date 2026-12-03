//! Python `adapters.pg_adapter`: PostgreSQL adapter and database.

use crate::database::{BaseAdapter, Database};
use crate::exceptions::{Error, Result};
use crate::python::python_str;
use crate::readers::pg_reader::{psycopg_connect, row_values};
use crate::readers::{BaseReader, PgReader};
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
}

impl PgAdapter {
    fn new(database_params: Map<String, Value>, dbname: String) -> Self {
        PgAdapter {
            database_params,
            dbname,
            writer: PgWriter,
            reader: None,
        }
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
        self.reader.get_or_insert_with(|| PgReader::new(params))
    }

    fn execute(&mut self, sql: &str, auto_commit: bool, manager: bool) -> Result<()> {
        let mut connection = self.connect(manager)?;
        let autocommit = auto_commit || manager;
        let result = if autocommit {
            connection.batch_execute(sql).map_err(Error::from)
        } else {
            (|| -> Result<()> {
                let mut transaction = connection.transaction()?;
                transaction.batch_execute(sql)?;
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
        })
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

    fn execute(&mut self, sql: &str, _parameters: &[Value]) -> Result<Vec<Vec<Value>>> {
        self.startup()?;
        let connection = self.connection.as_mut().expect("startup connected");
        if !self.in_transaction {
            connection.batch_execute("BEGIN")?;
            self.in_transaction = true;
        }
        let rows = connection.query(sql, &[])?;
        rows.iter().map(row_values).collect()
    }

    fn commit(&mut self) -> Result<()> {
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
