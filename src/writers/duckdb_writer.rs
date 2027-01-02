//! Python `writers.duckdb_writer`: DuckDB SQL writer.

use crate::exceptions::{Error, Result};
use crate::sql::quote_identifier;
use crate::structures::strings;
use crate::writers::base_writer::{BaseWriter, TypeConversions, NUMERIC_SIZE_WITHOUT_SIZE};
use serde_json::{Map, Value};

const TEXT_DTYPES: [&str; 6] = ["A", "C", "P", "T", "X", "Z"];

/// Python `REV_TYPES_DICT`: the text dtypes map to `VARCHAR`.
const REV_TYPES_DICT: &[(&str, &str)] = &[
    ("B", "BOOLEAN"),
    ("D", "DATE"),
    ("DH", "TIMESTAMP"),
    ("DHZ", "TIMESTAMP WITH TIME ZONE"),
    ("H", "TIME"),
    ("HZ", "TIME WITH TIME ZONE"),
    ("I", "INTEGER"),
    ("L", "BIGINT"),
    ("N", "DECIMAL"),
    ("O", "BLOB"),
    ("R", "FLOAT"),
    ("serial", "BIGINT"),
    ("jsonb", "JSON"),
    ("A", "VARCHAR"),
    ("C", "VARCHAR"),
    ("P", "VARCHAR"),
    ("T", "VARCHAR"),
    ("X", "VARCHAR"),
    ("Z", "VARCHAR"),
];

