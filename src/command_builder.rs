//! Python `command_builder`: the `CommandBuilderMixin` methods of `SqlMigrator`.
//!
//! Python `self.commands` is a `nested_defaultdict`: reading a missing key
//! creates an empty dict. `python::getitem` and `python::getpath` give the
//! same access, so the dicts appear in the same order as in Python.
//! Python handlers receive `table_dict` and `columns_dict` objects; here they
//! receive the schema and table names and reach the same dicts.

use crate::exceptions::{Error, Result};
use crate::migrator::SqlMigrator;
use crate::python::{
    get_bool, get_str, getitem, getpath, python_bool, python_eq, python_str, setdefault_list, text,
};
use crate::sqlite_conversion::{affinity, BACKUP_DEFAULT};
use crate::structures::{hashed_name, strings};
use crate::writers::base_writer::type_conversion;
use fancy_regex::Regex;
use serde_json::{json, Map, Value};

pub const BACKUP_COMMENT: &str = "asqueel:conversion-backup";

const TEXT_TYPES: [&str; 6] = ["T", "A", "C", "X", "Z", "P"];

impl SqlMigrator<'_, '_> {
    pub fn missing_handler_cb(&self) -> String {
        "missing".to_string()
    }

    pub fn record_skipped(&mut self, capability: &str, context: &str, action: &str) {
        let warning = format!("unsupported '{capability}': {action} {context}");
        let mut change = Map::new();
        change.insert("capability".to_string(), Value::from(capability));
        change.insert("context".to_string(), Value::from(context));
        change.insert("warning".to_string(), Value::from(warning.clone()));
        self.skipped.push(change);
        self.warnings.push(warning);
    }

    pub fn unsupported(&mut self, capability: &str, context: &str) -> bool {
        if self.db.adapter_ref().capabilities().contains(&capability) {
            return false;
        }
        self.record_skipped(capability, context, "skipped");
        true
    }

    fn has_capability(&self, capability: &str) -> bool {
        self.db.adapter_ref().capabilities().contains(&capability)
    }

    pub fn schema_tables(&mut self, schema_name: &str) -> &mut Value {
        getpath(
            &mut self.commands,
            &["db", "schemas", schema_name, "tables"],
        )
    }

    /// Python `self.schema_tables(schema_name)[table_name]`.
    fn table_dict(&mut self, schema_name: &str, table_name: &str) -> &mut Value {
        getitem(self.schema_tables(schema_name), table_name)
    }

    pub fn added_db(&mut self, item: &Value) -> Result<()> {
        let sql = self
            .db
            .adapter_ref()
            .create_db_sql(&self.db.get_dbname(), "UNICODE")?;
        *getpath(&mut self.commands, &["db", "command"]) = Value::from(sql);
        for schema in item["schemas"]
            .as_object()
            .cloned()
            .unwrap_or_default()
            .values()
        {
            self.added_schema(schema)?;
        }
        Ok(())
    }

    pub fn added_schema(&mut self, item: &Value) -> Result<()> {
        let schema_name = text(&item["entity_name"]);
        let sql = self.db.adapter_ref().create_schema_sql(&schema_name)?;
        *getpath(
            &mut self.commands,
            &["db", "schemas", &schema_name, "command"],
        ) = Value::from(sql);
        for table in item["tables"]
            .as_object()
            .cloned()
            .unwrap_or_default()
            .values()
        {
            self.added_table(table)?;
        }
        Ok(())
    }

    pub fn added_table(&mut self, item: &Value) -> Result<()> {
        let sqltablename = self.table_sql_name(item);
        let mut substatements = Vec::new();
        if !python_bool(&item["columns"]) {
            return Ok(());
        }
        for col in item["columns"]
            .as_object()
            .cloned()
            .unwrap_or_default()
            .values()
        {
            substatements.push(self.column_sql(col)?.trim().to_string());
        }
        if python_bool(&item["attributes"]["pkeys"]) {
            let adapter = self.db.adapter_ref();
            let pkeys = text(&item["attributes"]["pkeys"]);
            substatements.push(format!(
                "PRIMARY KEY ({})",
                pkeys
                    .split(',')
                    .map(|col| adapter.adapt_sql_name(col))
                    .collect::<Vec<_>>()
                    .join(",")
            ));
        }
        for const_item in item["constraints"]
            .as_object()
            .cloned()
            .unwrap_or_default()
            .values()
        {
            let constattr = &const_item["attributes"];
            let columns = constattr
                .get("columns")
                .filter(|value| !value.is_null())
                .map(strings);
            let const_sql = self.db.adapter_ref().struct_constraint_sql(
                &text(&const_item["entity_name"]),
                &text(&constattr["constraint_type"]),
                columns.as_deref(),
                get_str(constattr, "check_clause"),
            )?;
            substatements.push(const_sql);
        }
        let inline_fks = self.has_capability("inline_foreign_keys");
        if inline_fks {
            for rel in item["relations"]
                .as_object()
                .cloned()
                .unwrap_or_default()
                .values()
            {
                substatements.push(self.foreign_key_sql(rel)?);
            }
        }
        let joined_substatements = substatements.join(",\n ");
        let sql = format!("CREATE TABLE {sqltablename}(\n {joined_substatements}\n);");
        let (schema_name, table_name) = (text(&item["schema_name"]), text(&item["table_name"]));
        getitem(self.table_dict(&schema_name, &table_name), "command")
            .clone_from(&Value::from(sql));
        if get_bool(&item["attributes"], "comment") {
            let sql = self.db.adapter_ref().struct_comment_on_table_sql(
                &schema_name,
                &table_name,
                get_str(&item["attributes"], "comment"),
            )?;
            self.add_post_command(&schema_name, &table_name, sql);
        }
        for col in item["columns"]
            .as_object()
            .cloned()
            .unwrap_or_default()
            .values()
        {
            if get_bool(&col["attributes"], "comment") {
                let sql = self.db.adapter_ref().struct_comment_on_column_sql(
                    &schema_name,
                    &table_name,
                    &text(&col["entity_name"]),
                    get_str(&col["attributes"], "comment"),
                )?;
                self.add_post_command(&schema_name, &table_name, sql);
            }
        }
        for index_item in item["indexes"]
            .as_object()
            .cloned()
            .unwrap_or_default()
            .values()
        {
            self.added_index(index_item)?;
        }
        if !inline_fks {
            for rel_item in item["relations"]
                .as_object()
                .cloned()
                .unwrap_or_default()
                .values()
            {
                self.added_relation(rel_item)?;
            }
        }
        Ok(())
    }

