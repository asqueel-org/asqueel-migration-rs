//! Python `readers.base_reader`: the abstract base of the database readers.
//!
//! Python `BaseReader` is a class with instance attributes, abstract
//! `fetch_*` methods and the `process_*` methods. Here it is a trait. The
//! instance attributes live in `BaseReaderFields`, which every reader owns
//! and returns from `fields()`.

use crate::exceptions::{Error, Result};
use crate::python::{getitem, python_bool_opt};
use crate::structures::{
    clean_attributes, nested_defaultdict, new_column_item, new_constraint_item,
    new_event_trigger_item, new_extension_item, new_index_item, new_relation_item, new_schema_item,
    new_structure_root, new_table_item, strings, unique_index_column, COL_JSON_KEYS,
};
use indexmap::IndexMap;
use serde_json::{Map, Value};

/// Python dict keyed by the `(schema_name, table_name)` tuple.
pub type TableMap = IndexMap<(String, String), Map<String, Value>>;

/// Python dict keyed by the `(schema_name, table_name, column_name)` tuple.
pub type ColumnKeyed<T> = IndexMap<(String, String, String), Vec<T>>;

/// Python `PgReader.index_opclasses`: keyed by the
/// `(schema_name, table_name, index_name, column_name)` tuple, the value is
/// the `(qualified, canonical)` operator class names.
pub type IndexOpclasses = IndexMap<(String, String, String, String), (String, String)>;

/// Python `PgReader.fetch_programs` result: the function rows and the
/// trigger rows.
pub type Programs = (Vec<Vec<Value>>, Vec<Vec<Value>>);

/// The instance attributes of Python `BaseReader`.
#[derive(Default)]
pub struct BaseReaderFields {
    pub column_unique_objects: ColumnKeyed<(String, String)>,
    pub column_unique_indexes: ColumnKeyed<Value>,
    /// Python `PgReader.index_opclasses`; the other readers leave it empty,
    /// as Python `getattr(reader, 'index_opclasses', None)` finds none.
    pub index_opclasses: IndexOpclasses,
    pub json_structure: Value,
    pub json_meta: Value,
}

impl BaseReaderFields {
    /// Python `self.json_schemas`, the `root.schemas` dict of `json_structure`.
    pub fn json_schemas(&mut self) -> &mut Map<String, Value> {
        self.json_structure["root"]["schemas"]
            .as_object_mut()
            .expect("root.schemas is a dict")
    }
}

pub trait BaseReader {
    /// The Python instance attributes.
    fn fields(&mut self) -> &mut BaseReaderFields;

    /// Python `reads_generated_expressions`.
    fn reads_generated_expressions(&self) -> bool {
        false
    }

    fn connect(&mut self) -> Result<()>;

    fn close(&mut self);

    fn fetch_base_structure(&mut self, schemas: &[String]) -> Result<Vec<Map<String, Value>>>;

    fn fetch_constraints(&mut self, schemas: &[String]) -> Result<TableMap>;

    fn fetch_indexes(&mut self, schemas: &[String]) -> Result<TableMap>;

    fn fetch_extensions(&mut self) -> Result<Map<String, Value>>;

    fn fetch_event_triggers(&mut self) -> Result<Map<String, Value>>;

    /// Python `hasattr(self, 'fetch_programs')`: `None` for the readers
    /// without `fetch_programs`.
    fn fetch_programs(&mut self, _schemas: &[String]) -> Result<Option<Programs>> {
        Ok(None)
    }

    /// Python `process_programs`; only the readers with `fetch_programs`
    /// receive data.
    fn process_programs(&mut self, _data: Programs) -> Result<()> {
        Ok(())
    }

    fn is_empty_column(
        &mut self,
        schema_name: &str,
        table_name: &str,
        column_name: &str,
    ) -> Result<bool>;

    /// Python `same_generated_expression` of the readers that read generated
    /// expressions. The migrator calls it only when
    /// `reads_generated_expressions` is true.
    fn same_generated_expression(
        &mut self,
        _schema_name: &str,
        _table_name: &str,
        _wanted: &str,
        _stored: &str,
    ) -> Result<bool> {
        Err(Error::SqlMigrationError(
            "reader has no attribute 'same_generated_expression'".to_string(),
        ))
    }

