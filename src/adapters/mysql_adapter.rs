//! Python `adapters.mysql_adapter`: MySQL adapter and database.
//!
//! MySQL schemas are databases. The manager connection reaches the same
//! server without selecting a database. Every connection runs in
//! `ANSI_QUOTES` mode, so the shared double-quoted identifiers work.

use crate::database::{BaseAdapter, Database};
use crate::exceptions::{Error, Result};
use crate::python::python_str;
use crate::readers::mysql_reader::{mysql_error, mysql_fetchall, pymysql_connect};
use crate::readers::{BaseReader, MysqlReader};
use crate::writers::{BaseWriter, MysqlWriter};
use mysql::prelude::Queryable;
use mysql::Conn;
use serde_json::{Map, Value};

/// Python `MysqlDatabase.connection_params(manager)`, which the adapter
/// reads through `self.database`.
fn database_connection_params(
    connection_params: &Map<String, Value>,
    manager: bool,
) -> Map<String, Value> {
    let mut params = connection_params.clone();
    if manager {
        params.shift_remove("dbname");
    }
    params
}

pub struct MysqlAdapter {
    /// Python `self.database`: the values the adapter reads from it.
    database_params: Map<String, Value>,
    dbname: String,
    /// Python `self.database._connection`, which `foreign_key_index` reads
    /// through `self.database.execute`.
    database_connection: Option<Conn>,
    pub writer: MysqlWriter,
    reader: Option<MysqlReader>,
}

impl MysqlAdapter {
    /// Python `connect(manager=False, autocommit=False)`.
    pub fn connect(&self, manager: bool, autocommit: bool) -> Result<Conn> {
        let params = database_connection_params(&self.database_params, manager);
        pymysql_connect(&params, &self.dbname, autocommit)
    }

    fn split_statements(&self, sql: &str) -> Vec<String> {
        sql.split(";\n")
            .map(|chunk| chunk.trim().trim_end_matches(';').trim().to_string())
            .filter(|statement| !statement.is_empty())
            .collect()
    }
}

impl BaseAdapter for MysqlAdapter {
    fn type_name(&self) -> &'static str {
        "MysqlAdapter"
    }

    fn writer(&self) -> &dyn BaseWriter {
        &self.writer
    }

    fn reader(&mut self) -> &mut dyn BaseReader {
        let params = database_connection_params(&self.database_params, false);
        self.reader.get_or_insert_with(|| MysqlReader::new(params))
    }

    fn foreign_key_index(
        &mut self,
        schema_name: &str,
        table_name: &str,
        constraint_name: &str,
    ) -> Result<Option<String>> {
        let literal =
            |value: &str| format!("'{}'", value.replace('\\', "\\\\").replace('\'', "''"));
        if self.database_connection.is_none() {
            self.database_connection = Some(self.connect(false, false)?);
        }
        let connection = self.database_connection.as_mut().expect("connected");
        let rows = mysql_fetchall(
            connection,
            &format!(
                "SELECT count(*) FROM information_schema.STATISTICS WHERE TABLE_SCHEMA = {} AND TABLE_NAME = {} AND INDEX_NAME = {}",
                literal(schema_name),
                literal(table_name),
                literal(constraint_name)
            ),
            &[],
        )?;
        connection.query_drop("COMMIT").map_err(mysql_error)?;
        Ok(crate::python::python_bool(&rows[0][0]).then(|| constraint_name.to_string()))
    }

    fn execute(&mut self, sql: &str, auto_commit: bool, manager: bool) -> Result<()> {
        let autocommit = auto_commit || manager;
        let mut connection = self.connect(manager, autocommit)?;
        for statement in self.split_statements(sql) {
            connection.query_drop(&statement).map_err(mysql_error)?;
        }
        if !autocommit {
            connection.query_drop("COMMIT").map_err(mysql_error)?;
        }
        Ok(())
    }
}

pub struct MysqlDatabase {
    connection_params: Map<String, Value>,
    application_schemas: Vec<String>,
    read_only_schemas: Vec<String>,
    tenant_schemas: Vec<String>,
    adapter: MysqlAdapter,
    connection: Option<Conn>,
}

impl MysqlDatabase {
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
        let adapter = MysqlAdapter {
            database_params: connection_params.clone(),
            dbname: python_str(dbname),
            database_connection: None,
            writer: MysqlWriter,
            reader: None,
        };
        Ok(MysqlDatabase {
            connection_params,
            application_schemas: application_schemas.unwrap_or_default(),
            read_only_schemas: read_only_schemas.unwrap_or_default(),
            tenant_schemas: tenant_schemas.unwrap_or_default(),
            adapter,
            connection: None,
        })
    }

    pub fn startup(&mut self) -> Result<()> {
        if self.connection.is_none() {
            self.connection = Some(self.adapter.connect(false, false)?);
        }
        Ok(())
    }
}

impl Database for MysqlDatabase {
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
        mysql_fetchall(
            self.connection.as_mut().expect("startup connected"),
            sql,
            &[],
        )
    }

    fn read_plan_rows(&mut self, sql: &str) -> Result<Vec<Vec<Value>>> {
        // DDL and seed inserts run on a separate connection. A long-lived
        // REPEATABLE READ snapshot would miss the committed repair.
        let mut reader = self.adapter.connect(false, true)?;
        mysql_fetchall(&mut reader, sql, &[])
    }

    fn commit(&mut self) -> Result<()> {
        if let Some(connection) = self.connection.as_mut() {
            connection.query_drop("COMMIT").map_err(mysql_error)?;
        }
        Ok(())
    }

    fn close_connection(&mut self) {
        self.connection = None;
        self.adapter.database_connection = None;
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
