//! Python `executor`: the `ExecutorMixin` methods of `SqlMigrator`.

use crate::exceptions::{Error, Result};
use crate::migrator::SqlMigrator;
use crate::python::{getitem, text};
use crate::sql::quote_identifier;
use serde_json::{json, Map, Value};

impl SqlMigrator<'_, '_> {
    /// Assemble the SQL of the prepared commands.
    pub fn get_changes(&mut self) -> Result<String> {
        if self.commands.get("db").is_none() {
            self.prepare_migration_commands()?;
        }
        getitem(getitem(&mut self.commands, "db"), "extensions");
        let dbitem = self.commands["db"].clone();
        let sql_command = dbitem
            .get("command")
            .and_then(Value::as_str)
            .filter(|sql| !sql.is_empty());
        let schemas = dbitem
            .get("schemas")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let extensions_sql_commands: Vec<String> = dbitem["extensions"]
            .as_object()
            .map(|map| {
                map.values()
                    .map(|extension| text(&extension["command"]))
                    .collect()
            })
            .unwrap_or_default();
        if let Some(sql_command) = sql_command {
            self.sql_commands
                .insert("db_creation".to_string(), Value::from(sql_command));
        }
        if !extensions_sql_commands.is_empty() {
            self.sql_commands.insert(
                "extensions_commands".to_string(),
                Value::from(extensions_sql_commands.join("\n")),
            );
        }
        let empty = Value::Object(Map::new());
        let removals = dbitem.get("removals").unwrap_or(&empty);
        // Foreign keys are dropped first: a removed index or table may need it gone.
        let mut command_list: Vec<String> = values(dbitem.get("drop_triggers"));
        command_list.extend(list(removals.get("relations")));
        let mut relation_command_list = Vec::new();
        for (schema_name, schema_item) in &schemas {
            let schema_command = schema_item
                .get("command")
                .and_then(Value::as_str)
                .filter(|sql| !sql.is_empty());
            let tables = schema_item
                .get("tables")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            if let Some(schema_command) = schema_command {
                command_list.push(schema_command.to_string());
            }
            for (table_name, tbl_item) in &tables {
                let (commands, relation_commands) =
                    self.sql_commands_for_table(schema_name, table_name, tbl_item)?;
                command_list.extend(commands);
                relation_command_list.extend(relation_commands);
            }
        }
        command_list.extend(self.calendar_commands()?);
        command_list.extend(relation_command_list);
        command_list.extend(list(removals.get("table_commands")));
        // A dropped table can own a trigger referencing a removed function.
        command_list.extend(values(dbitem.get("drop_functions")));
        command_list.extend(values(dbitem.get("functions")));
        command_list.extend(values(dbitem.get("triggers")));
        command_list.extend(list(dbitem.get("program_hooks")));
        self.sql_commands.insert(
            "build_commands".to_string(),
            Value::from(command_list.join("\n")),
        );
        let ordered_phases = ["db_creation", "extensions_commands", "build_commands"];
        Ok(ordered_phases
            .iter()
            .filter_map(|key| self.sql_commands.get(*key).and_then(Value::as_str))
            .filter(|value| !value.is_empty())
            .collect::<Vec<_>>()
            .join("\n"))
    }