    pub fn add_post_command(&mut self, schema_name: &str, table_name: &str, sql: String) {
        let table_dict = self.table_dict(schema_name, table_name);
        setdefault_list(table_dict, "post_commands").push(Value::from(sql));
    }

    pub fn added_column(&mut self, item: &Value) -> Result<()> {
        let column_sql = self.column_sql(item)?;
        let sql = self.db.adapter_ref().struct_add_column_sql(&column_sql)?;
        let (schema_name, table_name) = (text(&item["schema_name"]), text(&item["table_name"]));
        let entity_name = text(&item["entity_name"]);
        let columns_dict = getitem(self.table_dict(&schema_name, &table_name), "columns");
        *getitem(getitem(columns_dict, &entity_name), "command") = Value::from(sql);
        if get_bool(&item["attributes"], "comment") {
            let sql = self.db.adapter_ref().struct_comment_on_column_sql(
                &schema_name,
                &table_name,
                &entity_name,
                get_str(&item["attributes"], "comment"),
            )?;
            self.add_post_command(&schema_name, &table_name, sql);
        }
        Ok(())
    }

    pub fn added_index(&mut self, item: &Value) -> Result<()> {
        let (schema_name, table_name) = (text(&item["schema_name"]), text(&item["table_name"]));
        getitem(self.table_dict(&schema_name, &table_name), "indexes");
        let sql = self.create_index_sql(item)?;
        let indexes_dict = getitem(self.table_dict(&schema_name, &table_name), "indexes");
        *getitem(
            getitem(indexes_dict, &text(&item["entity_name"])),
            "command",
        ) = Value::from(sql);
        Ok(())
    }

    pub fn added_relation(&mut self, item: &Value) -> Result<()> {
        let (schema_name, table_name) = (text(&item["schema_name"]), text(&item["table_name"]));
        if self.has_capability("inline_foreign_keys")
            && self.unsupported(
                "add_constraint",
                &format!("foreign key on {schema_name}.{table_name}"),
            )
        {
            return Ok(());
        }
        getitem(self.table_dict(&schema_name, &table_name), "relations");
        let sql = format!("ADD {}", self.foreign_key_sql(item)?);
        let relations = getitem(self.table_dict(&schema_name, &table_name), "relations");
        relations[text(&item["entity_name"])] = json!({"command": sql});
        Ok(())
    }

    /// Python `foreignKeySql`.
    pub fn foreign_key_sql(&self, item: &Value) -> Result<String> {
        let relattr = &item["attributes"];
        self.db.adapter_ref().struct_foreign_key_sql(
            &text(&item["entity_name"]),
            &strings(&relattr["columns"]),
            &text(&relattr["related_table"]),
            &text(&relattr["related_schema"]),
            &strings(&relattr["related_columns"]),
            get_str(relattr, "on_delete"),
            get_str(relattr, "on_update"),
            get_bool(relattr, "deferrable"),
            get_bool(relattr, "initially_deferred"),
        )
    }

    pub fn added_constraint(&mut self, item: &Value) -> Result<()> {
        let (schema_name, table_name) = (text(&item["schema_name"]), text(&item["table_name"]));
        let attributes = &item["attributes"];
        if self.unsupported(
            "add_constraint",
            &format!(
                "constraint {} on {schema_name}.{table_name}",
                python_str(&attributes["constraint_name"])
            ),
        ) {
            return Ok(());
        }
        getitem(self.table_dict(&schema_name, &table_name), "constraints");
        let columns = attributes
            .get("columns")
            .filter(|value| !value.is_null())
            .map(strings);
        let sql = self.db.adapter_ref().struct_constraint_sql(
            &text(&attributes["constraint_name"]),
            &text(&attributes["constraint_type"]),
            columns.as_deref(),
            get_str(attributes, "check_clause"),
        )?;
        let constraints_dict = getitem(self.table_dict(&schema_name, &table_name), "constraints");
        constraints_dict[text(&item["entity_name"])] = json!({"command": format!("ADD {sql}")});
        Ok(())
    }

    pub fn added_extension(&mut self, item: &Value) -> Result<()> {
        let name = text(&item["entity_name"]);
        let sql = self.db.adapter_ref().struct_create_extension_sql(&name)?;
        *getpath(&mut self.commands, &["db", "extensions", &name, "command"]) = Value::from(sql);
        Ok(())
    }

    pub fn changed_table(
        &mut self,
        item: &mut Value,
        changed_attribute: &str,
        _oldvalue: &Value,
        newvalue: &Value,
    ) -> Result<()> {
        let (schema_name, table_name) = (text(&item["schema_name"]), text(&item["table_name"]));
        if changed_attribute == "pkeys" {
            let adapter = self.db.adapter_ref();
            let drop_pk_sql = adapter.struct_drop_table_pkey_sql(&schema_name, &table_name)?;
            let add_pk_sql = adapter.struct_add_table_pkey_sql(
                &schema_name,
                &table_name,
                &python_str(newvalue),
            )?;
            *getitem(self.table_dict(&schema_name, &table_name), "command") =
                Value::from(format!("{drop_pk_sql}\n{add_pk_sql}"));
        } else if changed_attribute == "comment" {
            let sql = self.db.adapter_ref().struct_comment_on_table_sql(
                &schema_name,
                &table_name,
                newvalue.as_str(),
            )?;
            self.add_post_command(&schema_name, &table_name, sql);
        }
        Ok(())
    }

    pub fn is_empty_column(&mut self, item: &Value) -> Result<bool> {
        if self.conversion_checks.is_some() {
            let (schema, table, name) = (
                text(&item["schema_name"]),
                text(&item["table_name"]),
                text(&item["column_name"]),
            );
            let actual = self.sql_structure["root"]["schemas"][&schema]["tables"][&table]
                ["columns"][&name]
                .clone();
            let predicate = format!(
                "{} IS NOT NULL",
                self.db.adapter_ref().adapt_sql_name(&name)
            );
            let checks = self.conversion_checks.as_mut().expect("checked above");
            let (nonnull, _) = checks.add(
                &schema,
                &table,
                &name,
                &predicate,
                &actual["attributes"]["dtype"],
                &item["attributes"]["dtype"],
            )?;
            return Ok(nonnull == 0);
        }
        let empty = self.db.adapter().struct_is_empty_column(
            &text(&item["schema_name"]),
            &text(&item["table_name"]),
            &text(&item["column_name"]),
        )?;
        if empty {
            let col = self
                .db
                .adapter_ref()
                .adapt_sql_name(&text(&item["column_name"]));
            self.guard_conversion(item, &format!("{col} IS NOT NULL"), 0);
        }
        Ok(empty)
    }

