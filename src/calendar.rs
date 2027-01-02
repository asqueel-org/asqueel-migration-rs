//! Planned calendar data. Never populate on application reads.
use crate::{
    exceptions::{Error, Result},
    migrator::SqlMigrator,
};
use chrono::{Datelike, NaiveDate};
use serde_json::Value;
use std::collections::BTreeSet;

const FIELDS: [&str; 9] = [
    "date",
    "year",
    "quarter",
    "month",
    "day",
    "iso_year",
    "week",
    "weekday",
    "day_of_year",
];
fn row(date: NaiveDate) -> String {
    let iso = date.iso_week();
    format!(
        "('{}',{},{},{},{},{},{},{},{})",
        date,
        date.year(),
        date.month0() / 3 + 1,
        date.month(),
        date.day(),
        iso.year(),
        iso.week(),
        date.weekday().number_from_monday(),
        date.ordinal()
    )
}

impl SqlMigrator<'_, '_> {
    pub(crate) fn calendar_commands(&mut self) -> Result<Vec<String>> {
        let Some(spec) = self.orm_structure()["root"].get("days") else {
            return Ok(vec![]);
        };
        let year = |name: &str| {
            spec[name]
                .as_i64()
                .filter(|y| (1000..=9999).contains(y))
                .map(|y| y as i32)
                .ok_or_else(|| Error::ValueError(format!("Invalid days.{name}")))
        };
        let start = NaiveDate::from_ymd_opt(year("start_year")?, 1, 1).unwrap();
        let end = NaiveDate::from_ymd_opt(year("end_year")?, 12, 31).unwrap();
        if start > end {
            return Err(Error::ValueError("Invalid days range".into()));
        }
        let adapter = self.db.adapter_ref();
        let (schema, name) = match adapter.type_name() {
            "SqliteAdapter" => ("main", "_asql_days"),
            _ => ("_asql_", "days"),
        };
        if self.read_only_schemas.iter().any(|s| s == schema) {
            return Err(Error::UnsupportedMigration(format!(
                "days: read-only schema {schema}"
            )));
        }
        let table = &self.orm_structure()["root"]["schemas"][schema]["tables"][name];
        if FIELDS.iter().any(|f| table["columns"].get(*f).is_none()) {
            return Err(Error::ValueError(format!(
                "Invalid days table {schema}.{name} for {}",
                adapter.type_name()
            )));
        }
        let writer = adapter.writer();
        let target = writer.table_fullname(schema, name);
        let columns = FIELDS.map(|f| writer.quote_identifier(f));
        let key = &columns[0];
        let projection = if adapter.type_name() == "MssqlAdapter" {
            format!("CONVERT(varchar(10), {key}, 23)")
        } else {
            format!("CAST({key} AS CHAR(10))")
        };
        let mut existing = BTreeSet::new();
        if self.sql_structure["root"]["schemas"][schema]["tables"][name].is_object() {
            let filter = format!("FROM {target} WHERE {key} BETWEEN '{start}' AND '{end}'");
            let count = self
                .db
                .read_plan_rows(&format!("SELECT COUNT(*) {filter}"))?;
            if count
                .first()
                .and_then(|r| r.first())
                .and_then(Value::as_i64)
                == Some((end - start).num_days() + 1)
            {
                return Ok(vec![]);
            }
            for record in self
                .db
                .read_plan_rows(&format!("SELECT {projection} {filter}"))?
            {
                let d = record
                    .first()
                    .and_then(Value::as_str)
                    .and_then(|v| v.parse::<NaiveDate>().ok())
                    .ok_or_else(|| Error::ValueError("Invalid calendar date".into()))?;
                existing.insert(d);
            }
        }
        let prefix = format!("INSERT INTO {target} ({}) VALUES ", columns.join(","));
        let mut commands = Vec::new();
        let mut values = Vec::new();
        for date in start.iter_days().take_while(|d| *d <= end) {
            if existing.contains(&date) {
                continue;
            }
            values.push(row(date));
            if values.len() == 500 {
                commands.push(format!("{prefix}{};", values.join(",")));
                values.clear();
            }
        }
        if !values.is_empty() {
            commands.push(format!("{prefix}{};", values.join(",")))
        }
        Ok(commands)
    }
}
#[test]
fn civil_boundaries() {
    assert_eq!(
        row(NaiveDate::from_ymd_opt(2021, 1, 1).unwrap()),
        "('2021-01-01',2021,1,1,1,2020,53,5,1)"
    );
    assert_eq!(
        row(NaiveDate::from_ymd_opt(2000, 2, 29).unwrap()),
        "('2000-02-29',2000,1,2,29,2000,9,2,60)"
    );
}