    /// Read the database and return its normalized JSON structure.
    fn get_json_struct(&mut self, dbname: &str, schemas: Option<&[String]>) -> Result<Value> {
        self.get_json_struct_for_model(dbname, schemas, &Value::Null)
    }

    /// Resolve catalogs that report a UNIQUE object as both constraint and index.
    fn match_unique_indexes(
        &self,
        _desired: &Value,
        _constraints: &mut TableMap,
        _indexes: &mut TableMap,
    ) {
    }

    fn get_json_struct_for_model(
        &mut self,
        dbname: &str,
        schemas: Option<&[String]>,
        desired: &Value,
    ) -> Result<Value> {
        let fields = self.fields();
        fields.json_structure = new_structure_root(Value::from(dbname));
        fields.column_unique_objects = IndexMap::new();
        fields.column_unique_indexes = IndexMap::new();
        fields.json_meta = nested_defaultdict();
        let schemas: Vec<String> = schemas.map(<[String]>::to_vec).unwrap_or_default();
        // Python `fetched`: the fetch results in the order of the `process_*` calls.
        let mut base_structure = None;
        let mut constraints = None;
        let mut indexes = None;
        let mut extensions = None;
        let mut event_triggers = None;
        let mut programs = None;
        let fetched = (|| -> Result<()> {
            self.connect()?;
            if !schemas.is_empty() {
                base_structure = Some(self.fetch_base_structure(&schemas)?);
                constraints = Some(self.fetch_constraints(&schemas)?);
                indexes = Some(self.fetch_indexes(&schemas)?);
                extensions = Some(self.fetch_extensions()?);
                event_triggers = Some(self.fetch_event_triggers()?);
                programs = self.fetch_programs(&schemas)?;
            }
            Ok(())
        })();
        self.close();
        match fetched {
            Err(Error::NonExistingDbException(_)) => return Ok(Value::Object(Map::new())),
            Err(error) => return Err(error),
            Ok(()) => {}
        }
        if let Some(data) = base_structure {
            self.process_base_structure(data, &schemas)?;
        }
        if let (Some(c), Some(i)) = (&mut constraints, &mut indexes) {
            self.match_unique_indexes(desired, c, i);
        }
        if let Some(data) = constraints {
            self.process_constraints(data)?;
        }
        if let Some(data) = indexes {
            self.process_indexes(data)?;
        }
        if let Some(data) = extensions {
            self.process_extensions(data);
        }
        if let Some(data) = event_triggers {
            self.process_event_triggers(data);
        }
        if let Some(data) = programs {
            self.process_programs(data)?;
        }
        Ok(self.fields().json_structure.clone())
    }

    fn process_base_structure(
        &mut self,
        base_structure: Vec<Map<String, Value>>,
        schemas: &[String],
    ) -> Result<()> {
        let json_schemas = self.fields().json_schemas();
        for schema_name in schemas {
            json_schemas.insert(schema_name.clone(), Value::Null);
        }
        for mut c in base_structure {
            let schema_name = c.shift_remove("_pg_schema_name").unwrap_or(Value::Null);
            let schema_name = schema_name.as_str().unwrap_or_default().to_string();
            let table_name = c.shift_remove("_pg_table_name").unwrap_or(Value::Null);
            let is_nullable = c.shift_remove("_pg_is_nullable").unwrap_or(Value::Null);
            let column_name = c.shift_remove("name").unwrap_or(Value::Null);
            let table_comment = c.shift_remove("_pg_table_comment").unwrap_or(Value::Null);
            let mut colattr: Map<String, Value> = c
                .into_iter()
                .filter(|(key, value)| COL_JSON_KEYS.contains(&key.as_str()) && !value.is_null())
                .collect();
            let json_schemas = self.fields().json_schemas();
            let schema = json_schemas
                .get_mut(&schema_name)
                .ok_or_else(|| Error::SqlMigrationError(format!("KeyError: '{schema_name}'")))?;
            if !crate::python::python_bool(schema) {
                *schema = new_schema_item(&schema_name);
            }
            let tables = &mut schema["tables"];
            let table_name = table_name.as_str().filter(|name| !name.is_empty());
            if let Some(table_name) = table_name {
                if tables.get(table_name).is_none() {
                    tables[table_name] = new_table_item(&schema_name, table_name);
                }
                if crate::python::python_bool(&table_comment) {
                    tables[table_name]["attributes"]["comment"] = table_comment;
                }
            }
            if let Some(column_name) = column_name.as_str().filter(|name| !name.is_empty()) {
                if is_nullable.as_str() == Some("NO") {
                    colattr.insert("notnull".to_string(), Value::Bool(true));
                }
                let table_name = table_name.unwrap_or_default();
                let col_item =
                    new_column_item(&schema_name, table_name, column_name, Some(colattr))?;
                tables[table_name]["columns"][column_name] = col_item;
            }
        }
        let json_schemas = self.fields().json_schemas();
        for schema_name in schemas {
            if !crate::python::python_bool_opt(json_schemas.get(schema_name)) {
                json_schemas.shift_remove(schema_name);
            }
        }
        Ok(())
    }

