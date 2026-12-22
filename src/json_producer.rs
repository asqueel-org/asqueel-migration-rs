//! Python `json_producer`: build a structure-1.0 document from a compact JSON source.

use crate::exceptions::{Error, Result};
use crate::python::{get_bool, get_str, python_bool, python_bool_opt};
use crate::structures::{
    new_column_item, new_constraint_item, new_event_trigger_item, new_extension_item,
    new_function_item, new_index_item, new_relation_item, new_schema_item, new_structure_root,
    new_table_item, new_trigger_item, normalize_column_size, COL_JSON_KEYS,
};
use serde_json::{Map, Value};
use std::path::Path;

pub struct JsonStructureProducer {
    pub source: Value,
}

impl JsonStructureProducer {
    pub fn new(source: Value) -> Result<Self> {
        let source = match source {
            Value::String(text) => serde_json::from_str(&text)?,
            other => other,
        };
        if !source.as_object().is_some_and(|map| map.contains_key("db")) {
            return Err(Error::ValueError(
                "source must be a dict (or JSON) with a 'db' key".to_string(),
            ));
        }
        Ok(JsonStructureProducer { source })
    }

    pub fn from_file(path: &Path) -> Result<Self> {
        let text =
            std::fs::read_to_string(path).map_err(|error| Error::ValueError(error.to_string()))?;
        Self::new(Value::String(text))
    }

    pub fn get_json_struct(&self) -> Result<Value> {
        let mut structure =
            new_structure_root(self.source.get("db").cloned().unwrap_or(Value::Null));
        let root = &mut structure["root"];
        if let Some(prefix) = self.source.get("program_prefix") {
            root["program_prefix"] = prefix.clone();
        }
        for schema in list(&self.source, "schemas") {
            self.fill_schema(root, &schema)?;
        }
        for extension_name in list(&self.source, "extensions") {
            let name = extension_name.as_str().unwrap_or_default();
            root["extensions"][name] = new_extension_item(name);
        }
        for trigger in list(&self.source, "event_triggers") {
            self.add_event_trigger(root, &trigger);
        }
        Ok(structure)
    }

    fn add_event_trigger(&self, root: &mut Value, trigger: &Value) {
        let name = get_str(trigger, "name").unwrap_or_default();
        let mut item = new_event_trigger_item(name);
        if let Some(attributes) = trigger.get("attributes").and_then(Value::as_object) {
            for (key, value) in attributes {
                item["attributes"][key] = value.clone();
            }
        }
        root["event_triggers"][name] = item;
    }

    fn fill_schema(&self, root: &mut Value, schema: &Value) -> Result<()> {
        let schema_name = get_str(schema, "name").unwrap_or_default();
        root["schemas"][schema_name] = new_schema_item(schema_name);
        if schema.get("functions").is_some() {
            root["schemas"][schema_name]["functions"] = Value::Object(Map::new());
            for entry in list(schema, "functions") {
                let name = get_str(&entry, "name").unwrap_or_default();
                let attrs: Map<String, Value> = entry
                    .as_object()
                    .map(|map| {
                        map.iter()
                            .filter(|(key, _)| key.as_str() != "name")
                            .map(|(key, value)| (key.clone(), value.clone()))
                            .collect()
                    })
                    .unwrap_or_default();
                let item = new_function_item(schema_name, name, Some(attrs));
                let functions = &mut root["schemas"][schema_name]["functions"];
                let entity_name = item["entity_name"].as_str().unwrap_or_default().to_string();
                if functions.get(&entity_name).is_some() {
                    return Err(Error::ValueError(format!("Duplicate function {name}")));
                }
                functions[entity_name] = item;
            }
        }
        for table in list(schema, "tables") {
            self.fill_table(root, schema_name, &table)?;
        }
        Ok(())
    }

    fn fill_table(&self, root: &mut Value, schema_name: &str, table: &Value) -> Result<()> {
        let table_name = get_str(table, "name").unwrap_or_default();
        let mut table_item = new_table_item(schema_name, table_name);
        if table.get("triggers").is_some() {
            table_item["triggers"] = Value::Object(Map::new());
            for entry in list(table, "triggers") {
                let attrs: Map<String, Value> = entry
                    .as_object()
                    .map(|map| {
                        map.iter()
                            .filter(|(key, _)| !matches!(key.as_str(), "name" | "on_change_sql"))
                            .map(|(key, value)| (key.clone(), value.clone()))
                            .collect()
                    })
                    .unwrap_or_default();
                let name = get_str(&entry, "name").unwrap_or_default();
                if table_item["triggers"].get(name).is_some() {
                    return Err(Error::ValueError(format!("Duplicate trigger {name}")));
                }
                table_item["triggers"][name] = new_trigger_item(
                    schema_name,
                    table_name,
                    name,
                    Some(attrs),
                    get_str(&entry, "on_change_sql"),
                );
            }
        }
        let pkey = get_str(table, "pkey").filter(|text| !text.is_empty());
        if let Some(pkey) = pkey {
            table_item["attributes"]["pkeys"] = Value::from(pkey);
        }
        if get_bool(table, "comment") {
            table_item["attributes"]["comment"] = table["comment"].clone();
        }
        root["schemas"][schema_name]["tables"][table_name] = Value::Null;
        let pkey_cols: Vec<String> = pkey
            .map(|pkey| pkey.split(',').map(str::to_string).collect())
            .unwrap_or_default();
        for column in list(table, "columns") {
            self.fill_column(
                &mut table_item,
                schema_name,
                table_name,
                &column,
                &pkey_cols,
            )?;
        }
        for relation in list(table, "relations") {
            self.add_relation(&mut table_item, schema_name, table_name, &relation);
        }
        for constraint in list(table, "constraints") {
            self.fill_constraint(&mut table_item, schema_name, table_name, &constraint)?;
        }
        for index in list(table, "indexes") {
            self.add_index(&mut table_item, schema_name, table_name, &index)?;
        }
        root["schemas"][schema_name]["tables"][table_name] = table_item;
        Ok(())
    }

