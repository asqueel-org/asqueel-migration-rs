//! Python `structures`: data structures and utilities for the SQL migration system.
//!
//! The normalized JSON format has this hierarchical structure:
//!
//! ```text
//! root
//! └── schemas
//!     └── <schema_name>
//!         └── tables
//!             └── <table_name>
//!                 ├── columns
//!                 ├── relations (foreign keys)
//!                 ├── constraints (UNIQUE, CHECK, etc.)
//!                 └── indexes
//! ```
//!
//! Each entity is a dict with at least `entity`, `entity_name` and `attributes`.

use crate::exceptions::{Error, Result};
use crate::python::{json_dumps, python_bool, python_bool_opt, python_repr, python_repr_str};
use md5::{Digest, Md5};
use serde_json::{json, Map, Value};

/// Version of the normalized JSON contract.
pub const FORMAT_VERSION: &str = "1.0";

/// Closed set of normalized dtype codes accepted by the contract.
pub const DTYPE_CODES: [&str; 24] = [
    "A", "B", "C", "D", "DH", "DHZ", "DT", "H", "HZ", "I", "L", "M", "N", "O", "P", "R", "T",
    "TSV", "VEC", "X", "Z", "jsonb", "serial", "serial4",
];

/// Tree of the database objects. `None` marks a leaf.
pub fn entity_tree() -> Value {
    json!({"schemas": {"functions": null, "tables": {
        "triggers": null, "columns": null, "relations": null, "constraints": null, "indexes": null,
    }}})
}

/// Column attribute keys preserved in the JSON structure.
pub const COL_JSON_KEYS: [&str; 9] = [
    "dtype",
    "sql_type",
    "notnull",
    "sqldefault",
    "size",
    "unique",
    "extra_sql",
    "generated_expression",
    "comment",
];

/// Create the root structure of the migration JSON.
pub fn new_structure_root(dbname: Value) -> Value {
    json!({
        "root": {
            "entity": "db",
            "entity_name": dbname,
            "schemas": {},
            "extensions": {},
            "event_triggers": {},
        }
    })
}

/// Create a JSON item for a database schema.
pub fn new_schema_item(schema_name: &str) -> Value {
    json!({
        "entity": "schema",
        "entity_name": schema_name,
        "tables": {},
        "schema_name": schema_name,
    })
}

/// Build a PostgreSQL function keyed by its input type signature.
pub fn new_function_item(
    schema_name: &str,
    function_name: &str,
    attributes: Option<Map<String, Value>>,
) -> Value {
    let mut attrs = Map::new();
    attrs.insert("language".to_string(), Value::from("plpgsql"));
    attrs.insert("arguments".to_string(), Value::from(""));
    attrs.insert("volatility".to_string(), Value::from("VOLATILE"));
    attrs.insert("security".to_string(), Value::from("INVOKER"));
    attrs.extend(attributes.unwrap_or_default());
    for key in ["volatility", "security"] {
        let upper = text_value(&attrs[key]).to_uppercase();
        attrs.insert(key.to_string(), Value::from(upper));
    }
    let identity = attrs
        .get("identity_arguments")
        .unwrap_or(&attrs["arguments"])
        .clone();
    if identity == attrs["arguments"] {
        attrs.shift_remove("identity_arguments");
    }
    json!({
        "entity": "function",
        "entity_name": format!("{function_name}({})", text_value(&identity)),
        "schema_name": schema_name,
        "attributes": attrs,
    })
}

/// Build a named PostgreSQL table trigger. Optional SQL runs after installation.
pub fn new_trigger_item(
    schema_name: &str,
    table_name: &str,
    trigger_name: &str,
    attributes: Option<Map<String, Value>>,
    on_change_sql: Option<&str>,
) -> Value {
    let mut attrs = Map::new();
    attrs.insert("timing".to_string(), Value::from("AFTER"));
    attrs.insert("for_each".to_string(), Value::from("ROW"));
    attrs.insert("function_schema".to_string(), Value::from(schema_name));
    attrs.insert("arguments".to_string(), json!([]));
    attrs.insert("enabled".to_string(), Value::from("O"));
    attrs.extend(attributes.unwrap_or_default());
    for key in ["timing", "for_each"] {
        let upper = text_value(&attrs[key]).to_uppercase();
        attrs.insert(key.to_string(), Value::from(upper));
    }
    let mut events: Vec<String> = attrs
        .get("events")
        .map(strings)
        .unwrap_or_default()
        .iter()
        .map(|event| event.to_uppercase())
        .collect();
    events.sort();
    attrs.insert("events".to_string(), json!(events));
    let mut item = json!({
        "entity": "trigger",
        "entity_name": trigger_name,
        "schema_name": schema_name,
        "table_name": table_name,
        "attributes": attrs,
    });
    if let Some(sql) = on_change_sql.filter(|sql| !sql.is_empty()) {
        item["on_change_sql"] = Value::from(sql);
    }
    item
}

