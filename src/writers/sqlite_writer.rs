//! Python `writers.sqlite_writer`: SQLite SQL writer.

use crate::exceptions::{Error, Result};
use crate::structures::strings;
use crate::writers::base_writer::{BaseWriter, TypeConversions};
use crate::writers::pg_writer::rev_types_dict;
use serde_json::{Map, Value};

const REV_TYPES_DICT: &[(&str, &str)] = &[
    ("A", "character varying"),
    ("B", "boolean"),
    ("C", "character"),
    ("D", "date"),
    ("DH", "timestamp"),
    ("DHZ", "timestamp with time zone"),
    ("H", "time"),
    ("I", "integer"),
    ("L", "bigint"),
    ("N", "numeric"),
    ("O", "blob"),
    ("R", "real"),
    ("T", "text"),
    ("X", "blob"),
    ("jsonb", "jsonb"),
    ("serial", "integer"),
];

/// Python `SqliteWriter.CAPABILITIES`.
const CAPABILITIES: &[&str] = &[
    "lossless_column_conversion",
    "index_where",
    "foreign_keys",
    "inline_foreign_keys",
    "unique_constraints",
    "fk_deferrable",
];

pub struct SqliteWriter;

impl SqliteWriter {
    fn unsupported<T>(&self, operation: &str) -> Result<T> {
        Err(Error::SqlMigrationError(format!(
            "{operation} is not supported by SQLite"
        )))
    }
}

