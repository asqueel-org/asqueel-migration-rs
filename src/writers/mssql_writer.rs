//! Python `writers.mssql_writer`: SQL Server SQL writer.

use crate::exceptions::{Error, Result};
use crate::structures::strings;
use crate::writers::base_writer::{BaseWriter, TypeConversions, NUMERIC_SIZE_WITHOUT_SIZE};
use crate::writers::pg_writer::rev_types_dict;
use serde_json::{Map, Value};

const REV_TYPES_DICT: &[(&str, &str)] = &[
    ("A", "nvarchar"),
    ("B", "bit"),
    ("C", "nchar"),
    ("D", "date"),
    ("DH", "datetime2"),
    ("DHZ", "datetimeoffset"),
    ("H", "time"),
    ("I", "int"),
    ("L", "bigint"),
    ("N", "numeric"),
    ("O", "varbinary(max)"),
    ("R", "float"),
    ("T", "nvarchar(max)"),
    ("jsonb", "nvarchar(max)"),
    ("serial", "int IDENTITY(1,1)"),
];

const TEXT_DTYPES: [&str; 3] = ["A", "C", "T"];

/// Python `TYPE_CONVERSIONS = dict.fromkeys(CONVERSION_PAIRS, True)`.
/// `CONVERSION_PAIRS` holds the pairs of distinct dtypes of `TEXT_DTYPES`,
/// `NUMERIC_DTYPES` (`B I L N R`) and `TEMPORAL_DTYPES` (`D DH DHZ H`) where
/// one side is text, both are numeric, or both are temporal and the pair is
/// not `D`/`H`. `None` is the Rust form of the value `True`.
const TYPE_CONVERSIONS: TypeConversions = &[
    (("A", "C"), None),
    (("A", "T"), None),
    (("A", "B"), None),
    (("A", "I"), None),
    (("A", "L"), None),
    (("A", "N"), None),
    (("A", "R"), None),
    (("A", "D"), None),
    (("A", "DH"), None),
    (("A", "DHZ"), None),
    (("A", "H"), None),
    (("C", "A"), None),
    (("C", "T"), None),
    (("C", "B"), None),
    (("C", "I"), None),
    (("C", "L"), None),
    (("C", "N"), None),
    (("C", "R"), None),
    (("C", "D"), None),
    (("C", "DH"), None),
    (("C", "DHZ"), None),
    (("C", "H"), None),
    (("T", "A"), None),
    (("T", "C"), None),
    (("T", "B"), None),
    (("T", "I"), None),
    (("T", "L"), None),
    (("T", "N"), None),
    (("T", "R"), None),
    (("T", "D"), None),
    (("T", "DH"), None),
    (("T", "DHZ"), None),
    (("T", "H"), None),
    (("B", "A"), None),
    (("B", "C"), None),
    (("B", "T"), None),
    (("B", "I"), None),
    (("B", "L"), None),
    (("B", "N"), None),
    (("B", "R"), None),
    (("I", "A"), None),
    (("I", "C"), None),
    (("I", "T"), None),
    (("I", "B"), None),
    (("I", "L"), None),
    (("I", "N"), None),
    (("I", "R"), None),
    (("L", "A"), None),
    (("L", "C"), None),
    (("L", "T"), None),
    (("L", "B"), None),
    (("L", "I"), None),
    (("L", "N"), None),
    (("L", "R"), None),
    (("N", "A"), None),
    (("N", "C"), None),
    (("N", "T"), None),
    (("N", "B"), None),
    (("N", "I"), None),
    (("N", "L"), None),
    (("N", "R"), None),
    (("R", "A"), None),
    (("R", "C"), None),
    (("R", "T"), None),
    (("R", "B"), None),
    (("R", "I"), None),
    (("R", "L"), None),
    (("R", "N"), None),
    (("D", "A"), None),
    (("D", "C"), None),
    (("D", "T"), None),
    (("D", "DH"), None),
    (("D", "DHZ"), None),
    (("DH", "A"), None),
    (("DH", "C"), None),
    (("DH", "T"), None),
    (("DH", "D"), None),
    (("DH", "DHZ"), None),
    (("DH", "H"), None),
    (("DHZ", "A"), None),
    (("DHZ", "C"), None),
    (("DHZ", "T"), None),
    (("DHZ", "D"), None),
    (("DHZ", "DH"), None),
    (("DHZ", "H"), None),
    (("H", "A"), None),
    (("H", "C"), None),
    (("H", "T"), None),
    (("H", "DH"), None),
    (("H", "DHZ"), None),
];

/// Python `MssqlWriter.CAPABILITIES`.
const CAPABILITIES: &[&str] = &[
    "foreign_keys",
    "table_constraints",
    "index_where",
    "alter_column_type",
    "drop_constraint",
    "add_constraint",
    "conversion_loss_rule",
];

pub struct MssqlWriter;

impl MssqlWriter {
    fn fk_action<'a>(&self, action: &'a str) -> &'a str {
        if action.to_uppercase() == "RESTRICT" {
            return "NO ACTION";
        }
        action
    }
}

