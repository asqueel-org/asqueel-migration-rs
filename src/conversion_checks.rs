//! Python `conversion_checks`: collect conversion predicates without touching
//! table data, then evaluate them by table.

use crate::exceptions::{Error, Result};
use indexmap::IndexMap;
use serde_json::{json, Map, Value};

/// Python `(schema, table)` key of `ConversionChecks.tables`.
pub type TableKey = (String, String);

/// Python `(predicate, before, after)` of one column.
type Spec = (String, Value, Value);

/// Python `counts`: `(incompatible, nulls)` by table and column.
type Counts = IndexMap<TableKey, IndexMap<String, (i64, i64)>>;

/// One migration only. SQL predicates always come from the dialect, never a supplied plan.
#[derive(Debug, Default, Clone)]
pub struct ConversionChecks {
    pub tables: IndexMap<TableKey, IndexMap<String, Spec>>,
    /// Python `counts`: `None` during discovery, measured values after `measure`.
    pub counts: Option<Counts>,
    pub rows: IndexMap<TableKey, i64>,
}

impl ConversionChecks {
    pub fn new() -> Self {
        Self::default()
    }

    /// Return provisional zeroes during discovery, measured values during rendering.
    pub fn add(
        &mut self,
        schema: &str,
        table: &str,
        column: &str,
        predicate: &str,
        before: &Value,
        after: &Value,
    ) -> Result<(i64, i64)> {
        let key = (schema.to_string(), table.to_string());
        let spec = (predicate.to_string(), before.clone(), after.clone());
        let Some(counts) = &self.counts else {
            self.tables
                .entry(key)
                .or_default()
                .insert(column.to_string(), spec);
            return Ok((0, 0));
        };
        if self
            .tables
            .get(&key)
            .and_then(|columns| columns.get(column))
            != Some(&spec)
        {
            return Err(Error::SqlMigrationError(
                "Conversion changed during migration preparation".to_string(),
            ));
        }
        Ok(counts[&key][column])
    }

    /// COUNT returns zeroes on an empty table without evaluating any casts.
    pub fn measure(
        &mut self,
        execute: &mut dyn FnMut(&str) -> Result<Vec<Vec<Value>>>,
        quote: &dyn Fn(&str) -> String,
    ) -> Result<()> {
        let mut counts = IndexMap::new();
        let mut keys: Vec<&TableKey> = self.tables.keys().collect();
        keys.sort();
        for key in keys {
            let columns = &self.tables[key];
            let mut fields = vec!["count(*)".to_string()];
            for (name, (predicate, _, _)) in columns {
                fields.push(format!("count(CASE WHEN {predicate} THEN 1 END)"));
                fields.push(format!("count({})", quote(name)));
            }
            let target = format!("{}.{}", quote(&key.0), quote(&key.1));
            let rows = execute(&format!("SELECT {} FROM {target}", fields.join(", ")))?;
            let row: Vec<i64> = rows
                .first()
                .ok_or_else(|| Error::SqlMigrationError("COUNT returned no row".to_string()))?
                .iter()
                .map(|value| value.as_i64().unwrap_or_default())
                .collect();
            let measured: IndexMap<String, (i64, i64)> = columns
                .keys()
                .enumerate()
                .map(|(i, name)| (name.clone(), (row[2 * i + 1], row[0] - row[2 * i + 2])))
                .collect();
            counts.insert(key.clone(), measured);
            self.rows.insert(key.clone(), row[0]);
        }
        self.counts = Some(counts);
        Ok(())
    }

    pub fn report(&self) -> Value {
        let mut result = Map::new();
        for (key, columns) in &self.tables {
            let mut entry = Map::new();
            entry.insert("columns".to_string(), Value::Object(Map::new()));
            if self.counts.is_some() {
                entry.insert("rows".to_string(), json!(self.rows[key]));
            }
            for (name, (_, before, after)) in columns {
                let mut change = Map::new();
                change.insert("from".to_string(), before.clone());
                change.insert("to".to_string(), after.clone());
                if let Some(counts) = &self.counts {
                    let (incompatible, nulls) = counts[key][name];
                    change.insert("incompatible".to_string(), json!(incompatible));
                    change.insert("nulls".to_string(), json!(nulls));
                }
                entry["columns"]
                    .as_object_mut()
                    .expect("columns is a dict")
                    .insert(name.clone(), Value::Object(change));
            }
            result.insert(format!("{}.{}", key.0, key.1), Value::Object(entry));
        }
        Value::Object(result)
    }
}
