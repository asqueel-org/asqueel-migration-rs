//! Python `validation`: validate and normalize a structure-1.0 document.
//!
//! Python runs the formal JSON Schema check when the `jsonschema` package is
//! installed. The Rust port always runs it, with the `jsonschema` crate.
//! The text of a formal schema error comes from the validator library.

use crate::exceptions::{Error, Result};
use crate::python::{python_repr, python_str};
use crate::structures::{
    hashed_name, strings, validate_opclasses, vector_dimension, COL_JSON_KEYS, DTYPE_CODES,
    FORMAT_VERSION,
};
use serde_json::{json, Map, Value};

const ROOT_CONTAINERS: [&str; 3] = ["schemas", "extensions", "event_triggers"];
const TABLE_CONTAINERS: [&str; 4] = ["columns", "relations", "constraints", "indexes"];

/// Python `files('asqueel_migration') / 'schemas' / 'structure-1.0.json'`.
const STRUCTURE_SCHEMA: &str = include_str!("schemas/structure-1.0.json");

pub struct StructureValidator {
    pub format_version: String,
    pub errors: Vec<String>,
    current_root: Value,
}

impl StructureValidator {
    pub fn new(format_version: Option<&str>) -> Self {
        StructureValidator {
            format_version: format_version.unwrap_or(FORMAT_VERSION).to_string(),
            errors: Vec::new(),
            current_root: Value::Null,
        }
    }

    /// Validate `structure`; return the normalized `{'root': ...}` copy.
    pub fn validate(&mut self, structure: &Value) -> Result<Value> {
        self.errors = Vec::new();
        let Some(root) = structure.as_object().and_then(|map| map.get("root")) else {
            return Err(Error::SqlValidationError {
                errors: vec!["structure must be a dict with a 'root' key".to_string()],
            });
        };
        let declared_version = structure
            .get("format_version")
            .filter(|value| !value.is_null());
        if let Some(declared_version) = declared_version {
            if declared_version.as_str() != Some(self.format_version.as_str()) {
                self.errors.push(format!(
                    "unsupported format_version '{}' (expected '{}')",
                    python_str(declared_version),
                    self.format_version
                ));
            }
        }
        let mut normalized = json!({"root": root.clone()});
        self.normalize_containers(&mut normalized["root"]);
        if !self.errors.is_empty() {
            return Err(Error::SqlValidationError {
                errors: self.errors.clone(),
            });
        }
        self.check_formal_schema(&normalized);
        self.check_root(&normalized["root"]);
        if self.errors.is_empty() {
            self.errors.extend(crate::key_types::errors(
                &normalized,
                &crate::key_types::keys(&normalized),
            ));
        }
        if !self.errors.is_empty() {
            return Err(Error::SqlValidationError {
                errors: self.errors.clone(),
            });
        }
        Ok(normalized)
    }