    /// Python `_guard_conversion`.
    fn guard_conversion(&mut self, item: &Value, predicate: &str, expected: i64) {
        if self.db.adapter_ref().has_execute_guarded_ddl() {
            let key = (text(&item["schema_name"]), text(&item["table_name"]));
            self.conversion_guards
                .entry(key)
                .or_default()
                .push((predicate.to_string(), expected));
        }
    }

    pub fn changed_column(
        &mut self,
        item: &mut Value,
        changed_attribute: &str,
        oldvalue: &Value,
        newvalue: &Value,
    ) -> Result<()> {
        let (schema_name, table_name) = (text(&item["schema_name"]), text(&item["table_name"]));
        if (changed_attribute == "size" || changed_attribute == "dtype")
            && self.has_capability("lossless_column_conversion")
        {
            let column = text(&item["entity_name"]);
            let actual =
                &self.sql_structure["root"]["schemas"][&schema_name]["tables"][&table_name];
            let before = text(&actual["columns"][&column]["attributes"]["dtype"]);
            let after = text(&item["attributes"]["dtype"]);
            let pkeys_text = get_str(&actual["attributes"], "pkeys")
                .unwrap_or_default()
                .to_string();
            let pkeys: Vec<&str> = pkeys_text.split(',').collect();
            if let (Some(_), Some(target)) = (affinity(&before), affinity(&after)) {
                if !pkeys.contains(&column.as_str()) {
                    let sql_type = self
                        .db
                        .adapter_ref()
                        .column_sql_type(&after, get_str(&item["attributes"], "size"))?;
                    let table_dict = self.table_dict(&schema_name, &table_name);
                    let changes = crate::python::getitem_or(
                        table_dict,
                        "sqlite_conversions",
                        Value::Object(Map::new()),
                    );
                    changes[&column] =
                        json!({"name": column, "type": sql_type, "affinity": target});
                    return Ok(());
                }
            }
        }
        if (changed_attribute == "size" || changed_attribute == "dtype")
            && self.unsupported(
                "alter_column_type",
                &format!(
                    "{changed_attribute} change on {schema_name}.{table_name}.{}",
                    text(&item["entity_name"])
                ),
            )
        {
            return Ok(());
        }
        getitem(self.table_dict(&schema_name, &table_name), "columns");
        let column_name = text(&item["entity_name"]);
        if changed_attribute == "size" && !get_bool(item, "_rebuilt") {
            let before = text(
                &self.sql_structure["root"]["schemas"][&schema_name]["tables"][&table_name]
                    ["columns"][&column_name]["attributes"]["dtype"],
            );
            let after = text(&item["attributes"]["dtype"]);
            let compatible = self
                .db
                .adapter_ref()
                .type_compatibility()
                .contains(&(before.as_str(), after.as_str()));
            if before == after || compatible {
                if self.has_capability("conversion_loss_rule") {
                    self.apply_type_conversion(item, &column_name, &before, &after)?;
                } else if Self::size_widens(oldvalue, newvalue)? || self.is_empty_column(item)? {
                    self.handle_size_change(item, &column_name)?;
                } else {
                    self.record_skipped(
                        "alter_column_type",
                        &format!(
                            "{schema_name}.{table_name}.{column_name}: size {} -> {} on a populated column needs an explicit migration",
                            python_str(oldvalue),
                            python_str(newvalue)
                        ),
                        "skipped",
                    );
                }
            }
        } else if changed_attribute == "dtype" {
            self.handle_dtype_change(item, &column_name, oldvalue, newvalue)?;
        } else if changed_attribute == "notnull" {
            let sql = if python_bool(newvalue) {
                self.db
                    .adapter_ref()
                    .struct_add_not_null_sql(&column_name)?
            } else {
                self.db
                    .adapter_ref()
                    .struct_drop_not_null_sql(&column_name)?
            };
            self.set_column_command(&schema_name, &table_name, &column_name, sql);
        } else if changed_attribute == "unique" {
            if python_bool(newvalue) {
                if self.unsupported(
                    "add_constraint",
                    &format!("unique on {schema_name}.{table_name}.{column_name}"),
                ) {
                    return Ok(());
                }
                self.add_column_unique_constraint(item)?;
            } else {
                if self.unsupported(
                    "drop_constraint",
                    &format!("unique removal on {schema_name}.{table_name}.{column_name}"),
                ) {
                    return Ok(());
                }
                self.drop_column_uniqueness(item)?;
            }
        } else if changed_attribute == "comment" {
            let sql = self.db.adapter_ref().struct_comment_on_column_sql(
                &schema_name,
                &table_name,
                &column_name,
                newvalue.as_str(),
            )?;
            self.add_post_command(&schema_name, &table_name, sql);
        } else if changed_attribute == "generated_expression" {
            self.changed_generated_expression(item, oldvalue, newvalue)?;
        }
        Ok(())
    }

    /// Python `columns_dict[column_name]['command'] = sql`.
    fn set_column_command(
        &mut self,
        schema_name: &str,
        table_name: &str,
        column_name: &str,
        sql: String,
    ) {
        let columns_dict = getitem(self.table_dict(schema_name, table_name), "columns");
        *getitem(getitem(columns_dict, column_name), "command") = Value::from(sql);
    }

    pub fn changed_generated_expression(
        &mut self,
        item: &Value,
        oldvalue: &Value,
        newvalue: &Value,
    ) -> Result<()> {
        let (schema_name, table_name) = (text(&item["schema_name"]), text(&item["table_name"]));
        let reader = if self.conversion_connection {
            self.db.adapter().conversion_reader()?
        } else {
            self.db.adapter().reader()
        };
        if !reader.reads_generated_expressions() {
            return Ok(());
        }
        if python_bool(oldvalue)
            && python_bool(newvalue)
            && reader.same_generated_expression(
                &schema_name,
                &table_name,
                &text(newvalue),
                &text(oldvalue),
            )?
        {
            return Ok(());
        }
        self.record_skipped(
            "alter_generated_expression",
            &format!(
                "{schema_name}.{table_name}.{}; explicit migration required",
                text(&item["entity_name"])
            ),
            "skipped",
        );
        Ok(())
    }

