//! Column type conversions on PostgreSQL, with the rule of the Python migrator.
//! A value is lost when the inverse conversion does not give back the original value.
use crate::model::quote;
use crate::ConversionMode;

/// Conversions that PostgreSQL accepts, as in `PG_TYPE_CONVERSIONS` of the Python
/// migrator. `None` is a direct `ALTER TYPE`. A string is a `USING` expression.
const CONVERSIONS: &[(&str, &str, Option<&str>)] = &[
    ("A", "T", None),
    ("A", "C", None),
    ("A", "X", None),
    ("A", "Z", None),
    ("A", "P", None),
    ("T", "A", None),
    ("T", "C", None),
    ("T", "X", None),
    ("T", "Z", None),
    ("T", "P", None),
    ("C", "A", None),
    ("C", "T", None),
    ("C", "X", None),
    ("C", "Z", None),
    ("C", "P", None),
    ("I", "L", None),
    ("I", "N", None),
    ("B", "I", None),
    ("N", "I", None),
    ("N", "L", None),
    ("N", "R", None),
    ("L", "I", None),
    ("L", "N", None),
    ("L", "R", None),
    ("D", "DH", None),
    ("D", "DHZ", None),
    ("DH", "D", None),
    ("DH", "DHZ", None),
    ("DHZ", "D", None),
    ("DHZ", "DH", None),
    (
        "T",
        "DH",
        Some(
            r"CASE WHEN {column_name} IS NULL THEN NULL WHEN {column_name} ~ '^[0-9]{4}-[0-9]{2}-[0-9]{2}' THEN {column_name}::timestamp ELSE NULL END",
        ),
    ),
    (
        "T",
        "DHZ",
        Some(
            r"CASE WHEN {column_name} IS NULL THEN NULL WHEN {column_name} ~ '^[0-9]{4}-[0-9]{2}-[0-9]{2}' THEN {column_name}::timestamp with time zone ELSE NULL END",
        ),
    ),
    (
        "A",
        "DH",
        Some(
            r"CASE WHEN {column_name} IS NULL THEN NULL WHEN {column_name} ~ '^[0-9]{4}-[0-9]{2}-[0-9]{2}' THEN {column_name}::timestamp ELSE NULL END",
        ),
    ),
    (
        "A",
        "DHZ",
        Some(
            r"CASE WHEN {column_name} IS NULL THEN NULL WHEN {column_name} ~ '^[0-9]{4}-[0-9]{2}-[0-9]{2}' THEN {column_name}::timestamp with time zone ELSE NULL END",
        ),
    ),
    (
        "T",
        "D",
        Some(
            r"CASE WHEN {column_name} IS NULL THEN NULL WHEN {column_name} ~ '^[0-9]{4}-[0-9]{2}-[0-9]{2}' THEN {column_name}::date ELSE NULL END",
        ),
    ),
    (
        "A",
        "D",
        Some(
            r"CASE WHEN {column_name} IS NULL THEN NULL WHEN {column_name} ~ '^[0-9]{4}-[0-9]{2}-[0-9]{2}' THEN {column_name}::date ELSE NULL END",
        ),
    ),
    (
        "C",
        "D",
        Some(
            r"CASE WHEN {column_name} IS NULL THEN NULL WHEN TRIM({column_name}) ~ '^[0-9]{4}-[0-9]{2}-[0-9]{2}' THEN TRIM({column_name})::date ELSE NULL END",
        ),
    ),
    (
        "T",
        "H",
        Some(
            r"CASE WHEN {column_name} IS NULL THEN NULL WHEN {column_name} ~ '^[0-9]{2}:[0-9]{2}' THEN {column_name}::time ELSE NULL END",
        ),
    ),
    (
        "A",
        "H",
        Some(
            r"CASE WHEN {column_name} IS NULL THEN NULL WHEN {column_name} ~ '^[0-9]{2}:[0-9]{2}' THEN {column_name}::time ELSE NULL END",
        ),
    ),
    (
        "T",
        "N",
        Some(
            r"CASE WHEN {column_name} IS NULL THEN NULL WHEN {column_name} ~ '^-?[0-9]+(\.[0-9]+)?$' THEN {column_name}::numeric ELSE NULL END",
        ),
    ),
    (
        "A",
        "N",
        Some(
            r"CASE WHEN {column_name} IS NULL THEN NULL WHEN {column_name} ~ '^-?[0-9]+(\.[0-9]+)?$' THEN {column_name}::numeric ELSE NULL END",
        ),
    ),
    (
        "C",
        "N",
        Some(
            r"CASE WHEN {column_name} IS NULL THEN NULL WHEN TRIM({column_name}) ~ '^-?[0-9]+(\.[0-9]+)?$' THEN TRIM({column_name})::numeric ELSE NULL END",
        ),
    ),
    (
        "T",
        "I",
        Some(
            r"CASE WHEN {column_name} IS NULL THEN NULL WHEN {column_name} ~ '^-?[0-9]+$' THEN {column_name}::integer ELSE NULL END",
        ),
    ),
    (
        "A",
        "I",
        Some(
            r"CASE WHEN {column_name} IS NULL THEN NULL WHEN {column_name} ~ '^-?[0-9]+$' THEN {column_name}::integer ELSE NULL END",
        ),
    ),
    (
        "C",
        "I",
        Some(
            r"CASE WHEN {column_name} IS NULL THEN NULL WHEN TRIM({column_name}) ~ '^-?[0-9]+$' THEN TRIM({column_name})::integer ELSE NULL END",
        ),
    ),
    (
        "T",
        "L",
        Some(
            r"CASE WHEN {column_name} IS NULL THEN NULL WHEN {column_name} ~ '^-?[0-9]+$' THEN {column_name}::bigint ELSE NULL END",
        ),
    ),
    (
        "A",
        "L",
        Some(
            r"CASE WHEN {column_name} IS NULL THEN NULL WHEN {column_name} ~ '^-?[0-9]+$' THEN {column_name}::bigint ELSE NULL END",
        ),
    ),
    (
        "C",
        "L",
        Some(
            r"CASE WHEN {column_name} IS NULL THEN NULL WHEN TRIM({column_name}) ~ '^-?[0-9]+$' THEN TRIM({column_name})::bigint ELSE NULL END",
        ),
    ),
    (
        "T",
        "B",
        Some(
            r"CASE WHEN {column_name} IS NULL THEN NULL WHEN LOWER({column_name}) IN ('true', 't', 'yes', 'y', '1') THEN TRUE WHEN LOWER({column_name}) IN ('false', 'f', 'no', 'n', '0', '') THEN FALSE ELSE NULL END",
        ),
    ),
    (
        "A",
        "B",
        Some(
            r"CASE WHEN {column_name} IS NULL THEN NULL WHEN LOWER({column_name}) IN ('true', 't', 'yes', 'y', '1') THEN TRUE WHEN LOWER({column_name}) IN ('false', 'f', 'no', 'n', '0', '') THEN FALSE ELSE NULL END",
        ),
    ),
    (
        "C",
        "B",
        Some(
            r"CASE WHEN {column_name} IS NULL THEN NULL WHEN LOWER(TRIM({column_name})) IN ('true', 't', 'yes', 'y', '1') THEN TRUE WHEN LOWER(TRIM({column_name})) IN ('false', 'f', 'no', 'n', '0', '') THEN FALSE ELSE NULL END",
        ),
    ),
    (
        "R",
        "I",
        Some(r"CASE WHEN {column_name} IS NULL THEN NULL ELSE ROUND({column_name})::integer END"),
    ),
    (
        "R",
        "L",
        Some(r"CASE WHEN {column_name} IS NULL THEN NULL ELSE ROUND({column_name})::bigint END"),
    ),
];

