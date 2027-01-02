//! Python `migrator`: the `SqlMigrator` class.
//!
//! Python composes `SqlMigrator` from `DiffMixin`, `CommandBuilderMixin` and
//! `ExecutorMixin`. Here `SqlMigrator` is one struct; `diff_engine.rs`,
//! `command_builder.rs` and `executor.rs` each add the methods of one mixin.

use crate::conversion_checks::ConversionChecks;
use crate::database::{ConversionGuards, Database};
use crate::exceptions::{Error, Result};
use crate::python::{
    get_bool, get_str, getpath, python_bool_opt, python_str, setdefault_list, text,
};
use crate::readers::base_reader::{ColumnKeyed, IndexOpclasses};
use crate::sqlite_conversion::{conversion_plan, Column};
use crate::structures::{nested_defaultdict, unique_index_column};
use crate::validation::StructureValidator;
use indexmap::IndexMap;
use serde_json::{json, Map, Value};

pub struct SqlMigrator<'d, 'a> {
    pub db: &'d mut (dyn Database + 'a),
    pub extensions: Vec<String>,
    pub commands: Value,
    pub sql_commands: Map<String, Value>,
    pub exclude_read_only: bool,
    pub remove_disabled: bool,
    pub ignore_constraint_name: bool,
    pub force: bool,
    pub backup: bool,
    pub warnings: Vec<String>,
    pub skipped: Vec<Map<String, Value>>,
    pub sql_structure: Value,
    pub application_schemas: Vec<String>,
    pub read_only_schemas: Vec<String>,
    pub tenant_schemas: Vec<String>,
    pub column_unique_objects: ColumnKeyed<(String, String)>,
    pub planned_backups: Map<String, Value>,
    pub applied_backups: Map<String, Value>,
    /// Python `commands['db']['removals']['tables']`: a dict keyed by the
    /// `(schema_name, table_name)` tuple, which a JSON dict cannot hold.
    pub removal_tables: IndexMap<(String, String), Value>,
    /// Python `_conversion_checks`: `None` unless the service collects them.
    pub conversion_checks: Option<ConversionChecks>,
    /// Python `_conversion_connection is not None` and `_conversion_reader`:
    /// the adapter holds the connection of its open `conversion_transaction`;
    /// true makes the migrator read, measure and apply DDL through it.
    pub conversion_connection: bool,
    /// Python `_conversion_guards`.
    pub conversion_guards: ConversionGuards,
    /// Python `program_hooks`: keyed by the `(schema, table, trigger)` tuple,
    /// the value is the `(trigger item, on_change_sql)` pair.
    pub program_hooks: IndexMap<(String, String, String), (Value, String)>,
    pub source_structure: Value,
    orm_structure: Value,
}

