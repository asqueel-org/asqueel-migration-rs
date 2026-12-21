//! Port of `sqlite_conversion.py` of the Python migrator (reference:
//! asqueel-migration b36128e): plan SQLite column type conversions as a table
//! rebuild made of short statements.
//!
//! Planning reads the catalog of one table and counts the lost values of each
//! converted column. A value is lost when the inverse conversion does not give
//! back the original value. The rebuild keeps the stored `CREATE TABLE` text
//! and changes only the declared type of the converted columns.
//!
//! Rebuild steps, all inside the DDL transaction of the caller:
//!
//! 1. Create `temp.__asq_verify`. Each check inserts NULL into its NOT NULL
//!    column when it fails, so a failed check aborts the transaction.
//! 2. Check that foreign keys are off, that no temporary trigger watches the
//!    table, and that the table catalog is the same as at planning time.
//! 3. Copy the rows and the `sqlite_sequence` value to temporary tables.
//! 4. Drop the table and create it again with the new declared types.
//! 5. Insert the rows back. A lost value becomes NULL; with backup,
//!    `<column>_bck` keeps the original value.
//! 6. Check the row count, the count of lost values and the backup copies.
//! 7. Restore `sqlite_sequence`, the indexes and the triggers.
use crate::conversion_checks::ConversionChecks;
use crate::exceptions::Result;
use crate::sql::quote_identifier;
use indexmap::IndexMap;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// Python `AFFINITIES`: the SQLite affinity of each convertible dtype.
pub const AFFINITIES: &[(&str, &str)] = &[
    ("I", "INTEGER"),
    ("L", "INTEGER"),
    ("R", "REAL"),
    ("N", "NUMERIC"),
    ("T", "TEXT"),
    ("A", "TEXT"),
    ("C", "TEXT"),
];

/// Python `AFFINITIES.get(dtype)`.
pub fn affinity(dtype: &str) -> Option<&'static str> {
    AFFINITIES
        .iter()
        .find(|(code, _)| *code == dtype)
        .map(|(_, affinity)| *affinity)
}

pub const BACKUP_DEFAULT: &str = "NULL /* asqueel:conversion-backup */";

const VERIFY_TABLE: &str = "\"__asq_verify\"";

/// Python `STORAGE_CLASSES`: storage classes that a value of each affinity can
/// have after the cast.
fn storage_classes(affinity: &str) -> &'static str {
    match affinity {
        "TEXT" => "'text'",
        "INTEGER" => "'integer'",
        "REAL" => "'real'",
        "NUMERIC" => "'integer','real'",
        other => unreachable!("no storage classes for affinity {other}"),
    }
}

const ROWID_ALIASES: [&str; 3] = ["rowid", "_rowid_", "oid"];

const SPACES: &[char] = &[' ', '\t', '\r', '\n'];

/// Python `columns` item: one converted column with `name`, the new declared
/// `type` and the target `affinity`.
pub struct Column<'a> {
    pub name: &'a str,
    pub r#type: &'a str,
    pub affinity: &'a str,
}

impl<'a> Column<'a> {
    /// Read the Python dict `{'name': ..., 'type': ..., 'affinity': ...}`.
    pub fn from_value(value: &'a Value) -> Self {
        Column {
            name: value["name"].as_str().unwrap_or_default(),
            r#type: value["type"].as_str().unwrap_or_default(),
            affinity: value["affinity"].as_str().unwrap_or_default(),
        }
    }
}

/// Return the SQL condition: `value` converts to `affinity` and back unchanged.
fn exact_condition(value: &str, affinity: &str) -> String {
    let cast = format!("CAST({value} AS {affinity})");
    format!(
        "({value} IS NULL OR (typeof({cast}) IN ({}) AND CASE typeof({value}) \
         WHEN 'text' THEN (+{value} COLLATE BINARY) IS (CAST({cast} AS TEXT) COLLATE BINARY) \
         WHEN 'integer' THEN CASE WHEN typeof({cast}) = 'text' \
         THEN +{value} IS CAST({cast} AS INTEGER) ELSE +{value} IS +{cast} END \
         WHEN 'real' THEN CASE WHEN typeof({cast}) = 'text' \
         THEN +{value} IS CAST({cast} AS REAL) ELSE +{value} IS +{cast} END \
         ELSE 0 END))",
        storage_classes(affinity)
    )
}