    pub fn normalize_containers(&mut self, root: &mut Value) {
        if !root.is_object() {
            self.errors.push("root: must be a dict".to_string());
            return;
        }
        for container in ROOT_CONTAINERS {
            for (schema_path, schema_name) in self.normalize_collection(root, container, "root") {
                if container != "schemas" {
                    continue;
                }
                let schema_item = &mut root[container][&schema_name];
                if schema_item.get("functions").is_some() {
                    self.normalize_collection(schema_item, "functions", &schema_path);
                }
                for (table_path, table_name) in
                    self.normalize_collection(schema_item, "tables", &schema_path)
                {
                    let table_item = &mut schema_item["tables"][&table_name];
                    if table_item.get("triggers").is_some() {
                        self.normalize_collection(table_item, "triggers", &table_path);
                    }
                    if table_item.get("attributes").is_none() {
                        table_item["attributes"] = Value::Object(Map::new());
                    }
                    for table_container in TABLE_CONTAINERS {
                        let entries =
                            self.normalize_collection(table_item, table_container, &table_path);
                        if table_container == "columns" {
                            for (path, column) in entries {
                                self.normalize_vector_size(
                                    &path,
                                    &mut table_item["columns"][&column],
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    /// Keep normalized JSON consistent with producer-built VEC columns.
    pub fn normalize_vector_size(&mut self, path: &str, column: &mut Value) {
        let Some(attrs) = column.get_mut("attributes").and_then(Value::as_object_mut) else {
            return;
        };
        if attrs.get("dtype").and_then(Value::as_str) != Some("VEC") || !attrs.contains_key("size")
        {
            return;
        }
        let dimension = match vector_dimension(&attrs["size"]) {
            Ok(dimension) => dimension,
            Err(error) => {
                self.errors.push(format!("{path}: {error}"));
                return;
            }
        };
        match dimension {
            None => {
                attrs.shift_remove("size");
            }
            Some(dimension) => {
                attrs.insert("size".to_string(), Value::from(dimension));
            }
        }
    }

    /// Return `(item_path, name)` for each dict item of `parent[key]`.
    pub fn normalize_collection(
        &mut self,
        parent: &mut Value,
        key: &str,
        path: &str,
    ) -> Vec<(String, String)> {
        let path = format!("{path}.{key}");
        if parent.get(key).is_none() {
            parent[key] = Value::Object(Map::new());
        }
        let Some(collection) = parent[key].as_object() else {
            self.errors.push(format!("{path}: must be a dict"));
            return Vec::new();
        };
        let mut entities = Vec::new();
        for (name, item) in collection {
            let item_path = format!("{path}.{name}");
            if !item.is_object() {
                self.errors.push(format!("{item_path}: must be a dict"));
                continue;
            }
            if item
                .get("attributes")
                .is_some_and(|attributes| !attributes.is_object())
            {
                self.errors
                    .push(format!("{item_path}.attributes: must be a dict"));
            }
            entities.push((item_path, name.clone()));
        }
        entities
    }

    pub fn check_formal_schema(&mut self, normalized: &Value) {
        let schema: Value = serde_json::from_str(STRUCTURE_SCHEMA).expect("valid bundled schema");
        let validator = jsonschema::draft202012::new(&schema).expect("valid bundled schema");
        for error in validator.iter_errors(normalized) {
            let pointer = error.instance_path().to_string();
            let path = pointer.trim_start_matches('/').replace('/', ".");
            let path = if path.is_empty() {
                "<root>".to_string()
            } else {
                path
            };
            self.errors.push(format!("schema: {path}: {error}"));
        }
    }

    pub fn check_root(&mut self, root: &Value) {
        self.current_root = root.clone();
        if let Some(prefix) = root.get("program_prefix") {
            if prefix.as_str().is_none_or(|text| text.trim().is_empty()) {
                self.errors
                    .push("program_prefix must be a non-empty string".to_string());
            }
        }
        if root.get("entity").and_then(Value::as_str) != Some("db") {
            self.errors.push("root: entity must be 'db'".to_string());
        }
        if !crate::python::python_bool_opt(root.get("entity_name")) {
            self.errors
                .push("root: entity_name (database name) is required".to_string());
        }
        for (schema_name, schema_item) in root["schemas"].as_object().cloned().unwrap_or_default() {
            self.check_schema(&schema_name, &schema_item);
        }
    }

    pub fn current_root(&self) -> &Value {
        &self.current_root
    }

    pub fn check_programs(
        &mut self,
        owner: &Value,
        collection: &str,
        schema: &str,
        table: Option<&str>,
    ) {
        let items = owner
            .get(collection)
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        for (key, item) in items {
            let path = format!("{schema}.{}.{collection}.{key}", table.unwrap_or(""));
            if key.is_empty() {
                self.errors
                    .push(format!("{path}: expected a non-empty program name"));
                continue;
            }
            if let Some(prefix) = self
                .current_root()
                .get("program_prefix")
                .and_then(Value::as_str)
            {
                if !key.starts_with(prefix) {
                    self.errors.push(format!("{path}: outside program_prefix"));
                }
            }
            let empty = Map::new();
            let attrs = item
                .get("attributes")
                .and_then(Value::as_object)
                .unwrap_or(&empty);
            let entity = &collection[..collection.len() - 1];
            let table_value = table.map_or(Value::Null, Value::from);
            if item.get("entity").and_then(Value::as_str) != Some(entity)
                || item.get("entity_name").and_then(Value::as_str) != Some(key.as_str())
                || item.get("schema_name").and_then(Value::as_str) != Some(schema)
                || item.get("table_name").unwrap_or(&Value::Null) != &table_value
            {
                self.errors
                    .push(format!("{path}: identity must match its parent and key"));
            }
            let mut required: Vec<&str>;
            let allowed: Vec<&str>;
            if collection == "functions" {
                required = vec!["language", "return_type", "body", "volatility", "security"];
                allowed = [required.as_slice(), &["arguments", "identity_arguments"]].concat();
                let identity = attrs
                    .get("identity_arguments")
                    .or_else(|| attrs.get("arguments"));
                let valid_identity =
                    match (identity.and_then(Value::as_str), attrs.get("arguments")) {
                        (Some(identity), Some(Value::String(_))) => {
                            let suffix = format!("({identity})");
                            key.ends_with(&suffix) && key.len() > suffix.len()
                        }
                        _ => false,
                    };
                if !valid_identity {
                    self.errors
                        .push(format!("{path}: expected name(identity_arguments)"));
                }
                let one_of = |name: &str, values: &[&str]| {
                    attrs
                        .get(name)
                        .and_then(Value::as_str)
                        .is_some_and(|value| values.contains(&value))
                };
                if !one_of("language", &["sql", "plpgsql"])
                    || !one_of("security", &["INVOKER", "DEFINER"])
                    || !one_of("volatility", &["IMMUTABLE", "STABLE", "VOLATILE"])
                {
                    self.errors
                        .push(format!("{path}: invalid language, security or volatility"));
                }
            } else {
                required = vec![
                    "timing",
                    "function_schema",
                    "function_name",
                    "for_each",
                    "enabled",
                ];
                allowed = [required.as_slice(), &["events", "arguments", "condition"]].concat();
                let one_of = |name: &str, values: &[&str]| {
                    attrs
                        .get(name)
                        .and_then(Value::as_str)
                        .is_some_and(|value| values.contains(&value))
                };
                let valid_events = match attrs.get("events") {
                    Some(Value::Array(events)) if !events.is_empty() => {
                        let names: Option<Vec<&str>> = events.iter().map(Value::as_str).collect();
                        names.is_some_and(|names| {
                            let mut canonical = names.clone();
                            canonical.sort();
                            canonical.dedup();
                            names.iter().all(|event| {
                                ["INSERT", "UPDATE", "DELETE", "TRUNCATE"].contains(event)
                            }) && names == canonical
                                && !(names.contains(&"TRUNCATE")
                                    && attrs.get("for_each").and_then(Value::as_str) == Some("ROW"))
                        })
                    }
                    _ => false,
                };
                if !valid_events
                    || !one_of("timing", &["BEFORE", "AFTER"])
                    || !one_of("for_each", &["ROW", "STATEMENT"])
                    || !one_of("enabled", &["O", "D", "A", "R"])
                {
                    self.errors.push(format!(
                        "{path}: invalid trigger timing, events, scope or enabled mode"
                    ));
                }
                let valid_arguments = match attrs.get("arguments") {
                    Some(Value::Array(arguments)) => arguments.iter().all(Value::is_string),
                    _ => false,
                };
                if !valid_arguments {
                    self.errors
                        .push(format!("{path}: arguments must be a list of strings"));
                }
                if attrs.contains_key("condition") {
                    required.push("condition");
                }
                if item
                    .get("on_change_sql")
                    .is_some_and(|sql| !sql.is_string())
                {
                    self.errors
                        .push(format!("{path}: on_change_sql must be SQL text"));
                }
            }
            let mut unknown: Vec<Value> = attrs
                .keys()
                .filter(|name| !allowed.contains(&name.as_str()))
                .map(|name| Value::from(name.as_str()))
                .collect();
            if !unknown.is_empty() {
                unknown.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
                self.errors.push(format!(
                    "{path}: unknown attributes {}",
                    python_repr(&Value::Array(unknown))
                ));
            }
            for name in required {
                let valid = attrs
                    .get(name)
                    .and_then(Value::as_str)
                    .is_some_and(|text| !text.trim().is_empty());
                if !valid {
                    self.errors
                        .push(format!("{path}: missing or invalid {name}"));
                }
            }
        }
    }

    pub fn check_schema(&mut self, schema_name: &str, schema_item: &Value) {
        let where_ = format!("schemas.{schema_name}");
        if !schema_item.is_object() {
            self.errors.push(format!("{where_}: must be a dict"));
            return;
        }
        if schema_item.get("entity_name").and_then(Value::as_str) != Some(schema_name) {
            self.errors
                .push(format!("{where_}: entity_name must equal its key"));
        }
        self.check_programs(schema_item, "functions", schema_name, None);
        for (table_name, table_item) in schema_item["tables"]
            .as_object()
            .cloned()
            .unwrap_or_default()
        {
            self.check_table(schema_name, &table_name, &table_item);
        }
    }

    pub fn check_table(&mut self, schema_name: &str, table_name: &str, table_item: &Value) {
        let where_ = format!("schemas.{schema_name}.tables.{table_name}");
        if !table_item.is_object() {
            self.errors.push(format!("{where_}: must be a dict"));
            return;
        }
        self.check_programs(table_item, "triggers", schema_name, Some(table_name));
        let columns = table_item["columns"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        if let Some(pkeys) = table_item["attributes"]
            .get("pkeys")
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
        {
            for pkey_column in pkeys.split(',') {
                if !columns.contains_key(pkey_column) {
                    self.errors.push(format!(
                        "{where_}: pkey column '{pkey_column}' is not a table column"
                    ));
                }
            }
        }
        for (column_name, column_item) in &columns {
            self.check_column(&where_, column_name, column_item);
        }
        for constraint_item in table_item["constraints"]
            .as_object()
            .cloned()
            .unwrap_or_default()
            .values()
        {
            self.check_constraint(&where_, schema_name, table_name, &columns, constraint_item);
        }
        for relation_item in table_item["relations"]
            .as_object()
            .cloned()
            .unwrap_or_default()
            .values()
        {
            self.check_relation(&where_, schema_name, table_name, &columns, relation_item);
        }
        for index_item in table_item["indexes"]
            .as_object()
            .cloned()
            .unwrap_or_default()
            .values()
        {
            self.check_index(&where_, schema_name, table_name, &columns, index_item);
        }
    }

    pub fn check_column(&mut self, table_where: &str, column_name: &str, column_item: &Value) {
        let where_ = format!("{table_where}.columns.{column_name}");
        let empty = Value::Object(Map::new());
        let attributes = column_item.get("attributes").unwrap_or(&empty);
        for key in attributes
            .as_object()
            .map(|map| map.keys().cloned().collect::<Vec<_>>())
            .unwrap_or_default()
        {
            if !COL_JSON_KEYS.contains(&key.as_str()) {
                self.errors
                    .push(format!("{where_}: unknown attribute '{key}'"));
            }
        }
        let dtype = attributes.get("dtype").filter(|value| !value.is_null());
        if dtype.and_then(Value::as_str) == Some("serial4")
            && (crate::python::get_bool(attributes, "size")
                || crate::python::get_bool(attributes, "sqldefault"))
        {
            self.errors.push(format!(
                "{where_}: serial4 defines its own size and sequence default"
            ));
        }
        if let Some(dtype) = dtype {
            if !dtype
                .as_str()
                .is_some_and(|code| DTYPE_CODES.contains(&code))
            {
                self.errors
                    .push(format!("{where_}: unknown dtype '{}'", python_str(dtype)));
            }
        }
    }

    pub fn check_constraint(
        &mut self,
        table_where: &str,
        schema_name: &str,
        table_name: &str,
        columns: &Map<String, Value>,
        constraint_item: &Value,
    ) {
        let entity_name = constraint_item
            .get("entity_name")
            .map(python_str)
            .unwrap_or_else(|| "?".to_string());
        let where_ = format!("{table_where}.constraints.{entity_name}");
        let empty = Value::Object(Map::new());
        let attributes = constraint_item.get("attributes").unwrap_or(&empty);
        let constraint_type = attributes.get("constraint_type").and_then(Value::as_str);
        if constraint_type == Some("CHECK") {
            if !crate::python::get_bool(attributes, "check_clause") {
                self.errors
                    .push(format!("{where_}: CHECK requires a check_clause"));
            }
            if attributes.get("constraint_name").map(python_str) != Some(entity_name.clone()) {
                self.errors.push(format!(
                    "{where_}: CHECK entity_name must equal its constraint_name"
                ));
            }
            return;
        }
        let constraint_columns = strings(attributes.get("columns").unwrap_or(&Value::Null));
        for column_name in &constraint_columns {
            if !columns.contains_key(column_name) {
                self.errors.push(format!(
                    "{where_}: column '{column_name}' is not a table column"
                ));
            }
        }
        let expected = hashed_name(schema_name, table_name, &constraint_columns, "cst");
        if entity_name != expected {
            self.errors.push(format!(
                "{where_}: entity_name is not the structural hash '{expected}' of its columns"
            ));
        }
    }

    pub fn check_relation(
        &mut self,
        table_where: &str,
        schema_name: &str,
        table_name: &str,
        columns: &Map<String, Value>,
        relation_item: &Value,
    ) {
        let entity_name = relation_item
            .get("entity_name")
            .map(python_str)
            .unwrap_or_else(|| "?".to_string());
        let where_ = format!("{table_where}.relations.{entity_name}");
        let empty = Value::Object(Map::new());
        let attributes = relation_item.get("attributes").unwrap_or(&empty);
        let relation_columns = strings(attributes.get("columns").unwrap_or(&Value::Null));
        for column_name in &relation_columns {
            if !columns.contains_key(column_name) {
                self.errors.push(format!(
                    "{where_}: column '{column_name}' is not a table column"
                ));
            }
        }
        let expected = hashed_name(schema_name, table_name, &relation_columns, "fk");
        if entity_name != expected {
            self.errors.push(format!(
                "{where_}: entity_name is not the structural hash '{expected}' of its columns"
            ));
        }
        self.check_relation_target(&where_, attributes);
    }

    pub fn check_relation_target(&mut self, where_: &str, attributes: &Value) {
        let related_schema = attributes
            .get("related_schema")
            .cloned()
            .unwrap_or(Value::Null);
        let related_table = attributes
            .get("related_table")
            .cloned()
            .unwrap_or(Value::Null);
        let related_columns = strings(attributes.get("related_columns").unwrap_or(&Value::Null));
        let schemas = &self.current_root["schemas"];
        let target_schema = related_schema
            .as_str()
            .and_then(|name| schemas.get(name))
            .cloned();
        let Some(target_schema) = target_schema else {
            self.errors.push(format!(
                "{where_}: related_schema '{}' not in structure",
                python_str(&related_schema)
            ));
            return;
        };
        let target_table = related_table
            .as_str()
            .and_then(|name| target_schema["tables"].get(name))
            .cloned();
        let Some(target_table) = target_table else {
            self.errors.push(format!(
                "{where_}: related_table '{}.{}' not in structure",
                python_str(&related_schema),
                python_str(&related_table)
            ));
            return;
        };
        for column_name in related_columns {
            if target_table["columns"].get(&column_name).is_none() {
                self.errors.push(format!(
                    "{where_}: related column '{column_name}' not in '{}.{}'",
                    python_str(&related_schema),
                    python_str(&related_table)
                ));
            }
        }
    }

    pub fn check_index(
        &mut self,
        table_where: &str,
        schema_name: &str,
        table_name: &str,
        columns: &Map<String, Value>,
        index_item: &Value,
    ) {
        let entity_name = index_item
            .get("entity_name")
            .map(python_str)
            .unwrap_or_else(|| "?".to_string());
        let where_ = format!("{table_where}.indexes.{entity_name}");
        let empty = Value::Object(Map::new());
        let attributes = index_item.get("attributes").unwrap_or(&empty);
        let index_columns: Vec<String> = attributes
            .get("columns")
            .and_then(Value::as_object)
            .map(|map| map.keys().cloned().collect())
            .unwrap_or_default();
        let empty_opclasses = Value::Object(Map::new());
        if let Err(error) = validate_opclasses(
            &index_columns,
            attributes.get("opclasses").unwrap_or(&empty_opclasses),
        ) {
            self.errors.push(format!("{where_}: {error}"));
        }
        for column_name in &index_columns {
            if !columns.contains_key(column_name) {
                self.errors.push(format!(
                    "{where_}: column '{column_name}' is not a table column"
                ));
            }
        }
        let expected = hashed_name(schema_name, table_name, &index_columns, "idx");
        if entity_name != expected {
            self.errors.push(format!(
                "{where_}: entity_name is not the structural hash '{expected}' of its columns"
            ));
        }
    }
}