    /// Python `dropColumnUniqueness`.
    pub fn drop_column_uniqueness(&mut self, item: &Value) -> Result<()> {
        let (schema, table) = (text(&item["schema_name"]), text(&item["table_name"]));
        let key = (schema.clone(), table.clone(), text(&item["entity_name"]));
        let objects = self
            .column_unique_objects
            .get(&key)
            .cloned()
            .unwrap_or_default();
        for (kind, name) in objects {
            if kind == "constraint" {
                let sql = self.db.adapter_ref().struct_drop_constraint_sql(&name)?;
                let table_dict = self.table_dict(&schema, &table);
                getitem(table_dict, "constraints")[format!("drop_{name}")] =
                    json!({"command": sql});
            } else {
                let sql = self
                    .db
                    .adapter_ref()
                    .struct_drop_index_sql(&schema, &table, &name)?;
                let table_dict = self.table_dict(&schema, &table);
                getitem(table_dict, "indexes")[format!("drop_{name}")] = json!({"command": sql});
            }
        }
        Ok(())
    }

    /// Python `_size_widens`.
    pub fn size_widens(oldsize: &Value, newsize: &Value) -> Result<bool> {
        fn limits(size: &Value) -> Result<Option<Vec<i64>>> {
            if size.is_null() || size.as_str() == Some("") {
                return Ok(None);
            }
            let text = python_str(size);
            let parse = |part: &str| {
                part.trim().parse::<i64>().map_err(|_| {
                    Error::ValueError(format!("invalid literal for int() with base 10: '{part}'"))
                })
            };
            if text.contains(',') {
                let parts: Vec<i64> = text.split(',').map(parse).collect::<Result<_>>()?;
                let [precision, scale] = parts.as_slice() else {
                    return Err(Error::ValueError(format!(
                        "too many values to unpack: '{text}'"
                    )));
                };
                return Ok(Some(vec![precision - scale, *scale]));
            }
            Ok(Some(vec![parse(
                text.rsplit(':').next().unwrap_or_default(),
            )?]))
        }
        let (before, after) = (limits(oldsize)?, limits(newsize)?);
        let Some(after) = after else {
            return Ok(true);
        };
        let Some(before) = before.filter(|before| before.len() == after.len()) else {
            return Ok(false);
        };
        Ok(before.iter().zip(&after).all(|(old, new)| new >= old))
    }

    /// Python `_handle_size_change`.
    fn handle_size_change(&mut self, item: &Value, column_name: &str) -> Result<()> {
        let (schema_name, table_name) = (text(&item["schema_name"]), text(&item["table_name"]));
        let existing_command = {
            let columns_dict = getitem(self.table_dict(&schema_name, &table_name), "columns");
            get_str(getitem(columns_dict, column_name), "command")
                .unwrap_or_default()
                .to_string()
        };
        let new_sql_type = self.db.adapter_ref().column_sql_type(
            &text(&item["attributes"]["dtype"]),
            get_str(&item["attributes"], "size"),
        )?;
        let sql = if !existing_command.contains("USING") {
            self.db
                .adapter_ref()
                .struct_alter_column_sql(column_name, &new_sql_type)?
        } else {
            let pattern = Regex::new(r"TYPE\s+\S+(\s+USING)").expect("valid pattern");
            pattern
                .replace_all(
                    &existing_command,
                    format!("TYPE {new_sql_type}${{1}}").as_str(),
                )
                .into_owned()
        };
        self.set_column_command(&schema_name, &table_name, column_name, sql);
        Ok(())
    }

    /// Python `_handle_dtype_change`.
    fn handle_dtype_change(
        &mut self,
        item: &mut Value,
        column_name: &str,
        oldvalue: &Value,
        newvalue: &Value,
    ) -> Result<()> {
        let (old, new) = (
            oldvalue.as_str().unwrap_or_default(),
            newvalue.as_str().unwrap_or_default(),
        );
        let adapter = self.db.adapter_ref();
        if adapter.type_compatibility().contains(&(old, new)) {
            return Ok(());
        }
        if old == "serial4" || new == "serial4" {
            return Err(Error::SqlMigrationError(
                "Changing to or from serial4 requires an explicit migration; automatic conversion is not supported"
                    .to_string(),
            ));
        }
        let conversion = type_conversion(adapter.type_conversions(), old, new);
        let base_procedure = adapter.capabilities().contains(&"conversion_loss_rule")
            && !adapter.writer().alter_using()
            && conversion.is_some();
        let (schema_name, table_name) = (text(&item["schema_name"]), text(&item["table_name"]));
        if TEXT_TYPES.contains(&new) && !TEXT_TYPES.contains(&old) && !base_procedure {
            let new_sql_type = adapter.column_sql_type(
                &text(&item["attributes"]["dtype"]),
                get_str(&item["attributes"], "size"),
            )?;
            let sql = if old == "O" {
                let conversion_expression =
                    format!("encode({}, 'hex')", adapter.adapt_sql_name(column_name));
                adapter.struct_alter_column_with_conversion_sql(
                    column_name,
                    &new_sql_type,
                    &conversion_expression,
                )?
            } else {
                adapter.struct_alter_column_sql(column_name, &new_sql_type)?
            };
            self.set_column_command(&schema_name, &table_name, column_name, sql);
            return Ok(());
        }
        if conversion.is_some() {
            self.apply_type_conversion(item, column_name, old, new)?;
        } else if self.is_empty_column(item)? {
            let entity_name = text(&item["entity_name"]);
            let sql = format!(
                "DROP COLUMN {}",
                self.db.adapter_ref().adapt_sql_name(&entity_name)
            );
            let rem = format!("rem_{entity_name}");
            self.set_column_command(&schema_name, &table_name, &rem, sql);
            self.added_column(item)?;
            item["_rebuilt"] = Value::Bool(true);
        } else {
            self.record_skipped(
                "alter_column_type",
                &format!(
                    "{schema_name}.{table_name}.{}: {} -> {} on a populated column needs an explicit migration",
                    text(&item["entity_name"]),
                    python_str(oldvalue),
                    python_str(newvalue)
                ),
                "skipped",
            );
        }
        Ok(())
    }

