//! Port of `writers/pg_writer.py` of the Python migrator (reference: asqueel-migration 7d5a0ac).
//! Only the parts that the PostgreSQL type change handlers use.
use crate::model::quote;
use crate::{invalid, Result};

/// Python `BASE_TYPE_CONVERSIONS`: simple conversions, no USING needed.
const BASE_TYPE_CONVERSIONS: &[(&str, &str)] = &[
    ("A", "T"),
    ("A", "C"),
    ("A", "X"),
    ("A", "Z"),
    ("A", "P"),
    ("T", "A"),
    ("T", "C"),
    ("T", "X"),
    ("T", "Z"),
    ("T", "P"),
    ("C", "A"),
    ("C", "T"),
    ("C", "X"),
    ("C", "Z"),
    ("C", "P"),
    ("I", "L"),
    ("I", "N"),
    ("B", "I"),
    ("N", "I"),
    ("N", "L"),
    ("N", "R"),
    ("L", "I"),
    ("L", "N"),
    ("L", "R"),
    ("D", "DH"),
    ("D", "DHZ"),
    ("DH", "D"),
    ("DH", "DHZ"),
    ("DHZ", "D"),
    ("DHZ", "DH"),
];

/// Python `PG_TYPE_CONVERSIONS` entries with a USING expression.
/// Non-matching values become NULL.
const PG_TYPE_CONVERSIONS: &[(&str, &str, &str)] = &[
    (
        "T",
        "DH",
        r"CASE WHEN {column_name} IS NULL THEN NULL WHEN {column_name} ~ '^[0-9]{4}-[0-9]{2}-[0-9]{2}' THEN {column_name}::timestamp ELSE NULL END",
    ),
    (
        "T",
        "DHZ",
        r"CASE WHEN {column_name} IS NULL THEN NULL WHEN {column_name} ~ '^[0-9]{4}-[0-9]{2}-[0-9]{2}' THEN {column_name}::timestamp with time zone ELSE NULL END",
    ),
    (
        "A",
        "DH",
        r"CASE WHEN {column_name} IS NULL THEN NULL WHEN {column_name} ~ '^[0-9]{4}-[0-9]{2}-[0-9]{2}' THEN {column_name}::timestamp ELSE NULL END",
    ),
    (
        "A",
        "DHZ",
        r"CASE WHEN {column_name} IS NULL THEN NULL WHEN {column_name} ~ '^[0-9]{4}-[0-9]{2}-[0-9]{2}' THEN {column_name}::timestamp with time zone ELSE NULL END",
    ),
    (
        "T",
        "D",
        r"CASE WHEN {column_name} IS NULL THEN NULL WHEN {column_name} ~ '^[0-9]{4}-[0-9]{2}-[0-9]{2}' THEN {column_name}::date ELSE NULL END",
    ),
    (
        "A",
        "D",
        r"CASE WHEN {column_name} IS NULL THEN NULL WHEN {column_name} ~ '^[0-9]{4}-[0-9]{2}-[0-9]{2}' THEN {column_name}::date ELSE NULL END",
    ),
    (
        "C",
        "D",
        r"CASE WHEN {column_name} IS NULL THEN NULL WHEN TRIM({column_name}) ~ '^[0-9]{4}-[0-9]{2}-[0-9]{2}' THEN TRIM({column_name})::date ELSE NULL END",
    ),
    (
        "T",
        "H",
        r"CASE WHEN {column_name} IS NULL THEN NULL WHEN {column_name} ~ '^[0-9]{2}:[0-9]{2}' THEN {column_name}::time ELSE NULL END",
    ),
    (
        "A",
        "H",
        r"CASE WHEN {column_name} IS NULL THEN NULL WHEN {column_name} ~ '^[0-9]{2}:[0-9]{2}' THEN {column_name}::time ELSE NULL END",
    ),
    (
        "T",
        "N",
        r"CASE WHEN {column_name} IS NULL THEN NULL WHEN {column_name} ~ '^-?[0-9]+(\.[0-9]+)?$' THEN {column_name}::numeric ELSE NULL END",
    ),
    (
        "A",
        "N",
        r"CASE WHEN {column_name} IS NULL THEN NULL WHEN {column_name} ~ '^-?[0-9]+(\.[0-9]+)?$' THEN {column_name}::numeric ELSE NULL END",
    ),
    (
        "C",
        "N",
        r"CASE WHEN {column_name} IS NULL THEN NULL WHEN TRIM({column_name}) ~ '^-?[0-9]+(\.[0-9]+)?$' THEN TRIM({column_name})::numeric ELSE NULL END",
    ),
    (
        "T",
        "I",
        r"CASE WHEN {column_name} IS NULL THEN NULL WHEN {column_name} ~ '^-?[0-9]+$' THEN {column_name}::integer ELSE NULL END",
    ),
    (
        "A",
        "I",
        r"CASE WHEN {column_name} IS NULL THEN NULL WHEN {column_name} ~ '^-?[0-9]+$' THEN {column_name}::integer ELSE NULL END",
    ),
    (
        "C",
        "I",
        r"CASE WHEN {column_name} IS NULL THEN NULL WHEN TRIM({column_name}) ~ '^-?[0-9]+$' THEN TRIM({column_name})::integer ELSE NULL END",
    ),
    (
        "T",
        "L",
        r"CASE WHEN {column_name} IS NULL THEN NULL WHEN {column_name} ~ '^-?[0-9]+$' THEN {column_name}::bigint ELSE NULL END",
    ),
    (
        "A",
        "L",
        r"CASE WHEN {column_name} IS NULL THEN NULL WHEN {column_name} ~ '^-?[0-9]+$' THEN {column_name}::bigint ELSE NULL END",
    ),
    (
        "C",
        "L",
        r"CASE WHEN {column_name} IS NULL THEN NULL WHEN TRIM({column_name}) ~ '^-?[0-9]+$' THEN TRIM({column_name})::bigint ELSE NULL END",
    ),
    (
        "T",
        "B",
        r"CASE WHEN {column_name} IS NULL THEN NULL WHEN LOWER({column_name}) IN ('true', 't', 'yes', 'y', '1') THEN TRUE WHEN LOWER({column_name}) IN ('false', 'f', 'no', 'n', '0', '') THEN FALSE ELSE NULL END",
    ),
    (
        "A",
        "B",
        r"CASE WHEN {column_name} IS NULL THEN NULL WHEN LOWER({column_name}) IN ('true', 't', 'yes', 'y', '1') THEN TRUE WHEN LOWER({column_name}) IN ('false', 'f', 'no', 'n', '0', '') THEN FALSE ELSE NULL END",
    ),
    (
        "C",
        "B",
        r"CASE WHEN {column_name} IS NULL THEN NULL WHEN LOWER(TRIM({column_name})) IN ('true', 't', 'yes', 'y', '1') THEN TRUE WHEN LOWER(TRIM({column_name})) IN ('false', 'f', 'no', 'n', '0', '') THEN FALSE ELSE NULL END",
    ),
    (
        "R",
        "I",
        r"CASE WHEN {column_name} IS NULL THEN NULL ELSE ROUND({column_name})::integer END",
    ),
    (
        "R",
        "L",
        r"CASE WHEN {column_name} IS NULL THEN NULL ELSE ROUND({column_name})::bigint END",
    ),
];