    /// Python `sqlCommandsForTable`: return `commands` and `relation_commands`.
    pub fn sql_commands_for_table(
        &self,
        schema_name: &str,
        table_name: &str,
        tbl_item: &Value,
    ) -> Result<(Vec<String>, Vec<String>)> {
        let mut command_list = Vec::new();
        let mut relation_command_list = Vec::new();
        let alter_table_command = format!(
            "ALTER TABLE {}.{}",
            quote_identifier(schema_name),
            quote_identifier(table_name)
        );
        for pre_cmd in list(tbl_item.get("pre_commands")) {
            command_list.push(format!("{pre_cmd};"));
        }
        let commands_of = |key: &str| -> Vec<String> {
            tbl_item
                .get(key)
                .and_then(Value::as_object)
                .map(|map| map.values().map(|entry| text(&entry["command"])).collect())
                .unwrap_or_default()
        };
        let col_fragments = commands_of("columns");
        let constraint_commands = commands_of("constraints");
        relation_command_list.extend(
            commands_of("relations")
                .into_iter()
                .map(|command| format!("{alter_table_command}\n {command};")),
        );
        let table_command = tbl_item
            .get("command")
            .and_then(Value::as_str)
            .filter(|sql| !sql.is_empty());
        if !col_fragments.is_empty() {
            command_list.extend(self.db.adapter_ref().struct_alter_table_commands(
                schema_name,
                table_name,
                &col_fragments,
            )?);
        }
        if let Some(table_command) = table_command {
            command_list.push(table_command.to_string());
        }
        for constraint_sql in constraint_commands {
            command_list.push(format!("{alter_table_command}\n{constraint_sql};"));
        }
        command_list.extend(commands_of("indexes"));
        for post_cmd in list(tbl_item.get("post_commands")) {
            command_list.push(format!("{post_cmd};"));
        }
        Ok((command_list, relation_command_list))
    }

    /// Apply the prepared commands; return the execution result dict.
    pub fn apply_changes(&mut self) -> Result<Value> {
        self.get_changes()?;
        for change in &self.skipped {
            if change.get("capability").and_then(Value::as_str)
                == Some("lossless_column_conversion")
            {
                return Err(Error::SqlMigrationError(text(&change["warning"])));
            }
        }
        let atomic = self.db.adapter_ref().supports_atomic_ddl();
        let mut phases_applied: Vec<&str> = Vec::new();
        if !atomic {
            self.warnings.push(
                "DDL atomicity is not supported by this dialect; migration is best-effort and a failure may leave a partial state"
                    .to_string(),
            );
        }
        let db_creation = pop_text(&mut self.sql_commands, "db_creation");
        if let Some(db_creation) = db_creation {
            match self.db.adapter().execute(&db_creation, false, true) {
                Ok(()) => phases_applied.push("database_creation"),
                Err(error) => {
                    return Err(Error::migration_execution_error(
                        "database_creation",
                        &error,
                        false,
                        false,
                    ));
                }
            }
        }
        let build_commands = pop_text(&mut self.sql_commands, "build_commands");
        let extensions_commands = pop_text(&mut self.sql_commands, "extensions_commands");
        let ddl_commands = [extensions_commands, build_commands]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join("\n");
        if !ddl_commands.is_empty() {
            let executed = if self.conversion_connection {
                self.db.adapter().execute_conversion_ddl(&ddl_commands)
            } else if !self.conversion_guards.is_empty() {
                let guards = self.conversion_guards.clone();
                self.db
                    .adapter()
                    .execute_guarded_ddl(&guards, &ddl_commands)
            } else {
                self.db.adapter().execute(&ddl_commands, !atomic, false)
            };
            match executed {
                Ok(()) => {
                    phases_applied.push("ddl");
                    self.applied_backups = self.planned_backups.clone();
                }
                Err(error) => {
                    let database_created = phases_applied.contains(&"database_creation");
                    return Err(Error::migration_execution_error(
                        "ddl",
                        &error,
                        atomic,
                        !atomic || database_created,
                    ));
                }
            }
        }
        Ok(json!({"atomic": atomic, "best_effort": !atomic, "phases_applied": phases_applied}))
    }

    /// Return the applied conversion backups.
    pub fn verify_conversion_backups(&self) -> Map<String, Value> {
        self.applied_backups.clone()
    }
}

/// The string items of an optional Python list.
fn list(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| items.iter().map(text).collect())
        .unwrap_or_default()
}

/// Python `self.sql_commands.pop(key, None)`, as a non-empty string.
fn pop_text(sql_commands: &mut Map<String, Value>, key: &str) -> Option<String> {
    sql_commands
        .shift_remove(key)
        .and_then(|value| value.as_str().map(str::to_string))
        .filter(|value| !value.is_empty())
}

/// Python `list(d.get(key, {}).values())` of a dict of SQL strings.
fn values(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_object)
        .map(|map| map.values().map(text).collect())
        .unwrap_or_default()
}
