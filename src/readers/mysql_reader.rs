//! Python `readers.mysql_reader`: MySQL reader.
//!
//! The SQL text is the Python text. pymysql expands the `%s` of a list
//! parameter to `('a', 'b')`; here `fetch` writes `(?, ?)` with one bound
//! value each.

use crate::exceptions::{Error, Result};
use crate::python::{python_bool, python_str};
use crate::readers::base_reader::{BaseReader, BaseReaderFields, TableMap};
use crate::sql::quote_identifier;
use mysql::prelude::Queryable;
use mysql::{Conn, OptsBuilder};
use serde_json::{json, Map, Value};

const MYSQL_TYPES_DICT: &[(&str, &str)] = &[
    ("bigint", "L"),
    ("binary", "O"),
    ("blob", "O"),
    ("char", "C"),
    ("date", "D"),
    ("datetime", "DH"),
    ("decimal", "N"),
    ("double", "R"),
    ("float", "R"),
    ("int", "I"),
    ("json", "jsonb"),
    ("longblob", "O"),
    ("longtext", "T"),
    ("mediumblob", "O"),
    ("mediumint", "I"),
    ("mediumtext", "T"),
    ("smallint", "I"),
    ("text", "T"),
    ("time", "H"),
    ("timestamp", "DHZ"),
    ("tinyblob", "O"),
    ("tinyint", "I"),
    ("tinytext", "T"),
    ("varbinary", "O"),
    ("varchar", "A"),
];

const SCHEMA_INFO_SQL: &str = r#"
    SELECT
        c.TABLE_SCHEMA AS schema_name,
        c.TABLE_NAME AS table_name,
        c.COLUMN_NAME AS column_name,
        c.DATA_TYPE AS data_type,
        c.CHARACTER_MAXIMUM_LENGTH AS char_max_length,
        c.NUMERIC_PRECISION AS numeric_precision,
        c.NUMERIC_SCALE AS numeric_scale,
        c.COLUMN_TYPE AS column_type,
        c.IS_NULLABLE AS is_nullable,
        c.COLUMN_DEFAULT AS column_default,
        c.EXTRA AS extra,
        c.ORDINAL_POSITION AS ordinal_position
    FROM information_schema.TABLES t
    JOIN information_schema.COLUMNS c
        ON t.TABLE_SCHEMA = c.TABLE_SCHEMA AND t.TABLE_NAME = c.TABLE_NAME
    WHERE t.TABLE_TYPE = 'BASE TABLE'
        AND t.TABLE_SCHEMA IN %s
    ORDER BY c.TABLE_SCHEMA, c.TABLE_NAME, c.ORDINAL_POSITION;
"#;

const PRIMARY_KEY_SQL: &str = r#"
    SELECT
        tc.CONSTRAINT_SCHEMA AS schema_name,
        tc.TABLE_NAME AS table_name,
        tc.CONSTRAINT_NAME AS constraint_name,
        kcu.COLUMN_NAME AS column_name,
        kcu.ORDINAL_POSITION AS ordinal_position
    FROM information_schema.TABLE_CONSTRAINTS tc
    JOIN information_schema.KEY_COLUMN_USAGE kcu
        ON tc.CONSTRAINT_NAME = kcu.CONSTRAINT_NAME
        AND tc.CONSTRAINT_SCHEMA = kcu.CONSTRAINT_SCHEMA
        AND tc.TABLE_NAME = kcu.TABLE_NAME
    WHERE tc.CONSTRAINT_TYPE = 'PRIMARY KEY'
        AND tc.CONSTRAINT_SCHEMA IN %s
    ORDER BY kcu.ORDINAL_POSITION;
"#;