impl<'d, 'a> SqlMigrator<'d, 'a> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        db: &'d mut (dyn Database + 'a),
        extensions: Option<&str>,
        ignore_constraint_name: bool,
        exclude_read_only: bool,
        remove_disabled: bool,
        force: bool,
        backup: bool,
        structure: Option<Value>,
    ) -> Result<Self> {
        let mut migrator = SqlMigrator {
            db,
            extensions: extensions
                .filter(|text| !text.is_empty())
                .map(|text| text.split(',').map(str::to_string).collect())
                .unwrap_or_default(),
            commands: Value::Object(Map::new()),
            sql_commands:
                json!({"db_creation": null, "build_commands": null, "extensions_commands": null})
                    .as_object()
                    .cloned()
                    .unwrap_or_default(),
            exclude_read_only,
            remove_disabled,
            ignore_constraint_name,
            force: force || backup,
            backup,
            warnings: Vec::new(),
            skipped: Vec::new(),
            sql_structure: Value::Null,
            application_schemas: Vec::new(),
            read_only_schemas: Vec::new(),
            tenant_schemas: Vec::new(),
            column_unique_objects: IndexMap::new(),
            planned_backups: Map::new(),
            applied_backups: Map::new(),
            removal_tables: IndexMap::new(),
            conversion_checks: None,
            conversion_connection: false,
            conversion_guards: IndexMap::new(),
            program_hooks: IndexMap::new(),
            source_structure: Value::Null,
            orm_structure: Value::Null,
        };
        migrator.set_orm_structure(Value::Object(Map::new()))?;
        if let Some(structure) = structure {
            let validated =
                StructureValidator::new(None).validate(&Self::decode_structure(structure)?)?;
            migrator.set_orm_structure(validated)?;
        }
        Ok(migrator)
    }

    fn decode_structure(value: Value) -> Result<Value> {
        let value = match value {
            Value::String(text) => serde_json::from_str(&text)?,
            other => other,
        };
        if !value.is_object() {
            return Err(Error::TypeError(
                "structure must be a dict or a JSON document containing an object".to_string(),
            ));
        }
        Ok(value)
    }

    /// Python `ormStructure` property getter.
    pub fn orm_structure(&self) -> &Value {
        &self.orm_structure
    }

    /// Python `ormStructure` property, for the handlers that change the
    /// working copy.
    pub fn orm_structure_mut(&mut self) -> &mut Value {
        &mut self.orm_structure
    }

    /// Python `ormStructure` property setter.
    pub fn set_orm_structure(&mut self, value: Value) -> Result<()> {
        self.source_structure = Self::decode_structure(value)?;
        self.orm_structure = self.source_structure.clone();
        self.commands = Value::Object(Map::new());
        self.sql_commands = Map::new();
        Ok(())
    }

    /// Prepare migration commands by comparing ORM and DB.
    pub fn prepare_migration_commands(&mut self) -> Result<()> {
        // A low-level caller may execute these commands much later. PostgreSQL
        // rechecks its recorded conversion assumptions under the same DDL lock.
        self.conversion_guards = IndexMap::new();
        self.planned_backups = Map::new();
        self.applied_backups = Map::new();
        self.prepare_structures()?;
        self.prepare_programs();
        self.commands = nested_defaultdict();
        self.removal_tables = IndexMap::new();
        self.sql_commands = Map::new();
        self.dict_differ_changes(|migrator, evt, mut kw| {
            if evt == "removed" && migrator.remove_disabled {
                return Ok(());
            }
            if let Some(schema_name) = get_str(&kw.item, "schema_name") {
                if migrator
                    .read_only_schemas
                    .iter()
                    .any(|name| name == schema_name)
                {
                    return Ok(());
                }
            }
            migrator.dispatch(evt, &mut kw)?;
            if let Some(path) = &kw.item_path {
                *Self::get_item_from_pathlist_mut(&mut migrator.orm_structure, path) =
                    kw.item.clone();
            }
            Ok(())
        })?;
        self.plan_table_removals()?;
        self.plan_program_hooks();
        // Collect every changed column before rebuilding a table once.
        if self
            .db
            .adapter_ref()
            .capabilities()
            .contains(&"lossless_column_conversion")
        {
            let schemas = self.commands["db"]["schemas"]
                .as_object()
                .cloned()
                .unwrap_or_default();
            for (schema, entry) in schemas {
                let tables = entry["tables"].as_object().cloned().unwrap_or_default();
                for (table, commands) in tables {
                    let Some(changes) = commands
                        .get("sqlite_conversions")
                        .and_then(Value::as_object)
                    else {
                        continue;
                    };
                    if changes.is_empty() {
                        continue;
                    }
                    let desired = self.orm_structure["root"]["schemas"][&schema]["tables"][&table]
                        ["columns"]
                        .clone();
                    let desired_names: Vec<String> = desired
                        .as_object()
                        .map(|map| map.keys().cloned().collect())
                        .unwrap_or_default();
                    let columns: Vec<Column> = changes.values().map(Column::from_value).collect();
                    let use_connection = self.conversion_connection;
                    let db = &mut *self.db;
                    // Python `self._conversion_connection or self.db`.
                    let mut execute = |sql: &str, parameters: &[Value]| {
                        if use_connection {
                            db.adapter().conversion_execute(sql, parameters)
                        } else {
                            db.execute(sql, parameters)
                        }
                    };
                    let (statements, losses, problem) = conversion_plan(
                        &mut execute,
                        &schema,
                        &table,
                        &columns,
                        &desired_names,
                        self.force,
                        self.backup,
                        self.conversion_checks.as_mut(),
                    )?;
                    if self.backup {
                        for (column, count) in &losses {
                            let old = &self.sql_structure["root"]["schemas"][&schema]["tables"]
                                [&table]["columns"][column];
                            self.planned_backups.insert(
                                format!("{schema}.{table}.{column}"),
                                json!({
                                    "conversion": format!("{} -> {}", python_str(&old["attributes"]["dtype"]), python_str(&desired[column]["attributes"]["dtype"])),
                                    "lost_values": count,
                                    "backup_column": format!("{column}_bck"),
                                    "message": format!("{count} value(s) preserved in {column}_bck"),
                                }),
                            );
                        }
                    }
                    if let Some(problem) = problem {
                        let names: Vec<&str> = changes.keys().map(String::as_str).collect();
                        self.record_skipped(
                            "lossless_column_conversion",
                            &format!("{schema}.{table} ({}): {problem}", names.join(", ")),
                            "skipped",
                        );
                    } else {
                        let table_dict = getpath(
                            &mut self.commands,
                            &["db", "schemas", &schema, "tables", &table],
                        );
                        let pre_commands = setdefault_list(table_dict, "pre_commands");
                        let inserted: Vec<Value> =
                            statements.into_iter().map(Value::from).collect();
                        pre_commands.splice(0..0, inserted);
                    }
                }
            }
        }
        Ok(())
    }

    /// Python `getattr(self, f'{evt}_{entity}', self.missing_handler_cb)(**kw)`.
    fn dispatch(&mut self, evt: &str, kw: &mut crate::diff_engine::Kw) -> Result<()> {
        let attribute = kw.changed_attribute.clone().unwrap_or_default();
        let (oldvalue, newvalue) = (kw.oldvalue.clone(), kw.newvalue.clone());
        let item = &mut kw.item;
        match (evt, kw.entity.as_str()) {
            ("added", "db") => self.added_db(item),
            ("added", "schema") => self.added_schema(item),
            ("added", "table") => self.added_table(item),
            ("added", "column") => self.added_column(item),
            ("added", "index") => self.added_index(item),
            ("added", "relation") => self.added_relation(item),
            ("added", "constraint") => self.added_constraint(item),
            ("added", "extension") => self.added_extension(item),
            ("added", "event_trigger") => Ok(()),
            ("added", "function") => self.added_function(item),
            ("added", "trigger") => self.added_trigger(item),
            ("changed", "function") => self.changed_function(item),
            ("changed", "trigger") => self.changed_trigger(item),
            ("changed", "table") => self.changed_table(item, &attribute, &oldvalue, &newvalue),
            ("changed", "column") => self.changed_column(item, &attribute, &oldvalue, &newvalue),
            ("changed", "index") => self.changed_index(item, &attribute, &oldvalue, &newvalue),
            ("changed", "relation") => {
                self.changed_relation(item, &attribute, &oldvalue, &newvalue)
            }
            ("changed", "constraint") => {
                self.changed_constraint(item, &attribute, &oldvalue, &newvalue)
            }
            ("removed", "table") => {
                self.removed_table(item);
                Ok(())
            }
            ("removed", "column") => self.removed_column(item),
            ("removed", "index") => self.removed_index(item),
            ("removed", "relation") => self.removed_relation(item),
            ("removed", "function") => self.removed_function(item),
            ("removed", "trigger") => self.removed_trigger(item),
            ("removed", "constraint") | ("removed", "extension") | ("removed", "event_trigger") => {
                Ok(())
            }
            _ => {
                self.missing_handler_cb();
                Ok(())
            }
        }
    }

    /// Prepare the desired working copy and read the database structure.
    pub fn prepare_structures(&mut self) -> Result<()> {
        self.warnings = Vec::new();
        self.skipped = Vec::new();
        self.application_schemas = self.db.get_application_schemas();
        self.read_only_schemas = self.db.read_only_schemas();
        if self.exclude_read_only {
            let read_only = self.read_only_schemas.clone();
            self.application_schemas
                .retain(|schema| !read_only.contains(schema));
        }
        self.tenant_schemas = match self.db.get_tenant_schemas() {
            Ok(schemas) => schemas,
            Err(Error::NonExistingDbException(_)) => Vec::new(),
            Err(error) => return Err(error),
        };
        self.extract_orm();
        self.apply_capabilities()?;
        let schemas: Vec<String> = self
            .application_schemas
            .iter()
            .chain(&self.tenant_schemas)
            .cloned()
            .collect();
        self.extract_sql(Some(&schemas))?;
        self.calendar_checks()?;
        crate::key_types::check(&mut self.orm_structure, &mut self.sql_structure)
    }

    /// Restore a fresh working copy of the caller-injected source.
    pub fn extract_orm(&mut self) {
        self.orm_structure = self.source_structure.clone();
        if let Some(map) = self.orm_structure.as_object_mut() {
            map.shift_remove("format_version");
        }
    }

    /// Strip from ormStructure what the target dialect cannot represent.
    pub fn apply_capabilities(&mut self) -> Result<()> {
        let caps = self.db.adapter_ref().capabilities();
        if !python_bool_opt(self.orm_structure.get("root")) {
            return Ok(());
        }
        for entity_kind in ["extensions", "event_triggers"] {
            let root = &mut self.orm_structure["root"];
            if !caps.contains(&entity_kind) && python_bool_opt(root.get(entity_kind)) {
                let names: Vec<String> = root[entity_kind]
                    .as_object()
                    .map(|map| map.keys().cloned().collect())
                    .unwrap_or_default();
                root[entity_kind] = Value::Object(Map::new());
                self.record_skipped(entity_kind, &names.join(", "), "ignored");
            }
        }
        let schemas = self.orm_structure["root"]
            .get("schemas")
            .and_then(Value::as_object)
            .map(|map| map.keys().cloned().collect::<Vec<_>>())
            .unwrap_or_default();
        for schema_name in schemas {
            let tables = self.orm_structure["root"]["schemas"][&schema_name]
                .get("tables")
                .and_then(Value::as_object)
                .map(|map| map.keys().cloned().collect::<Vec<_>>())
                .unwrap_or_default();
            for table_name in tables {
                let mut table = self.orm_structure["root"]["schemas"][&schema_name]["tables"]
                    [&table_name]
                    .take();
                let result = self.apply_table_capabilities(
                    caps,
                    &format!("{schema_name}.{table_name}"),
                    &mut table,
                );
                self.orm_structure["root"]["schemas"][&schema_name]["tables"][&table_name] = table;
                result?;
            }
        }
        Ok(())
    }

    /// Strip unsupported attributes from one table of the ormStructure.
    pub fn apply_table_capabilities(
        &mut self,
        caps: &[&str],
        tablepath: &str,
        table: &mut Value,
    ) -> Result<()> {
        let (text_size_stored, default_numeric_size) = {
            let writer = self.db.adapter_ref().writer();
            (writer.text_size_stored(), writer.default_numeric_size())
        };
        let writable = !self
            .read_only_schemas
            .iter()
            .any(|name| table["schema_name"] == *name);
        if let Some(columns) = table.get_mut("columns").and_then(Value::as_object_mut) {
            for column in columns.values_mut() {
                let attributes = column["attributes"]
                    .as_object_mut()
                    .expect("attributes dict");
                let dtype = attributes
                    .get("dtype")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                if dtype.as_deref() == Some("VEC") && !caps.contains(&"vector") {
                    return Err(Error::SqlMigrationError(format!(
                        "VEC is supported only by PostgreSQL: {tablepath}.{}",
                        python_str(&column["entity_name"])
                    )));
                }
                if dtype.as_deref() == Some("VEC") && writable && caps.contains(&"extensions") {
                    let extensions = &mut self.orm_structure["root"]["extensions"];
                    if extensions.is_null() {
                        *extensions = json!({});
                    }
                    if let Some(map) = extensions.as_object_mut() {
                        map.entry("vector")
                            .or_insert_with(|| crate::structures::new_extension_item("vector"));
                    }
                }
                if !text_size_stored
                    && matches!(dtype.as_deref(), Some("A" | "C" | "P" | "T" | "X" | "Z"))
                {
                    // The dialect stores every text column as one type without length.
                    attributes.insert("dtype".to_string(), Value::from("T"));
                    attributes.shift_remove("size");
                }
                if let Some(size) = default_numeric_size {
                    if attributes.get("dtype").and_then(Value::as_str) == Some("N")
                        && !python_bool_opt(attributes.get("size"))
                    {
                        attributes.insert("size".to_string(), Value::from(size));
                    }
                }
            }
        }
        if !caps.contains(&"serial4") {
            if let Some(columns) = table.get("columns").and_then(Value::as_object) {
                for (column_name, column) in columns {
                    if get_str(&column["attributes"], "dtype") == Some("serial4") {
                        return Err(Error::SqlMigrationError(format!(
                            "serial4 is supported only by PostgreSQL: {tablepath}.{column_name}"
                        )));
                    }
                }
            }
        }
        if !caps.contains(&"foreign_keys") && python_bool_opt(table.get("relations")) {
            let names = keys(&table["relations"]).join(", ");
            table["relations"] = Value::Object(Map::new());
            self.record_skipped(
                "foreign_keys",
                &format!("relations on {tablepath} ({names})"),
                "ignored",
            );
        }
        if caps.contains(&"inline_foreign_keys") {
            for name in keys(table.get("relations").unwrap_or(&Value::Null)) {
                let relation = &table["relations"][&name];
                if relation["attributes"]["related_schema"] != relation["schema_name"] {
                    if let Some(relations) = table["relations"].as_object_mut() {
                        relations.shift_remove(&name);
                    }
                    self.record_skipped(
                        "cross_schema_foreign_keys",
                        &format!("relation on {tablepath} ({name})"),
                        "ignored",
                    );
                }
            }
        }
        if !caps.contains(&"table_constraints") && python_bool_opt(table.get("constraints")) {
            let unsupported_names: Vec<String> = table["constraints"]
                .as_object()
                .map(|map| {
                    map.iter()
                        .filter(|(name, constraint)| {
                            if self.orm_structure["root"].get("days").is_some()
                                && name.starts_with("days_")
                                && constraint["attributes"]["constraint_type"] == "CHECK"
                            {
                                return false;
                            }
                            !(caps.contains(&"unique_constraints")
                                && get_str(&constraint["attributes"], "constraint_type")
                                    == Some("UNIQUE"))
                        })
                        .map(|(name, _)| name.clone())
                        .collect()
                })
                .unwrap_or_default();
            if !unsupported_names.is_empty() {
                if let Some(constraints) = table["constraints"].as_object_mut() {
                    for name in &unsupported_names {
                        constraints.shift_remove(name);
                    }
                }
                let names = unsupported_names.join(", ");
                self.record_skipped(
                    "table_constraints",
                    &format!("constraints on {tablepath} ({names})"),
                    "ignored",
                );
            }
        }
        if !caps.contains(&"comments") {
            let removed = table["attributes"]
                .as_object_mut()
                .and_then(|map| map.shift_remove("comment"));
            if python_bool_opt(removed.as_ref()) {
                self.record_skipped("comments", &format!("comment on {tablepath}"), "ignored");
            }
            for column_name in keys(table.get("columns").unwrap_or(&Value::Null)) {
                let removed = table["columns"][&column_name]["attributes"]
                    .as_object_mut()
                    .and_then(|map| map.shift_remove("comment"));
                if python_bool_opt(removed.as_ref()) {
                    self.record_skipped(
                        "comments",
                        &format!("comment on {tablepath}.{column_name}"),
                        "ignored",
                    );
                }
            }
        }
        if !caps.contains(&"fk_deferrable") {
            for relation_name in keys(table.get("relations").unwrap_or(&Value::Null)) {
                for key in ["deferrable", "initially_deferred"] {
                    let removed = table["relations"][&relation_name]["attributes"]
                        .as_object_mut()
                        .and_then(|map| map.shift_remove(key));
                    if python_bool_opt(removed.as_ref()) {
                        self.record_skipped(
                            "fk_deferrable",
                            &format!("'{key}' on {tablepath} relation {relation_name}"),
                            "ignored",
                        );
                    }
                }
            }
        }
        if let Some(indexes) = table.get_mut("indexes").and_then(Value::as_object_mut) {
            for index in indexes.values_mut() {
                let attrs = index["attributes"]
                    .as_object_mut()
                    .expect("attributes dict");
                if !python_bool_opt(attrs.get("opclasses")) {
                    attrs.shift_remove("opclasses");
                } else if !caps.contains(&"index_opclasses") {
                    return Err(Error::SqlMigrationError(format!(
                        "Index opclasses require PostgreSQL: {tablepath}"
                    )));
                }
                if caps.contains(&"index_opclasses") {
                    if attrs.get("method").and_then(Value::as_str) == Some("btree") {
                        attrs.shift_remove("method");
                    }
                    if python_bool_opt(attrs.get("with_options")) {
                        let options: Map<String, Value> = attrs["with_options"]
                            .as_object()
                            .map(|map| {
                                map.iter()
                                    .map(|(key, value)| {
                                        (key.clone(), Value::from(python_str(value)))
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        attrs.insert("with_options".to_string(), Value::Object(options));
                    }
                }
            }
        }
        let index_capabilities = [
            ("index_where", "where"),
            ("index_method", "method"),
            ("index_tablespace", "tablespace"),
            ("index_with_options", "with_options"),
        ];
        for (capability, attribute) in index_capabilities {
            if caps.contains(&capability) {
                continue;
            }
            for index_name in keys(table.get("indexes").unwrap_or(&Value::Null)) {
                let removed = table["indexes"][&index_name]["attributes"]
                    .as_object_mut()
                    .and_then(|map| map.shift_remove(attribute));
                if python_bool_opt(removed.as_ref()) {
                    self.record_skipped(
                        capability,
                        &format!("'{attribute}' on {tablepath} index {index_name}"),
                        "ignored",
                    );
                }
            }
        }
        Ok(())
    }

    /// Extract the JSON structure from the actual database.
    pub fn extract_sql(&mut self, schemas: Option<&[String]>) -> Result<()> {
        let dbname = self.db.get_dbname();
        let reader = if self.conversion_connection {
            self.db.adapter().conversion_reader()?
        } else {
            self.db.adapter().reader()
        };
        self.sql_structure =
            reader.get_json_struct_for_model(&dbname, schemas, &self.orm_structure)?;
        let fields = reader.fields();
        self.column_unique_objects = fields.column_unique_objects.clone();
        let column_unique_indexes = fields.column_unique_indexes.clone();
        let index_opclasses = fields.index_opclasses.clone();
        self.match_explicit_unique_indexes(&column_unique_indexes);
        if !index_opclasses.is_empty() {
            self.match_index_opclasses(&index_opclasses);
        }
        Ok(())
    }

    /// Match explicit defaults and qualified spellings only for the same catalog class.
    fn match_index_opclasses(&mut self, catalog: &IndexOpclasses) {
        let desired_schemas = self.orm_structure["root"]["schemas"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        for (schema, definition) in desired_schemas {
            for (table, desired) in definition["tables"]
                .as_object()
                .cloned()
                .unwrap_or_default()
            {
                let Some(actual) = self
                    .sql_structure
                    .get_mut("root")
                    .and_then(|root| root.get_mut("schemas"))
                    .and_then(|schemas| schemas.get_mut(&schema))
                    .and_then(|owner| owner.get_mut("tables"))
                    .and_then(|tables| tables.get_mut(&table))
                    .and_then(|owner| owner.get_mut("indexes"))
                else {
                    continue;
                };
                let indexes = desired
                    .get("indexes")
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                for (key, index) in indexes {
                    let Some(attrs) = actual.get_mut(&key).map(|entry| &mut entry["attributes"])
                    else {
                        continue;
                    };
                    let opclasses = index["attributes"]
                        .get("opclasses")
                        .and_then(Value::as_object)
                        .cloned()
                        .unwrap_or_default();
                    for (col, name) in opclasses {
                        let identity = (
                            schema.clone(),
                            table.clone(),
                            python_str(&attrs["index_name"]),
                            col.clone(),
                        );
                        let known = catalog
                            .get(&identity)
                            .is_some_and(|(qualified, canonical)| {
                                name.as_str() == Some(qualified.as_str())
                                    || name.as_str() == Some(canonical.as_str())
                            });
                        if known {
                            if attrs.get("opclasses").is_none() {
                                attrs["opclasses"] = Value::Object(Map::new());
                            }
                            attrs["opclasses"][&col] = name;
                        }
                    }
                }
            }
        }
    }

    /// Keep authored index declarations distinct from column unique=True.
    fn match_explicit_unique_indexes(&mut self, column_unique_indexes: &ColumnKeyed<Value>) {
        let schemas = self.orm_structure["root"]
            .get("schemas")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        for (schema_name, schema) in &schemas {
            let tables = schema
                .get("tables")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            for (table_name, table) in &tables {
                let indexes = table
                    .get("indexes")
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                for (index_key, index) in &indexes {
                    let column =
                        unique_index_column(&index["attributes"], table["attributes"].get("pkeys"));
                    let Some(column) = column else {
                        continue;
                    };
                    let key = (schema_name.clone(), table_name.clone(), column.clone());
                    let Some(candidates) = column_unique_indexes
                        .get(&key)
                        .filter(|list| !list.is_empty())
                    else {
                        continue;
                    };
                    let desired_name = index["attributes"].get("index_name");
                    let existing = candidates
                        .iter()
                        .find(|candidate| {
                            Some(&candidate["attributes"]["index_name"]) == desired_name
                        })
                        .unwrap_or(&candidates[0])
                        .clone();
                    let actual = &mut self.sql_structure["root"]["schemas"][schema_name]["tables"]
                        [table_name];
                    actual["indexes"][index_key] = existing.clone();
                    let name = text(&existing["attributes"]["index_name"]);
                    if let Some(objects) = self.column_unique_objects.get_mut(&key) {
                        if let Some(position) = objects
                            .iter()
                            .position(|(kind, object)| kind == "index" && *object == name)
                        {
                            objects.remove(position);
                        }
                    }
                    let objects_empty = self
                        .column_unique_objects
                        .get(&key)
                        .is_none_or(Vec::is_empty);
                    if objects_empty
                        && !get_bool(&table["columns"][&column]["attributes"], "unique")
                    {
                        if let Some(attributes) =
                            actual["columns"][&column]["attributes"].as_object_mut()
                        {
                            attributes.shift_remove("unique");
                        }
                    }
                }
            }
        }
    }

    /// Reset the SQL structure extracted from the database.
    pub fn clear_sql(&mut self) {
        self.sql_structure = Value::Object(Map::new());
    }

    /// Reset the ORM structure.
    pub fn clear_orm(&mut self) -> Result<()> {
        self.set_orm_structure(Value::Object(Map::new()))
    }

    /// Reset the DB creation commands to force regeneration.
    pub fn clear_commands(&mut self) {
        if let Some(map) = self.commands.as_object_mut() {
            map.shift_remove("db");
        }
    }
}

/// The keys of a Python dict, as a list.
fn keys(value: &Value) -> Vec<String> {
    value
        .as_object()
        .map(|map| map.keys().cloned().collect())
        .unwrap_or_default()
}
