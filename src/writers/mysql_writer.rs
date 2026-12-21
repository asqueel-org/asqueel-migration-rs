//! Python `writers.mysql_writer`: MySQL SQL writer.

use crate::exceptions::{Error, Result};
use crate::structures::strings;
use crate::writers::base_writer::{BaseWriter, TypeConversions, NUMERIC_SIZE_WITHOUT_SIZE};
use crate::writers::pg_writer::rev_types_dict;
use serde_json::{Map, Value};

const REV_TYPES_DICT: &[(&str, &str)] = &[
    ("A", "varchar"),
    ("B", "boolean"),
    ("C", "char"),
    ("D", "date"),
    ("DH", "datetime"),
    ("DHZ", "timestamp"),
    ("H", "time"),
    ("I", "int"),
    ("L", "bigint"),
    ("N", "decimal"),
    ("O", "blob"),
    ("R", "double"),
    ("T", "text"),
    ("jsonb", "json"),
    ("serial", "bigint auto_increment"),
];

const TEXT_DTYPES: [&str; 3] = ["A", "C", "T"];

const CAST_TYPES: &[(&str, &str)] = &[
    ("B", "SIGNED"),
    ("D", "DATE"),
    ("DH", "DATETIME"),
    ("DHZ", "DATETIME"),
    ("H", "TIME"),
    ("I", "SIGNED"),
    ("L", "SIGNED"),
    ("R", "DOUBLE"),
    ("T", "CHAR"),
];

const INTEGER_RANGES: &[(&str, (i64, i64))] =
    &[("B", (-128, 127)), ("I", (-2147483648, 2147483647))];

/// Python `TYPE_CONVERSIONS`: every pair of distinct dtypes of `CONVERTIBLE`
/// (`A B C D DH DHZ H I L N R T`) maps to `True`, a conversion that is not
/// an expression. `None` is the Rust form of that value.
const TYPE_CONVERSIONS: TypeConversions = &[
    (("A", "B"), None),
    (("A", "C"), None),
    (("A", "D"), None),
    (("A", "DH"), None),
    (("A", "DHZ"), None),
    (("A", "H"), None),
    (("A", "I"), None),
    (("A", "L"), None),
    (("A", "N"), None),
    (("A", "R"), None),
    (("A", "T"), None),
    (("B", "A"), None),
    (("B", "C"), None),
    (("B", "D"), None),
    (("B", "DH"), None),
    (("B", "DHZ"), None),
    (("B", "H"), None),
    (("B", "I"), None),
    (("B", "L"), None),
    (("B", "N"), None),
    (("B", "R"), None),
    (("B", "T"), None),
    (("C", "A"), None),
    (("C", "B"), None),
    (("C", "D"), None),
    (("C", "DH"), None),
    (("C", "DHZ"), None),
    (("C", "H"), None),
    (("C", "I"), None),
    (("C", "L"), None),
    (("C", "N"), None),
    (("C", "R"), None),
    (("C", "T"), None),
    (("D", "A"), None),
    (("D", "B"), None),
    (("D", "C"), None),
    (("D", "DH"), None),
    (("D", "DHZ"), None),
    (("D", "H"), None),
    (("D", "I"), None),
    (("D", "L"), None),
    (("D", "N"), None),
    (("D", "R"), None),
    (("D", "T"), None),
    (("DH", "A"), None),
    (("DH", "B"), None),
    (("DH", "C"), None),
    (("DH", "D"), None),
    (("DH", "DHZ"), None),
    (("DH", "H"), None),
    (("DH", "I"), None),
    (("DH", "L"), None),
    (("DH", "N"), None),
    (("DH", "R"), None),
    (("DH", "T"), None),
    (("DHZ", "A"), None),
    (("DHZ", "B"), None),
    (("DHZ", "C"), None),
    (("DHZ", "D"), None),
    (("DHZ", "DH"), None),
    (("DHZ", "H"), None),
    (("DHZ", "I"), None),
    (("DHZ", "L"), None),
    (("DHZ", "N"), None),
    (("DHZ", "R"), None),
    (("DHZ", "T"), None),
    (("H", "A"), None),
    (("H", "B"), None),
    (("H", "C"), None),
    (("H", "D"), None),
    (("H", "DH"), None),
    (("H", "DHZ"), None),
    (("H", "I"), None),
    (("H", "L"), None),
    (("H", "N"), None),
    (("H", "R"), None),
    (("H", "T"), None),
    (("I", "A"), None),
    (("I", "B"), None),
    (("I", "C"), None),
    (("I", "D"), None),
    (("I", "DH"), None),
    (("I", "DHZ"), None),
    (("I", "H"), None),
    (("I", "L"), None),
    (("I", "N"), None),
    (("I", "R"), None),
    (("I", "T"), None),
    (("L", "A"), None),
    (("L", "B"), None),
    (("L", "C"), None),
    (("L", "D"), None),
    (("L", "DH"), None),
    (("L", "DHZ"), None),
    (("L", "H"), None),
    (("L", "I"), None),
    (("L", "N"), None),
    (("L", "R"), None),
    (("L", "T"), None),
    (("N", "A"), None),
    (("N", "B"), None),
    (("N", "C"), None),
    (("N", "D"), None),
    (("N", "DH"), None),
    (("N", "DHZ"), None),
    (("N", "H"), None),
    (("N", "I"), None),
    (("N", "L"), None),
    (("N", "R"), None),
    (("N", "T"), None),
    (("R", "A"), None),
    (("R", "B"), None),
    (("R", "C"), None),
    (("R", "D"), None),
    (("R", "DH"), None),
    (("R", "DHZ"), None),
    (("R", "H"), None),
    (("R", "I"), None),
    (("R", "L"), None),
    (("R", "N"), None),
    (("R", "T"), None),
    (("T", "A"), None),
    (("T", "B"), None),
    (("T", "C"), None),
    (("T", "D"), None),
    (("T", "DH"), None),
    (("T", "DHZ"), None),
    (("T", "H"), None),
    (("T", "I"), None),
    (("T", "L"), None),
    (("T", "N"), None),
    (("T", "R"), None),
];