impl BaseWriter for SqliteWriter {
    fn type_name(&self) -> &'static str {
        "SqliteWriter"
    }

    fn type_conversions(&self) -> TypeConversions {
        &[]
    }

    fn capabilities(&self) -> &'static [&'static str] {
        CAPABILITIES
    }

    fn column_sql_type(&self, dtype: &str, size: Option<&str>) -> Result<String> {
        let mut dtype = dtype;
        let mut size = size.filter(|size| !size.is_empty());
        if dtype != "N" {
            if let Some(text) = size {
                if text.contains(':') {
                    size = text.split(':').nth(1);
                    dtype = "A";
                } else {
                    dtype = "C";
                }
            }
        }
        let sql_type = rev_types_dict(REV_TYPES_DICT, dtype)?;
        match size.filter(|size| !size.is_empty()) {
            Some(size) => Ok(format!("{sql_type}({size})")),
            None => Ok(sql_type.to_string()),
        }
    }

    fn column_sql_definition(
        &self,
        column_name: &str,
        dtype: &str,
        size: Option<&str>,
        notnull: bool,
        default: Option<&str>,
        extra_sql: Option<&str>,
        generated_expression: Option<&str>,
    ) -> Result<String> {
        let sql_type = self.column_sql_type(dtype, size)?;
        let mut parts = vec![format!("{} {sql_type}", self.quote_identifier(column_name))];
        if let Some(generated_expression) = generated_expression.filter(|text| !text.is_empty()) {
            parts.push(format!(
                "GENERATED ALWAYS AS ({generated_expression}) STORED"
            ));
        } else {
            if let Some(default) = default.filter(|text| !text.is_empty()) {
                parts.push(format!("DEFAULT {default}"));
            }
            if notnull {
                parts.push("NOT NULL".to_string());
            }
        }
        if let Some(extra_sql) = extra_sql.filter(|text| !text.is_empty()) {
            parts.push(extra_sql.to_string());
        }
        Ok(parts.join(" "))
    }

    fn table_fullname(&self, schema_name: &str, table_name: &str) -> String {
        format!(
            "{}.{}",
            self.quote_identifier(schema_name),
            self.quote_identifier(table_name)
        )
    }

    fn alter_table_commands(
        &self,
        schema_name: &str,
        table_name: &str,
        column_fragments: &[String],
    ) -> Result<Vec<String>> {
        let full_table = self.table_fullname(schema_name, table_name);
        Ok(column_fragments
            .iter()
            .map(|fragment| format!("ALTER TABLE {full_table}\n{fragment};"))
            .collect())
    }

    fn constraint_sql(
        &self,
        constraint_name: &str,
        constraint_type: &str,
        columns: Option<&[String]>,
        check_clause: Option<&str>,
    ) -> Result<String> {
        if constraint_type == "UNIQUE" {
            let columns_str = columns
                .unwrap_or_default()
                .iter()
                .map(|col| self.quote_identifier(col))
                .collect::<Vec<_>>()
                .join(", ");
            return Ok(format!(
                "CONSTRAINT {} UNIQUE ({columns_str})",
                self.quote_identifier(constraint_name)
            ));
        } else if constraint_type == "CHECK" {
            return Ok(format!(
                "CONSTRAINT {} CHECK ({})",
                self.quote_identifier(constraint_name),
                check_clause.unwrap_or("None")
            ));
        }
        Err(Error::ValueError(format!(
            "Unsupported constraint type: {constraint_type}"
        )))
    }

    fn create_index_sql(
        &self,
        schema_name: &str,
        table_name: &str,
        columns: &Value,
        index_name: Option<&str>,
        unique: bool,
        _method: Option<&str>,
        _with_options: Option<&Map<String, Value>>,
        _tablespace: Option<&str>,
        where_: Option<&str>,
        _opclasses: Option<&Map<String, Value>>,
    ) -> Result<String> {
        let q = |name: &str| self.quote_identifier(name);
        let column_list = match columns {
            Value::Object(map) => {
                let mut column_defs = Vec::new();
                for (column, order) in map {
                    match order.as_str().filter(|text| !text.is_empty()) {
                        Some(order) => column_defs.push(format!("{} {order}", q(column))),
                        None => column_defs.push(q(column)),
                    }
                }
                column_defs.join(", ")
            }
            _ => strings(columns)
                .iter()
                .map(|col| q(col))
                .collect::<Vec<_>>()
                .join(", "),
        };
        let where_clause = where_
            .filter(|text| !text.is_empty())
            .map(|condition| format!("WHERE {condition}"))
            .unwrap_or_default();
        let unique_clause = if unique { " UNIQUE " } else { " " };
        let sql = format!(
            "CREATE{unique_clause}INDEX {}.{} ON {} ({column_list}) {where_clause}",
            q(schema_name),
            q(index_name.unwrap_or("None")),
            q(table_name)
        );
        Ok(sql.trim_end().to_string() + ";")
    }

    fn create_db_sql(&self, _dbname: &str, _encoding: &str) -> Result<String> {
        self.unsupported("create_db_sql")
    }

    fn create_schema_sql(&self, _schema_name: &str) -> Result<String> {
        self.unsupported("create_schema_sql")
    }

    fn alter_column_sql(&self, _column_name: &str, _new_sql_type: &str) -> Result<String> {
        self.unsupported("alter_column_sql")
    }

    fn alter_column_with_conversion_sql(
        &self,
        _column_name: &str,
        _new_sql_type: &str,
        _conversion_expression: &str,
    ) -> Result<String> {
        self.unsupported("alter_column_with_conversion_sql")
    }

    fn add_not_null_sql(&self, _column_name: &str) -> Result<String> {
        self.unsupported("add_not_null_sql")
    }

    fn drop_not_null_sql(&self, _column_name: &str) -> Result<String> {
        self.unsupported("drop_not_null_sql")
    }

    fn drop_constraint_sql(&self, _constraint_name: &str) -> Result<String> {
        self.unsupported("drop_constraint_sql")
    }

    fn drop_table_pkey_sql(&self, _schema_name: &str, _table_name: &str) -> Result<String> {
        self.unsupported("drop_table_pkey_sql")
    }

    fn add_table_pkey_sql(
        &self,
        _schema_name: &str,
        _table_name: &str,
        _pkeys: &str,
    ) -> Result<String> {
        self.unsupported("add_table_pkey_sql")
    }

    fn create_extension_sql(&self, _extension_name: &str) -> Result<String> {
        self.unsupported("create_extension_sql")
    }

    fn comment_on_column_sql(
        &self,
        _schema_name: &str,
        _table_name: &str,
        _column_name: &str,
        _comment: Option<&str>,
    ) -> Result<String> {
        self.unsupported("comment_on_column_sql")
    }

    fn comment_on_table_sql(
        &self,
        _schema_name: &str,
        _table_name: &str,
        _comment: Option<&str>,
    ) -> Result<String> {
        self.unsupported("comment_on_table_sql")
    }

    fn foreign_key_sql(
        &self,
        fk_name: &str,
        columns: &[String],
        related_table: &str,
        _related_schema: &str,
        related_columns: &[String],
        on_delete: Option<&str>,
        on_update: Option<&str>,
        deferrable: bool,
        initially_deferred: bool,
    ) -> Result<String> {
        let q = |name: &str| self.quote_identifier(name);
        let local = columns
            .iter()
            .map(|col| q(col))
            .collect::<Vec<_>>()
            .join(", ");
        let remote = related_columns
            .iter()
            .map(|col| q(col))
            .collect::<Vec<_>>()
            .join(", ");
        let mut sql = format!(
            "CONSTRAINT {} FOREIGN KEY ({local}) REFERENCES {} ({remote})",
            q(fk_name),
            q(related_table)
        );
        for (clause, action) in [("DELETE", on_delete), ("UPDATE", on_update)] {
            if let Some(action) = action.filter(|text| !text.is_empty()) {
                sql += &format!(" ON {clause} {action}");
            }
        }
        if deferrable {
            sql += " DEFERRABLE";
            if initially_deferred {
                sql += " INITIALLY DEFERRED";
            }
        }
        Ok(sql)
    }
}