const UNIQUE_CONSTRAINT_SQL: &str = r#"
    SELECT
        tc.CONSTRAINT_SCHEMA AS schema_name,
        tc.TABLE_NAME AS table_name,
        tc.CONSTRAINT_NAME AS constraint_name,
        kcu.COLUMN_NAME AS column_name,
        kcu.ORDINAL_POSITION AS ordinal_position
    FROM information_schema.TABLE_CONSTRAINTS tc
    JOIN information_schema.KEY_COLUMN_USAGE kcu
        ON tc.CONSTRAINT_NAME = kcu.CONSTRAINT_NAME
        AND tc.CONSTRAINT_SCHEMA = kcu.CONSTRAINT_SCHEMA
        AND tc.TABLE_NAME = kcu.TABLE_NAME
    WHERE tc.CONSTRAINT_TYPE = 'UNIQUE'
        AND tc.CONSTRAINT_SCHEMA IN %s
    ORDER BY tc.CONSTRAINT_NAME, kcu.ORDINAL_POSITION;
"#;

const FOREIGN_KEY_SQL: &str = r#"
    SELECT
        kcu.CONSTRAINT_SCHEMA AS schema_name,
        kcu.TABLE_NAME AS table_name,
        kcu.CONSTRAINT_NAME AS constraint_name,
        kcu.COLUMN_NAME AS column_name,
        kcu.ORDINAL_POSITION AS ordinal_position,
        rc.UPDATE_RULE AS on_update,
        rc.DELETE_RULE AS on_delete,
        kcu.REFERENCED_TABLE_SCHEMA AS related_schema,
        kcu.REFERENCED_TABLE_NAME AS related_table,
        kcu.REFERENCED_COLUMN_NAME AS related_column
    FROM information_schema.KEY_COLUMN_USAGE kcu
    JOIN information_schema.REFERENTIAL_CONSTRAINTS rc
        ON kcu.CONSTRAINT_NAME = rc.CONSTRAINT_NAME
        AND kcu.CONSTRAINT_SCHEMA = rc.CONSTRAINT_SCHEMA
    WHERE kcu.REFERENCED_TABLE_NAME IS NOT NULL
        AND kcu.CONSTRAINT_SCHEMA IN %s
    ORDER BY kcu.CONSTRAINT_NAME, kcu.ORDINAL_POSITION;
"#;

const CHECK_CONSTRAINT_SQL: &str = r#"
    SELECT
        tc.CONSTRAINT_SCHEMA AS schema_name,
        tc.TABLE_NAME AS table_name,
        cc.CONSTRAINT_NAME AS constraint_name,
        cc.CHECK_CLAUSE AS check_clause
    FROM information_schema.CHECK_CONSTRAINTS cc
    JOIN information_schema.TABLE_CONSTRAINTS tc
        ON cc.CONSTRAINT_NAME = tc.CONSTRAINT_NAME
        AND cc.CONSTRAINT_SCHEMA = tc.CONSTRAINT_SCHEMA
    WHERE tc.CONSTRAINT_TYPE = 'CHECK'
        AND tc.CONSTRAINT_SCHEMA IN %s
    ORDER BY cc.CONSTRAINT_NAME;
"#;

const INDEXES_SQL: &str = r#"
    SELECT
        s.TABLE_SCHEMA AS schema_name,
        s.TABLE_NAME AS table_name,
        s.INDEX_NAME AS index_name,
        s.COLUMN_NAME AS column_name,
        s.NON_UNIQUE AS non_unique,
        s.COLLATION AS collation,
        s.SEQ_IN_INDEX AS seq_in_index,
        tc.CONSTRAINT_TYPE AS constraint_type
    FROM information_schema.STATISTICS s
    LEFT JOIN information_schema.TABLE_CONSTRAINTS tc
        ON s.TABLE_SCHEMA = tc.CONSTRAINT_SCHEMA
        AND s.TABLE_NAME = tc.TABLE_NAME
        AND s.INDEX_NAME = tc.CONSTRAINT_NAME
    WHERE s.TABLE_SCHEMA IN %s
    ORDER BY s.TABLE_SCHEMA, s.TABLE_NAME, s.INDEX_NAME, s.SEQ_IN_INDEX;
