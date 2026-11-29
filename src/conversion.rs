//! SQL shared with the Python and JavaScript SQLite adapters. Bind catalog
//! values rather than crossing the native driver boundary with application rows.
use crate::{model::quote, ConversionMode, Plan, Result};
use rusqlite::{params, Connection};
use serde::Serialize;

#[derive(Serialize)]
pub(crate) struct Change<'a> {
    pub name: &'a str,
    #[serde(rename = "type")]
    pub declared: String,
    pub affinity: &'static str,
}

pub(crate) fn affinity(declared: &str) -> Option<&'static str> {
    match declared.split('(').next()?.trim() {
        "integer" | "bigint" => Some("INTEGER"),
        "numeric" => Some("NUMERIC"),
        "real" => Some("REAL"),
        "text" | "character varying" | "character" => Some("TEXT"),
        _ => None,
    }
}

pub(crate) fn prepare(
    db: &Connection,
    table: &str,
    changes: &[Change],
    desired_names: Vec<&String>,
    mode: ConversionMode,
) -> Result<Plan> {
    let sql = include_str!("sqlite_conversion.sql").replace("__CATALOG__", "main.sqlite_schema");
    let mut stmt = db.prepare(&sql)?;
    let mut result = Plan::default();
    let requested = serde_json::to_string(changes)?;
    let names = serde_json::to_string(&desired_names)?;
    let keep = i64::from(mode == ConversionMode::Backup);
    let mut losses = std::collections::BTreeMap::new();
    // Strict mode accepts no losses. Force and Backup count them first.
    if mode != ConversionMode::Strict {
        let mut probes = stmt.query(params![
            "main",
            table,
            requested,
            Option::<String>::None,
            names,
            keep
        ])?;
        while let Some(row) = probes.next()? {
            let kind: String = row.get(0)?;
            let sql: String = row.get(1)?;
            if kind == "blocked" {
                result.blocked.push(format!("{}: {sql}", quote(table)));
                return Ok(result);
            }
            let count: i64 = db.query_row(&sql, [], |r| r.get(0))?;
            if count > 0 {
                losses.insert(row.get::<_, String>(2)?, count);
            }
        }
    }
    let mut rows = stmt.query(params![
        "main",
        table,
        requested,
        serde_json::to_string(&losses)?,
        names,
        keep
    ])?;
    while let Some(row) = rows.next()? {
        let kind: String = row.get(0)?;
        let sql: String = row.get(1)?;
        let reason = match kind.as_str() {
            "blocked" => Some(sql),
            "probe" if db.query_row(&sql, [], |r| r.get::<_, bool>(0))? => {
                Some("conversion would lose values".to_owned())
            }
            "sql" => {
                result.statements.push(sql);
                None
            }
            _ => None,
        };
        if let Some(reason) = reason {
            result.blocked.push(format!(
                "{} ({}): {reason}",
                quote(table),
                changes
                    .iter()
                    .map(|c| quote(c.name))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
            break;
        }
    }
    Ok(result)
}