    /// Python `_apply_type_conversion`.
    fn apply_type_conversion(
        &mut self,
        item: &Value,
        column_name: &str,
        oldvalue: &str,
        newvalue: &str,
    ) -> Result<()> {
        let (schema_name, table_name) = (text(&item["schema_name"]), text(&item["table_name"]));
        let actual_table =
            self.sql_structure["root"]["schemas"][&schema_name]["tables"][&table_name].clone();
        let actual = actual_table["columns"][column_name]["attributes"].clone();
        let actual_size = actual.get("size").cloned().unwrap_or(Value::Null);
        let new_size_value = item["attributes"]
            .get("size")
            .cloned()
            .unwrap_or(Value::Null);
        let text_widening = oldvalue == newvalue
            && ["A", "C", "T"].contains(&newvalue)
            && Self::size_widens(&actual_size, &new_size_value)?;
        let refusal = if text_widening {
            None
        } else {
            self.db
                .adapter()
                .conversion_refusal(&schema_name, &table_name, column_name)?
        };
        if let Some(refusal) = refusal.filter(|text| !text.is_empty()) {
            self.record_skipped(
                "alter_column_type",
                &format!("{schema_name}.{table_name}.{column_name}: {refusal}"),
                "skipped",
            );
            return Ok(());
        }
        let adapter = self.db.adapter_ref();
        let conversion_def =
            type_conversion(adapter.type_conversions(), oldvalue, newvalue).flatten();
        let full_table = format!(
            "{}.{}",
            adapter.adapt_sql_name(&schema_name),
            adapter.adapt_sql_name(&table_name)
        );
        let column = adapter.adapt_sql_name(column_name);
        let new_dtype = text(&item["attributes"]["dtype"]);
        let new_size = get_str(&item["attributes"], "size");
        let new_sql_type = adapter.column_sql_type(&new_dtype, new_size)?;
        let old_sql_type =
            adapter.column_sql_type(&text(&actual["dtype"]), get_str(&actual, "size"))?;
        let writer = adapter.writer();
        let alter_using = writer.alter_using();
        let (converted, exact) = if !alter_using {
            let converted = writer.conversion_cast_sql(&column, &new_dtype, new_size)?;
            let exact = writer.exact_conversion_sql(
                &column,
                &converted,
                &text(&actual["dtype"]),
                get_str(&actual, "size"),
                &new_dtype,
                new_size,
            )?;
            (converted, exact)
        } else if let Some(conversion_def) = conversion_def {
            let converted = crate::python::str_format(
                conversion_def,
                &[("column_name", &column), ("new_sql_type", &new_sql_type)],
            );
            let exact = format!("({converted})::{old_sql_type} IS NOT DISTINCT FROM {column}");
            (converted, exact)
        } else {
            let converted = format!("{column}::{new_sql_type}");
            let exact = format!("({converted})::{old_sql_type} IS NOT DISTINCT FROM {column}");
            (converted, exact)
        };
        let (lost, nulls) = if let Some(checks) = self.conversion_checks.as_mut() {
            checks.add(
                &schema_name,
                &table_name,
                column_name,
                &format!("NOT ({exact})"),
                &Value::from(oldvalue),
                &Value::from(newvalue),
            )?
        } else {
            let rows = self.db.execute(
                &format!(
                    "SELECT count(CASE WHEN NOT ({exact}) THEN 1 END), count(CASE WHEN {column} IS NULL THEN 1 END) FROM {full_table}"
                ),
                &[],
            )?;
            self.db.commit()?;
            let row = rows.first().cloned().unwrap_or_default();
            let lost = row.first().and_then(Value::as_i64).unwrap_or_default();
            let nulls = row.get(1).and_then(Value::as_i64).unwrap_or_default();
            self.guard_conversion(item, &format!("NOT ({exact})"), lost);
            (lost, nulls)
        };
        let change_type = if alter_using {
            None
        } else {
            Some(self.db.adapter_ref().writer().change_column_type_sql(
                column_name,
                &new_dtype,
                new_size,
                get_bool(&item["attributes"], "notnull"),
                get_str(&item["attributes"], "sqldefault"),
            )?)
        };
        if lost == 0 {
            let sql = if !alter_using {
                change_type.clone().unwrap_or_default()
            } else if conversion_def.is_some() {
                self.db
                    .adapter_ref()
                    .struct_alter_column_with_conversion_sql(
                        column_name,
                        &new_sql_type,
                        &converted,
                    )?
            } else {
                self.db
                    .adapter_ref()
                    .struct_alter_column_sql(column_name, &new_sql_type)?
            };
            self.set_column_command(&schema_name, &table_name, column_name, sql);
            return Ok(());
        }
        let context = format!("{schema_name}.{table_name} ({column_name})");
        let backup_column_name = format!("{column_name}_bck");
        let desired_columns = &self.orm_structure()["root"]["schemas"][&schema_name]["tables"]
            [&table_name]["columns"];
        let used_names: Vec<String> = actual_table["columns"]
            .as_object()
            .into_iter()
            .flat_map(|map| map.keys())
            .chain(
                desired_columns
                    .as_object()
                    .into_iter()
                    .flat_map(|map| map.keys()),
            )
            .map(|name| name.to_lowercase())
            .collect();
        let problem = if get_bool(&actual, "notnull") || get_bool(&item["attributes"], "notnull") {
            Some(format!(
                "{column_name}: NOT NULL prevents replacing incompatible values"
            ))
        } else if !self.force {
            Some("conversion would lose values".to_string())
        } else if self.backup && used_names.contains(&backup_column_name.to_lowercase()) {
            Some(format!("{column_name}: backup column name already in use"))
        } else {
            None
        };
        if let Some(problem) = problem {
            self.record_skipped(
                "lossless_column_conversion",
                &format!("{context}: {problem}"),
                "skipped",
            );
            return Ok(());
        }
        let mut new_pre_commands = Vec::new();
        let (check, expected);
        if self.backup {
            let adapter = self.db.adapter_ref();
            let backup = adapter.adapt_sql_name(&backup_column_name);
            new_pre_commands.push(format!(
                "ALTER TABLE {full_table} {}",
                adapter.struct_add_column_sql(&format!("{backup} {old_sql_type}"))?
            ));
            new_pre_commands.push(format!("UPDATE {full_table} SET {backup} = {column}"));
            if adapter.capabilities().contains(&"comments") {
                new_pre_commands.push(adapter.struct_comment_on_column_sql(
                    &schema_name,
                    &table_name,
                    &backup_column_name,
                    Some(BACKUP_COMMENT),
                )?);
            }
            check = format!(
                "SELECT count(*) FROM {full_table} WHERE {backup} IS NOT NULL AND {column} IS NULL"
            );
            expected = lost;
            let conversion = if oldvalue != newvalue {
                format!("{oldvalue} -> {newvalue}")
            } else {
                format!("{old_sql_type} -> {new_sql_type}")
            };
            self.planned_backups.insert(
                format!("{schema_name}.{table_name}.{column_name}"),
                json!({
                    "conversion": conversion,
                    "lost_values": lost,
                    "backup_column": backup_column_name,
                    "message": format!("{lost} value(s) preserved in {backup_column_name}"),
                }),
            );
        } else {
            check = format!("SELECT count(*) FROM {full_table} WHERE {column} IS NULL");
            expected = lost + nulls;
        }
        let message = format!("lost value count changed for {context}");
        let adapter = self.db.adapter_ref();
        let writer = adapter.writer();
        if !alter_using {
            new_pre_commands.push(writer.count_check_sql(
                &format!("SELECT count(*) FROM {full_table} WHERE NOT ({exact})"),
                lost,
                &message,
            )?);
            new_pre_commands.extend(writer.set_lost_values_null_sql(
                &full_table,
                &column,
                &exact,
            )?);
            let atomic = adapter.supports_atomic_ddl();
            let pre_commands =
                setdefault_list(self.table_dict(&schema_name, &table_name), "pre_commands");
            pre_commands.extend(new_pre_commands.into_iter().map(Value::from));
            self.set_column_command(
                &schema_name,
                &table_name,
                column_name,
                change_type.unwrap_or_default(),
            );
            if !atomic {
                self.warnings.push(format!(
                    "{context}: this dialect commits each DDL statement. The lost value check runs before any value changes; a failure after it is not rolled back"
                ));
            }
            return Ok(());
        }
        let count_check = writer.count_check_sql(&check, expected, &message)?;
        let sql = adapter.struct_alter_column_with_conversion_sql(
            column_name,
            &new_sql_type,
            &format!("CASE WHEN {exact} THEN {converted} END"),
        )?;
        let pre_commands =
            setdefault_list(self.table_dict(&schema_name, &table_name), "pre_commands");
        pre_commands.extend(new_pre_commands.into_iter().map(Value::from));
        self.add_post_command(&schema_name, &table_name, count_check);
        self.set_column_command(&schema_name, &table_name, column_name, sql);
        Ok(())
    }