/// Comment of a backup column. Python automatic column removal keeps such a column.
const BACKUP_COMMENT: &str = "asqueel:conversion-backup";

/// Return the dtype of a stored `format_type` spelling, or None for other types.
pub(crate) fn stored_dtype(format_type: &str) -> Option<&'static str> {
    match format_type.split('(').next()?.trim() {
        "text" => Some("T"),
        "character varying" => Some("A"),
        "character" => Some("C"),
        "integer" => Some("I"),
        "bigint" => Some("L"),
        "numeric" => Some("N"),
        "real" | "double precision" => Some("R"),
        "boolean" => Some("B"),
        "date" => Some("D"),
        "timestamp without time zone" => Some("DH"),
        "timestamp with time zone" => Some("DHZ"),
        "time without time zone" => Some("H"),
        _ => None,
    }
}

/// One supported type change of a populated or empty column.
pub(crate) struct Conversion {
    pub table: String,
    pub context: String,
    pub column: String,
    pub old_type: String,
    pub new_type: String,
    converted: String,
    direct: bool,
}

impl Conversion {
    /// Return the conversion from `old` to `new` dtype, or None when it is not supported.
    pub fn new(
        schema: &str,
        table: &str,
        column: &str,
        (old, new): (&str, &str),
        (old_type, new_type): (&str, &str),
    ) -> Option<Self> {
        let (_, _, using) = CONVERSIONS
            .iter()
            .find(|(o, n, _)| *o == old && *n == new)?;
        let q = quote(column);
        Some(Self {
            table: format!("{}.{}", quote(schema), quote(table)),
            context: format!("{schema}.{table} ({column})"),
            column: column.into(),
            old_type: old_type.into(),
            new_type: new_type.into(),
            converted: match using {
                Some(template) => template.replace("{column_name}", &q),
                None => format!("{q}::{new_type}"),
            },
            direct: using.is_none(),
        })
    }