/// Python `TYPE_CONVERSIONS`: every pair of distinct dtypes of `CONVERTIBLE`
/// (`B D DH DHZ H I L N R T`) converts with `TRY_CAST`.
const TYPE_CONVERSIONS: TypeConversions = &[
    (
        ("B", "D"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("B", "DH"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("B", "DHZ"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("B", "H"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("B", "I"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("B", "L"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("B", "N"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("B", "R"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("B", "T"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("D", "B"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("D", "DH"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("D", "DHZ"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("D", "H"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("D", "I"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("D", "L"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("D", "N"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("D", "R"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("D", "T"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("DH", "B"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("DH", "D"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("DH", "DHZ"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("DH", "H"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("DH", "I"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("DH", "L"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("DH", "N"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("DH", "R"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("DH", "T"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("DHZ", "B"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("DHZ", "D"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("DHZ", "DH"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("DHZ", "H"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("DHZ", "I"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("DHZ", "L"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("DHZ", "N"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("DHZ", "R"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("DHZ", "T"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("H", "B"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("H", "D"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("H", "DH"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("H", "DHZ"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("H", "I"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("H", "L"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("H", "N"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("H", "R"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("H", "T"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("I", "B"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("I", "D"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("I", "DH"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("I", "DHZ"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("I", "H"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("I", "L"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("I", "N"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("I", "R"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("I", "T"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("L", "B"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("L", "D"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("L", "DH"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("L", "DHZ"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("L", "H"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("L", "I"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("L", "N"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("L", "R"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("L", "T"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("N", "B"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("N", "D"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("N", "DH"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("N", "DHZ"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("N", "H"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("N", "I"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("N", "L"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("N", "R"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("N", "T"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("R", "B"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("R", "D"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("R", "DH"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("R", "DHZ"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("R", "H"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("R", "I"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("R", "L"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("R", "N"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("R", "T"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("T", "B"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("T", "D"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("T", "DH"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("T", "DHZ"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("T", "H"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("T", "I"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("T", "L"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("T", "N"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
    (
        ("T", "R"),
        Some("TRY_CAST({column_name} AS {new_sql_type})"),
    ),
];

/// Python `DuckdbWriter.CAPABILITIES`.
const CAPABILITIES: &[&str] = &[
    "foreign_keys",
    "inline_foreign_keys",
    "unique_constraints",
    "comments",
    "alter_column_type",
    "conversion_loss_rule",
    "serial_sequence",
];

pub fn serial_sequence_name(schema_name: &str, table_name: &str, column_name: &str) -> String {
    format!(
        "{}.{}",
        quote_identifier(schema_name),
        quote_identifier(&format!("{table_name}_{column_name}_seq"))
    )
}

pub fn serial_default(schema_name: &str, table_name: &str, column_name: &str) -> String {
    let literal = serial_sequence_name(schema_name, table_name, column_name).replace('\'', "''");
    format!("nextval('{literal}')")
}

pub struct DuckdbWriter;

impl DuckdbWriter {
    fn comment_literal(comment: Option<&str>) -> String {
        match comment {
            None => "NULL".to_string(),
            Some(comment) => format!("'{}'", comment.replace('\'', "''")),
        }
    }
}

impl BaseWriter for DuckdbWriter {
    fn type_name(&self) -> &'static str {
        "DuckdbWriter"
    }

    fn type_conversions(&self) -> TypeConversions {
        TYPE_CONVERSIONS
    }

    fn alter_using(&self) -> bool {
        true
    }

    fn capabilities(&self) -> &'static [&'static str] {
        CAPABILITIES
    }

    fn text_size_stored(&self) -> bool {
        false
    }

    fn default_numeric_size(&self) -> Option<&'static str> {
        Some(NUMERIC_SIZE_WITHOUT_SIZE)
    }

    fn column_sql_type(&self, dtype: &str, size: Option<&str>) -> Result<String> {
        if TEXT_DTYPES.contains(&dtype) {
            return Ok("VARCHAR".to_string());
        }
        if dtype == "N" {
            let size = size
                .filter(|size| !size.is_empty())
                .unwrap_or(NUMERIC_SIZE_WITHOUT_SIZE);
            return Ok(format!("DECIMAL({size})"));
        }
        REV_TYPES_DICT
            .iter()
            .find(|(key, _)| *key == dtype)
            .map(|(_, sql_type)| sql_type.to_string())
            .ok_or_else(|| {
                Error::SqlMigrationError(format!("dtype {dtype} is not supported by DuckDB"))
            })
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
        if generated_expression.is_some_and(|text| !text.is_empty()) {
            return Err(Error::SqlMigrationError(
                "Generated columns are not supported by the DuckDB migration".to_string(),
            ));
        }
        let mut parts = vec![format!(
            "{} {}",
            self.quote_identifier(column_name),
            self.column_sql_type(dtype, size)?
        )];
        if let Some(default) = default.filter(|text| !text.is_empty()) {
            parts.push(format!("DEFAULT {default}"));
        }
        if notnull {
            parts.push("NOT NULL".to_string());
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

    fn create_db_sql(&self, _dbname: &str, _encoding: &str) -> Result<String> {
        Ok("SELECT 1;".to_string())
    }

    fn create_schema_sql(&self, schema_name: &str) -> Result<String> {
        Ok(format!(
            "CREATE SCHEMA {};",
            self.quote_identifier(schema_name)
        ))
    }

    fn alter_column_sql(&self, column_name: &str, new_sql_type: &str) -> Result<String> {
        Ok(format!(
            "ALTER COLUMN {} TYPE {new_sql_type}",
            self.quote_identifier(column_name)
        ))
    }

    fn alter_column_with_conversion_sql(
        &self,
        column_name: &str,
        new_sql_type: &str,
        conversion_expression: &str,
    ) -> Result<String> {
        Ok(format!(
            "ALTER COLUMN {} TYPE {new_sql_type} USING {conversion_expression}",
            self.quote_identifier(column_name)
        ))
    }

    fn add_not_null_sql(&self, column_name: &str) -> Result<String> {
        Ok(format!(
            "ALTER COLUMN {} SET NOT NULL",
            self.quote_identifier(column_name)
        ))
    }

    fn drop_not_null_sql(&self, column_name: &str) -> Result<String> {
        Ok(format!(
            "ALTER COLUMN {} DROP NOT NULL",
            self.quote_identifier(column_name)
        ))
    }

    fn constraint_sql(
        &self,
        constraint_name: &str,
        constraint_type: &str,
        columns: Option<&[String]>,
        check_clause: Option<&str>,
    ) -> Result<String> {
        if constraint_type == "CHECK" && constraint_name.starts_with("days_") {
            if let Some(clause) = check_clause {
                return Ok(format!(
                    "CONSTRAINT {} CHECK ({clause})",
                    self.quote_identifier(constraint_name)
                ));
            }
        }
        if constraint_type != "UNIQUE" {
            return Err(Error::SqlMigrationError(format!(
                "{constraint_type} constraints are not supported by the DuckDB migration"
            )));
        }
        let columns_sql = columns
            .unwrap_or_default()
            .iter()
            .map(|column| self.quote_identifier(column))
            .collect::<Vec<_>>()
            .join(", ");
        Ok(format!(
            "CONSTRAINT {} UNIQUE ({columns_sql})",
            self.quote_identifier(constraint_name)
        ))
    }

    fn drop_constraint_sql(&self, _constraint_name: &str) -> Result<String> {
        Err(Error::SqlMigrationError(
            "DROP CONSTRAINT is not supported by DuckDB".to_string(),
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
        for action in [on_delete, on_update].into_iter().flatten() {
            if !action.is_empty() && action.to_uppercase() != "NO ACTION" {
                return Err(Error::SqlMigrationError(format!(
                    "Foreign key action {action} is not supported by DuckDB"
                )));
            }
        }
        let q = |name: &str| self.quote_identifier(name);
        let local = columns
            .iter()
            .map(|column| q(column))
            .collect::<Vec<_>>()
            .join(", ");
        let remote = related_columns
            .iter()
            .map(|column| q(column))
            .collect::<Vec<_>>()
            .join(", ");
        Ok(format!(
            "CONSTRAINT {} FOREIGN KEY ({local}) REFERENCES {}.{} ({remote})",
            q(fk_name),
            q(related_schema),
            q(related_table)
        ))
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
            Value::Object(map) => map
                .iter()
                .map(
                    |(column, order)| match order.as_str().filter(|text| !text.is_empty()) {
                        Some(order) => format!("{} {order}", q(column)),
                        None => q(column),
                    },
                )
                .collect::<Vec<_>>()
                .join(", "),
            _ => strings(columns)
                .iter()
                .map(|column| q(column))
                .collect::<Vec<_>>()
                .join(", "),
        };
        let unique_clause = if unique { " UNIQUE " } else { " " };
        Ok(format!(
            "CREATE{unique_clause}INDEX {} ON {} ({column_list});",
            q(index_name.unwrap_or("None")),
            self.table_fullname(schema_name, table_name)
        ))
    }

    fn drop_table_pkey_sql(&self, _schema_name: &str, _table_name: &str) -> Result<String> {
        Err(Error::SqlMigrationError(
            "Dropping a primary key is not supported by DuckDB".to_string(),
        ))
    }

    fn add_table_pkey_sql(
        &self,
        _schema_name: &str,
        _table_name: &str,
        _pkeys: &str,
    ) -> Result<String> {
        Err(Error::SqlMigrationError(
            "Changing a primary key is not supported by the DuckDB migration".to_string(),
        ))
    }

    fn create_serial_sequence_sql(
        &self,
        schema_name: &str,
        table_name: &str,
        column_name: &str,
    ) -> Result<String> {
        Ok(format!(
            "CREATE SEQUENCE {}",
            serial_sequence_name(schema_name, table_name, column_name)
        ))
    }

    fn drop_serial_sequence_sql(
        &self,
        schema_name: &str,
        table_name: &str,
        column_name: &str,
    ) -> Result<String> {
        Ok(format!(
            "DROP SEQUENCE {}",
            serial_sequence_name(schema_name, table_name, column_name)
        ))
    }

    fn serial_default(
        &self,
        schema_name: &str,
        table_name: &str,
        column_name: &str,
    ) -> Result<String> {
        Ok(serial_default(schema_name, table_name, column_name))
    }

    fn create_extension_sql(&self, _extension_name: &str) -> Result<String> {
        Err(Error::SqlMigrationError(
            "Extensions are not managed by the DuckDB migration".to_string(),
        ))
    }

    fn comment_on_column_sql(
        &self,
        schema_name: &str,
        table_name: &str,
        column_name: &str,
        comment: Option<&str>,
    ) -> Result<String> {
        Ok(format!(
            "COMMENT ON COLUMN {}.{} IS {}",
            self.table_fullname(schema_name, table_name),
            self.quote_identifier(column_name),
            Self::comment_literal(comment)
        ))
    }

    fn comment_on_table_sql(
        &self,
        schema_name: &str,
        table_name: &str,
        comment: Option<&str>,
    ) -> Result<String> {
        Ok(format!(
            "COMMENT ON TABLE {} IS {}",
            self.table_fullname(schema_name, table_name),
            Self::comment_literal(comment)
        ))
    }

    fn count_check_sql(&self, check: &str, expected: i64, message: &str) -> Result<String> {
        let literal = message.replace('\'', "''");
        Ok(format!(
            "SELECT CASE WHEN ({check}) <> {expected} THEN error('{literal}') END"
        ))
    }
}