/// Create a JSON item for a PostgreSQL extension.
pub fn new_extension_item(extension_name: &str) -> Value {
    json!({
        "entity": "extension",
        "entity_name": extension_name,
        "attributes": {},
    })
}

/// Create a JSON item for a PostgreSQL event trigger.
pub fn new_event_trigger_item(event_trigger_name: &str) -> Value {
    json!({
        "entity": "event_trigger",
        "entity_name": event_trigger_name,
        "attributes": {},
    })
}

/// Create a JSON item for a database table.
pub fn new_table_item(schema_name: &str, table_name: &str) -> Value {
    json!({
        "entity": "table",
        "entity_name": table_name,
        "attributes": {"pkeys": null},
        "columns": {},
        "relations": {},
        "constraints": {},
        "indexes": {},
        "schema_name": schema_name,
        "table_name": table_name,
    })
}

/// Create a JSON item for a database column.
pub fn new_column_item(
    schema_name: &str,
    table_name: &str,
    column_name: &str,
    attributes: Option<Map<String, Value>>,
) -> Result<Value> {
    let mut attributes = attributes.unwrap_or_default();
    if attributes.get("dtype").and_then(Value::as_str) == Some("VEC")
        && attributes.contains_key("size")
    {
        let dimension = vector_dimension(&attributes["size"])?;
        attributes.insert(
            "size".to_string(),
            dimension.map_or(Value::Null, Value::from),
        );
    }
    Ok(json!({
        "entity": "column",
        "entity_name": column_name,
        "attributes": clean_attributes(&attributes),
        "schema_name": schema_name,
        "table_name": table_name,
        "column_name": column_name,
    }))
}

/// Create a JSON item for a constraint (multi-column UNIQUE or CHECK).
pub fn new_constraint_item(
    schema_name: &str,
    table_name: &str,
    columns: Value,
    constraint_type: &str,
    constraint_name: Option<&str>,
    check_clause: Value,
) -> Result<Value> {
    if constraint_type == "CHECK" {
        let Some(constraint_name) = constraint_name.filter(|name| !name.is_empty()) else {
            return Err(Error::ValueError(
                "CHECK constraints require an explicit constraint_name".to_string(),
            ));
        };
        return Ok(json!({
            "entity": "constraint",
            "entity_name": constraint_name,
            "attributes": {
                "constraint_name": constraint_name,
                "constraint_type": "CHECK",
                "check_clause": check_clause,
            },
            "schema_name": schema_name,
            "table_name": table_name,
        }));
    }
    let hashed_entity_name = hashed_name(schema_name, table_name, &strings(&columns), "cst");
    let constraint_name = constraint_name
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| hashed_entity_name.clone());
    Ok(json!({
        "entity": "constraint",
        "entity_name": hashed_entity_name,
        "attributes": {
            "columns": columns,
            "constraint_name": constraint_name,
            "constraint_type": constraint_type,
        },
        "schema_name": schema_name,
        "table_name": table_name,
    }))
}

/// Create a JSON item for a relation (foreign key).
pub fn new_relation_item(
    schema_name: &str,
    table_name: &str,
    columns: Value,
    attributes: Option<Map<String, Value>>,
    constraint_name: Option<&str>,
) -> Value {
    let mut attributes = attributes.unwrap_or_default();
    let hashed_entity_name = hashed_name(schema_name, table_name, &strings(&columns), "fk");
    attributes.insert("columns".to_string(), columns);
    let constraint_name = constraint_name
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| hashed_entity_name.clone());
    attributes.insert("constraint_name".to_string(), Value::from(constraint_name));
    json!({
        "entity": "relation",
        "entity_name": hashed_entity_name,
        "attributes": clean_attributes(&attributes),
        "schema_name": schema_name,
        "table_name": table_name,
    })
}

/// Accept literal PostgreSQL names, never SQL or prequoted paths.
pub fn validate_opclasses(columns: &[String], opclasses: &Value) -> Result<()> {
    let Some(opclasses) = opclasses.as_object() else {
        return Err(Error::ValueError("opclasses must be a mapping".to_string()));
    };
    let pattern = fancy_regex::Regex::new(
        r"^[A-Za-z_][A-Za-z_0-9$]{0,62}(?:\.[A-Za-z_][A-Za-z_0-9$]{0,62})?$",
    )
    .expect("valid pattern");
    for (key, name) in opclasses {
        if !columns.contains(key) {
            return Err(Error::ValueError(format!(
                "opclasses: {} is not an index key",
                python_repr_str(key)
            )));
        }
        let valid = name
            .as_str()
            .is_some_and(|name| pattern.is_match(name).unwrap_or(false));
        if !valid {
            return Err(Error::ValueError(format!(
                "opclasses: invalid identifier {} for {}",
                python_repr(name),
                python_repr_str(key)
            )));
        }
    }
    Ok(())
}

