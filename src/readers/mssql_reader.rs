//! Python `readers.mssql_reader`: SQL Server reader.
//!
//! The SQL text is the Python text. pymssql writes the values of the `%s`
//! placeholders into the SQL; here `schema_query` writes `@P1, @P2` and binds
//! the values.

use crate::exceptions::{Error, Result};
use crate::python::{python_bool, python_eq, python_str};
use crate::readers::base_reader::{BaseReader, BaseReaderFields, TableMap};
use crate::sql::quote_identifier;
use serde_json::{json, Map, Value};
use tiberius::{AuthMethod, Client, ColumnData, Config};
use tokio::net::TcpStream;
use tokio::runtime::Runtime;
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt};

const FK_ACTION_MAP: &[(&str, &str)] = &[
    ("NO_ACTION", "NO ACTION"),
    ("CASCADE", "CASCADE"),
    ("SET_NULL", "SET NULL"),
    ("SET_DEFAULT", "SET DEFAULT"),
];

const SCHEMA_INFO_SQL: &str = r#"
    SELECT
        s.name AS schema_name,
        t.name AS table_name,
        c.name AS column_name,
        ty.name AS data_type,
        c.max_length AS max_length,
        c.precision AS numeric_precision,
        c.scale AS numeric_scale,
        c.is_nullable AS is_nullable,
        c.is_identity AS is_identity,
        dc.definition AS default_definition,
        c.column_id AS column_id
    FROM sys.schemas s
    LEFT JOIN sys.tables t ON t.schema_id = s.schema_id
    LEFT JOIN sys.columns c ON c.object_id = t.object_id
    LEFT JOIN sys.types ty ON ty.user_type_id = c.user_type_id
    LEFT JOIN sys.default_constraints dc
        ON dc.parent_object_id = c.object_id
        AND dc.parent_column_id = c.column_id
    WHERE s.name IN ({placeholders})
    ORDER BY s.name, t.name, c.column_id;
"#;

const PRIMARY_KEY_SQL: &str = r#"
    SELECT
        s.name AS schema_name,
        t.name AS table_name,
        kc.name AS constraint_name,
        col.name AS column_name,
        ic.key_ordinal AS ordinal_position
    FROM sys.key_constraints kc
    JOIN sys.tables t ON t.object_id = kc.parent_object_id
    JOIN sys.schemas s ON s.schema_id = t.schema_id
    JOIN sys.index_columns ic
        ON ic.object_id = kc.parent_object_id AND ic.index_id = kc.unique_index_id
    JOIN sys.columns col
        ON col.object_id = ic.object_id AND col.column_id = ic.column_id
    WHERE kc.type = 'PK' AND s.name IN ({placeholders})
    ORDER BY kc.name, ic.key_ordinal;
"#;

const UNIQUE_CONSTRAINT_SQL: &str = r#"
    SELECT
        s.name AS schema_name,
        t.name AS table_name,
        kc.name AS constraint_name,
        col.name AS column_name,
        ic.key_ordinal AS ordinal_position
    FROM sys.key_constraints kc
    JOIN sys.tables t ON t.object_id = kc.parent_object_id
    JOIN sys.schemas s ON s.schema_id = t.schema_id
    JOIN sys.index_columns ic
        ON ic.object_id = kc.parent_object_id AND ic.index_id = kc.unique_index_id
    JOIN sys.columns col
        ON col.object_id = ic.object_id AND col.column_id = ic.column_id
    WHERE kc.type = 'UQ' AND s.name IN ({placeholders})
    ORDER BY kc.name, ic.key_ordinal;
"#;