    pub fn changed_index(
        &mut self,
        item: &mut Value,
        changed_attribute: &str,
        _oldvalue: &Value,
        _newvalue: &Value,
    ) -> Result<()> {
        let (schema, table) = (text(&item["schema_name"]), text(&item["table_name"]));
        getitem(self.table_dict(&schema, &table), "indexes");
        let entity_name = text(&item["entity_name"]);
        let previous = self.sql_structure["root"]["schemas"][&schema]["tables"][&table]["indexes"]
            [&entity_name]
            .clone();
        let old_name = get_str(&previous["attributes"], "index_name")
            .filter(|name| !name.is_empty())
            .unwrap_or(&entity_name)
            .to_string();
        let mut new_name = get_str(&item["attributes"], "index_name")
            .filter(|name| !name.is_empty())
            .unwrap_or(&entity_name)
            .to_string();
        if self.ignore_constraint_name {
            new_name = old_name.clone();
            if changed_attribute == "index_name" {
                return Ok(());
            }
        }
        let without_name = |attributes: &Value| -> Value {
            let mut map = attributes.as_object().cloned().unwrap_or_default();
            map.shift_remove("index_name");
            Value::Object(map)
        };
        let old_attrs = without_name(&previous["attributes"]);
        let new_attrs = without_name(&item["attributes"]);
        let mut sql = if python_eq(&old_attrs, &new_attrs) {
            self.db
                .adapter_ref()
                .struct_rename_index_sql(&schema, &table, &old_name, &new_name)?
        } else {
            None
        };
        if sql.is_none() {
            let mut replacement = item.clone();
            replacement["attributes"]["index_name"] = Value::from(new_name);
            sql = Some(format!(
                "{}\n{}",
                self.db
                    .adapter_ref()
                    .struct_drop_index_sql(&schema, &table, &old_name)?,
                self.create_index_sql(&replacement)?
            ));
        }
        let indexes_dict = getitem(self.table_dict(&schema, &table), "indexes");
        *getitem(getitem(indexes_dict, &entity_name), "command") =
            Value::from(sql.unwrap_or_default());
        Ok(())
    }

    pub fn changed_relation(
        &mut self,
        item: &mut Value,
        changed_attribute: &str,
        oldvalue: &Value,
        newvalue: &Value,
    ) -> Result<()> {
        let (schema_name, table_name) = (text(&item["schema_name"]), text(&item["table_name"]));
        getitem(self.table_dict(&schema_name, &table_name), "relations");
        let entity_name = text(&item["entity_name"]);
        if changed_attribute == "constraint_name" {
            if self.ignore_constraint_name {
                item["attributes"]["constraint_name"] = oldvalue.clone();
            } else if !self.unsupported(
                "drop_constraint",
                &format!("foreign key rename on {schema_name}.{table_name}"),
            ) {
                let adapter = self.db.adapter_ref();
                let sql = format!(
                    "RENAME CONSTRAINT {} TO {};",
                    adapter.adapt_sql_name(&text(oldvalue)),
                    adapter.adapt_sql_name(&text(newvalue))
                );
                let relations_dict =
                    getitem(self.table_dict(&schema_name, &table_name), "relations");
                *getitem(
                    getitem(relations_dict, &format!("rem_{entity_name}")),
                    "command",
                ) = Value::from(sql);
            }
            return Ok(());
        }
        if self.unsupported(
            "drop_constraint",
            &format!("foreign key rebuild on {schema_name}.{table_name} ({entity_name})"),
        ) {
            return Ok(());
        }
        let relattr = &item["attributes"];
        let adapter = self.db.adapter_ref();
        let add_sql = adapter.struct_foreign_key_sql(
            &text(&relattr["constraint_name"]),
            &strings(&relattr["columns"]),
            &text(&relattr["related_table"]),
            &text(&relattr["related_schema"]),
            &strings(&relattr["related_columns"]),
            get_str(relattr, "on_delete"),
            get_str(relattr, "on_update"),
            get_bool(relattr, "deferrable"),
            get_bool(relattr, "initially_deferred"),
        )?;
        let drop_sql = adapter.struct_drop_constraint_sql(&text(&relattr["constraint_name"]))?;
        let relations_dict = getitem(self.table_dict(&schema_name, &table_name), "relations");
        *getitem(
            getitem(relations_dict, &format!("rem_{entity_name}")),
            "command",
        ) = Value::from(drop_sql);
        *getitem(
            getitem(relations_dict, &format!("add_{entity_name}")),
            "command",
        ) = Value::from(format!("ADD {add_sql}"));
        Ok(())
    }

