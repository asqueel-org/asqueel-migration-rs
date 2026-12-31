//! Python `readers.sqlite_reader`: SQLite introspection reader.
//!
//! `masked` keeps the byte length of the original SQL: a masked character
//! becomes as many `_` or spaces as its UTF-8 bytes. Python masks one
//! character with one character. Both keep each position of `masked`
//! on the same character of the original text.

use crate::exceptions::{Error, Result};
use crate::readers::base_reader::{BaseReader, BaseReaderFields, TableMap};
use crate::session::SharedSession;
use crate::sql::quote_identifier;
use fancy_regex::Regex;
use indexmap::IndexMap;
use rusqlite::types::ValueRef;
use rusqlite::Connection;
use serde_json::{json, Map, Value};
use std::path::Path;

const SQLITE_TYPES_DICT: &[(&str, &str)] = &[
    ("bigint", "L"),
    ("blob", "O"),
    ("boolean", "B"),
    ("char", "C"),
    ("character", "C"),
    ("character varying", "A"),
    ("date", "D"),
    ("integer", "I"),
    ("jsonb", "jsonb"),
    ("numeric", "N"),
    ("real", "R"),
    ("text", "T"),
    ("time", "H"),
    ("time without time zone", "H"),
    ("timestamp", "DH"),
    ("timestamp without time zone", "DH"),
    ("timestamp with time zone", "DHZ"),
    ("varchar", "A"),
];

/// Literals and quoted identifiers, comments, then runs of other text.
const SQL_PIECES: &str = concat!(
    r#"'(?:''|[^'])*'|"(?:""|[^"])*"|`(?:``|[^`])*`|\[[^\]]*\]"#,
    r#"|--[^\r\n]*|/\*[\s\S]*?\*/|(?:[^-/'"`\[]|-(?!-)|/(?!\*))+"#
);

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("valid pattern")
}

/// The values of one rusqlite row, as the Python objects sqlite3 returns.
pub fn sqlite_row(row: &rusqlite::Row, width: usize) -> rusqlite::Result<Vec<Value>> {
    (0..width)
        .map(|index| {
            Ok(match row.get_ref(index)? {
                ValueRef::Null => Value::Null,
                ValueRef::Integer(number) => Value::from(number),
                ValueRef::Real(number) => Value::from(number),
                ValueRef::Text(text) => Value::from(String::from_utf8_lossy(text).into_owned()),
                ValueRef::Blob(bytes) => Value::from(bytes.to_vec()),
            })
        })
        .collect()
}