    fn fill_column(
        &self,
        table_item: &mut Value,
        schema_name: &str,
        table_name: &str,
        column: &Value,
        pkey_cols: &[String],
    ) -> Result<()> {
        let name = get_str(column, "name").unwrap_or_default();
        let mut attrs: Map<String, Value> = COL_JSON_KEYS
            .iter()
            .filter_map(|key| {
                column
                    .get(*key)
                    .filter(|value| !value.is_null())
                    .map(|value| (key.to_string(), value.clone()))
            })
            .collect();
        if !attrs.contains_key("dtype") {
            let dtype = if python_bool_opt(attrs.get("size")) {
                "A"
            } else {
                "T"
            };
            attrs.insert("dtype".to_string(), Value::from(dtype));
        }
        if attrs.contains_key("size") {
            let size = normalize_column_size(&attrs["dtype"], &attrs["size"]);
            attrs.insert("size".to_string(), size);
        }
        if pkey_cols.iter().any(|col| col == name) {
            attrs.insert("notnull".to_string(), Value::from("_auto_"));
            if pkey_cols.len() == 1 {
                attrs.shift_remove("unique");
            }
        }
        table_item["columns"][name] = new_column_item(schema_name, table_name, name, Some(attrs))?;
        Ok(())
    }

    fn add_relation(
        &self,
        table_item: &mut Value,
        schema_name: &str,
        table_name: &str,
        relation: &Value,
    ) {
        let mut attrs = Map::new();
        for key in ["related_schema", "related_table", "related_columns"] {
            attrs.insert(
                key.to_string(),
                relation.get(key).cloned().unwrap_or(Value::Null),
            );
        }
        attrs.insert("constraint_type".to_string(), Value::from("FOREIGN KEY"));
        for key in ["on_delete", "on_update"] {
            if get_bool(relation, key) {
                attrs.insert(key.to_string(), relation[key].clone());
            }
        }
        for key in ["deferrable", "initially_deferred"] {
            if get_bool(relation, key) {
                attrs.insert(key.to_string(), Value::Bool(true));
            }
        }
        let item = new_relation_item(
            schema_name,
            table_name,
            relation.get("columns").cloned().unwrap_or(Value::Null),
            Some(attrs),
            get_str(relation, "name"),
        );
        let entity_name = item["entity_name"].as_str().unwrap_or_default().to_string();
        table_item["relations"][entity_name] = item;
    }

    fn fill_constraint(
        &self,
        table_item: &mut Value,
        schema_name: &str,
        table_name: &str,
        constraint: &Value,
    ) -> Result<()> {
        let item = if get_str(constraint, "type") == Some("CHECK") {
            new_constraint_item(
                schema_name,
                table_name,
                Value::Null,
                "CHECK",
                get_str(constraint, "name"),
                constraint
                    .get("check_clause")
                    .cloned()
                    .unwrap_or(Value::Null),
            )?
        } else {
            new_constraint_item(
                schema_name,
                table_name,
                constraint.get("columns").cloned().unwrap_or(Value::Null),
                "UNIQUE",
                get_str(constraint, "name"),
                Value::Null,
            )?
        };
        let entity_name = item["entity_name"].as_str().unwrap_or_default().to_string();
        table_item["constraints"][entity_name] = item;
        Ok(())
    }

    fn add_index(
        &self,
        table_item: &mut Value,
        schema_name: &str,
        table_name: &str,
        index: &Value,
    ) -> Result<()> {
        let mut columns = index.get("columns").cloned().unwrap_or(Value::Null);
        if let Value::Array(items) = &columns {
            // Python `dict.fromkeys(columns)`.
            let map: Map<String, Value> = items
                .iter()
                .map(|item| (item.as_str().unwrap_or_default().to_string(), Value::Null))
                .collect();
            columns = Value::Object(map);
        }
        let column_names: Vec<String> = columns
            .as_object()
            .map(|map| map.keys().cloned().collect())
            .unwrap_or_default();
        let mut attrs = Map::new();
        attrs.insert("columns".to_string(), columns);
        if let Some(opclasses) = index.get("opclasses") {
            attrs.insert("opclasses".to_string(), opclasses.clone());
        }
        if get_bool(index, "unique") {
            attrs.insert("unique".to_string(), Value::Bool(true));
        }
        for key in ["method", "where", "tablespace", "with_options"] {
            if index.get(key).is_some_and(python_bool) {
                attrs.insert(key.to_string(), index[key].clone());
            }
        }
        let item = new_index_item(
            schema_name,
            table_name,
            &column_names,
            Some(attrs),
            get_str(index, "name"),
        )?;
        let entity_name = item["entity_name"].as_str().unwrap_or_default().to_string();
        table_item["indexes"][entity_name] = item;
        Ok(())
    }
}

/// Python `source.get(key, [])`.
fn list(value: &Value, key: &str) -> Vec<Value> {
    value
        .get(key)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}
