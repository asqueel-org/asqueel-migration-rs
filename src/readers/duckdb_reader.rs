//! Python `readers.duckdb_reader`: DuckDB introspection reader.

use crate::exceptions::{Error, Result};
use crate::readers::base_reader::{BaseReader, BaseReaderFields, TableMap};
use crate::sql::quote_identifier;
use crate::writers::duckdb_writer::serial_default;
use duckdb::types::Value as DuckValue;
use duckdb::Connection;
use fancy_regex::Regex;
use serde_json::{json, Map, Value};
use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

const DUCKDB_TYPES_DICT: &[(&str, &str)] = &[
    ("BIGINT", "L"),
    ("BLOB", "O"),
    ("BOOLEAN", "B"),
    ("DATE", "D"),
    ("DOUBLE", "R"),
    ("FLOAT", "R"),
    ("INTEGER", "I"),
    ("JSON", "jsonb"),
    ("SMALLINT", "I"),
    ("TIME", "H"),
    ("TIME WITH TIME ZONE", "HZ"),
    ("TIMESTAMP", "DH"),
    ("TIMESTAMP WITH TIME ZONE", "DHZ"),
    ("TINYINT", "I"),
    ("VARCHAR", "T"),
];

const COLUMNS_SQL: &str = "
    SELECT s.schema_name, t.table_name, c.column_name, c.data_type, c.is_nullable,
           c.column_default, c.comment, t.comment
    FROM duckdb_schemas() s
    LEFT JOIN duckdb_tables() t
      ON t.database_name = s.database_name AND t.schema_name = s.schema_name AND NOT t.temporary
    LEFT JOIN duckdb_columns() c
      ON c.database_name = t.database_name AND c.schema_name = t.schema_name AND c.table_name = t.table_name
    WHERE s.database_name = current_database() AND s.schema_name IN ({placeholders})
    ORDER BY s.schema_name, t.table_name, c.column_index
";

const CONSTRAINTS_SQL: &str = "
    SELECT schema_name, table_name, constraint_type, constraint_name,
           constraint_column_names, referenced_table, referenced_column_names
    FROM duckdb_constraints()
    WHERE database_name = current_database() AND schema_name IN ({placeholders})
      AND constraint_type IN ('PRIMARY KEY', 'UNIQUE', 'FOREIGN KEY')
    ORDER BY schema_name, table_name, constraint_index
";

const INDEXES_SQL: &str = "
    SELECT schema_name, table_name, index_name, is_unique, sql
    FROM duckdb_indexes()
    WHERE database_name = current_database() AND schema_name IN ({placeholders})
    ORDER BY schema_name, table_name, index_name
";

const DECIMAL_RE: &str = r"^DECIMAL\((\d+),\s*(\d+)\)$";

/// The Python duckdb instance cache: one database instance per file in the
/// process. Python `duckdb.connect(path)` returns a new connection to the
/// cached instance; here `duckdb_connect` clones a connection of it. The
/// database, its adapter and its reader share one cache.
pub type InstanceCache = Rc<RefCell<Option<Connection>>>;

/// Python `duckdb.connect(dbname)`.
pub fn duckdb_connect(instance_cache: &InstanceCache, dbname: &str) -> duckdb::Result<Connection> {
    let mut instance = instance_cache.borrow_mut();
    if instance.is_none() {
        *instance = Some(Connection::open(dbname)?);
    }
    instance.as_ref().expect("an open instance").try_clone()
}

/// One DuckDB value, as the Python object the duckdb module returns.
fn python_value(value: DuckValue) -> Value {
    match value {
        DuckValue::Null => Value::Null,
        DuckValue::Boolean(flag) => Value::Bool(flag),
        DuckValue::TinyInt(number) => Value::from(number),
        DuckValue::SmallInt(number) => Value::from(number),
        DuckValue::Int(number) => Value::from(number),
        DuckValue::BigInt(number) => Value::from(number),
        DuckValue::HugeInt(number) => Value::from(number as f64),
        DuckValue::UTinyInt(number) => Value::from(number),
        DuckValue::USmallInt(number) => Value::from(number),
        DuckValue::UInt(number) => Value::from(number),
        DuckValue::UBigInt(number) => Value::from(number),
        DuckValue::Float(number) => Value::from(number as f64),
        DuckValue::Double(number) => Value::from(number),
        DuckValue::Text(text) | DuckValue::Enum(text) => Value::from(text),
        DuckValue::List(items) | DuckValue::Array(items) => {
            Value::Array(items.into_iter().map(python_value).collect())
        }
        other => Value::from(format!("{other:?}")),
    }
}