/// Create a JSON item for a database index.
pub fn new_index_item(
    schema_name: &str,
    table_name: &str,
    columns: &[String],
    attributes: Option<Map<String, Value>>,
    index_name: Option<&str>,
) -> Result<Value> {
    let mut attributes = attributes.unwrap_or_default();
    let hashed_entity_name = hashed_name(schema_name, table_name, columns, "idx");
    if let Some(opclasses) = attributes.get("opclasses") {
        validate_opclasses(columns, opclasses)?;
    }
    let index_name = index_name
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| hashed_entity_name.clone());
    attributes.insert("index_name".to_string(), Value::from(index_name));
    Ok(json!({
        "entity": "index",
        "entity_name": hashed_entity_name,
        "attributes": clean_attributes(&attributes),
        "schema_name": schema_name,
        "table_name": table_name,
    }))
}

/// Create a recursively nested defaultdict. See `python::getitem`.
pub fn nested_defaultdict() -> Value {
    Value::Object(Map::new())
}

/// Convert a camelCase string to snake_case.
pub fn camel_to_snake(camel_str: &str) -> String {
    let pattern = fancy_regex::Regex::new(r"(?<!^)([A-Z])").expect("valid pattern");
    pattern.replace_all(camel_str, "_$1").to_lowercase()
}

/// Compare two JSON structures regardless of element order.
pub fn json_equal(json1: &Value, json2: &Value) -> bool {
    json_dumps(json1) == json_dumps(json2)
}

/// Legacy single-column UNIQUE indexes represent column uniqueness.
///
/// Partial, expression and multi-column indexes retain their own semantics.
pub fn unique_index_column(attributes: &Value, pkeys: Option<&Value>) -> Option<String> {
    let columns: Vec<String> = match attributes.get("columns") {
        Some(Value::Object(map)) => map.keys().cloned().collect(),
        _ => Vec::new(),
    };
    let pkeys = pkeys.and_then(Value::as_str);
    if python_bool_opt(attributes.get("unique"))
        && columns.len() == 1
        && !python_bool_opt(attributes.get("where"))
        && !python_bool_opt(attributes.get("expressions"))
        && Some(columns[0].as_str()) != pkeys
    {
        return Some(columns[0].clone());
    }
    None
}

/// Remove attributes with empty, None, False or default values.
///
/// Python `v not in (None, {}, False, [], '', "NO ACTION")`: `0` equals `False`.
pub fn clean_attributes(attributes: &Map<String, Value>) -> Map<String, Value> {
    attributes
        .iter()
        .filter(|(_, value)| {
            let empty = match value {
                Value::Null => true,
                Value::String(text) => text.is_empty() || text == "NO ACTION",
                Value::Bool(_) | Value::Number(_) => !python_bool(value),
                Value::Array(items) => items.is_empty(),
                Value::Object(map) => map.is_empty(),
            };
            !empty
        })
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

/// Generate a unique and deterministic name for constraints or indexes.
///
/// The format is `{obj_type}_{hash8}`, from the MD5 of
/// `{schema}_{table}_{columns}_{obj_type}`.
pub fn hashed_name(schema: &str, table: &str, columns: &[String], obj_type: &str) -> String {
    let columns_str = columns.join("_");
    let identifier = format!("{schema}_{table}_{columns_str}_{obj_type}");
    let digest = Md5::digest(identifier.as_bytes());
    let hash_suffix: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("{obj_type}_{}", &hash_suffix[..8])
}

/// Canonical pgvector dimension, or None for an unconstrained vector.
pub fn vector_dimension(size: &Value) -> Result<Option<String>> {
    let text = match size {
        Value::Null => return Ok(None),
        Value::Number(number) if number.is_i64() || number.is_u64() => number.to_string(),
        Value::String(text) => text.clone(),
        _ => String::new(),
    };
    let digits = !text.is_empty() && text.len() <= 5 && text.bytes().all(|b| b.is_ascii_digit());
    if digits {
        let dimension: u32 = text.parse().expect("ASCII digits");
        if (1..=16000).contains(&dimension) {
            return Ok(Some(dimension.to_string()));
        }
    }
    Err(Error::ValueError(format!(
        "VEC size must be an integer from 1 to 16000, got {}",
        python_repr(size)
    )))
}

/// Canonicalize varchar min:max sizes; databases retain only the maximum.
pub fn normalize_column_size(dtype: &Value, size: &Value) -> Value {
    if let (Some("A"), Some(text)) = (dtype.as_str(), size.as_str()) {
        if let Some((_, maximum)) = text.split_once(':') {
            return Value::from(format!("0:{maximum}"));
        }
    }
    size.clone()
}

/// Python `str` of a string value; other values give their JSON text.
fn text_value(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// The string items of a Python list of names.
pub fn strings(value: &Value) -> Vec<String> {
    match value {
        Value::Array(items) => items
            .iter()
            .map(|item| item.as_str().unwrap_or_default().to_string())
            .collect(),
        _ => Vec::new(),
    }
}