"#;

/// Python `_pymysql_params`: the pymysql keywords, with `dbname` as `database`.
fn pymysql_params(params: &Map<String, Value>) -> Map<String, Value> {
    let mut params = params.clone();
    if let Some(dbname) = params
        .shift_remove("dbname")
        .filter(|value| !value.is_null())
    {
        params.insert("database".to_string(), dbname);
    }
    params
}

/// Python `pymysql.connect(**params, autocommit=autocommit)` with the error
/// taxonomy of the reader and the adapter, then the `ANSI_QUOTES` session.
pub fn pymysql_connect(
    params: &Map<String, Value>,
    dbname: &str,
    autocommit: bool,
) -> Result<Conn> {
    let params = pymysql_params(params);
    let text = |key: &str| {
        params
            .get(key)
            .filter(|value| !value.is_null())
            .map(python_str)
    };
    let port = text("port")
        .and_then(|port| port.parse::<u16>().ok())
        .unwrap_or(3306);
    let options = OptsBuilder::new()
        .ip_or_hostname(Some(
            text("host").unwrap_or_else(|| "localhost".to_string()),
        ))
        .tcp_port(port)
        .user(text("user"))
        .pass(text("password"))
        .db_name(text("database"))
        .prefer_socket(false);
    let mut connection = Conn::new(options).map_err(|error| match &error {
        mysql::Error::MySqlError(server) if server.code == 1049 => {
            Error::NonExistingDbException(dbname.to_string())
        }
        _ => Error::SqlConnectionException {
            dbname: dbname.to_string(),
            original_error: error.to_string(),
        },
    })?;
    if !autocommit {
        connection
            .query_drop("SET autocommit = 0")
            .map_err(mysql_error)?;
    }
    connection
        .query_drop("SET SESSION sql_mode = CONCAT(@@sql_mode, ',ANSI_QUOTES')")
        .map_err(mysql_error)?;
    Ok(connection)
}

/// Python `str()` of a pymysql error: the tuple `(code, message)` for an
/// error of the server.
pub fn mysql_error(error: mysql::Error) -> Error {
    match error {
        mysql::Error::MySqlError(server) => {
            crate::driver_error::mysql_server_error(server.code, &server.message, &server.state)
        }
        // pymysql raises OperationalError when the connection fails.
        other => {
            crate::driver_error::DriverError::new("pymysql", "OperationalError", other.to_string())
                .into()
        }
    }
}

/// One MySQL value, as the Python object pymysql returns.
fn python_value(value: mysql::Value) -> Value {
    match value {
        mysql::Value::NULL => Value::Null,
        mysql::Value::Bytes(bytes) => Value::from(String::from_utf8_lossy(&bytes).into_owned()),
        mysql::Value::Int(number) => Value::from(number),
        mysql::Value::UInt(number) => Value::from(number),
        mysql::Value::Float(number) => Value::from(number as f64),
        mysql::Value::Double(number) => Value::from(number),
        other => Value::from(other.as_sql(true).trim_matches('\'').to_string()),
    }
}

/// Python `cursor.execute(sql, params)` followed by `cursor.fetchall()`.
pub fn mysql_fetchall(
    connection: &mut Conn,
    sql: &str,
    params: &[Value],
) -> Result<Vec<Vec<Value>>> {
    let params: Vec<mysql::Value> = params
        .iter()
        .map(|value| match value {
            Value::Null => mysql::Value::NULL,
            Value::Number(number) => match number.as_i64() {
                Some(integer) => mysql::Value::Int(integer),
                None => mysql::Value::Double(number.as_f64().unwrap_or_default()),
            },
            other => mysql::Value::Bytes(python_str(other).into_bytes()),
        })
        .collect();
    let params = if params.is_empty() {
        mysql::Params::Empty
    } else {
        mysql::Params::Positional(params)
    };
    let rows: Vec<mysql::Row> = connection.exec(sql, params).map_err(mysql_error)?;
    Ok(rows
        .into_iter()
        .map(|row| row.unwrap().into_iter().map(python_value).collect())
        .collect())
}