/// Python `connection.execute(sql, parameters).fetchall()`.
pub fn duckdb_fetchall(
    connection: &Connection,
    sql: &str,
    parameters: &[Value],
) -> Result<Vec<Vec<Value>>> {
    let parameters: Vec<DuckValue> = parameters
        .iter()
        .map(|value| match value {
            Value::Null => DuckValue::Null,
            Value::Bool(flag) => DuckValue::Boolean(*flag),
            Value::Number(number) => match number.as_i64() {
                Some(integer) => DuckValue::BigInt(integer),
                None => DuckValue::Double(number.as_f64().unwrap_or_default()),
            },
            Value::String(text) => DuckValue::Text(text.clone()),
            other => DuckValue::Text(other.to_string()),
        })
        .collect();
    let mut statement = connection.prepare(sql).map_err(duckdb_error)?;
    let mut rows = statement
        .query(duckdb::params_from_iter(parameters))
        .map_err(duckdb_error)?;
    let mut result = Vec::new();
    while let Some(row) = rows.next().map_err(duckdb_error)? {
        let width = row.as_ref().column_count();
        let mut values = Vec::with_capacity(width);
        for index in 0..width {
            values.push(python_value(
                row.get::<_, DuckValue>(index).map_err(duckdb_error)?,
            ));
        }
        result.push(values);
    }
    Ok(result)
}

/// Python duckdb error (see `driver_error::duckdb_driver_error`).
pub fn duckdb_error(error: duckdb::Error) -> Error {
    crate::driver_error::duckdb_driver_error(error.to_string())
}

pub struct DuckdbReader {
    fields: BaseReaderFields,
    pub connection_params: Map<String, Value>,
    instance_cache: InstanceCache,
    conn: Option<Connection>,
}

impl DuckdbReader {
    pub fn new(connection_params: Map<String, Value>, instance_cache: InstanceCache) -> Self {
        DuckdbReader {
            fields: BaseReaderFields::default(),
            connection_params,
            instance_cache,
            conn: None,
        }
    }

    pub fn dbname(&self) -> String {
        self.connection_params["dbname"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    }

    fn connection(&self) -> Result<&Connection> {
        self.conn
            .as_ref()
            .ok_or_else(|| Error::SqlMigrationError("the reader is not connected".to_string()))
    }

    fn fetch(&self, sql: &str, schemas: &[String]) -> Result<Vec<Vec<Value>>> {
        let placeholders = vec!["?"; schemas.len()].join(", ");
        let parameters: Vec<Value> = schemas
            .iter()
            .map(|schema| Value::from(schema.clone()))
            .collect();
        duckdb_fetchall(
            self.connection()?,
            &sql.replace("{placeholders}", &placeholders),
            &parameters,
        )
    }

    fn reverse_type(data_type: &str) -> (String, Option<String>) {
        let pattern = Regex::new(DECIMAL_RE).expect("valid pattern");
        if let Ok(Some(found)) = pattern.captures(data_type) {
            return (
                "N".to_string(),
                Some(format!("{},{}", &found[1], &found[2])),
            );
        }
        let dtype = DUCKDB_TYPES_DICT
            .iter()
            .find(|(name, _)| *name == data_type)
            .map(|(_, code)| *code)
            .unwrap_or("T");
        (dtype.to_string(), None)
    }

    fn index_columns(index_sql: &str) -> Map<String, Value> {
        let on = index_sql.to_uppercase().find(" ON ").unwrap_or(0);
        let opening = index_sql[on..]
            .find('(')
            .map(|position| position + on)
            .unwrap_or(0);
        let closing = index_sql.rfind(')').unwrap_or(index_sql.len());
        let body = &index_sql[opening + 1..closing];
        let mut columns = Map::new();
        for part in body.split(',') {
            let mut part = part.to_string();
            let trimmed = part.trim().to_string();
            let words: Vec<&str> = match trimmed.rsplit_once(char::is_whitespace) {
                Some((head, tail)) => vec![head.trim_end(), tail],
                None => vec![trimmed.as_str()],
            };
            let mut order = Value::Null;
            if words.len() == 2 && ["ASC", "DESC"].contains(&words[1].to_uppercase().as_str()) {
                order = if words[1].to_uppercase() == "DESC" {
                    Value::from("DESC")
                } else {
                    Value::Null
                };
                part = words[0].to_string();
            }
            let mut name = part.trim().to_string();
            if name.starts_with('"') && name.ends_with('"') && name.len() >= 2 {
                name = name[1..name.len() - 1].replace("\"\"", "\"");
            }
            columns.insert(name, order);
        }
        columns
    }
}

impl BaseReader for DuckdbReader {
    fn fields(&mut self) -> &mut BaseReaderFields {
        &mut self.fields
    }

    fn connect(&mut self) -> Result<()> {
        let dbname = self.dbname();
        if !Path::new(&dbname).exists() {
            return Err(Error::NonExistingDbException(dbname));
        }
        match duckdb_connect(&self.instance_cache, &dbname) {
            Ok(connection) => {
                self.conn = Some(connection);
                Ok(())
            }
            Err(error) => Err(Error::SqlConnectionException {
                dbname,
                original_error: error.to_string(),
            }),
        }
    }

