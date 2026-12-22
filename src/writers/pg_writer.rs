//! Python `writers.pg_writer`: PostgreSQL SQL writer.

use crate::exceptions::{Error, Result};
use crate::python::{python_bool, python_str};
use crate::structures::{strings, validate_opclasses, vector_dimension};
use crate::writers::base_writer::{BaseWriter, TypeConversions};
use serde_json::{Map, Value};

const REV_TYPES_DICT: &[(&str, &str)] = &[
    ("A", "character varying"),
    ("B", "boolean"),
    ("C", "character"),
    ("D", "date"),
    ("DH", "timestamp without time zone"),
    ("DHZ", "timestamp with time zone"),
    ("DT", "interval"),
    ("H", "time without time zone"),
    ("HZ", "time with time zone"),
    ("I", "integer"),
    ("L", "bigint"),
    ("M", "money"),
    ("N", "numeric"),
    ("O", "bytea"),
    ("P", "text"),
    ("R", "real"),
    ("T", "text"),
    ("TSV", "tsvector"),
    ("VEC", "vector"),
    ("X", "text"),
    ("Z", "text"),
    ("jsonb", "jsonb"),
    ("serial", "serial8"),
    ("serial4", "serial4"),
];

/// Python `PG_TYPE_CONVERSIONS`: `BASE_TYPE_CONVERSIONS` followed by the PostgreSQL expressions.
pub const PG_TYPE_CONVERSIONS: TypeConversions = &[
    (("A", "T"), None),
    (("A", "C"), None),
    (("A", "X"), None),
    (("A", "Z"), None),
    (("A", "P"), None),
    (("T", "A"), None),
    (("T", "C"), None),
    (("T", "X"), None),
    (("T", "Z"), None),
    (("T", "P"), None),
    (("C", "A"), None),
    (("C", "T"), None),
    (("C", "X"), None),
    (("C", "Z"), None),
    (("C", "P"), None),
    (("I", "L"), None),
    (("I", "N"), None),
    (("B", "I"), None),
    (("N", "I"), None),
    (("N", "L"), None),
    (("N", "R"), None),
    (("L", "I"), None),
    (("L", "N"), None),
    (("L", "R"), None),
    (("D", "DH"), None),
    (("D", "DHZ"), None),
    (("DH", "D"), None),
    (("DH", "DHZ"), None),
    (("DHZ", "D"), None),
    (("DHZ", "DH"), None),
    (
        ("T", "DH"),
        Some(
            r#"CASE WHEN {column_name} IS NULL THEN NULL WHEN {column_name} ~ '^[0-9]{{4}}-[0-9]{{2}}-[0-9]{{2}}' THEN {column_name}::timestamp ELSE NULL END"#,
        ),
    ),
    (
        ("T", "DHZ"),
        Some(
            r#"CASE WHEN {column_name} IS NULL THEN NULL WHEN {column_name} ~ '^[0-9]{{4}}-[0-9]{{2}}-[0-9]{{2}}' THEN {column_name}::timestamp with time zone ELSE NULL END"#,
        ),
    ),
    (
        ("A", "DH"),
        Some(
            r#"CASE WHEN {column_name} IS NULL THEN NULL WHEN {column_name} ~ '^[0-9]{{4}}-[0-9]{{2}}-[0-9]{{2}}' THEN {column_name}::timestamp ELSE NULL END"#,
        ),
    ),
    (
        ("A", "DHZ"),
        Some(
            r#"CASE WHEN {column_name} IS NULL THEN NULL WHEN {column_name} ~ '^[0-9]{{4}}-[0-9]{{2}}-[0-9]{{2}}' THEN {column_name}::timestamp with time zone ELSE NULL END"#,
        ),
    ),
    (
        ("T", "D"),
        Some(
            r#"CASE WHEN {column_name} IS NULL THEN NULL WHEN {column_name} ~ '^[0-9]{{4}}-[0-9]{{2}}-[0-9]{{2}}' THEN {column_name}::date ELSE NULL END"#,
        ),
    ),
    (
        ("A", "D"),
        Some(
            r#"CASE WHEN {column_name} IS NULL THEN NULL WHEN {column_name} ~ '^[0-9]{{4}}-[0-9]{{2}}-[0-9]{{2}}' THEN {column_name}::date ELSE NULL END"#,
        ),
    ),
    (
        ("C", "D"),
        Some(
            r#"CASE WHEN {column_name} IS NULL THEN NULL WHEN TRIM({column_name}) ~ '^[0-9]{{4}}-[0-9]{{2}}-[0-9]{{2}}' THEN TRIM({column_name})::date ELSE NULL END"#,
        ),
    ),
    (
        ("T", "H"),
        Some(
            r#"CASE WHEN {column_name} IS NULL THEN NULL WHEN {column_name} ~ '^[0-9]{{2}}:[0-9]{{2}}' THEN {column_name}::time ELSE NULL END"#,
        ),
    ),
    (
        ("A", "H"),
        Some(
            r#"CASE WHEN {column_name} IS NULL THEN NULL WHEN {column_name} ~ '^[0-9]{{2}}:[0-9]{{2}}' THEN {column_name}::time ELSE NULL END"#,
        ),
    ),
    (
        ("T", "N"),
        Some(
            r#"CASE WHEN {column_name} IS NULL THEN NULL WHEN {column_name} ~ '^-?[0-9]+(\.[0-9]+)?$' THEN {column_name}::numeric ELSE NULL END"#,
        ),
    ),
    (
        ("A", "N"),
        Some(
            r#"CASE WHEN {column_name} IS NULL THEN NULL WHEN {column_name} ~ '^-?[0-9]+(\.[0-9]+)?$' THEN {column_name}::numeric ELSE NULL END"#,
        ),
    ),
    (
        ("C", "N"),
        Some(
            r#"CASE WHEN {column_name} IS NULL THEN NULL WHEN TRIM({column_name}) ~ '^-?[0-9]+(\.[0-9]+)?$' THEN TRIM({column_name})::numeric ELSE NULL END"#,
        ),
    ),
    (
        ("T", "I"),
        Some(
            r#"CASE WHEN {column_name} IS NULL THEN NULL WHEN {column_name} ~ '^-?[0-9]+$' THEN {column_name}::integer ELSE NULL END"#,
        ),
    ),
    (
        ("A", "I"),
        Some(
            r#"CASE WHEN {column_name} IS NULL THEN NULL WHEN {column_name} ~ '^-?[0-9]+$' THEN {column_name}::integer ELSE NULL END"#,
        ),
    ),
    (
        ("C", "I"),
        Some(
            r#"CASE WHEN {column_name} IS NULL THEN NULL WHEN TRIM({column_name}) ~ '^-?[0-9]+$' THEN TRIM({column_name})::integer ELSE NULL END"#,
        ),
    ),
    (
        ("T", "L"),
        Some(
            r#"CASE WHEN {column_name} IS NULL THEN NULL WHEN {column_name} ~ '^-?[0-9]+$' THEN {column_name}::bigint ELSE NULL END"#,
        ),
    ),
    (
        ("A", "L"),
        Some(
            r#"CASE WHEN {column_name} IS NULL THEN NULL WHEN {column_name} ~ '^-?[0-9]+$' THEN {column_name}::bigint ELSE NULL END"#,
        ),
    ),
    (
        ("C", "L"),
        Some(
            r#"CASE WHEN {column_name} IS NULL THEN NULL WHEN TRIM({column_name}) ~ '^-?[0-9]+$' THEN TRIM({column_name})::bigint ELSE NULL END"#,
        ),
    ),
    (
        ("T", "B"),
        Some(
            r#"CASE WHEN {column_name} IS NULL THEN NULL WHEN LOWER({column_name}) IN ('true', 't', 'yes', 'y', '1') THEN TRUE WHEN LOWER({column_name}) IN ('false', 'f', 'no', 'n', '0', '') THEN FALSE ELSE NULL END"#,
        ),
    ),
    (
        ("A", "B"),
        Some(
            r#"CASE WHEN {column_name} IS NULL THEN NULL WHEN LOWER({column_name}) IN ('true', 't', 'yes', 'y', '1') THEN TRUE WHEN LOWER({column_name}) IN ('false', 'f', 'no', 'n', '0', '') THEN FALSE ELSE NULL END"#,
        ),
    ),
    (
        ("C", "B"),
        Some(
            r#"CASE WHEN {column_name} IS NULL THEN NULL WHEN LOWER(TRIM({column_name})) IN ('true', 't', 'yes', 'y', '1') THEN TRUE WHEN LOWER(TRIM({column_name})) IN ('false', 'f', 'no', 'n', '0', '') THEN FALSE ELSE NULL END"#,
        ),
    ),
    (
        ("R", "I"),
        Some(r#"CASE WHEN {column_name} IS NULL THEN NULL ELSE ROUND({column_name})::integer END"#),
    ),
    (
        ("R", "L"),
        Some(r#"CASE WHEN {column_name} IS NULL THEN NULL ELSE ROUND({column_name})::bigint END"#),
    ),
];

/// Python `BASE_TYPE_CONVERSIONS`: the first 30 pairs of `PG_TYPE_CONVERSIONS`.
pub const BASE_TYPE_CONVERSIONS: TypeConversions = PG_TYPE_CONVERSIONS.split_at(30).0;

/// Python `PgWriter.CAPABILITIES`.
const CAPABILITIES: &[&str] = &[
    "extensions",
    "event_triggers",
    "functions",
    "triggers",
    "comments",
    "serial4",
    "vector",
    "foreign_keys",
    "table_constraints",
    "fk_deferrable",
    "index_where",
    "index_method",
    "index_tablespace",
    "index_opclasses",
    "index_with_options",
    "alter_column_type",
    "drop_constraint",
    "add_constraint",
    "conversion_loss_rule",
];

/// Python `REV_TYPES_DICT[dtype]`.
pub fn rev_types_dict(table: &[(&str, &'static str)], dtype: &str) -> Result<&'static str> {
    table
        .iter()
        .find(|(key, _)| *key == dtype)
        .map(|(_, sql_type)| *sql_type)
        .ok_or_else(|| Error::SqlMigrationError(format!("KeyError: '{dtype}'")))
}

pub struct PgWriter;

impl PgWriter {
    fn program_literal(text: &str) -> String {
        format!("E'{}'", text.replace('\\', "\\\\").replace('\'', "''"))
    }

    fn function_name(&self, item: &Value) -> String {
        let attrs = &item["attributes"];
        let signature = attrs
            .get("identity_arguments")
            .unwrap_or(&attrs["arguments"]);
        let entity_name = python_str(&item["entity_name"]);
        let suffix = format!("({})", python_str(signature));
        let name = entity_name.strip_suffix(&suffix).unwrap_or(&entity_name);
        format!(
            "{}.{}",
            self.quote_identifier(&python_str(&item["schema_name"])),
            self.quote_identifier(name)
        )
    }

    fn comment_literal(&self, comment: Option<&str>) -> String {
        match comment {
            None => "NULL".to_string(),
            Some(comment) => format!("'{}'", comment.replace('\'', "''")),
        }
    }
}

impl BaseWriter for PgWriter {
    fn type_name(&self) -> &'static str {
        "PgWriter"
    }

    fn type_conversions(&self) -> TypeConversions {
        PG_TYPE_CONVERSIONS
    }

    fn alter_using(&self) -> bool {
        true
    }

    fn capabilities(&self) -> &'static [&'static str] {
        CAPABILITIES
    }

    fn create_function_sql(&self, item: &Value, replace: bool) -> Result<String> {
        let a = &item["attributes"];
        let verb = if replace {
            "CREATE OR REPLACE"
        } else {
            "CREATE"
        };
        Ok(format!(
            "{verb} FUNCTION {}({}) RETURNS {} LANGUAGE {} {} SECURITY {} AS {};",
            self.function_name(item),
            python_str(&a["arguments"]),
            python_str(&a["return_type"]),
            self.quote_identifier(&python_str(&a["language"])),
            python_str(&a["volatility"]),
            python_str(&a["security"]),
            Self::program_literal(&python_str(&a["body"]))
        ))
    }

    fn alter_function_sql(&self, item: &Value) -> Result<String> {
        let a = &item["attributes"];
        let signature = a.get("identity_arguments").unwrap_or(&a["arguments"]);
        Ok(format!(
            "ALTER FUNCTION {}({}) {} SECURITY {};",
            self.function_name(item),
            python_str(signature),
            python_str(&a["volatility"]),
            python_str(&a["security"])
        ))
    }

    fn drop_function_sql(&self, item: &Value) -> Result<String> {
        let a = &item["attributes"];
        let signature = a.get("identity_arguments").unwrap_or(&a["arguments"]);
        Ok(format!(
            "DROP FUNCTION {}({});",
            self.function_name(item),
            python_str(signature)
        ))
    }

    fn drop_trigger_sql(&self, item: &Value) -> Result<String> {
        let q = |name: &Value| self.quote_identifier(&python_str(name));
        Ok(format!(
            "DROP TRIGGER {} ON {}.{};",
            q(&item["entity_name"]),
            q(&item["schema_name"]),
            q(&item["table_name"])
        ))
    }

    fn create_trigger_sql(&self, item: &Value) -> Result<String> {
        let q = |name: &Value| self.quote_identifier(&python_str(name));
        let a = &item["attributes"];
        let name = q(&item["entity_name"]);
        let target = format!("{}.{}", q(&item["schema_name"]), q(&item["table_name"]));
        let function = format!("{}.{}", q(&a["function_schema"]), q(&a["function_name"]));
        let events = strings(&a["events"]).join(" OR ");
        let args = strings(&a["arguments"])
            .iter()
            .map(|arg| Self::program_literal(arg))
            .collect::<Vec<_>>()
            .join(", ");
        let when = match a.get("condition") {
            Some(condition) if python_bool(condition) => {
                format!(" WHEN ({})", python_str(condition))
            }
            _ => String::new(),
        };
        let mut sql = format!(
            "CREATE TRIGGER {name} {} {events} ON {target} FOR EACH {}{when} EXECUTE FUNCTION {function}({args});",
            python_str(&a["timing"]),
            python_str(&a["for_each"])
        );
        let enabled = python_str(&a["enabled"]);
        if enabled != "O" {
            let mode = match enabled.as_str() {
                "D" => "DISABLE",
                "A" => "ENABLE ALWAYS",
                "R" => "ENABLE REPLICA",
                other => return Err(Error::SqlMigrationError(format!("KeyError: '{other}'"))),
            };
            sql.push_str(&format!("\nALTER TABLE {target} {mode} TRIGGER {name};"));
        }
        Ok(sql)
    }

    fn column_sql_type(&self, dtype: &str, size: Option<&str>) -> Result<String> {
        if dtype == "VEC" {
            let dimension = vector_dimension(&size.map_or(Value::Null, Value::from))?;
            return Ok(match dimension {
                Some(dimension) => format!("vector({dimension})"),
                None => "vector".to_string(),
            });
        }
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

    fn create_db_sql(&self, dbname: &str, encoding: &str) -> Result<String> {
        Ok(format!(
            "CREATE DATABASE {} ENCODING '{encoding}';",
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
            "DROP CONSTRAINT IF EXISTS {}",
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
        deferrable: bool,
        initially_deferred: bool,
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
        let deferrable_str = if deferrable { " DEFERRABLE" } else { "" };
        let initially_deferred_str = if deferrable && initially_deferred {
            " INITIALLY DEFERRED"
        } else {
            ""
        };
        Ok(format!(
            "CONSTRAINT {} FOREIGN KEY ({columns_str}) REFERENCES {}.{} ({related_columns_str}){on_delete_str}{on_update_str}{deferrable_str}{initially_deferred_str}",
            q(fk_name),
            q(related_schema),
            q(related_table)
        ))
    }

    fn rename_index_sql(
        &self,
        schema_name: &str,
        _table_name: &str,
        old_name: &str,
        new_name: &str,
    ) -> Result<Option<String>> {
        let q = |name: &str| self.quote_identifier(name);
        Ok(Some(format!(
            "ALTER INDEX {}.{} RENAME TO {};",
            q(schema_name),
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
        method: Option<&str>,
        with_options: Option<&Map<String, Value>>,
        tablespace: Option<&str>,
        where_: Option<&str>,
        opclasses: Option<&Map<String, Value>>,
    ) -> Result<String> {
        let empty = Map::new();
        let with_options = with_options.unwrap_or(&empty);
        let method = method.filter(|text| !text.is_empty()).unwrap_or("btree");
        let q = |name: &str| self.quote_identifier(name);
        let columns: Map<String, Value> = match columns {
            Value::Object(map) => map.clone(),
            // Python `dict.fromkeys(columns)`.
            _ => strings(columns)
                .into_iter()
                .map(|column| (column, Value::Null))
                .collect(),
        };
        let opclasses = opclasses.unwrap_or(&empty);
        let column_names: Vec<String> = columns.keys().cloned().collect();
        validate_opclasses(&column_names, &Value::Object(opclasses.clone()))?;
        let mut column_defs = Vec::new();
        for (column, order) in &columns {
            let mut parts = vec![q(column)];
            if let Some(opclass) = opclasses.get(column) {
                parts.push(
                    python_str(opclass)
                        .split('.')
                        .map(q)
                        .collect::<Vec<_>>()
                        .join("."),
                );
            }
            if let Some(order) = order.as_str().filter(|text| !text.is_empty()) {
                parts.push(order.to_string());
            }
            column_defs.push(parts.join(" "));
        }
        let column_list = column_defs.join(", ");
        let with_parts: Vec<String> = with_options
            .iter()
            .map(|(key, value)| format!("{key} = {}", python_str(value)))
            .collect();
        let with_clause = if with_parts.is_empty() {
            String::new()
        } else {
            format!("WITH ({})", with_parts.join(", "))
        };
        let tablespace_clause = tablespace
            .filter(|text| !text.is_empty())
            .map(|tablespace| format!("TABLESPACE {}", q(tablespace)))
            .unwrap_or_default();
        let where_clause = where_
            .filter(|text| !text.is_empty())
            .map(|condition| format!("WHERE {condition}"))
            .unwrap_or_default();
        let full_table_name = format!("{}.{}", q(schema_name), q(table_name));
        let unique_clause = if unique { " UNIQUE " } else { " " };
        let clauses = [
            format!(
                "CREATE{unique_clause}INDEX {} ON {full_table_name}",
                q(index_name.unwrap_or("None"))
            ),
            format!("USING {method} ({column_list})"),
            with_clause,
            tablespace_clause,
            where_clause,
        ];
        Ok(clauses
            .iter()
            .filter(|clause| !clause.is_empty())
            .cloned()
            .collect::<Vec<_>>()
            .join(" ")
            + ";")
    }

    fn drop_table_pkey_sql(&self, schema_name: &str, table_name: &str) -> Result<String> {
        let full_table = self.table_fullname(schema_name, table_name);
        let constraint = self.quote_identifier(&format!("{table_name}_pkey"));
        Ok(format!(
            "ALTER TABLE {full_table} DROP CONSTRAINT IF EXISTS {constraint};"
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

    fn count_check_sql(&self, check: &str, expected: i64, message: &str) -> Result<String> {
        let literal = message.replace('\'', "''");
        Ok(format!(
            "DO $asq$ BEGIN IF ({check}) <> {expected} THEN RAISE EXCEPTION '{literal}'; END IF; END $asq$"
        ))
    }

    fn comment_on_column_sql(
        &self,
        schema_name: &str,
        table_name: &str,
        column_name: &str,
        comment: Option<&str>,
    ) -> Result<String> {
        let value = self.comment_literal(comment);
        Ok(format!(
            "COMMENT ON COLUMN {}.{}.{} IS {value}",
            self.quote_identifier(schema_name),
            self.quote_identifier(table_name),
            self.quote_identifier(column_name)
        ))
    }

    fn comment_on_table_sql(
        &self,
        schema_name: &str,
        table_name: &str,
        comment: Option<&str>,
    ) -> Result<String> {
        let value = self.comment_literal(comment);
        Ok(format!(
            "COMMENT ON TABLE {}.{} IS {value}",
            self.quote_identifier(schema_name),
            self.quote_identifier(table_name)
        ))
    }

    fn create_extension_sql(&self, extension_name: &str) -> Result<String> {
        Ok(format!(
            "CREATE EXTENSION IF NOT EXISTS {};",
            self.quote_identifier(extension_name)
        ))
    }
}