pub struct MysqlReader {
    fields: BaseReaderFields,
    pub connection_params: Map<String, Value>,
    conn: Option<Conn>,
}

impl MysqlReader {
    pub fn new(connection_params: Map<String, Value>) -> Self {
        MysqlReader {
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

    fn fetch(&mut self, sql: &str, params: Option<&[String]>) -> Result<Vec<Vec<Value>>> {
        let conn = self
            .conn
            .as_mut()
            .ok_or_else(|| Error::SqlMigrationError("the reader is not connected".to_string()))?;
        match params {
            Some(schemas) => {
                let placeholders = format!("({})", vec!["?"; schemas.len()].join(", "));
                let values: Vec<Value> = schemas
                    .iter()
                    .map(|schema| Value::from(schema.clone()))
                    .collect();
                mysql_fetchall(conn, &sql.replace("%s", &placeholders), &values)
            }
            None => mysql_fetchall(conn, sql, &[]),
        }
    }
}

impl BaseReader for MysqlReader {
    fn fields(&mut self) -> &mut BaseReaderFields {
        &mut self.fields
    }

    fn connect(&mut self) -> Result<()> {
        let dbname = self.dbname();
        self.conn = Some(pymysql_connect(&self.connection_params, &dbname, false)?);
        Ok(())
    }

    fn close(&mut self) {
        self.conn = None;
    }

    fn fetch_base_structure(&mut self, schemas: &[String]) -> Result<Vec<Map<String, Value>>> {
        let mut columns = Vec::new();
        for row in self.fetch(SCHEMA_INFO_SQL, Some(schemas))? {
            let [schema_name, table_name, column_name, data_type, char_max_length, numeric_precision, numeric_scale, column_type, is_nullable, column_default, extra, _ordinal_position] =
                <[Value; 12]>::try_from(row)
                    .map_err(|_| Error::SqlMigrationError("row size".to_string()))?;
            let mut col = json!({
                "_pg_schema_name": schema_name,
                "_pg_table_name": table_name,
                "name": column_name,
                "dtype": data_type.clone(),
                "length": char_max_length,
                "_pg_is_nullable": is_nullable,
                "sqldefault": column_default,
                "_pg_numeric_precision": numeric_precision,
                "_pg_numeric_scale": numeric_scale,
            })
            .as_object()
            .cloned()
            .unwrap_or_default();
            let is_auto_increment = extra
                .as_str()
                .unwrap_or_default()
                .to_lowercase()
                .contains("auto_increment");
            let mut dtype = if data_type.as_str() == Some("tinyint")
                && column_type
                    .as_str()
                    .unwrap_or_default()
                    .starts_with("tinyint(1)")
            {
                "B".to_string()
            } else {
                MYSQL_TYPES_DICT
                    .iter()
                    .find(|(name, _)| Some(*name) == data_type.as_str())
                    .map(|(_, code)| code.to_string())
                    .unwrap_or_else(|| "T".to_string())
            };
            col["dtype"] = Value::from(dtype.clone());
            if is_auto_increment {
                col.shift_remove("sqldefault");
            }
            if dtype == "N" {
                let precision = col
                    .shift_remove("_pg_numeric_precision")
                    .unwrap_or(Value::Null);
                let scale = col.shift_remove("_pg_numeric_scale").unwrap_or(Value::Null);
                if !precision.is_null() && !scale.is_null() {
                    col.insert(
                        "size".to_string(),
                        Value::from(format!("{precision},{scale}")),
                    );
                } else if !precision.is_null() {
                    col.insert("size".to_string(), Value::from(format!("{precision}")));
                }
            } else if dtype == "A" {
                let size = col.shift_remove("length").unwrap_or(Value::Null);
                if python_bool(&size) {
                    col.insert("size".to_string(), Value::from(format!("0:{size}")));
                } else {
                    dtype = "T".to_string();
                    col["dtype"] = Value::from("T");
                }
            } else if dtype == "C" {
                let size = col.shift_remove("length").unwrap_or(Value::Null);
                if !size.is_null() {
                    col.insert("size".to_string(), Value::from(size.to_string()));
                }
            }
            if (dtype == "I" || dtype == "L") && is_auto_increment {
                col["dtype"] = Value::from("serial");
            }
            columns.push(col);
        }
        Ok(columns)
    }

    fn fetch_constraints(&mut self, schemas: &[String]) -> Result<TableMap> {
        let mut constraints = TableMap::new();
        let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
        for row in self.fetch(PRIMARY_KEY_SQL, Some(schemas))? {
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
        for row in self.fetch(UNIQUE_CONSTRAINT_SQL, Some(schemas))? {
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
        for row in self.fetch(FOREIGN_KEY_SQL, Some(schemas))? {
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
                    "on_update": on_update,
                    "on_delete": on_delete,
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
        for row in self.fetch(CHECK_CONSTRAINT_SQL, Some(schemas))? {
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

    fn match_unique_indexes(
        &self,
        desired: &Value,
        constraints: &mut TableMap,
        indexes: &mut TableMap,
    ) {
        // MySQL reports explicit unique indexes twice. Keep real index
        // attributes (including DESC) for the ordinary diff.
        for (key, actual) in indexes {
            let Some(unique) = constraints
                .get_mut(key)
                .and_then(|c| c.get_mut("UNIQUE"))
                .and_then(Value::as_object_mut)
            else {
                continue;
            };
            let (schema, table) = key;
            let target = &desired["root"]["schemas"][schema]["tables"][table];
            let Some(specs) = target["indexes"].as_object() else {
                continue;
            };
            for item in specs.values() {
                let attrs = &item["attributes"];
                let Some(name) = attrs["index_name"].as_str() else {
                    continue;
                };
                let Some(index) = actual.get_mut(name) else {
                    continue;
                };
                if attrs["unique"] == true
                    && unique.contains_key(name)
                    && index["unique"] == true
                    && index["constraint_type"] == "UNIQUE"
                    && attrs["columns"]
                        .as_object()
                        .zip(index["columns"].as_object())
                        .is_some_and(|(a, b)| a.keys().eq(b.keys()))
                {
                    unique.shift_remove(name);
                    index["constraint_type"] = Value::Null;
                }
            }
        }
    }

    fn fetch_indexes(&mut self, schemas: &[String]) -> Result<TableMap> {
        let mut indexes = TableMap::new();
        for row in self.fetch(INDEXES_SQL, Some(schemas))? {
            let [schema_name, table_name, index_name, column_name, non_unique, collation, _seq, constraint_type] =
                <[Value; 8]>::try_from(row)
                    .map_err(|_| Error::SqlMigrationError("row size".to_string()))?;
            let index_name = index_name.as_str().unwrap_or_default().to_string();
            if index_name == "PRIMARY" {
                continue;
            }
            let table = indexes
                .entry((
                    schema_name.as_str().unwrap_or_default().to_string(),
                    table_name.as_str().unwrap_or_default().to_string(),
                ))
                .or_default();
            if !table.contains_key(&index_name) {
                table.insert(
                    index_name.clone(),
                    json!({
                        "unique": !python_bool(&non_unique),
                        "method": null,
                        "tablespace": null,
                        "where": null,
                        "with_options": {},
                        "columns": {},
                        "constraint_type": constraint_type,
                    }),
                );
            }
            let sort_order = if collation.as_str() == Some("D") {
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
            "\n            SELECT COUNT(*) = 0 AS is_empty\n            FROM {}.{}\n            WHERE {} IS NOT NULL\n        ",
            quote_identifier(schema_name),
            quote_identifier(table_name),
            quote_identifier(column_name)
        );
        self.connect()?;
        let rows = self.fetch(&sql, None);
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