    fn process_constraints(&mut self, constraints_dict: TableMap) -> Result<()> {
        for ((schema_name, table_name), constraints_by_type) in constraints_dict {
            let mut d = constraints_by_type;
            let primary_key_const = d.shift_remove("PRIMARY KEY").unwrap_or(Value::Null);
            let unique = d.shift_remove("UNIQUE").unwrap_or(Value::Null);
            let foreign_keys = d.shift_remove("FOREIGN KEY").unwrap_or(Value::Null);
            let checks = d.shift_remove("CHECK").unwrap_or(Value::Null);
            {
                let table_json =
                    &mut self.fields().json_schemas()[&schema_name]["tables"][&table_name];
                if crate::python::python_bool(&primary_key_const) {
                    let pkeys = strings(&primary_key_const["columns"]);
                    table_json["attributes"]["pkeys"] = Value::from(pkeys.join(","));
                    for col in &pkeys {
                        table_json["columns"][col]["attributes"]["notnull"] = Value::from("_auto_");
                    }
                }
            }
            let mut multiple_unique = unique.as_object().cloned().unwrap_or_default();
            if let Some(unique) = unique.as_object() {
                for (k, v) in unique {
                    let columns = strings(&v["columns"]);
                    if columns.len() == 1 {
                        let pkeys = self.fields().json_schemas()[&schema_name]["tables"]
                            [&table_name]["attributes"]["pkeys"]
                            .clone();
                        if pkeys.as_str() == Some(columns[0].as_str()) {
                            continue;
                        }
                        multiple_unique.shift_remove(k);
                        self.mark_column_unique(
                            &schema_name,
                            &table_name,
                            &columns[0],
                            "constraint",
                            k,
                        );
                    }
                }
            }
            self.process_table_relations(
                &schema_name,
                &table_name,
                foreign_keys.as_object().cloned().unwrap_or_default(),
            );
            let table_json = &mut self.fields().json_schemas()[&schema_name]["tables"][&table_name];
            if let Some(checks) = checks.as_object() {
                for (check_name, check_const) in checks {
                    let const_item = new_constraint_item(
                        &schema_name,
                        &table_name,
                        Value::Null,
                        "CHECK",
                        Some(check_name),
                        check_const
                            .get("check_clause")
                            .cloned()
                            .unwrap_or(Value::Null),
                    )?;
                    let entity_name = const_item["entity_name"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string();
                    table_json["constraints"][&entity_name] = const_item;
                }
            }
            for multiple_unique_const in multiple_unique.values() {
                let const_item = new_constraint_item(
                    &schema_name,
                    &table_name,
                    multiple_unique_const["columns"].clone(),
                    "UNIQUE",
                    multiple_unique_const["constraint_name"].as_str(),
                    Value::Null,
                )?;
                let entity_name = const_item["entity_name"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                table_json["constraints"][&entity_name] = const_item;
            }
        }
        Ok(())
    }

    fn process_table_relations(
        &mut self,
        schema_name: &str,
        table_name: &str,
        foreign_keys_dict: Map<String, Value>,
    ) {
        let relations =
            &mut self.fields().json_schemas()[schema_name]["tables"][table_name]["relations"];
        for entity_attributes in foreign_keys_dict.into_values() {
            let mut entity_attributes = entity_attributes.as_object().cloned().unwrap_or_default();
            let constraint_name = entity_attributes.shift_remove("constraint_name");
            let columns = entity_attributes
                .get("columns")
                .cloned()
                .unwrap_or(Value::Null);
            let relation_item = new_relation_item(
                schema_name,
                table_name,
                columns,
                Some(entity_attributes),
                constraint_name.as_ref().and_then(Value::as_str),
            );
            let entity_name = relation_item["entity_name"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            relations[&entity_name] = relation_item;
        }
    }

    fn process_indexes(&mut self, indexes_dict: TableMap) -> Result<()> {
        for ((schema_name, table_name), index_dict) in indexes_dict {
            for (index_name, index_attributes) in index_dict {
                if python_bool_opt(index_attributes.get("constraint_type")) {
                    continue;
                }
                let pkeys = self.fields().json_schemas()[&schema_name]["tables"][&table_name]
                    ["attributes"]
                    .get("pkeys")
                    .cloned();
                let column = unique_index_column(&index_attributes, pkeys.as_ref());
                let mut index_attributes =
                    index_attributes.as_object().cloned().unwrap_or_default();
                index_attributes.shift_remove("expressions");
                let indexed_columns: Vec<String> = index_attributes
                    .get("columns")
                    .and_then(Value::as_object)
                    .map(|columns| columns.keys().cloned().collect())
                    .unwrap_or_default();
                let index_item = new_index_item(
                    &schema_name,
                    &table_name,
                    &indexed_columns,
                    Some(index_attributes.clone()),
                    Some(&index_name),
                )?;
                // Column uniqueness cannot represent a non-default operator class.
                let column = column.filter(|_| !python_bool_opt(index_attributes.get("opclasses")));
                if let Some(column) = column {
                    self.mark_column_unique(
                        &schema_name,
                        &table_name,
                        &column,
                        "index",
                        &index_name,
                    );
                    let key = (schema_name.clone(), table_name.clone(), column);
                    self.fields()
                        .column_unique_indexes
                        .entry(key)
                        .or_default()
                        .push(index_item);
                    continue;
                }
                let entity_name = index_item["entity_name"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                self.fields().json_schemas()[&schema_name]["tables"][&table_name]["indexes"]
                    [&entity_name] = index_item;
            }
        }
        Ok(())
    }

    /// Python `mark_column_unique(table_json, column_name, kind, object_name)`:
    /// the table is named by its schema and table names.
    fn mark_column_unique(
        &mut self,
        schema_name: &str,
        table_name: &str,
        column_name: &str,
        kind: &str,
        object_name: &str,
    ) {
        let fields = self.fields();
        fields.json_schemas()[schema_name]["tables"][table_name]["columns"][column_name]
            ["attributes"]["unique"] = Value::Bool(true);
        let key = (
            schema_name.to_string(),
            table_name.to_string(),
            column_name.to_string(),
        );
        fields
            .column_unique_objects
            .entry(key)
            .or_default()
            .push((kind.to_string(), object_name.to_string()));
    }

    fn process_extensions(&mut self, extensions: Map<String, Value>) {
        for (extension_name, extension_dict) in extensions {
            if extension_dict.get("schema_name").and_then(Value::as_str) == Some("pg_catalog") {
                continue;
            }
            let extension_dict =
                clean_attributes(extension_dict.as_object().unwrap_or(&Map::new()));
            let extension_item = new_extension_item(&extension_name);
            let fields = self.fields();
            *getitem(getitem(&mut fields.json_meta, "root"), "extension") =
                Value::Object(extension_dict);
            fields.json_structure["root"]["extensions"][&extension_name] = extension_item;
        }
    }

    fn process_event_triggers(&mut self, event_triggers: Map<String, Value>) {
        for (event_trigger_name, event_trigger_dict) in event_triggers {
            let mut event_trigger_item = new_event_trigger_item(&event_trigger_name);
            if let (Some(attributes), Some(update)) = (
                event_trigger_item["attributes"].as_object_mut(),
                event_trigger_dict.as_object(),
            ) {
                for (key, value) in update {
                    attributes.insert(key.clone(), value.clone());
                }
            }
            self.fields().json_structure["root"]["event_triggers"][&event_trigger_name] =
                event_trigger_item;
        }
    }
}