const FOREIGN_KEY_SQL: &str = r#"
    SELECT
        s.name AS schema_name,
        t.name AS table_name,
        fk.name AS constraint_name,
        col.name AS column_name,
        fkc.constraint_column_id AS ord,
        fk.update_referential_action_desc AS on_update,
        fk.delete_referential_action_desc AS on_delete,
        rs.name AS related_schema,
        rt.name AS related_table,
        rcol.name AS related_column
    FROM sys.foreign_keys fk
    JOIN sys.tables t ON t.object_id = fk.parent_object_id
    JOIN sys.schemas s ON s.schema_id = t.schema_id
    JOIN sys.foreign_key_columns fkc ON fkc.constraint_object_id = fk.object_id
    JOIN sys.columns col
        ON col.object_id = fkc.parent_object_id
        AND col.column_id = fkc.parent_column_id
    JOIN sys.tables rt ON rt.object_id = fk.referenced_object_id
    JOIN sys.schemas rs ON rs.schema_id = rt.schema_id
    JOIN sys.columns rcol
        ON rcol.object_id = fkc.referenced_object_id
        AND rcol.column_id = fkc.referenced_column_id
    WHERE s.name IN ({placeholders})
    ORDER BY fk.name, fkc.constraint_column_id;
"#;

const CHECK_CONSTRAINT_SQL: &str = r#"
    SELECT
        s.name AS schema_name,
        t.name AS table_name,
        cc.name AS constraint_name,
        cc.definition AS check_clause
    FROM sys.check_constraints cc
    JOIN sys.tables t ON t.object_id = cc.parent_object_id
    JOIN sys.schemas s ON s.schema_id = t.schema_id
    WHERE s.name IN ({placeholders})
    ORDER BY cc.name;
"#;

const INDEXES_SQL: &str = r#"
    SELECT
        s.name AS schema_name,
        t.name AS table_name,
        i.name AS index_name,
        col.name AS column_name,
        i.is_unique AS is_unique,
        ic.is_descending_key AS is_descending,
        ic.key_ordinal AS ordinal_position,
        i.has_filter AS has_filter,
        i.filter_definition AS filter_definition,
        i.is_primary_key AS is_primary_key,
        i.is_unique_constraint AS is_unique_constraint
    FROM sys.indexes i
    JOIN sys.tables t ON t.object_id = i.object_id
    JOIN sys.schemas s ON s.schema_id = t.schema_id
    JOIN sys.index_columns ic
        ON ic.object_id = i.object_id AND ic.index_id = i.index_id
    JOIN sys.columns col
        ON col.object_id = ic.object_id AND col.column_id = ic.column_id
    WHERE i.type > 0 AND i.name IS NOT NULL AND ic.is_included_column = 0
        AND s.name IN ({placeholders})
    ORDER BY s.name, t.name, i.name, ic.key_ordinal;
"#;

/// One SQL Server value, as the Python object pymssql returns.
fn python_value(data: ColumnData<'_>) -> Value {
    match data {
        ColumnData::U8(value) => value.map(Value::from).unwrap_or(Value::Null),
        ColumnData::I16(value) => value.map(Value::from).unwrap_or(Value::Null),
        ColumnData::I32(value) => value.map(Value::from).unwrap_or(Value::Null),
        ColumnData::I64(value) => value.map(Value::from).unwrap_or(Value::Null),
        ColumnData::F32(value) => value
            .map(|number| Value::from(number as f64))
            .unwrap_or(Value::Null),
        ColumnData::F64(value) => value.map(Value::from).unwrap_or(Value::Null),
        ColumnData::Bit(value) => value.map(Value::Bool).unwrap_or(Value::Null),
        ColumnData::String(value) => value
            .map(|text| Value::from(text.into_owned()))
            .unwrap_or(Value::Null),
        ColumnData::Numeric(value) => value
            .map(|number| Value::from(number.to_string()))
            .unwrap_or(Value::Null),
        ColumnData::Binary(value) => value
            .map(|bytes| Value::from(bytes.into_owned()))
            .unwrap_or(Value::Null),
        other => Value::from(format!("{other:?}")),
    }
}

/// Python pymssql error (see `driver_error::mssql_server_error`).
pub fn tiberius_error(error: tiberius::error::Error) -> Error {
    match error {
        tiberius::error::Error::Server(token) => crate::driver_error::mssql_server_error(
            token.code(),
            token.class(),
            token.state(),
            token.line(),
            token.message(),
        ),
        // pymssql raises OperationalError when the connection fails.
        other => {
            crate::driver_error::DriverError::new("pymssql", "OperationalError", other.to_string())
                .into()
        }
    }
}