/// Split the text inside `CREATE TABLE (...)` at its top-level commas.
///
/// Commas inside parentheses and inside quoted text or identifiers stay in
/// their clause.
fn split_clauses(body: &str) -> Vec<String> {
    let (mut clauses, mut start, mut depth, mut quote) = (Vec::new(), 0, 0, None);
    let closing = |c: char| match c {
        '"' => Some('"'),
        '\'' => Some('\''),
        '`' => Some('`'),
        '[' => Some(']'),
        _ => None,
    };
    for (position, character) in body.char_indices() {
        if let Some(q) = quote {
            if character == q {
                quote = None;
            }
        } else if let Some(q) = closing(character) {
            quote = Some(q);
        } else if character == '(' {
            depth += 1;
        } else if character == ')' {
            depth -= 1;
        } else if character == ',' && depth == 0 {
            clauses.push(body[start..position].trim_matches(SPACES).to_owned());
            start = position + 1;
        }
    }
    clauses.push(body[start..].trim_matches(SPACES).to_owned());
    clauses
}

/// Python slice comparison `text[:len(prefix)].lower() == prefix.lower()`.
fn starts_with_ignore_case(text: &str, prefix: &str) -> bool {
    text.get(..prefix.len())
        .is_some_and(|head| head.to_lowercase() == prefix.to_lowercase())
}

/// Return `clause` with the declared type of column `name` changed, or None.
fn retype_clause(clause: &str, name: &str, old_type: &str, new_type: &str) -> Option<String> {
    let spellings = [
        quote_identifier(name),
        name.to_owned(),
        format!("[{name}]"),
        format!("`{}`", name.replace('`', "``")),
    ];
    for spelling in spellings {
        if !starts_with_ignore_case(clause, &spelling) {
            continue;
        }
        let rest = &clause[spelling.len()..];
        if !rest.starts_with(SPACES) {
            continue;
        }
        let rest = rest.trim_start_matches(SPACES);
        if !starts_with_ignore_case(rest, old_type) {
            continue;
        }
        let tail = &rest[old_type.len()..];
        if !tail.is_empty() && !tail.starts_with(SPACES) {
            continue;
        }
        return Some(format!("{spelling} {new_type}{tail}"));
    }
    None
}

