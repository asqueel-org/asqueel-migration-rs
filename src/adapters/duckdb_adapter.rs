//! Python `adapters.duckdb_adapter`: DuckDB adapter and database.

use crate::database::{BaseAdapter, Database};
use crate::exceptions::{Error, Result};
use crate::readers::duckdb_reader::{duckdb_connect, duckdb_error, duckdb_fetchall, InstanceCache};
use crate::readers::{BaseReader, DuckdbReader};
use crate::writers::{BaseWriter, DuckdbWriter};
use duckdb::Connection;
use serde_json::{Map, Value};
use std::cell::RefCell;
use std::rc::Rc;

pub struct DuckdbAdapter {
    /// Python `self.database`: the values the adapter reads from it.
    connection_params: Map<String, Value>,
    dbname: String,
    instance_cache: InstanceCache,
    /// Python `self.database._connection`, which `conversion_refusal` reads
    /// through `self.database.execute`.
    database_connection: Option<Connection>,
    pub writer: DuckdbWriter,
    reader: Option<DuckdbReader>,
}

impl DuckdbAdapter {
    /// Python `connect(manager=False, autocommit=False)`.
    pub fn connect(&self) -> Result<Connection> {
        let dbname = self.dbname.clone();
        let absolute = std::path::absolute(&dbname)
            .map_err(|error| Error::SqlMigrationError(error.to_string()))?;
        if let Some(directory) = absolute.parent() {
            std::fs::create_dir_all(directory)
                .map_err(|error| Error::SqlMigrationError(error.to_string()))?;
        }
        duckdb_connect(&self.instance_cache, &dbname).map_err(|error| {
            Error::SqlConnectionException {
                dbname,
                original_error: error.to_string(),
            }
        })
    }
}

impl BaseAdapter for DuckdbAdapter {
    fn type_name(&self) -> &'static str {
        "DuckdbAdapter"
    }

    fn writer(&self) -> &dyn BaseWriter {
        &self.writer
    }

    fn supports_atomic_ddl(&self) -> bool {
        true
    }

    fn create_schema_sql(&self, schema_name: &str) -> Result<String> {
        if schema_name == "main" {
            return Ok(String::new());
        }
        self.writer.create_schema_sql(schema_name)
    }

    fn reader(&mut self) -> &mut dyn BaseReader {
        let (params, cache) = (self.connection_params.clone(), self.instance_cache.clone());
        self.reader
            .get_or_insert_with(|| DuckdbReader::new(params, cache))
    }

    fn conversion_refusal(
        &mut self,
        schema_name: &str,
        table_name: &str,
        column_name: &str,
    ) -> Result<Option<String>> {
        let reasons: [(&str, Vec<Value>, &str); 3] = [
            (
                "SELECT count(*) FROM duckdb_indexes() WHERE database_name = current_database() AND schema_name = ? AND table_name = ?",
                vec![Value::from(schema_name), Value::from(table_name)],
                "the table has an index",
            ),
            (
                "SELECT count(*) FROM duckdb_constraints() WHERE database_name = current_database() AND schema_name = ? AND table_name = ? AND constraint_type IN ('PRIMARY KEY', 'UNIQUE') AND list_contains(constraint_column_names, ?)",
                vec![Value::from(schema_name), Value::from(table_name), Value::from(column_name)],
                "the column is part of a PRIMARY KEY or UNIQUE constraint",
            ),
            (
                "SELECT count(*) FROM duckdb_constraints() WHERE database_name = current_database() AND schema_name = ? AND constraint_type = 'FOREIGN KEY' AND referenced_table = ?",
                vec![Value::from(schema_name), Value::from(table_name)],
                "a foreign key references the table",
            ),
        ];
        if self.database_connection.is_none() {
            self.database_connection = Some(self.connect()?);
        }
        let connection = self.database_connection.as_ref().expect("connected");
        for (sql, parameters, reason) in reasons {
            let rows = duckdb_fetchall(connection, sql, &parameters)?;
            if crate::python::python_bool(&rows[0][0]) {
                return Ok(Some(format!(
                    "DuckDB cannot change the column type: {reason}; create the table again"
                )));
            }
        }
        Ok(None)
    }

    fn execute(&mut self, sql: &str, _auto_commit: bool, _manager: bool) -> Result<()> {
        let connection = self.connect()?;
        let result = (|| -> duckdb::Result<()> {
            connection.execute_batch("BEGIN TRANSACTION")?;
            connection.execute_batch(sql)?;
            connection.execute_batch("COMMIT")
        })();
        if result.is_err() {
            let _ = connection.execute_batch("ROLLBACK");
        }
        drop(connection);
        result.map_err(duckdb_error)
    }
}

pub struct DuckdbDatabase {
    connection_params: Map<String, Value>,
    application_schemas: Vec<String>,
    read_only_schemas: Vec<String>,
    tenant_schemas: Vec<String>,
    adapter: DuckdbAdapter,
    connection: Option<Connection>,
    instance_cache: InstanceCache,
}

impl DuckdbDatabase {
    pub fn new(
        connection_params: Map<String, Value>,
        application_schemas: Option<Vec<String>>,
        read_only_schemas: Option<Vec<String>>,
        tenant_schemas: Option<Vec<String>>,
    ) -> Result<Self> {
        let Some(dbname) = connection_params.get("dbname").and_then(Value::as_str) else {
            return Err(Error::SqlMigrationError(
                "connection_params must include 'dbname'".to_string(),
            ));
        };
        let instance_cache: InstanceCache = Rc::new(RefCell::new(None));
        let adapter = DuckdbAdapter {
            connection_params: connection_params.clone(),
            dbname: dbname.to_string(),
            instance_cache: instance_cache.clone(),
            database_connection: None,
            writer: DuckdbWriter,
            reader: None,
        };
        Ok(DuckdbDatabase {
            connection_params,
            application_schemas: application_schemas.unwrap_or_default(),
            read_only_schemas: read_only_schemas.unwrap_or_default(),
            tenant_schemas: tenant_schemas.unwrap_or_default(),
            adapter,
            connection: None,
            instance_cache,
        })
    }

    pub fn startup(&mut self) -> Result<()> {
        if self.connection.is_none() {
            self.connection = Some(self.adapter.connect()?);
        }
        Ok(())
    }
}

impl Database for DuckdbDatabase {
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
        duckdb_fetchall(
            self.connection.as_ref().expect("startup connected"),
            sql,
            parameters,
        )
    }

    fn commit(&mut self) -> Result<()> {
        Ok(())
    }

    /// Python closes the last connection, and the duckdb module releases the
    /// cached instance. Here the instance closes with the connections.
    fn close_connection(&mut self) {
        self.connection = None;
        self.adapter.database_connection = None;
        self.instance_cache.borrow_mut().take();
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