    fn exact(&self) -> String {
        format!(
            "({})::{} IS NOT DISTINCT FROM {}",
            self.converted,
            self.old_type,
            quote(&self.column)
        )
    }

    /// Query that returns the lost value count and the NULL count.
    pub fn probe(&self) -> String {
        format!(
            "SELECT count(*) FILTER (WHERE NOT ({})), count(*) FILTER (WHERE {} IS NULL) FROM {}",
            self.exact(),
            quote(&self.column),
            self.table
        )
    }

    fn alter(&self, using: Option<&str>) -> String {
        let head = format!(
            "ALTER TABLE {} ALTER COLUMN {} TYPE {}",
            self.table,
            quote(&self.column),
            self.new_type
        );
        match using {
            Some(expression) => format!("{head} USING {expression}"),
            None => head,
        }
    }

    /// Statements for a conversion without lost values.
    pub fn lossless(&self) -> Vec<String> {
        vec![self.alter((!self.direct).then_some(self.converted.as_str()))]
    }

    /// Statements that replace each lost value with NULL. With Backup mode,
    /// `<column>_bck` keeps the original values. A check before commit compares
    /// the result with the planned counts.
    pub fn lossy(&self, mode: ConversionMode, lost: i64, nulls: i64) -> Vec<String> {
        let column = quote(&self.column);
        let mut statements = Vec::new();
        let (check, expected) = if mode == ConversionMode::Backup {
            let backup = quote(&format!("{}_bck", self.column));
            statements.push(format!(
                "ALTER TABLE {} ADD COLUMN {backup} {}",
                self.table, self.old_type
            ));
            statements.push(format!("UPDATE {} SET {backup} = {column}", self.table));
            statements.push(format!(
                "COMMENT ON COLUMN {}.{backup} IS '{BACKUP_COMMENT}'",
                self.table
            ));
            (
                format!(
                    "SELECT count(*) FROM {} WHERE {backup} IS NOT NULL AND {column} IS NULL",
                    self.table
                ),
                lost,
            )
        } else {
            (
                format!("SELECT count(*) FROM {} WHERE {column} IS NULL", self.table),
                lost + nulls,
            )
        };
        statements.push(self.alter(Some(&format!(
            "CASE WHEN {} THEN {} END",
            self.exact(),
            self.converted
        ))));
        let message = format!("lost value count changed for {}", self.context).replace('\'', "''");
        statements.push(format!(
            "DO $asq$ BEGIN IF ({check}) <> {expected} THEN RAISE EXCEPTION '{message}'; END IF; END $asq$"
        ));
        statements
    }
}