fn sql_literal(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

/// Python `conversion_plan` result: the rebuild statements, the lost-value
/// count per column and a blocking reason.
pub type ConversionPlan = (Vec<String>, IndexMap<String, i64>, Option<String>);

/// Return the rebuild statements, the lost-value count per column and a blocking reason.
///
/// `columns` holds one item per converted column with `name`, the new declared
/// `type` and the target `affinity`. Without force or backup, a lost value
/// blocks the plan. With force, each lost value becomes NULL. With backup,
/// each column with lost values also keeps its original values in `<column>_bck`.
/// Python `db.execute(sql, parameters).fetchall()`.
pub type Execute<'e> = dyn FnMut(&str, &[Value]) -> Result<Vec<Vec<Value>>> + 'e;

/// `db` is Python `db` or `connection`: only `execute(sql, parameters)` is used.
#[allow(clippy::too_many_arguments)]
pub fn conversion_plan(
    db: &mut Execute,
    schema: &str,
    table: &str,
    columns: &[Column],
    desired_names: &[String],
    force: bool,
    backup: bool,
    checks: Option<&mut ConversionChecks>,
) -> Result<ConversionPlan> {
    let mut checks = checks;
    let q_schema = quote_identifier(schema);
    let dest = format!("{q_schema}.{}", quote_identifier(table));
    let catalog = format!("{q_schema}.sqlite_schema");
    let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
    let integer = |value: &Value| value.as_i64().unwrap_or_default();
    // (name, type, notnull, pk, hidden)
    let info: Vec<(String, String, bool, i64, i64)> = db(
        "SELECT name, type, \"notnull\", pk, hidden FROM pragma_table_xinfo(?, ?) ORDER BY cid",
        &[Value::from(table), Value::from(schema)],
    )?
    .iter()
    .map(|r| {
        (
            text(&r[0]),
            text(&r[1]),
            integer(&r[2]) != 0,
            integer(&r[3]),
            integer(&r[4]),
        )
    })
    .collect();
    // (name, type, sql)
    let objects: Vec<(String, String, String)> = db(
            &format!("SELECT name, type, sql FROM {catalog} WHERE tbl_name = ? AND sql IS NOT NULL ORDER BY rowid"),
            &[Value::from(table)],
        )?
        .iter()
        .map(|r| (text(&r[0]), text(&r[1]), text(&r[2])))
        .collect();
    let table_list: Option<(String, bool)> = db(
        "SELECT type, wr FROM pragma_table_list WHERE schema = ? AND name = ?",
        &[Value::from(schema), Value::from(table)],
    )?
    .first()
    .map(|r| (text(&r[0]), integer(&r[1]) != 0));
    let temp_trigger: Option<i64> = db(
        "SELECT 1 FROM sqlite_temp_schema WHERE type = 'trigger' AND tbl_name = ? COLLATE NOCASE",
        &[Value::from(table)],
    )?
    .first()
    .map(|r| integer(&r[0]));
    let has_sequence = !db(
        &format!("SELECT 1 FROM {catalog} WHERE name = 'sqlite_sequence'"),
        &[],
    )?
    .is_empty();

    let by_name: BTreeMap<&str, &(String, String, bool, i64, i64)> =
        info.iter().map(|row| (row.0.as_str(), row)).collect();
    let table_sql = objects
        .iter()
        .find(|(_, kind, _)| kind == "table")
        .map(|(_, _, sql)| sql.as_str());
    let names_lower: BTreeSet<String> = info.iter().map(|row| row.0.to_lowercase()).collect();
    let rowid = ROWID_ALIASES
        .into_iter()
        .find(|alias| !names_lower.contains(*alias));
    let unsupported = match (table_sql, rowid) {
        (Some(table_sql), Some(_)) => {
            table.contains('(')
                || table_sql.contains("--")
                || table_sql
                    .replace("/* asqueel:conversion-backup */", "")
                    .contains("/*")
                || table_list
                    .as_ref()
                    .is_none_or(|(kind, wr)| kind != "table" || *wr)
                || info.iter().any(|row| row.4 != 0)
                || columns
                    .iter()
                    .any(|column| by_name.get(column.name).is_none_or(|row| row.3 != 0))
                || temp_trigger.is_some()
                || objects
                    .iter()
                    .filter(|(_, kind, _)| kind != "table")
                    .any(|(_, kind, _)| kind != "index" && kind != "trigger")
        }
        _ => true,
    };
    let (Some(table_sql), Some(rowid), false) = (table_sql, rowid, unsupported) else {
        return Ok((
            vec![],
            IndexMap::new(),
            Some("unsupported table definition for lossless conversion".into()),
        ));
    };

    let affinity: IndexMap<&str, &str> = columns
        .iter()
        .map(|column| (column.name, column.affinity))
        .collect();
    let q: BTreeMap<&str, String> = info
        .iter()
        .map(|row| (row.0.as_str(), quote_identifier(&row.0)))
        .collect();

    // Count the lost values; without force or backup, one lost value blocks.
    let mut losses = IndexMap::new();
    for column in columns {
        let name = column.name;
        let condition = exact_condition(&q[name], affinity[name]);
        if let Some(checks) = checks.as_deref_mut() {
            let (count, _) = checks.add(
                schema,
                table,
                name,
                &format!("NOT {condition}"),
                &Value::from(by_name[name].1.clone()),
                &Value::from(column.r#type),
            )?;
            if count != 0 && !(force || backup) {
                return Ok((
                    vec![],
                    IndexMap::new(),
                    Some("conversion would lose values".into()),
                ));
            }
            if count != 0 {
                losses.insert(name.to_owned(), count);
            }
        } else if force || backup {
            let count = integer(
                &db(
                    &format!("SELECT count(*) FROM {dest} WHERE NOT {condition}"),
                    &[],
                )?[0][0],
            );
            if count != 0 {
                losses.insert(name.to_owned(), count);
            }
        } else if integer(
            &db(
                &format!("SELECT EXISTS(SELECT 1 FROM {dest} WHERE NOT {condition})"),
                &[],
            )?[0][0],
        ) != 0
        {
            return Ok((
                vec![],
                IndexMap::new(),
                Some("conversion would lose values".into()),
            ));
        }
    }

    let mut used = names_lower.clone();
    used.extend(desired_names.iter().map(|name| name.to_lowercase()));
    for name in losses.keys() {
        if by_name[name.as_str()].2 {
            return Ok((
                vec![],
                IndexMap::new(),
                Some(format!(
                    "{name}: NOT NULL prevents replacing incompatible values"
                )),
            ));
        }
        if backup && used.contains(&format!("{name}_bck").to_lowercase()) {
            return Ok((
                vec![],
                IndexMap::new(),
                Some(format!("{name}: backup column name already in use")),
            ));
        }
    }
    let kept: Vec<&str> = losses
        .keys()
        .filter(|_| backup)
        .map(String::as_str)
        .collect();

    // Change the declared types in the stored CREATE TABLE text.
    let opening = table_sql.find('(').unwrap_or_default();
    let closing = table_sql.rfind(')').unwrap_or_default();
    let mut clauses = split_clauses(&table_sql[opening + 1..closing]);
    let mut edited = 0;
    for clause in clauses.iter_mut() {
        for column in columns {
            let name = column.name;
            let Some(mut replacement) =
                retype_clause(clause, name, &by_name[name].1, column.r#type)
            else {
                continue;
            };
            if kept.contains(&name) {
                replacement += &format!(
                    ", {} {} DEFAULT ({BACKUP_DEFAULT})",
                    quote_identifier(&format!("{name}_bck")),
                    by_name[name].1
                );
            }
            *clause = replacement;
            edited += 1;
            break;
        }
    }
    if edited != columns.len() {
        return Ok((
            vec![],
            IndexMap::new(),
            Some("unsupported table definition for lossless conversion".into()),
        ));
    }
    let create_sql = format!(
        "CREATE TABLE {dest} ({}){}",
        clauses.join(", "),
        &table_sql[closing + 1..]
    );

    let plain: Vec<&str> = info.iter().map(|row| row.0.as_str()).collect();
    let snapshot = objects
        .iter()
        .map(|(name, kind, sql)| format!("{name}|{kind}|{sql}"))
        .collect::<Vec<_>>()
        .join(",");
    let rows = "temp.\"__asq_rows\"";
    let sequence = "temp.\"__asq_sequence\"";
    let mut statements = vec![
        format!("CREATE TEMP TABLE {VERIFY_TABLE} (ok INTEGER CONSTRAINT lossless_conversion NOT NULL)"),
        format!(
            "INSERT INTO temp.{VERIFY_TABLE} SELECT nullif((SELECT foreign_keys FROM pragma_foreign_keys) = 0 \
             AND NOT EXISTS(SELECT 1 FROM sqlite_temp_schema WHERE type = 'trigger' \
             AND tbl_name = {} COLLATE NOCASE), 0)",
            sql_literal(table)
        ),
        format!(
            "INSERT INTO temp.{VERIFY_TABLE} SELECT nullif((SELECT group_concat(name || '|' || type || '|' || sql) \
             FROM (SELECT name, type, sql FROM {catalog} WHERE tbl_name = {} \
             AND sql IS NOT NULL ORDER BY rowid)) IS {}, 0)",
            sql_literal(table),
            sql_literal(&snapshot)
        ),
        format!(
            "CREATE TEMP TABLE \"__asq_rows\" AS SELECT +{rowid} AS \"__asq_rid\", {} FROM {dest}",
            plain
                .iter()
                .map(|name| format!("+{} AS {}", q[name], q[name]))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        "CREATE TEMP TABLE \"__asq_sequence\" (seq)".to_owned(),
    ];
    if has_sequence {
        statements.push(format!(
            "INSERT INTO {sequence} SELECT seq FROM {q_schema}.sqlite_sequence WHERE name = {}",
            sql_literal(table)
        ));
    }
    statements.extend([format!("DROP TABLE {dest}"), create_sql]);

    let (mut targets, mut values) = (vec![rowid.to_owned()], vec!["o.\"__asq_rid\"".to_owned()]);
    for name in &plain {
        targets.push(q[name].clone());
        if let Some(affinity) = affinity.get(name) {
            let old = format!("o.{}", q[name]);
            values.push(format!(
                "CASE WHEN {} THEN CAST({old} AS {affinity}) END",
                exact_condition(&old, affinity)
            ));
            if kept.contains(name) {
                targets.push(quote_identifier(&format!("{name}_bck")));
                values.push(old);
            }
        } else {
            values.push(format!("o.{}", q[name]));
        }
    }
    statements.push(format!(
        "INSERT OR ABORT INTO {dest} ({}) SELECT {} FROM {rows} AS o",
        targets.join(", "),
        values.join(", ")
    ));

    let joined = format!("{rows} AS o JOIN {dest} AS n ON n.{rowid} = o.\"__asq_rid\"");
    statements.push(format!(
        "INSERT INTO temp.{VERIFY_TABLE} SELECT nullif((SELECT count(*) FROM {rows}) \
         = (SELECT count(*) FROM {dest}), 0)"
    ));
    for name in affinity.keys() {
        statements.push(format!(
            "INSERT INTO temp.{VERIFY_TABLE} SELECT nullif((SELECT count(*) FROM {joined} \
             WHERE o.{q} IS NOT NULL AND n.{q} IS NULL) = {}, 0)",
            losses.get(*name).copied().unwrap_or(0),
            q = q[name]
        ));
        if kept.contains(name) {
            let backup_column = quote_identifier(&format!("{name}_bck"));
            statements.push(format!(
                "INSERT INTO temp.{VERIFY_TABLE} SELECT nullif(NOT EXISTS(SELECT 1 FROM {joined} \
                 WHERE typeof(n.{backup_column}) IS NOT typeof(o.{q}) \
                 OR (+n.{backup_column} COLLATE BINARY) IS NOT (+o.{q} COLLATE BINARY)), 0)",
                q = q[name]
            ));
        }
    }

    if has_sequence {
        statements.extend([
            format!(
                "DELETE FROM {q_schema}.sqlite_sequence WHERE name = {} AND EXISTS(SELECT 1 FROM {sequence})",
                sql_literal(table)
            ),
            format!(
                "INSERT INTO {q_schema}.sqlite_sequence (name, seq) SELECT {}, seq FROM {sequence}",
                sql_literal(table)
            ),
        ]);
    }
    for (_, kind, sql) in &objects {
        if kind == "table" {
            continue;
        }
        // Qualify the new object with the schema: "CREATE [UNIQUE] INDEX name" / "CREATE TRIGGER name".
        let prefix = if sql.to_uppercase().starts_with("CREATE UNIQUE INDEX ") {
            "CREATE UNIQUE INDEX ".len()
        } else if kind == "index" {
            "CREATE INDEX ".len()
        } else {
            "CREATE TRIGGER ".len()
        };
        statements.push(format!("{}{q_schema}.{}", &sql[..prefix], &sql[prefix..]));
    }
    statements.extend([
        format!("DROP TABLE {sequence}"),
        format!("DROP TABLE {rows}"),
        format!("DROP TABLE temp.{VERIFY_TABLE}"),
    ]);
    Ok((statements, losses, None))
}