/// A Python pymssql connection: a tiberius client driven by a
/// current-thread tokio runtime. pymssql opens a transaction with
/// `BEGIN TRAN` when `autocommit` is false, and opens the next one after
/// each `commit` and `rollback`.
pub struct PymssqlConnection {
    runtime: Runtime,
    client: Client<Compat<TcpStream>>,
    autocommit: bool,
}

impl PymssqlConnection {
    /// Python `pymssql.connect(autocommit=autocommit, **params)`; the error
    /// is the text of the driver error.
    pub fn connect(
        params: &Map<String, Value>,
        autocommit: bool,
    ) -> std::result::Result<Self, String> {
        let text = |key: &str| {
            params
                .get(key)
                .filter(|value| !value.is_null())
                .map(python_str)
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| error.to_string())?;
        let mut config = Config::new();
        config.host(text("server").unwrap_or_else(|| "localhost".to_string()));
        config.port(
            text("port")
                .and_then(|port| port.parse().ok())
                .unwrap_or(1433),
        );
        config.authentication(AuthMethod::sql_server(
            text("user").unwrap_or_default(),
            text("password").unwrap_or_default(),
        ));
        if let Some(database) = text("database") {
            config.database(database);
        }
        // pymssql (FreeTDS) does not require TLS; the client here does not ask for it.
        config.encryption(tiberius::EncryptionLevel::NotSupported);
        let client = runtime.block_on(async {
            let tcp = TcpStream::connect(config.get_addr())
                .await
                .map_err(|error| error.to_string())?;
            tcp.set_nodelay(true).map_err(|error| error.to_string())?;
            Client::connect(config, tcp.compat_write())
                .await
                .map_err(|error| error.to_string())
        })?;
        let mut connection = PymssqlConnection {
            runtime,
            client,
            autocommit,
        };
        if !autocommit {
            connection
                .execute("BEGIN TRAN")
                .map_err(|error| error.to_string())?;
        }
        Ok(connection)
    }

    /// Python `cursor.execute(sql)` without parameters: one SQL batch.
    pub fn execute(&mut self, sql: &str) -> Result<()> {
        let client = &mut self.client;
        self.runtime
            .block_on(async {
                client
                    .simple_query(sql)
                    .await?
                    .into_results()
                    .await
                    .map(|_| ())
            })
            .map_err(tiberius_error)
    }

    /// Python `cursor.execute(sql, params)` followed by `cursor.fetchall()`.
    pub fn fetchall(&mut self, sql: &str, params: &[String]) -> Result<Vec<Vec<Value>>> {
        let client = &mut self.client;
        let rows = self
            .runtime
            .block_on(async {
                if params.is_empty() {
                    client.simple_query(sql).await?.into_first_result().await
                } else {
                    let values: Vec<&dyn tiberius::ToSql> = params
                        .iter()
                        .map(|value| value as &dyn tiberius::ToSql)
                        .collect();
                    client.query(sql, &values).await?.into_first_result().await
                }
            })
            .map_err(tiberius_error)?;
        Ok(rows
            .into_iter()
            .map(|row| row.into_iter().map(python_value).collect())
            .collect())
    }

    /// Python `connection.commit()`.
    pub fn commit(&mut self) -> Result<()> {
        if !self.autocommit {
            self.execute("COMMIT TRAN")?;
            self.execute("BEGIN TRAN")?;
        }
        Ok(())
    }

    /// Python `connection.rollback()`.
    pub fn rollback(&mut self) -> Result<()> {
        if !self.autocommit {
            self.execute("IF @@TRANCOUNT > 0 ROLLBACK TRAN")?;
            self.execute("BEGIN TRAN")?;
        }
        Ok(())
    }
}

pub struct MssqlReader {
    fields: BaseReaderFields,
    pub connection_params: Map<String, Value>,
    conn: Option<PymssqlConnection>,
}

impl MssqlReader {
    pub fn new(connection_params: Map<String, Value>) -> Self {
        MssqlReader {
            fields: BaseReaderFields::default(),
            connection_params,
            conn: None,
        }
    }

    pub fn dbname(&self) -> String {
        self.connection_params
            .get("dbname")
            .map(python_str)
            .unwrap_or_default()
    }