    fn close(&mut self) {
        self.conn = None;
    }

    fn fetch_base_structure(&mut self, schemas: &[String]) -> Result<Vec<Map<String, Value>>> {
        let mut columns = Vec::new();
        for row in self.fetch(COLUMNS_SQL, schemas)? {
            let [schema_name, table_name, column_name, data_type, is_nullable, column_default, comment, table_comment] =
                <[Value; 8]>::try_from(row)
                    .map_err(|_| Error::SqlMigrationError("row size".to_string()))?;
            let nullable = crate::python::python_bool(&is_nullable) || column_name.is_null();
            let mut col = json!({
                "_pg_schema_name": schema_name,
                "_pg_table_name": table_name,
                "name": column_name,
                "_pg_is_nullable": if nullable { "YES" } else { "NO" },
            })
            .as_object()
            .cloned()
            .unwrap_or_default();
            if let Some(column_name) = column_name.as_str() {
                let (mut dtype, size) = Self::reverse_type(data_type.as_str().unwrap_or_default());
                let mut column_default = column_default;
                let (schema_name, table_name) = (text(&schema_name), text(&table_name));
                if dtype == "L"
                    && column_default.as_str()
                        == Some(serial_default(&schema_name, &table_name, column_name).as_str())
                {
                    dtype = "serial".to_string();
                    column_default = Value::Null;
                }
                col.insert("dtype".to_string(), Value::from(dtype));
                col.insert("sqldefault".to_string(), column_default);
                col.insert("comment".to_string(), comment);
                col.insert("_pg_table_comment".to_string(), table_comment);
                if let Some(size) = size {
                    col.insert("size".to_string(), Value::from(size));
                }
            }
            columns.push(col);
        }
        Ok(columns)
    }

    fn fetch_constraints(&mut self, schemas: &[String]) -> Result<TableMap> {
        let mut constraints = TableMap::new();
        for row in self.fetch(CONSTRAINTS_SQL, schemas)? {
            let [schema_name, table_name, constraint_type, constraint_name, columns, referenced_table, referenced_columns] =
                <[Value; 7]>::try_from(row)
                    .map_err(|_| Error::SqlMigrationError("row size".to_string()))?;
            let table_constraints = constraints
                .entry((text(&schema_name), text(&table_name)))
                .or_default();
            let name = text(&constraint_name);
            match constraint_type.as_str() {
                Some("PRIMARY KEY") => {
                    table_constraints.insert(
                        "PRIMARY KEY".to_string(),
                        json!({"constraint_name": constraint_name, "constraint_type": "PRIMARY KEY", "columns": columns}),
                    );
                }
                Some("UNIQUE") => {
                    let uniques = table_constraints
                        .entry("UNIQUE".to_string())
                        .or_insert_with(|| Value::Object(Map::new()));
                    uniques[&name] = json!({"constraint_name": constraint_name, "constraint_type": "UNIQUE", "columns": columns});
                }
                _ => {
                    let foreign_keys = table_constraints
                        .entry("FOREIGN KEY".to_string())
                        .or_insert_with(|| Value::Object(Map::new()));
                    foreign_keys[&name] = json!({
                        "constraint_name": constraint_name,
                        "constraint_type": "FOREIGN KEY",
                        "columns": columns,
                        "related_schema": schema_name,
                        "related_table": referenced_table,
                        "related_columns": referenced_columns,
                        "on_update": "NO ACTION",
                        "on_delete": "NO ACTION",
                        "deferrable": false,
                        "initially_deferred": false,
                    });
                }
            }
        }
        Ok(constraints)
    }

    fn fetch_indexes(&mut self, schemas: &[String]) -> Result<TableMap> {
        let mut indexes = TableMap::new();
        for row in self.fetch(INDEXES_SQL, schemas)? {
            let [schema_name, table_name, index_name, is_unique, sql] = <[Value; 5]>::try_from(row)
                .map_err(|_| Error::SqlMigrationError("row size".to_string()))?;
            indexes
                .entry((text(&schema_name), text(&table_name)))
                .or_default()
                .insert(
                    text(&index_name),
                    json!({
                        "unique": crate::python::python_bool(&is_unique),
                        "columns": Self::index_columns(&text(&sql)),
                        "constraint_type": null,
                        "where": null,
                    }),
                );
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
            "SELECT count(*) = 0 FROM {}.{} WHERE {} IS NOT NULL",
            quote_identifier(schema_name),
            quote_identifier(table_name),
            quote_identifier(column_name)
        );
        self.connect()?;
        let rows = duckdb_fetchall(self.connection()?, &sql, &[]);
        self.close();
        Ok(crate::python::python_bool(&rows?[0][0]))
    }
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}