/// Python `connection.execute(sql, params).fetchall()`.
pub fn sqlite_fetchall(
    connection: &Connection,
    sql: &str,
    params: &[Value],
) -> Result<Vec<Vec<Value>>> {
    let mut statement = connection.prepare(sql)?;
    let width = statement.column_count();
    let params: Vec<rusqlite::types::Value> = params
        .iter()
        .map(|value| match value {
            Value::Null => rusqlite::types::Value::Null,
            Value::Bool(flag) => rusqlite::types::Value::Integer(i64::from(*flag)),
            Value::Number(number) => match number.as_i64() {
                Some(integer) => rusqlite::types::Value::Integer(integer),
                None => rusqlite::types::Value::Real(number.as_f64().unwrap_or_default()),
            },
            Value::String(text) => rusqlite::types::Value::Text(text.clone()),
            other => rusqlite::types::Value::Text(other.to_string()),
        })
        .collect();
    let rows = statement.query_map(rusqlite::params_from_iter(params), |row| {
        sqlite_row(row, width)
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

pub struct SqliteReader<'a> {
    fields: BaseReaderFields,
    pub connection_params: Map<String, Value>,
    conn: Option<Connection>,
    borrowed: Option<&'a Connection>,
    /// Python `_borrowed is not None` for a connection that Rust moves into
    /// the reader: `connect` and `close` keep `conn`.
    lent: bool,
    connected: bool,
    pub schema_files: IndexMap<String, String>,
    /// The caller session: every query goes through it.
    session: Option<SharedSession>,
}

impl<'a> SqliteReader<'a> {
    pub fn new(
        connection_params: Map<String, Value>,
        schemas: IndexMap<String, String>,
        connection: Option<&'a Connection>,
    ) -> Self {
        SqliteReader {
            fields: BaseReaderFields::default(),
            connection_params,
            conn: None,
            borrowed: connection,
            lent: false,
            connected: false,
            schema_files: schemas,
            session: None,
        }
    }

    /// A reader on the caller session. The caller has attached the schemas.
    pub fn with_session(
        connection_params: Map<String, Value>,
        schemas: IndexMap<String, String>,
        session: SharedSession,
    ) -> Self {
        SqliteReader {
            fields: BaseReaderFields::default(),
            connection_params,
            conn: None,
            borrowed: None,
            lent: false,
            connected: false,
            schema_files: schemas,
            session: Some(session),
        }
    }

    /// Python `SqliteReader(..., connection=connection)` for a connection
    /// that the adapter opened. Rust moves it into the reader.
    pub fn with_lent_connection(
        connection_params: Map<String, Value>,
        schemas: IndexMap<String, String>,
        connection: Connection,
    ) -> Self {
        SqliteReader {
            fields: BaseReaderFields::default(),
            connection_params,
            conn: Some(connection),
            borrowed: None,
            lent: true,
            connected: false,
            schema_files: schemas,
            session: None,
        }
    }

    /// The borrowed or lent connection, connected or not.
    pub fn lent_connection(&self) -> Result<&Connection> {
        self.borrowed
            .or(self.conn.as_ref())
            .ok_or_else(|| Error::SqlMigrationError("the reader is not connected".to_string()))
    }

    pub fn dbname(&self) -> String {
        self.connection_params
            .get("dbname")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    }

    fn connection(&self) -> Result<&Connection> {
        if !self.connected {
            return Err(Error::SqlMigrationError(
                "the reader is not connected".to_string(),
            ));
        }
        self.borrowed
            .or(self.conn.as_ref())
            .ok_or_else(|| Error::SqlMigrationError("the reader is not connected".to_string()))
    }

    fn fetch(&self, sql: &str, params: &[Value]) -> Result<Vec<Vec<Value>>> {
        if let Some(session) = &self.session {
            return session.borrow_mut().query(sql, params);
        }
        sqlite_fetchall(self.connection()?, sql, params)
    }

    fn reverse_type(&self, declared: &Value) -> (String, Option<String>) {
        let Some(declared) = declared.as_str().filter(|text| !text.is_empty()) else {
            return ("T".to_string(), None);
        };
        let text = declared.trim().to_lowercase();
        let pattern = regex(r"^([a-z ]+?)\s*(?:\(([^)]*)\))?$");
        let Ok(Some(captures)) = pattern.captures(&text) else {
            return ("T".to_string(), None);
        };
        let base = captures
            .get(1)
            .map(|m| m.as_str().trim())
            .unwrap_or_default();
        let args = captures
            .get(2)
            .map(|m| m.as_str().to_string())
            .filter(|args| !args.is_empty());
        let dtype = SQLITE_TYPES_DICT
            .iter()
            .find(|(name, _)| *name == base)
            .map(|(_, code)| *code)
            .unwrap_or("T");
        match dtype {
            "A" => ("A".to_string(), args.map(|args| format!("0:{args}"))),
            "C" => ("C".to_string(), args),
            "N" => ("N".to_string(), args),
            _ => (dtype.to_string(), None),
        }
    }

    fn table_names(&self, schema_name: &str, ordered: bool) -> Result<Vec<String>> {
        let order = if ordered { " ORDER BY name" } else { "" };
        let rows = self.fetch(
            &format!(
                "SELECT name FROM {}.sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'{order}",
                quote_identifier(schema_name)
            ),
            &[],
        )?;
        Ok(rows.into_iter().map(|row| text(&row[0])).collect())
    }

    fn table_sql(&self, schema_name: &str, table_name: &str) -> Result<String> {
        let rows = self.fetch(
            &format!(
                "SELECT sql FROM {}.sqlite_master WHERE type='table' AND name=?",
                quote_identifier(schema_name)
            ),
            &[Value::from(table_name)],
        )?;
        Ok(text(&rows[0][0]))
    }

    fn generated_expressions(
        &self,
        schema_name: &str,
        table_name: &str,
    ) -> Result<IndexMap<String, String>> {
        let create_sql = self.table_sql(schema_name, table_name)?;
        let mut result = IndexMap::new();
        for (text, masked) in Self::table_body_items(&create_sql) {
            let clause = regex(r"(?i)\bAS\s*\(").find(&masked).ok().flatten();
            let Some(clause) = clause else {
                continue;
            };
            let bytes = masked.as_bytes();
            let (mut end, mut depth) = (clause.end(), 1);
            while end < bytes.len() && depth > 0 {
                if bytes[end] == b'(' {
                    depth += 1;
                } else if bytes[end] == b')' {
                    depth -= 1;
                }
                end += 1;
            }
            if depth > 0 {
                return Err(Error::SqlMigrationError(format!(
                    "Cannot introspect generated expression of {schema_name}.{table_name}"
                )));
            }
            let name = regex(r"^\s*(\S+)").captures(&masked).ok().flatten();
            let name = name
                .and_then(|captures| captures.get(1))
                .expect("a column name");
            result.insert(
                Self::unquote(&text[name.start()..name.end()]),
                text[clause.end()..end - 1].trim().to_string(),
            );
        }
        Ok(result)
    }

    fn normalized_sql(sql: &str) -> Vec<String> {
        let mut tokens = Vec::new();
        let words = regex(r"\w+|\S");
        for piece in regex(SQL_PIECES).find_iter(sql).flatten() {
            let piece = piece.as_str();
            if piece.starts_with("--") || piece.starts_with("/*") {
                continue;
            }
            if piece.starts_with(['\'', '"', '`', '[']) {
                tokens.push(piece.to_string());
            } else {
                tokens.extend(
                    words
                        .find_iter(piece)
                        .flatten()
                        .map(|m| m.as_str().to_string()),
                );
            }
        }
        tokens
    }

    fn fetch_foreign_keys(
        &self,
        schema_name: &str,
        table_name: &str,
        table_constraints: &mut Map<String, Value>,
    ) -> Result<()> {
        let mut groups: IndexMap<i64, Vec<Vec<Value>>> = IndexMap::new();
        for row in self.fetch(
            &format!(
                "PRAGMA {}.foreign_key_list({})",
                quote_identifier(schema_name),
                quote_identifier(table_name)
            ),
            &[],
        )? {
            groups
                .entry(row[0].as_i64().unwrap_or_default())
                .or_default()
                .push(row);
        }
        let deferral = if groups.is_empty() {
            IndexMap::new()
        } else {
            self.fk_deferral(schema_name, table_name)?
        };
        for (fk_id, mut rows) in groups {
            rows.sort_by_key(|row| row[1].as_i64().unwrap_or_default());
            let target = text(&rows[0][2]);
            let (on_update, on_delete) = (rows[0][5].clone(), rows[0][6].clone());
            let mut related_columns: Vec<Value> = rows.iter().map(|row| row[4].clone()).collect();
            if related_columns.iter().any(Value::is_null) {
                let mut pk = Map::new();
                self.fetch_primary_key(schema_name, &target, &mut pk)?;
                related_columns = pk
                    .get("PRIMARY KEY")
                    .and_then(|pk| pk.get("columns"))
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
            }
            let columns: Vec<String> = rows.iter().map(|row| text(&row[3])).collect();
            let key: Vec<String> = columns.iter().map(|name| name.to_lowercase()).collect();
            let (deferrable, initially_deferred) =
                deferral.get(&key).copied().unwrap_or((false, false));
            let foreign_keys = table_constraints
                .entry("FOREIGN KEY".to_string())
                .or_insert_with(|| Value::Object(Map::new()));
            foreign_keys[fk_id.to_string()] = json!({
                "constraint_type": "FOREIGN KEY",
                "columns": columns,
                "related_schema": schema_name,
                "related_table": target,
                "related_columns": related_columns,
                "on_update": on_update,
                "on_delete": on_delete,
                "deferrable": deferrable,
                "initially_deferred": initially_deferred,
            });
        }
        Ok(())
    }

    fn fk_deferral(
        &self,
        schema_name: &str,
        table_name: &str,
    ) -> Result<IndexMap<Vec<String>, (bool, bool)>> {
        let create_sql = self.table_sql(schema_name, table_name)?;
        let mut result = IndexMap::new();
        for (text, masked) in Self::table_body_items(&create_sql) {
            let references = regex(r"(?i)\bREFERENCES\b").find(&masked).ok().flatten();
            let Some(references) = references else {
                continue;
            };
            let head = regex(r"(?i)^\s*(?:CONSTRAINT\s+\S+\s+)?FOREIGN\s+KEY\s*\(([^)]*)\)")
                .captures(&masked)
                .ok()
                .flatten();
            let columns: Vec<String> = match head.and_then(|captures| captures.get(1)) {
                Some(group) => text[group.start()..group.end()]
                    .split(',')
                    .map(str::to_string)
                    .collect(),
                None => vec![text
                    .split_whitespace()
                    .next()
                    .unwrap_or_default()
                    .to_string()],
            };
            let clause = regex(r"(?i)(NOT\s+)?DEFERRABLE(?:\s+INITIALLY\s+(DEFERRED|IMMEDIATE))?")
                .captures(&masked[references.end()..])
                .ok()
                .flatten();
            let deferrable = clause
                .as_ref()
                .is_some_and(|clause| clause.get(1).is_none());
            let initially_deferred = deferrable
                && clause
                    .as_ref()
                    .and_then(|clause| clause.get(2))
                    .is_some_and(|group| group.as_str().to_uppercase() == "DEFERRED");
            let key = columns
                .iter()
                .map(|column| Self::unquote(column).to_lowercase())
                .collect();
            result.insert(key, (deferrable, initially_deferred));
        }
        Ok(result)
    }

    /// Return `(text, masked)` for each top-level item of the table body.
    fn table_body_items(create_sql: &str) -> Vec<(String, String)> {
        let closers = |character: u8| match character {
            b'"' => Some(b'"'),
            b'\'' => Some(b'\''),
            b'`' => Some(b'`'),
            b'[' => Some(b']'),
            _ => None,
        };
        let bytes = create_sql.as_bytes();
        let find = |needle: &str, from: usize| -> Option<usize> {
            create_sql
                .get(from..)
                .and_then(|tail| tail.find(needle))
                .map(|position| position + from)
        };
        let mut masked: Vec<u8> = Vec::with_capacity(bytes.len());
        let mut index = 0;
        while index < bytes.len() {
            let character = bytes[index];
            if bytes[index..].starts_with(b"--") || bytes[index..].starts_with(b"/*") {
                let end = if character == b'-' {
                    find("\n", index).unwrap_or(bytes.len())
                } else {
                    find("*/", index + 2)
                        .map(|end| end + 2)
                        .unwrap_or(bytes.len())
                };
                masked.extend(std::iter::repeat_n(b' ', end - index));
                index = end;
                continue;
            }
            if let Some(closer) = closers(character) {
                let mut end = find(&(closer as char).to_string(), index + 1).unwrap_or(bytes.len());
                while closer != b']' && end + 1 < bytes.len() && bytes[end + 1] == character {
                    end = find(&(character as char).to_string(), end + 2).unwrap_or(bytes.len());
                }
                let end = end.min(bytes.len().saturating_sub(1));
                masked.push(character);
                masked.extend(std::iter::repeat_n(b'_', end.saturating_sub(index + 1)));
                masked.push(closer);
                index = end + 1;
                continue;
            }
            masked.push(character);
            index += 1;
        }
        let masked = String::from_utf8(masked).expect("masked SQL is ASCII where it changed");
        let mbytes = masked.as_bytes();
        let start = masked.find('(').map(|position| position + 1).unwrap_or(0);
        let mut items = Vec::new();
        let mut depth = 0;
        let mut item_start = start;
        for position in start..mbytes.len() {
            let character = mbytes[position];
            if character == b'(' {
                depth += 1;
            } else if character == b')' && depth > 0 {
                depth -= 1;
            } else if (character == b',' || character == b')') && depth == 0 {
                items.push((
                    create_sql[item_start..position].to_string(),
                    masked[item_start..position].to_string(),
                ));
                item_start = position + 1;
                if character == b')' {
                    break;
                }
            }
        }
        items
    }

    fn unquote(identifier: &str) -> String {
        let identifier = identifier.trim();
        let first = identifier.chars().next();
        let last = identifier.chars().last();
        if let (Some(quote @ ('"' | '`')), Some(end)) = (first, last) {
            if end == quote && identifier.len() >= 2 {
                return identifier[1..identifier.len() - 1]
                    .replace(&format!("{quote}{quote}"), &quote.to_string());
            }
        }
        if first == Some('[') && last == Some(']') && identifier.len() >= 2 {
            return identifier[1..identifier.len() - 1].to_string();
        }
        identifier.to_string()
    }

    fn fetch_primary_key(
        &self,
        schema_name: &str,
        table_name: &str,
        table_constraints: &mut Map<String, Value>,
    ) -> Result<()> {
        let mut pk_columns: Vec<(i64, String)> = Vec::new();
        for row in self.fetch(
            &format!(
                "PRAGMA {}.table_info({})",
                quote_identifier(schema_name),
                quote_identifier(table_name)
            ),
            &[],
        )? {
            let pk = row[5].as_i64().unwrap_or_default();
            if pk != 0 {
                pk_columns.push((pk, text(&row[1])));
            }
        }
        if !pk_columns.is_empty() {
            pk_columns.sort();
            table_constraints.insert(
                "PRIMARY KEY".to_string(),
                json!({
                    "constraint_name": format!("{table_name}_pkey"),
                    "constraint_type": "PRIMARY KEY",
                    "columns": pk_columns.into_iter().map(|(_, name)| name).collect::<Vec<_>>(),
                }),
            );
        }
        Ok(())
    }

    fn fetch_unique(
        &self,
        schema_name: &str,
        table_name: &str,
        table_constraints: &mut Map<String, Value>,
    ) -> Result<()> {
        for row in self.fetch(
            &format!(
                "PRAGMA {}.index_list({})",
                quote_identifier(schema_name),
                quote_identifier(table_name)
            ),
            &[],
        )? {
            let (index_name, unique, origin) = (text(&row[1]), &row[2], text(&row[3]));
            if !self.is_unique_constraint_index(&index_name, unique, &origin) {
                continue;
            }
            let info = self.fetch(
                &format!(
                    "PRAGMA {}.index_info({})",
                    quote_identifier(schema_name),
                    quote_identifier(&index_name)
                ),
                &[],
            )?;
            let column_names: Vec<Value> = info.into_iter().map(|row| row[2].clone()).collect();
            let uniques = table_constraints
                .entry("UNIQUE".to_string())
                .or_insert_with(|| Value::Object(Map::new()));
            uniques[&index_name] = json!({
                "constraint_name": index_name,
                "constraint_type": "UNIQUE",
                "columns": column_names,
            });
        }
        Ok(())
    }

    fn is_unique_constraint_index(&self, index_name: &str, unique: &Value, origin: &str) -> bool {
        if origin == "u" {
            return true;
        }
        crate::python::python_bool(unique) && index_name.starts_with("cst_")
    }

    fn index_columns(&self, schema_name: &str, index_name: &str) -> Result<Map<String, Value>> {
        let mut columns = Map::new();
        for row in self.fetch(
            &format!(
                "PRAGMA {}.index_xinfo({})",
                quote_identifier(schema_name),
                quote_identifier(index_name)
            ),
            &[],
        )? {
            let (name, desc, key) = (&row[2], &row[3], &row[5]);
            if !crate::python::python_bool(key) || name.is_null() {
                continue;
            }
            let order = if crate::python::python_bool(desc) {
                Value::from("DESC")
            } else {
                Value::Null
            };
            columns.insert(text(name), order);
        }
        Ok(columns)
    }

    fn index_where(&self, index_sql: Option<&Value>) -> Value {
        let Some(index_sql) = index_sql
            .and_then(Value::as_str)
            .filter(|sql| !sql.is_empty())
        else {
            return Value::Null;
        };
        match regex(r"(?is)\)\s+WHERE\s+(.+)$")
            .captures(index_sql)
            .ok()
            .flatten()
        {
            Some(captures) => Value::from(
                captures
                    .get(1)
                    .map(|m| m.as_str().trim())
                    .unwrap_or_default(),
            ),
            None => Value::Null,
        }
    }
}

impl BaseReader for SqliteReader<'_> {
    fn fields(&mut self) -> &mut BaseReaderFields {
        &mut self.fields
    }

    fn reads_generated_expressions(&self) -> bool {
        true
    }

    fn connect(&mut self) -> Result<()> {
        if self.borrowed.is_some() || self.lent || self.session.is_some() {
            self.connected = true;
            return Ok(());
        }
        let dbname = self.dbname();
        if !Path::new(&dbname).exists() {
            return Err(Error::NonExistingDbException(dbname));
        }
        let opened = (|| -> rusqlite::Result<Connection> {
            let conn = Connection::open(&dbname)?;
            conn.execute_batch("PRAGMA foreign_keys = ON")?;
            for (schema_name, path) in &self.schema_files {
                if schema_name == "main" {
                    continue;
                }
                conn.execute(
                    &format!("ATTACH DATABASE ? AS {}", quote_identifier(schema_name)),
                    [path],
                )?;
            }
            Ok(conn)
        })();
        match opened {
            Ok(conn) => {
                self.conn = Some(conn);
                self.connected = true;
                Ok(())
            }
            Err(error) => Err(Error::SqlConnectionException {
                dbname,
                original_error: error.to_string(),
            }),
        }
    }

    fn close(&mut self) {
        if !self.lent {
            self.conn = None;
        }
        self.connected = false;
    }

    fn fetch_base_structure(&mut self, schemas: &[String]) -> Result<Vec<Map<String, Value>>> {
        let mut columns = Vec::new();
        for schema_name in schemas {
            let tables = self.table_names(schema_name, true)?;
            if tables.is_empty() {
                columns.push(
                    json!({"_pg_schema_name": schema_name, "_pg_table_name": null, "name": null, "_pg_is_nullable": "YES"})
                        .as_object()
                        .cloned()
                        .unwrap_or_default(),
                );
                continue;
            }
            for table_name in tables {
                let mut expressions: Option<IndexMap<String, String>> = None;
                for row in self.fetch(
                    &format!(
                        "PRAGMA {}.table_xinfo({})",
                        quote_identifier(schema_name),
                        quote_identifier(&table_name)
                    ),
                    &[],
                )? {
                    let (name, declared, notnull, dflt, hidden) =
                        (&row[1], &row[2], &row[3], &row[4], &row[6]);
                    let hidden = hidden.as_i64().unwrap_or_default();
                    if hidden == 1 {
                        continue;
                    }
                    let (dtype, size) = self.reverse_type(declared);
                    let mut col = json!({
                        "_pg_schema_name": schema_name,
                        "_pg_table_name": table_name,
                        "name": name,
                        "dtype": dtype,
                        "_pg_is_nullable": if crate::python::python_bool(notnull) { "NO" } else { "YES" },
                        "sqldefault": dflt,
                    })
                    .as_object()
                    .cloned()
                    .unwrap_or_default();
                    if let Some(size) = size {
                        col.insert("size".to_string(), Value::from(size));
                    }
                    if hidden != 0 {
                        if expressions.is_none() {
                            expressions =
                                Some(self.generated_expressions(schema_name, &table_name)?);
                        }
                        let name = text(name);
                        let Some(expression) = expressions.as_ref().and_then(|map| map.get(&name))
                        else {
                            return Err(Error::SqlMigrationError(format!(
                                "Cannot introspect generated column {schema_name}.{table_name}.{name}"
                            )));
                        };
                        col.insert(
                            "generated_expression".to_string(),
                            Value::from(expression.clone()),
                        );
                    }
                    columns.push(col);
                }
            }
        }
        Ok(columns)
    }

    fn same_generated_expression(
        &mut self,
        _schema_name: &str,
        _table_name: &str,
        wanted: &str,
        stored: &str,
    ) -> Result<bool> {
        Ok(Self::normalized_sql(wanted) == Self::normalized_sql(stored))
    }

    fn fetch_constraints(&mut self, schemas: &[String]) -> Result<TableMap> {
        let mut constraints = TableMap::new();
        for schema_name in schemas {
            for table_name in self.table_names(schema_name, false)? {
                let table_key = (schema_name.clone(), table_name.clone());
                let mut table_constraints =
                    constraints.shift_remove(&table_key).unwrap_or_default();
                self.fetch_primary_key(schema_name, &table_name, &mut table_constraints)?;
                self.fetch_unique(schema_name, &table_name, &mut table_constraints)?;
                self.fetch_foreign_keys(schema_name, &table_name, &mut table_constraints)?;
                constraints.insert(table_key, table_constraints);
            }
        }
        Ok(constraints)
    }

    fn fetch_indexes(&mut self, schemas: &[String]) -> Result<TableMap> {
        let mut indexes = TableMap::new();
        for schema_name in schemas {
            let master: Map<String, Value> = self
                .fetch(
                    &format!(
                        "SELECT type, name, tbl_name, sql FROM {}.sqlite_master WHERE type='index'",
                        quote_identifier(schema_name)
                    ),
                    &[],
                )?
                .into_iter()
                .map(|row| (text(&row[1]), row[3].clone()))
                .collect();
            for table_name in self.table_names(schema_name, false)? {
                let table_key = (schema_name.clone(), table_name.clone());
                for row in self.fetch(
                    &format!(
                        "PRAGMA {}.index_list({})",
                        quote_identifier(schema_name),
                        quote_identifier(&table_name)
                    ),
                    &[],
                )? {
                    let (index_name, unique, origin) = (text(&row[1]), &row[2], text(&row[3]));
                    let columns = self.index_columns(schema_name, &index_name)?;
                    let constraint_type = if origin != "c" {
                        Value::from(origin.clone())
                    } else if self.is_unique_constraint_index(&index_name, unique, &origin) {
                        Value::from("u")
                    } else {
                        Value::Null
                    };
                    let where_ = self.index_where(master.get(&index_name));
                    indexes.entry(table_key.clone()).or_default().insert(
                        index_name,
                        json!({
                            "unique": crate::python::python_bool(unique),
                            "columns": columns,
                            "constraint_type": constraint_type,
                            "where": where_,
                        }),
                    );
                }
            }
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
            "SELECT COUNT(*) = 0 FROM {}.{} WHERE {} IS NOT NULL",
            quote_identifier(schema_name),
            quote_identifier(table_name),
            quote_identifier(column_name)
        );
        self.connect()?;
        let rows = self.fetch(&sql, &[]);
        self.close();
        let rows = rows?;
        Ok(rows
            .first()
            .is_some_and(|row| crate::python::python_bool(&row[0])))
    }
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}