    fn pymssql_kwargs(&self) -> Map<String, Value> {
        let mut params = self.connection_params.clone();
        params.shift_remove("dbname");
        params.insert("database".to_string(), Value::from("master"));
        params
    }

    fn fetch(&mut self, sql: &str, params: &[String]) -> Result<Vec<Vec<Value>>> {
        self.conn
            .as_mut()
            .ok_or_else(|| Error::SqlMigrationError("the reader is not connected".to_string()))?
            .fetchall(sql, params)
    }

    fn schema_query(&mut self, template: &str, schemas: &[String]) -> Result<Vec<Vec<Value>>> {
        let placeholders = (1..=schemas.len())
            .map(|position| format!("@P{position}"))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = template.replace("{placeholders}", &placeholders);
        self.fetch(&sql, schemas)
    }

    fn strip_default(&self, definition: &Value) -> Value {
        let Some(definition) = definition.as_str() else {
            return Value::Null;
        };
        let mut value = definition.trim().to_string();
        while value.starts_with('(') && value.ends_with(')') {
            let mut depth = 0;
            let mut balanced = true;
            let last = value.chars().count() - 1;
            for (i, ch) in value.chars().enumerate() {
                if ch == '(' {
                    depth += 1;
                } else if ch == ')' {
                    depth -= 1;
                    if depth == 0 && i != last {
                        balanced = false;
                        break;
                    }
                }
            }
            if !balanced {
                break;
            }
            value = value[1..value.len() - 1].trim().to_string();
        }
        Value::from(value)
    }

    fn map_dtype(&self, col: &mut Map<String, Value>) -> String {
        let data_type = col.shift_remove("_mssql_data_type").unwrap_or(Value::Null);
        let data_type = data_type.as_str().unwrap_or_default();
        let max_length = col
            .shift_remove("_mssql_max_length")
            .and_then(|value| value.as_i64());
        let precision = col
            .shift_remove("_mssql_numeric_precision")
            .unwrap_or(Value::Null);
        let scale = col
            .shift_remove("_mssql_numeric_scale")
            .unwrap_or(Value::Null);
        let is_identity = col
            .shift_remove("_mssql_is_identity")
            .unwrap_or(Value::from(0));
        // Python `//`: floor division.
        let half = |length: i64| length.div_euclid(2);
        let length = max_length.unwrap_or_default();
        match data_type {
            "nvarchar" => {
                if length == -1 {
                    return "T".to_string();
                }
                col.insert(
                    "size".to_string(),
                    Value::from(format!("0:{}", half(length))),
                );
                "A".to_string()
            }
            "varchar" => {
                if length == -1 {
                    return "T".to_string();
                }
                col.insert("size".to_string(), Value::from(format!("0:{length}")));
                "A".to_string()
            }
            "nchar" => {
                col.insert("size".to_string(), Value::from(half(length).to_string()));
                "C".to_string()
            }
            "char" => {
                col.insert("size".to_string(), Value::from(length.to_string()));
                "C".to_string()
            }
            "int" => if python_bool(&is_identity) {
                "serial"
            } else {
                "I"
            }
            .to_string(),
            "smallint" | "tinyint" => "I".to_string(),
            "bigint" => "L".to_string(),
            "float" | "real" => "R".to_string(),
            "numeric" | "decimal" => {
                if !precision.is_null() && !scale.is_null() {
                    col.insert(
                        "size".to_string(),
                        Value::from(format!("{precision},{scale}")),
                    );
                } else if !precision.is_null() {
                    col.insert("size".to_string(), Value::from(format!("{precision}")));
                }
                "N".to_string()
            }
            "bit" => "B".to_string(),
            "date" => "D".to_string(),
            "time" => "H".to_string(),
            "datetime2" | "datetime" | "smalldatetime" => "DH".to_string(),
            "datetimeoffset" => "DHZ".to_string(),
            "varbinary" | "binary" | "image" => "O".to_string(),
            _ => "T".to_string(),
        }
    }
}

impl BaseReader for MssqlReader {
    fn fields(&mut self) -> &mut BaseReaderFields {
        &mut self.fields
    }