    pub fn changed_constraint(
        &mut self,
        item: &mut Value,
        changed_attribute: &str,
        oldvalue: &Value,
        newvalue: &Value,
    ) -> Result<()> {
        let (schema_name, table_name) = (text(&item["schema_name"]), text(&item["table_name"]));
        getitem(self.table_dict(&schema_name, &table_name), "constraints");
        let entity_name = text(&item["entity_name"]);
        if changed_attribute == "constraint_name" {
            if self.ignore_constraint_name {
                item["attributes"]["constraint_name"] = oldvalue.clone();
            } else if !self.unsupported(
                "drop_constraint",
                &format!("constraint rename on {schema_name}.{table_name}"),
            ) {
                let adapter = self.db.adapter_ref();
                let sql = format!(
                    "RENAME CONSTRAINT {} TO {};",
                    adapter.adapt_sql_name(&text(oldvalue)),
                    adapter.adapt_sql_name(&text(newvalue))
                );
                let constraints_dict =
                    getitem(self.table_dict(&schema_name, &table_name), "constraints");
                *getitem(
                    getitem(constraints_dict, &format!("rem_{entity_name}")),
                    "command",
                ) = Value::from(sql);
            }
            return Ok(());
        }
        if self.unsupported(
            "drop_constraint",
            &format!("constraint rebuild on {schema_name}.{table_name} ({entity_name})"),
        ) {
            return Ok(());
        }
        let constraint_attr = &item["attributes"];
        let adapter = self.db.adapter_ref();
        let columns = constraint_attr
            .get("columns")
            .filter(|value| !value.is_null())
            .map(strings);
        let add_sql = adapter.struct_constraint_sql(
            &text(&constraint_attr["constraint_name"]),
            &text(&constraint_attr["constraint_type"]),
            columns.as_deref(),
            get_str(constraint_attr, "check_clause"),
        )?;
        let drop_sql = format!(
            "DROP CONSTRAINT {}",
            adapter.adapt_sql_name(&text(&constraint_attr["constraint_name"]))
        );
        let constraints_dict = getitem(self.table_dict(&schema_name, &table_name), "constraints");
        *getitem(
            getitem(constraints_dict, &format!("drop_{entity_name}")),
            "command",
        ) = Value::from(drop_sql);
        *getitem(
            getitem(constraints_dict, &format!("add_{entity_name}")),
            "command",
        ) = Value::from(format!("ADD {add_sql}"));
        Ok(())
    }

    pub fn removals(&mut self) -> &mut Value {
        getpath(&mut self.commands, &["db", "removals"])
    }

    pub fn removed_table(&mut self, item: &Value) {
        self.removals();
        self.removal_tables.insert(
            (text(&item["schema_name"]), text(&item["table_name"])),
            item.clone(),
        );
    }

    pub fn plan_table_removals(&mut self) -> Result<()> {
        self.removals();
        let mut pending = self.removal_tables.clone();
        if pending.is_empty() {
            return Ok(());
        }
        let has_drop_constraint = self.has_capability("drop_constraint");
        if !has_drop_constraint {
            let schemas = self.sql_structure["root"]["schemas"]
                .as_object()
                .cloned()
                .unwrap_or_default();
            for (schema_name, schema) in &schemas {
                let tables = schema
                    .get("tables")
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                for (table_name, table) in &tables {
                    if pending.contains_key(&(schema_name.clone(), table_name.clone())) {
                        continue;
                    }
                    let relations = table
                        .get("relations")
                        .and_then(Value::as_object)
                        .cloned()
                        .unwrap_or_default();
                    for relation in relations.values() {
                        let target = (
                            text(&relation["attributes"]["related_schema"]),
                            text(&relation["attributes"]["related_table"]),
                        );
                        if pending.contains_key(&target) {
                            pending.shift_remove(&target);
                            self.record_skipped(
                                "drop_constraint",
                                &format!(
                                    "table removal {}.{}: a foreign key of {schema_name}.{table_name} references it",
                                    target.0, target.1
                                ),
                                "skipped",
                            );
                        }
                    }
                }
            }
        }
        setdefault_list(self.removals(), "table_commands");
        let mut commands = Vec::new();
        while !pending.is_empty() {
            let mut referenced = Vec::new();
            for (key, item) in &pending {
                let relations = item
                    .get("relations")
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                for relation in relations.values() {
                    let target = (
                        text(&relation["attributes"]["related_schema"]),
                        text(&relation["attributes"]["related_table"]),
                    );
                    if &target != key {
                        referenced.push(target);
                    }
                }
            }
            let mut ready: Vec<(String, String)> = pending
                .keys()
                .filter(|key| !referenced.contains(key))
                .cloned()
                .collect();
            if ready.is_empty() {
                if has_drop_constraint {
                    for item in pending.clone().values() {
                        let relations = item
                            .get("relations")
                            .and_then(Value::as_object)
                            .cloned()
                            .unwrap_or_default();
                        for relation in relations.values() {
                            self.removed_relation(relation)?;
                        }
                    }
                }
                ready = pending.keys().cloned().collect();
            }
            for key in ready {
                let item = pending.shift_remove(&key).unwrap_or(Value::Null);
                commands.push(format!("DROP TABLE {};", self.table_sql_name(&item)));
                for column in item["columns"]
                    .as_object()
                    .cloned()
                    .unwrap_or_default()
                    .values()
                {
                    if self.serial_sequence(column) {
                        let sql = self.db.adapter_ref().writer().drop_serial_sequence_sql(
                            &text(&item["schema_name"]),
                            &text(&item["table_name"]),
                            &text(&column["entity_name"]),
                        )?;
                        commands.push(format!("{sql};"));
                    }
                }
            }
        }
        setdefault_list(self.removals(), "table_commands")
            .extend(commands.into_iter().map(Value::from));
        Ok(())
    }

    pub fn removed_column(&mut self, item: &Value) -> Result<()> {
        let entity_name = text(&item["entity_name"]);
        if entity_name.ends_with("_bck")
            && (get_str(&item["attributes"], "sqldefault") == Some(BACKUP_DEFAULT)
                || get_str(&item["attributes"], "comment") == Some(BACKUP_COMMENT)
                || self.backup_without_marker(item))
        {
            return Ok(());
        }
        let (schema_name, table_name) = (text(&item["schema_name"]), text(&item["table_name"]));
        let sql = format!(
            "DROP COLUMN {}",
            self.db.adapter_ref().adapt_sql_name(&entity_name)
        );
        self.set_column_command(&schema_name, &table_name, &entity_name, sql);
        if self.serial_sequence(item) {
            let sql = self.db.adapter_ref().writer().drop_serial_sequence_sql(
                &schema_name,
                &table_name,
                &entity_name,
            )?;
            self.add_post_command(&schema_name, &table_name, sql);
        }
        Ok(())
    }