/// Python `MysqlWriter.CAPABILITIES`.
const CAPABILITIES: &[&str] = &[
    "foreign_keys",
    "table_constraints",
    "alter_column_type",
    "drop_constraint",
    "add_constraint",
    "conversion_loss_rule",
];

pub struct MysqlWriter;

impl MysqlWriter {
    pub fn cast_type(dtype: &str, size: Option<&str>) -> Result<String> {
        let size = size.filter(|size| !size.is_empty());
        if dtype == "N" {
            return Ok(match size {
                Some(size) => format!("DECIMAL({size})"),
                None => "DECIMAL".to_string(),
            });
        }
        if dtype == "A" || dtype == "C" {
            let length = size.map(|size| size.rsplit(':').next().unwrap_or_default().to_string());
            return Ok(match length.filter(|length| !length.is_empty()) {
                Some(length) => format!("CHAR({length})"),
                None => "CHAR".to_string(),
            });
        }
        CAST_TYPES
            .iter()
            .find(|(key, _)| *key == dtype)
            .map(|(_, cast)| cast.to_string())
            .ok_or_else(|| Error::SqlMigrationError(format!("KeyError: '{dtype}'")))
    }
}

impl BaseWriter for MysqlWriter {
    fn type_name(&self) -> &'static str {
        "MysqlWriter"
    }

    fn type_conversions(&self) -> TypeConversions {
        TYPE_CONVERSIONS
    }

    fn default_numeric_size(&self) -> Option<&'static str> {
        Some(NUMERIC_SIZE_WITHOUT_SIZE)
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

    fn create_db_sql(&self, dbname: &str, _encoding: &str) -> Result<String> {
        Ok(format!(
            "CREATE DATABASE {} CHARACTER SET utf8mb4;",
            self.quote_identifier(dbname)
        ))
    }

    fn create_schema_sql(&self, schema_name: &str) -> Result<String> {
        Ok(format!(
            "CREATE SCHEMA {};",
            self.quote_identifier(schema_name)
        ))
    }

    fn alter_column_sql(&self, column_name: &str, new_sql_type: &str) -> Result<String> {
        Ok(format!(
            "MODIFY COLUMN {} {new_sql_type}",
            self.quote_identifier(column_name)
        ))
    }

    fn conversion_cast_sql(
        &self,
        expression: &str,
        dtype: &str,
        size: Option<&str>,
    ) -> Result<String> {
        Ok(format!(
            "CAST({expression} AS {})",
            Self::cast_type(dtype, size)?
        ))
    }

    fn exact_conversion_sql(
        &self,
        column: &str,
        converted: &str,
        old_dtype: &str,
        old_size: Option<&str>,
        new_dtype: &str,
        _new_size: Option<&str>,
    ) -> Result<String> {
        let inverse_type = if TEXT_DTYPES.contains(&old_dtype) {
            "CHAR".to_string()
        } else {
            Self::cast_type(old_dtype, old_size)?
        };
        let inverse = format!("CAST({converted} AS {inverse_type})");
        let mut condition = if TEXT_DTYPES.contains(&old_dtype) {
            format!("BINARY {inverse} <=> BINARY {column}")
        } else {
            format!("{inverse} <=> {column}")
        };
        if let Some((_, (low, high))) = INTEGER_RANGES.iter().find(|(key, _)| *key == new_dtype) {
            condition = format!("{converted} BETWEEN {low} AND {high} AND {condition}");
        }
        Ok(format!(
            "(CASE WHEN {column} IS NULL OR ({condition}) THEN 1 ELSE 0 END) = 1"
        ))
    }

    fn set_lost_values_null_sql(
        &self,
        full_table: &str,
        column: &str,
        exact: &str,
    ) -> Result<Vec<String>> {
        Ok(vec![
            "SET @asq_sql_mode = @@SESSION.sql_mode".to_string(),
            "SET SESSION sql_mode = REPLACE(REPLACE(@@SESSION.sql_mode, 'STRICT_TRANS_TABLES', ''), 'STRICT_ALL_TABLES', '')".to_string(),
            format!("UPDATE {full_table} SET {column} = NULL WHERE NOT ({exact})"),
            "SET SESSION sql_mode = @asq_sql_mode".to_string(),
        ])
    }

    fn change_column_type_sql(
        &self,
        column_name: &str,
        dtype: &str,
        size: Option<&str>,
        notnull: bool,
        default: Option<&str>,
    ) -> Result<String> {
        let definition =
            self.column_sql_definition(column_name, dtype, size, notnull, default, None, None)?;
        Ok(format!("MODIFY COLUMN {definition}"))
    }

    fn count_check_sql(&self, check: &str, expected: i64, message: &str) -> Result<String> {
        let literal = message.replace('\'', "''");
        Ok(format!(
            "SELECT IF(({check}) <> {expected}, UUID_TO_BIN('{literal}'), 0)"
        ))
    }

    fn alter_column_with_conversion_sql(
        &self,
        column_name: &str,
        _new_sql_type: &str,
        _conversion_expression: &str,
    ) -> Result<String> {
        Err(Error::SqlMigrationError(format!(
            "MySQL has no USING clause for type conversions (column {})",
            self.quote_identifier(column_name)
        )))
    }

    fn add_not_null_sql(&self, column_name: &str) -> Result<String> {
        Err(Error::SqlMigrationError(format!(
            "MySQL cannot add NOT NULL without the full column definition (column {})",
            self.quote_identifier(column_name)
        )))
    }

    fn drop_not_null_sql(&self, column_name: &str) -> Result<String> {
        Err(Error::SqlMigrationError(format!(
            "MySQL cannot drop NOT NULL without the full column definition (column {})",
            self.quote_identifier(column_name)
        )))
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

    fn drop_constraint_sql(&self, constraint_name: &str) -> Result<String> {
        Ok(format!(
            "DROP CONSTRAINT {}",
            self.quote_identifier(constraint_name)
        ))
    }

    fn foreign_key_sql(
        &self,
        fk_name: &str,
        columns: &[String],
        related_table: &str,
        related_schema: &str,
        related_columns: &[String],
        on_delete: Option<&str>,
        on_update: Option<&str>,
        _deferrable: bool,
        _initially_deferred: bool,
    ) -> Result<String> {
        let q = |name: &str| self.quote_identifier(name);
        let columns_str = columns
            .iter()
            .map(|col| q(col))
            .collect::<Vec<_>>()
            .join(", ");
        let related_columns_str = related_columns
            .iter()
            .map(|col| q(col))
            .collect::<Vec<_>>()
            .join(", ");
        let on_delete_str = on_delete
            .filter(|text| !text.is_empty())
            .map(|action| format!(" ON DELETE {action}"))
            .unwrap_or_default();
        let on_update_str = on_update
            .filter(|text| !text.is_empty())
            .map(|action| format!(" ON UPDATE {action}"))
            .unwrap_or_default();
        Ok(format!(
            "CONSTRAINT {} FOREIGN KEY ({columns_str}) REFERENCES {}.{} ({related_columns_str}){on_delete_str}{on_update_str}",
            q(fk_name),
            q(related_schema),
            q(related_table)
        ))
    }

    fn drop_index_sql(
        &self,
        schema_name: &str,
        table_name: &str,
        index_name: &str,
    ) -> Result<String> {
        let q = |name: &str| self.quote_identifier(name);
        Ok(format!(
            "DROP INDEX {} ON {}.{};",
            q(index_name),
            q(schema_name),
            q(table_name)
        ))
    }

    fn rename_index_sql(
        &self,
        schema_name: &str,
        table_name: &str,
        old_name: &str,
        new_name: &str,
    ) -> Result<Option<String>> {
        let q = |name: &str| self.quote_identifier(name);
        Ok(Some(format!(
            "ALTER TABLE {}.{} RENAME INDEX {} TO {};",
            q(schema_name),
            q(table_name),
            q(old_name),
            q(new_name)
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
        _where: Option<&str>,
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
        let full_table_name = format!("{}.{}", q(schema_name), q(table_name));
        let unique_clause = if unique { " UNIQUE " } else { " " };
        Ok(format!(
            "CREATE{unique_clause}INDEX {} ON {full_table_name} ({column_list});",
            q(index_name.unwrap_or("None"))
        ))
    }

    fn drop_table_pkey_sql(&self, schema_name: &str, table_name: &str) -> Result<String> {
        Ok(format!(
            "ALTER TABLE {} DROP PRIMARY KEY;",
            self.table_fullname(schema_name, table_name)
        ))
    }

    fn add_table_pkey_sql(
        &self,
        schema_name: &str,
        table_name: &str,
        pkeys: &str,
    ) -> Result<String> {
        let full_table = self.table_fullname(schema_name, table_name);
        let columns = pkeys
            .split(',')
            .map(|col| self.quote_identifier(col))
            .collect::<Vec<_>>()
            .join(",");
        Ok(format!(
            "ALTER TABLE {full_table} ADD PRIMARY KEY ({columns});"
        ))
    }

    fn comment_on_column_sql(
        &self,
        _schema_name: &str,
        _table_name: &str,
        _column_name: &str,
        _comment: Option<&str>,
    ) -> Result<String> {
        Err(Error::SqlMigrationError(
            "MySQL dialect does not emit column comments".to_string(),
        ))
    }

    fn comment_on_table_sql(
        &self,
        _schema_name: &str,
        _table_name: &str,
        _comment: Option<&str>,
    ) -> Result<String> {
        Err(Error::SqlMigrationError(
            "MySQL dialect does not emit table comments".to_string(),
        ))
    }

    fn create_extension_sql(&self, _extension_name: &str) -> Result<String> {
        Err(Error::SqlMigrationError(
            "MySQL has no extensions".to_string(),
        ))
    }
}