    fn connect(&mut self) -> Result<()> {
        let dbname = self.dbname();
        let connection =
            PymssqlConnection::connect(&self.pymssql_kwargs(), false).map_err(|error| {
                Error::SqlConnectionException {
                    dbname: dbname.clone(),
                    original_error: error,
                }
            })?;
        self.conn = Some(connection);
        let conn = self.conn.as_mut().expect("connected");
        let prepared = conn
            .execute("SET QUOTED_IDENTIFIER ON")
            .and_then(|()| conn.execute(&format!("USE {}", quote_identifier(&dbname))));
        if let Err(error) = prepared {
            self.close();
            let text = error.to_string();
            if text.to_lowercase().contains("does not exist") {
                return Err(Error::NonExistingDbException(dbname));
            }
            return Err(Error::SqlConnectionException {
                dbname,
                original_error: text,
            });
        }
        Ok(())
    }

    fn close(&mut self) {
        self.conn = None;
    }

    fn fetch_base_structure(&mut self, schemas: &[String]) -> Result<Vec<Map<String, Value>>> {
        let mut columns = Vec::new();
        for row in self.schema_query(SCHEMA_INFO_SQL, schemas)? {
            let [schema_name, table_name, column_name, data_type, max_length, numeric_precision, numeric_scale, is_nullable, is_identity, default_definition, _column_id] =
                <[Value; 11]>::try_from(row)
                    .map_err(|_| Error::SqlMigrationError("row size".to_string()))?;
            let mut col = json!({
                "_pg_schema_name": schema_name,
                "_pg_table_name": table_name,
                "name": column_name,
                "_mssql_data_type": data_type,
                "_mssql_max_length": max_length,
                "_mssql_numeric_precision": numeric_precision,
                "_mssql_numeric_scale": numeric_scale,
                "_mssql_is_identity": is_identity,
                "_pg_is_nullable": if python_eq(&is_nullable, &Value::from(0)) { "NO" } else { "YES" },
                "sqldefault": self.strip_default(&default_definition),
            })
            .as_object()
            .cloned()
            .unwrap_or_default();
            if column_name.is_null() {
                for key in [
                    "_mssql_data_type",
                    "_mssql_max_length",
                    "_mssql_numeric_precision",
                    "_mssql_numeric_scale",
                    "_mssql_is_identity",
                ] {
                    col.shift_remove(key);
                }
                col.insert("dtype".to_string(), Value::Null);
                columns.push(col);
                continue;
            }
            let dtype = self.map_dtype(&mut col);
            col.insert("dtype".to_string(), Value::from(dtype));
            columns.push(col);
        }
        Ok(columns)
    }

    fn fetch_constraints(&mut self, schemas: &[String]) -> Result<TableMap> {
        let mut constraints = TableMap::new();
        let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
        for row in self.schema_query(PRIMARY_KEY_SQL, schemas)? {
            let table = constraints
                .entry((text(&row[0]), text(&row[1])))
                .or_default();
            if !table.contains_key("PRIMARY KEY") {
                table.insert(
                    "PRIMARY KEY".to_string(),
                    json!({"constraint_name": row[2], "constraint_type": "PRIMARY KEY", "columns": []}),
                );
            }
            push(&mut table["PRIMARY KEY"]["columns"], row[3].clone());
        }
        for row in self.schema_query(UNIQUE_CONSTRAINT_SQL, schemas)? {
            let name = text(&row[2]);
            let table = constraints
                .entry((text(&row[0]), text(&row[1])))
                .or_default();
            let unique = table
                .entry("UNIQUE".to_string())
                .or_insert_with(|| Value::Object(Map::new()));
            if unique.get(&name).is_none() {
                unique[&name] =
                    json!({"constraint_name": name, "constraint_type": "UNIQUE", "columns": []});
            }
            push(&mut unique[&name]["columns"], row[3].clone());
        }
        let action = |value: &Value| {
            FK_ACTION_MAP
                .iter()
                .find(|(key, _)| Some(*key) == value.as_str())
                .map(|(_, action)| *action)
                .unwrap_or("NO ACTION")
        };
        for row in self.schema_query(FOREIGN_KEY_SQL, schemas)? {
            let [schema_name, table_name, constraint_name, column_name, _ord, on_update, on_delete, related_schema, related_table, related_column] =
                <[Value; 10]>::try_from(row)
                    .map_err(|_| Error::SqlMigrationError("row size".to_string()))?;
            let name = text(&constraint_name);
            let table = constraints
                .entry((text(&schema_name), text(&table_name)))
                .or_default();
            let foreign_keys = table
                .entry("FOREIGN KEY".to_string())
                .or_insert_with(|| Value::Object(Map::new()));
            if foreign_keys.get(&name).is_none() {
                foreign_keys[&name] = json!({
                    "constraint_name": name,
                    "constraint_type": "FOREIGN KEY",
                    "columns": [],
                    "on_update": action(&on_update),
                    "on_delete": action(&on_delete),
                    "related_schema": related_schema,
                    "related_table": related_table,
                    "deferrable": false,
                    "initially_deferred": false,
                    "related_columns": [],
                });
            }
            let fk = &mut foreign_keys[&name];
            push(&mut fk["columns"], column_name);
            push(&mut fk["related_columns"], related_column);
        }
        for row in self.schema_query(CHECK_CONSTRAINT_SQL, schemas)? {
            let name = text(&row[2]);
            let table = constraints
                .entry((text(&row[0]), text(&row[1])))
                .or_default();
            let checks = table
                .entry("CHECK".to_string())
                .or_insert_with(|| Value::Object(Map::new()));
            checks[&name] = json!({"constraint_name": name, "constraint_type": "CHECK", "check_clause": row[3]});
        }
        Ok(constraints)
    }