// Catalogs rewrite BETWEEN (Postgres and SQL Server), add casts or drop
// identifier quotes. Restrict equivalence to the two generated closed bounds.
fn same_range(actual: &str, wanted: &str) -> bool {
    let Some((field, bounds)) = wanted.split_once(" BETWEEN ") else {
        return false;
    };
    let Some((a, b)) = bounds.split_once(" AND ") else {
        return false;
    };
    let compact = |s: &str| {
        s.replace("::date", "")
            .replace("_utf8mb4", "")
            // MySQL information_schema escapes the date literal delimiters.
            .replace(r"\'", "'")
            .replace(['"', '`', '[', ']', '(', ')', ' '], "")
            .to_ascii_lowercase()
    };
    let x = compact(actual);
    x == compact(wanted) || x == compact(&format!("{field}>={a} AND {field}<={b}"))
}
impl SqlMigrator<'_, '_> {
    pub(crate) fn calendar_checks(&mut self) -> Result<()> {
        if self.orm_structure()["root"].get("days").is_none() {
            return Ok(());
        }
        let mut checks = vec![];
        for (schema, s) in self.orm_structure()["root"]["schemas"]
            .as_object()
            .into_iter()
            .flatten()
        {
            for (table, t) in s["tables"].as_object().into_iter().flatten() {
                if !self.sql_structure["root"]["schemas"][schema]["tables"][table].is_object() {
                    continue;
                }
                for (name, c) in t["constraints"].as_object().into_iter().flatten() {
                    if name.starts_with("days_") && c["attributes"]["constraint_type"] == "CHECK" {
                        checks.push((schema.clone(), table.clone(), name.clone(), c.clone()));
                    }
                }
            }
        }
        let backend = self.db.adapter_ref().type_name();
        for (schema, table, name, c) in checks {
            let expected = c["attributes"]["check_clause"].as_str().unwrap_or_default();
            let quote = |s: &str| format!("'{}'", s.replace('\'', "''"));
            let catalog=match backend{
                "SqliteAdapter"=>Some(format!("SELECT sql FROM sqlite_master WHERE type='table' AND name={}",quote(&table))),
                "DuckdbAdapter"=>Some(format!("SELECT expression FROM duckdb_constraints() WHERE database_name=current_database() AND schema_name={} AND table_name={} AND constraint_type='CHECK'",quote(&schema),quote(&table))),
                _=>None,
            };
            let ok = if let Some(sql) = catalog {
                let found = self.db.execute(&sql, &[])?.iter().any(|r| {
                    r.first().and_then(Value::as_str).is_some_and(|s| {
                        if backend == "SqliteAdapter" {
                            s.contains(&format!("CHECK ({expected})"))
                        } else {
                            same_range(s, expected)
                        }
                    })
                });
                if !found {
                    return Err(Error::UnsupportedMigration(format!("{schema}.{table}: adding or changing {name} requires a table rebuild on {backend}")));
                }
                true
            } else {
                self.sql_structure["root"]["schemas"][&schema]["tables"][&table]["constraints"]
                    [&name]["attributes"]["check_clause"]
                    .as_str()
                    .is_some_and(|s| same_range(s, expected))
            };
            if ok {
                self.sql_structure["root"]["schemas"][&schema]["tables"][&table]["constraints"]
                    [&name] = c;
            }
        }
        Ok(())
    }
}

#[test]
fn mysql_calendar_catalog_bounds() {
    let clause = r"(`issued` between _utf8mb4\'2020-01-01\' and _utf8mb4\'2021-12-31\')";
    let expected = r#""issued" BETWEEN '2020-01-01' AND '2021-12-31'"#;
    assert!(same_range(clause, expected));
    assert!(!same_range(&clause.replace("2021", "2022"), expected));
    assert!(!same_range(&clause.replace("issued", "due"), expected));
}
