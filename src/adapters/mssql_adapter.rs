//! Python `adapters.mssql_adapter`: SQL Server adapter and database.
//!
//! SQL Server schemas live inside one database. The manager connection
//! uses the `master` database. Every connection sets `QUOTED_IDENTIFIER`.

use crate::database::{BaseAdapter, Database};
use crate::exceptions::{Error, Result};
use crate::python::python_str;
use crate::readers::mssql_reader::PymssqlConnection;
use crate::readers::{BaseReader, MssqlReader};
use crate::writers::{BaseWriter, MssqlWriter};
use serde_json::{Map, Value};

/// Python `MssqlDatabase.connection_params(manager)`, which the adapter
/// reads through `self.database`.
fn database_connection_params(
    connection_params: &Map<String, Value>,
    manager: bool,
) -> Map<String, Value> {
    let mut params = connection_params.clone();
    if manager {
        params.insert("dbname".to_string(), Value::from("master"));
    }
    params
}

pub struct MssqlAdapter {
    /// Python `self.database`: the values the adapter reads from it.
    database_params: Map<String, Value>,
    dbname: String,
    /// Python `self.database._connection`, which `conversion_refusal` reads
    /// through `self.database.execute`.
    database_connection: Option<PymssqlConnection>,
    pub writer: MssqlWriter,
    reader: Option<MssqlReader>,
}

impl MssqlAdapter {
    /// Python `connect(manager=False, autocommit=False)`.
    pub fn connect(&self, manager: bool, autocommit: bool) -> Result<PymssqlConnection> {
        let mut params = database_connection_params(&self.database_params, manager);
        if let Some(dbname) = params
            .shift_remove("dbname")
            .filter(|value| !value.is_null())
        {
            params.insert("database".to_string(), dbname);
        }
        let mut connection = PymssqlConnection::connect(&params, autocommit).map_err(|error| {
            if error.to_lowercase().contains("cannot open database") {
                Error::NonExistingDbException(self.dbname.clone())
            } else {
                Error::SqlConnectionException {
                    dbname: self.dbname.clone(),
                    original_error: error,
                }
            }
        })?;
        connection.execute("SET QUOTED_IDENTIFIER ON")?;
        Ok(connection)
    }

    pub fn split_statements(&self, sql: &str) -> Vec<String> {
        sql.split(";\n")
            .map(|chunk| chunk.trim().trim_end_matches(';').trim().to_string())
            .filter(|statement| !statement.is_empty())
            .collect()
    }
}

impl BaseAdapter for MssqlAdapter {
    fn type_name(&self) -> &'static str {
        "MssqlAdapter"
    }

    fn writer(&self) -> &dyn BaseWriter {
        &self.writer
    }

    fn supports_atomic_ddl(&self) -> bool {
        true
    }

    fn reader(&mut self) -> &mut dyn BaseReader {
        let params = database_connection_params(&self.database_params, false);
        self.reader.get_or_insert_with(|| MssqlReader::new(params))
    }

    fn execute(&mut self, sql: &str, auto_commit: bool, manager: bool) -> Result<()> {
        let autocommit = auto_commit || manager;
        let mut connection = self.connect(manager, autocommit)?;
        let result = (|| -> Result<()> {
            for statement in self.split_statements(sql) {
                connection.execute(&statement)?;
            }
            if !autocommit {
                connection.commit()?;
            }
            Ok(())
        })();
        if result.is_err() && !autocommit {
            let _ = connection.rollback();
        }
        result
    }

    fn conversion_refusal(
        &mut self,
        schema_name: &str,
        table_name: &str,
        column_name: &str,
    ) -> Result<Option<String>> {
        let literal = |value: &str| format!("N'{}'", value.replace('\'', "''"));
        let target = format!(
            "c.object_id = OBJECT_ID({}) AND c.name = {}",
            literal(&format!("[{schema_name}].[{table_name}]")),
            literal(column_name)
        );
        let reasons = [
            (
                format!("SELECT count(*) FROM sys.index_columns ic JOIN sys.columns c ON c.object_id = ic.object_id AND c.column_id = ic.column_id WHERE {target}"),
                "an index, PRIMARY KEY or UNIQUE constraint uses the column",
            ),
            (
                format!("SELECT count(*) FROM sys.foreign_key_columns fk JOIN sys.columns c ON (c.object_id = fk.parent_object_id AND c.column_id = fk.parent_column_id) OR (c.object_id = fk.referenced_object_id AND c.column_id = fk.referenced_column_id) WHERE {target}"),
                "a foreign key uses the column",
            ),
            (
                format!("SELECT count(*) FROM sys.check_constraints cc JOIN sys.columns c ON c.object_id = cc.parent_object_id AND c.column_id = cc.parent_column_id WHERE {target}"),
                "a CHECK constraint uses the column",
            ),
        ];
        if self.database_connection.is_none() {
            self.database_connection = Some(self.connect(false, false)?);
        }
        let connection = self.database_connection.as_mut().expect("connected");
        let mut refusal = Ok(None);
        for (sql, reason) in &reasons {
            match connection.fetchall(sql, &[]) {
                Ok(rows) if crate::python::python_bool(&rows[0][0]) => {
                    refusal = Ok(Some(format!(
                        "SQL Server cannot change the column type: {reason}"
                    )));
                    break;
                }
                Ok(_) => {}
                Err(error) => {
                    refusal = Err(error);
                    break;
                }
            }
        }
        connection.commit()?;
        refusal
    }
}

pub struct MssqlDatabase {
    connection_params: Map<String, Value>,
    application_schemas: Vec<String>,
    read_only_schemas: Vec<String>,
    tenant_schemas: Vec<String>,
    adapter: MssqlAdapter,
    connection: Option<PymssqlConnection>,
}

impl MssqlDatabase {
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
        let adapter = MssqlAdapter {
            database_params: connection_params.clone(),
            dbname: python_str(dbname),
            database_connection: None,
            writer: MssqlWriter,
            reader: None,
        };
        Ok(MssqlDatabase {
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

impl Database for MssqlDatabase {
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
        self.connection
            .as_mut()
            .expect("startup connected")
            .fetchall(sql, &[])
    }

    fn commit(&mut self) -> Result<()> {
        if let Some(connection) = self.connection.as_mut() {
            connection.commit()?;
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