    fn fetch_indexes(&mut self, schemas: &[String]) -> Result<TableMap> {
        let mut indexes = TableMap::new();
        for row in self.schema_query(INDEXES_SQL, schemas)? {
            let [schema_name, table_name, index_name, column_name, is_unique, is_descending, _ordinal_position, has_filter, filter_definition, is_primary_key, is_unique_constraint] =
                <[Value; 11]>::try_from(row)
                    .map_err(|_| Error::SqlMigrationError("row size".to_string()))?;
            if python_bool(&is_primary_key) {
                continue;
            }
            let index_name = index_name.as_str().unwrap_or_default().to_string();
            let table = indexes
                .entry((
                    schema_name.as_str().unwrap_or_default().to_string(),
                    table_name.as_str().unwrap_or_default().to_string(),
                ))
                .or_default();
            if !table.contains_key(&index_name) {
                let constraint_type = if python_bool(&is_unique_constraint) {
                    Value::from("u")
                } else {
                    Value::Null
                };
                table.insert(
                    index_name.clone(),
                    json!({
                        "unique": python_bool(&is_unique),
                        "method": null,
                        "tablespace": null,
                        "where": if python_bool(&has_filter) { filter_definition } else { Value::Null },
                        "with_options": {},
                        "columns": {},
                        "constraint_type": constraint_type,
                    }),
                );
            }
            let sort_order = if python_bool(&is_descending) {
                Value::from("DESC")
            } else {
                Value::Null
            };
            table[&index_name]["columns"][column_name.as_str().unwrap_or_default()] = sort_order;
        }
        Ok(indexes)
    }

    fn fetch_extensions(&mut self) -> Result<Map<String, Value>> {
        Ok(Map::new())
    }

    fn fetch_event_triggers(&mut self) -> Result<Map<String, Value>> {
        Ok(Map::new())
    }

    fn is_empty_column(
        &mut self,
        schema_name: &str,
        table_name: &str,
        column_name: &str,
    ) -> Result<bool> {
        let sql = format!(
            "SELECT CASE WHEN COUNT(*) = 0 THEN 1 ELSE 0 END FROM {}.{} WHERE {} IS NOT NULL",
            quote_identifier(schema_name),
            quote_identifier(table_name),
            quote_identifier(column_name)
        );
        self.connect()?;
        let rows = self.fetch(&sql, &[]);
        self.close();
        let rows = rows?;
        Ok(rows.first().is_some_and(|row| python_bool(&row[0])))
    }
}

fn push(list: &mut Value, value: Value) {
    if let Value::Array(items) = list {
        items.push(value);
    }
}
