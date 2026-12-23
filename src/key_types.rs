//! Key equality must be stable under joins and grouping.
use crate::exceptions::{Error, Result};
use crate::structures::strings;
use serde_json::Value;
use std::collections::BTreeSet;

type Keys = BTreeSet<(String, String, String)>;

fn fields(value: &Value) -> impl Iterator<Item = (&String, &Value)> {
    value.as_object().into_iter().flatten()
}

pub(crate) fn keys(structure: &Value) -> Keys {
    let mut keys = Keys::new();
    for (schema, item) in fields(&structure["root"]["schemas"]) {
        for (name, table) in fields(&item["tables"]) {
            let attrs = &table["attributes"];
            let pk = attrs["pkeys"].as_str().unwrap_or_default();
            for col in pk
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .chain(strings(&attrs["relation_keys"]))
            {
                keys.insert((schema.clone(), name.clone(), col));
            }
            for (_, relation) in fields(&table["relations"]) {
                let edge = &relation["attributes"];
                for col in strings(&edge["columns"]) {
                    keys.insert((schema.clone(), name.clone(), col));
                }
                if let (Some(s), Some(t)) = (
                    edge["related_schema"].as_str(),
                    edge["related_table"].as_str(),
                ) {
                    for col in strings(&edge["related_columns"]) {
                        keys.insert((s.into(), t.into(), col));
                    }
                }
            }
        }
    }
    keys
}

pub(crate) fn errors(structure: &Value, keys: &Keys) -> Vec<String> {
    let mut errors = Vec::new();
    for (schema, name, column) in keys {
        let table = &structure["root"]["schemas"][schema]["tables"][name];
        let field = &table["columns"][column];
        if field.is_null() && strings(&table["attributes"]["relation_keys"]).contains(column) {
            errors.push(format!("{schema}.{name}.{column}: unknown relation key"));
        }
        if ["sql_type", "dtype"].iter().any(|k| {
            field["attributes"][*k].as_str().is_some_and(|s| {
                s.rsplit('.')
                    .next()
                    .unwrap_or_default()
                    .trim()
                    .trim_matches('"')
                    .eq_ignore_ascii_case("citext")
            })
        }) {
            errors.push(format!("{schema}.{name}.{column}: citext is forbidden in primary keys and relation keys, including virtual relations"));
        }
    }
    errors
}

pub(crate) fn check(desired: &mut Value, actual: &mut Value) -> Result<()> {
    let mut all = keys(desired);
    all.extend(keys(actual));
    for structure in [&*desired, &*actual] {
        if let Some(message) = errors(structure, &all).into_iter().next() {
            return Err(Error::SqlMigrationError(message));
        }
    }
    for table in tables_mut(desired) {
        if let Some(attrs) = table["attributes"].as_object_mut() {
            attrs.shift_remove("relation_keys");
        }
    }
    for table in tables_mut(actual) {
        for col in table["columns"]
            .as_object_mut()
            .into_iter()
            .flat_map(|m| m.values_mut())
        {
            if let Some(attrs) = col["attributes"].as_object_mut() {
                if attrs.get("sql_type").and_then(Value::as_str) == Some("citext") {
                    attrs.shift_remove("sql_type");
                }
            }
        }
    }
    Ok(())
}

fn tables_mut(structure: &mut Value) -> impl Iterator<Item = &mut Value> {
    structure
        .pointer_mut("/root/schemas")
        .and_then(Value::as_object_mut)
        .into_iter()
        .flat_map(|schemas| schemas.values_mut())
        .filter_map(|s| s.get_mut("tables")?.as_object_mut())
        .flat_map(|ts| ts.values_mut())
}