    pub fn backup_without_marker(&self, item: &Value) -> bool {
        if self.has_capability("comments") || self.has_capability("lossless_column_conversion") {
            return false;
        }
        let table = &self.sql_structure["root"]["schemas"][text(&item["schema_name"])]["tables"]
            [text(&item["table_name"])];
        let entity_name = text(&item["entity_name"]);
        let base = entity_name.strip_suffix("_bck").unwrap_or(&entity_name);
        table["columns"].get(base).is_some()
    }

    pub fn removed_index(&mut self, item: &Value) -> Result<()> {
        if get_bool(&item["attributes"], "constraint_type") {
            return Ok(());
        }
        let entity_name = text(&item["entity_name"]);
        let name = get_str(&item["attributes"], "index_name")
            .filter(|name| !name.is_empty())
            .unwrap_or(&entity_name)
            .to_string();
        let (schema_name, table_name) = (text(&item["schema_name"]), text(&item["table_name"]));
        getitem(self.table_dict(&schema_name, &table_name), "indexes");
        let sql = self
            .db
            .adapter_ref()
            .struct_drop_index_sql(&schema_name, &table_name, &name)?;
        let indexes_dict = getitem(self.table_dict(&schema_name, &table_name), "indexes");
        *getitem(getitem(indexes_dict, &entity_name), "command") = Value::from(sql);
        Ok(())
    }

    pub fn removed_relation(&mut self, item: &Value) -> Result<()> {
        let (schema_name, table_name) = (text(&item["schema_name"]), text(&item["table_name"]));
        let entity_name = text(&item["entity_name"]);
        let context = format!("foreign key removal on {schema_name}.{table_name} ({entity_name})");
        if self.unsupported("drop_constraint", &context) {
            return Ok(());
        }
        let constraint_name = get_str(&item["attributes"], "constraint_name")
            .filter(|name| !name.is_empty())
            .unwrap_or(&entity_name)
            .to_string();
        let drop_sql = self
            .db
            .adapter_ref()
            .struct_drop_constraint_sql(&constraint_name)?;
        let table_sql_name = self.table_sql_name(item);
        setdefault_list(self.removals(), "relations").push(Value::from(format!(
            "ALTER TABLE {table_sql_name}\n {drop_sql};"
        )));
        let index_name =
            self.db
                .adapter()
                .foreign_key_index(&schema_name, &table_name, &constraint_name)?;
        if let Some(index_name) = index_name.filter(|name| !name.is_empty()) {
            let sql = self.db.adapter_ref().struct_drop_index_sql(
                &schema_name,
                &table_name,
                &index_name,
            )?;
            setdefault_list(self.removals(), "relations").push(Value::from(sql));
        }
        Ok(())
    }

    /// Python `addColumnUniqueConstraint`.
    pub fn add_column_unique_constraint(&mut self, col: &Value) -> Result<()> {
        let (schema_name, table_name) = (text(&col["schema_name"]), text(&col["table_name"]));
        self.table_dict(&schema_name, &table_name);
        let columns = vec![text(&col["entity_name"])];
        let constraint_name = hashed_name(&schema_name, &table_name, &columns, "cst");
        let sql = self.db.adapter_ref().struct_constraint_sql(
            &constraint_name,
            "UNIQUE",
            Some(&columns),
            None,
        )?;
        let constraints_dict = getitem(self.table_dict(&schema_name, &table_name), "constraints");
        constraints_dict[&constraint_name] = json!({"command": format!("ADD {sql}")});
        Ok(())
    }

    pub fn serial_sequence(&self, col: &Value) -> bool {
        get_str(&col["attributes"], "dtype") == Some("serial")
            && self.has_capability("serial_sequence")
    }

    /// Python `columnSql`.
    pub fn column_sql(&mut self, col: &Value) -> Result<String> {
        let colattr = &col["attributes"];
        if get_bool(colattr, "unique") {
            self.add_column_unique_constraint(col)?;
        }
        let mut default = get_str(colattr, "sqldefault").map(str::to_string);
        if self.serial_sequence(col) {
            let (schema_name, table_name) = (text(&col["schema_name"]), text(&col["table_name"]));
            let entity_name = text(&col["entity_name"]);
            let writer = self.db.adapter_ref().writer();
            let sql = writer.create_serial_sequence_sql(&schema_name, &table_name, &entity_name)?;
            default = Some(writer.serial_default(&schema_name, &table_name, &entity_name)?);
            setdefault_list(self.table_dict(&schema_name, &table_name), "pre_commands")
                .push(Value::from(sql));
        }
        self.db.adapter_ref().column_sql_definition(
            &text(&col["entity_name"]),
            &text(&colattr["dtype"]),
            get_str(colattr, "size"),
            get_bool(colattr, "notnull"),
            default.as_deref(),
            get_str(colattr, "extra_sql"),
            get_str(colattr, "generated_expression"),
        )
    }

    /// Python `createIndexSql`.
    pub fn create_index_sql(&self, index_item: &Value) -> Result<String> {
        let empty = Value::Object(Map::new());
        let attributes = index_item.get("attributes").unwrap_or(&empty);
        let entity_name = text(&index_item["entity_name"]);
        let index_name = get_str(attributes, "index_name")
            .filter(|name| !name.is_empty())
            .unwrap_or(&entity_name);
        self.db.adapter_ref().struct_create_index_sql(
            &text(&index_item["schema_name"]),
            &text(&index_item["table_name"]),
            attributes.get("columns").unwrap_or(&Value::Null),
            Some(index_name),
            get_bool(attributes, "unique"),
            get_str(attributes, "method"),
            attributes.get("with_options").and_then(Value::as_object),
            get_str(attributes, "tablespace"),
            get_str(attributes, "where"),
        )
    }

    /// Python `tableSqlName`.
    pub fn table_sql_name(&self, item: &Value) -> String {
        let adapter = self.db.adapter_ref();
        format!(
            "{}.{}",
            adapter.adapt_sql_name(&text(&item["schema_name"])),
            adapter.adapt_sql_name(&text(&item["table_name"]))
        )
    }
}