/// Python `TYPE_CONVERSIONS.get((oldvalue, newvalue))`, with
/// `PG_TYPE_CONVERSIONS = {**BASE_TYPE_CONVERSIONS, ...}`.
/// `None`: no entry. `Some(None)`: simple ALTER TYPE. `Some(Some(expression))`: USING.
pub(crate) fn type_conversions(key: (&str, &str)) -> Option<Option<&'static str>> {
    if BASE_TYPE_CONVERSIONS.contains(&key) {
        return Some(None);
    }
    PG_TYPE_CONVERSIONS
        .iter()
        .find(|(o, n, _)| (*o, *n) == key)
        .map(|(_, _, expression)| Some(*expression))
}

/// Python `REV_TYPES_DICT`.
fn rev_types_dict(dtype: &str) -> Result<&'static str> {
    Ok(match dtype {
        "A" => "character varying",
        "B" => "boolean",
        "C" => "character",
        "D" => "date",
        "DH" => "timestamp without time zone",
        "DHZ" => "timestamp with time zone",
        "DT" => "interval",
        "H" => "time without time zone",
        "HZ" => "time with time zone",
        "I" => "integer",
        "L" => "bigint",
        "M" => "money",
        "N" => "numeric",
        "O" => "bytea",
        "P" => "text",
        "R" => "real",
        "T" => "text",
        "TSV" => "tsvector",
        "VEC" => "vector",
        "X" => "text",
        "Z" => "text",
        "jsonb" => "jsonb",
        "serial" => "serial8",
        "serial4" => "serial4",
        other => return invalid(format!("REV_TYPES_DICT has no dtype {other}")),
    })
}

/// Python `PgWriter.column_sql_type`.
pub(crate) fn column_sql_type(dtype: &str, size: Option<&str>) -> Result<String> {
    let mut dtype = dtype;
    let mut size = size;
    if dtype != "N" {
        if let Some(s) = size.filter(|s| !s.is_empty()) {
            if let Some((_, length)) = s.split_once(':') {
                size = Some(length);
                dtype = "A";
            } else {
                dtype = "C";
            }
        }
    }
    Ok(match size.filter(|s| !s.is_empty()) {
        Some(size) => format!("{}({size})", rev_types_dict(dtype)?),
        None => rev_types_dict(dtype)?.to_owned(),
    })
}

/// Python `PgWriter.struct_alter_column_sql`.
pub(crate) fn struct_alter_column_sql(column_name: &str, new_sql_type: &str) -> String {
    format!("ALTER COLUMN {} TYPE {new_sql_type}", quote(column_name))
}

/// Python `PgWriter.struct_alter_column_with_conversion_sql`.
pub(crate) fn struct_alter_column_with_conversion_sql(
    column_name: &str,
    new_sql_type: &str,
    conversion_expression: &str,
) -> String {
    format!(
        "ALTER COLUMN {} TYPE {new_sql_type} USING {conversion_expression}",
        quote(column_name)
    )
}

/// Python `BaseWriter.struct_add_column_sql`.
pub(crate) fn struct_add_column_sql(column_definition: &str) -> String {
    format!("ADD COLUMN {column_definition}")
}

/// Python `BaseWriter.alter_table_commands`: one statement with the fragments
/// joined by commas. Rust statements carry no trailing semicolon.
pub(crate) fn alter_table_commands(full_table: &str, column_fragments: &[String]) -> Vec<String> {
    vec![format!(
        "ALTER TABLE {full_table}\n{}",
        column_fragments.join(",\n")
    )]
}