impl BaseWriter for MssqlWriter {
    fn type_name(&self) -> &'static str {
        "MssqlWriter"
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

    fn add_column_sql(&self, column_definition: &str) -> Result<String> {
        Ok(format!("ADD {column_definition}"))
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
            parts.push(format!("AS ({generated_expression})"));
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
            "CREATE DATABASE {};",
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
            "ALTER COLUMN {} {new_sql_type}",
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
            "TRY_CAST({expression} AS {})",
            self.column_sql_type(dtype, size)?
        ))
    }

    fn exact_conversion_sql(
        &self,
        column: &str,
        converted: &str,
        old_dtype: &str,
        old_size: Option<&str>,
        _new_dtype: &str,
        _new_size: Option<&str>,
    ) -> Result<String> {
        let inverse = format!(
            "CAST({converted} AS {})",
            self.column_sql_type(old_dtype, old_size)?
        );
        let condition = if TEXT_DTYPES.contains(&old_dtype) {
            format!(
                "{inverse} COLLATE Latin1_General_BIN2 = {column} COLLATE Latin1_General_BIN2 AND DATALENGTH({inverse}) = DATALENGTH({column})"
            )
        } else {
            format!("{inverse} = {column}")
        };
        Ok(format!(
            "(CASE WHEN {column} IS NULL OR ({converted} IS NOT NULL AND {condition}) THEN 1 ELSE 0 END) = 1"
        ))
    }

    fn change_column_type_sql(
        &self,
        column_name: &str,
        dtype: &str,
        size: Option<&str>,
        notnull: bool,
        _default: Option<&str>,
    ) -> Result<String> {
        let nullability = if notnull { "NOT NULL" } else { "NULL" };
        Ok(format!(
            "ALTER COLUMN {} {} {nullability}",
            self.quote_identifier(column_name),
            self.column_sql_type(dtype, size)?
        ))
    }

    fn count_check_sql(&self, check: &str, expected: i64, message: &str) -> Result<String> {
        let literal = message.replace('\'', "''");
        Ok(format!(
            "IF ({check}) <> {expected} THROW 50000, N'{literal}', 1"
        ))
    }

    fn alter_column_with_conversion_sql(
        &self,
        _column_name: &str,
        _new_sql_type: &str,
        _conversion_expression: &str,
    ) -> Result<String> {
        Err(Error::SqlMigrationError(
            "MSSQL does not support ALTER COLUMN with a conversion expression".to_string(),
        ))
    }

    fn add_not_null_sql(&self, _column_name: &str) -> Result<String> {
        Err(Error::SqlMigrationError(
            "MSSQL ALTER COLUMN requires the full type; NOT NULL toggle is not expressible here"
                .to_string(),
        ))
    }

    fn drop_not_null_sql(&self, _column_name: &str) -> Result<String> {
        Err(Error::SqlMigrationError(
            "MSSQL ALTER COLUMN requires the full type; NOT NULL toggle is not expressible here"
                .to_string(),
        ))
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
            .map(|action| format!(" ON DELETE {}", self.fk_action(action)))
            .unwrap_or_default();
        let on_update_str = on_update
            .filter(|text| !text.is_empty())
            .map(|action| format!(" ON UPDATE {}", self.fk_action(action)))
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
        let full_table_name = format!("{}.{}", q(schema_name), q(table_name));
        let unique_clause = if unique { " UNIQUE " } else { " " };
        let sql = format!(
            "CREATE{unique_clause}INDEX {} ON {full_table_name} ({column_list})",
            q(index_name.unwrap_or("None"))
        );
        let tail = if where_clause.is_empty() {
            String::new()
        } else {
            format!(" {where_clause}")
        };
        Ok(sql + &tail + ";")
    }

    fn drop_table_pkey_sql(&self, schema_name: &str, table_name: &str) -> Result<String> {
        let full_table = self.table_fullname(schema_name, table_name);
        let constraint = self.quote_identifier(&format!("{table_name}_pkey"));
        Ok(format!(
            "ALTER TABLE {full_table} DROP CONSTRAINT {constraint};"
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
            .map(|col| self.quote_identifier(col.trim()))
            .collect::<Vec<_>>()
            .join(", ");
        let constraint = self.quote_identifier(&format!("{table_name}_pkey"));
        Ok(format!(
            "ALTER TABLE {full_table} ADD CONSTRAINT {constraint} PRIMARY KEY ({columns});"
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
            "MSSQL dialect does not support column comments".to_string(),
        ))
    }

    fn comment_on_table_sql(
        &self,
        _schema_name: &str,
        _table_name: &str,
        _comment: Option<&str>,
    ) -> Result<String> {
        Err(Error::SqlMigrationError(
            "MSSQL dialect does not support table comments".to_string(),
        ))
    }

    fn create_extension_sql(&self, _extension_name: &str) -> Result<String> {
        Err(Error::SqlMigrationError(
            "MSSQL dialect does not support extensions".to_string(),
        ))
    }
}
