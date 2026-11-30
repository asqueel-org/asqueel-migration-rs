//! Port of the PostgreSQL type change handlers of `command_builder.py` in the
//! Python migrator (reference: asqueel-migration 7d5a0ac): `changed_column`
//! (`size` and `dtype` branches), `_handle_dtype_change`, `_apply_type_conversion`,
//! `added_column`, `is_empty_column`, `record_skipped` and `add_post_command`.
//! The other branches of `changed_column` have no Rust counterpart yet: the
//! caller blocks those changes.
//!
//! Removal handlers (reference: asqueel-migration v0.4.0, PR #41): `removals`,
//! `removed_table`, `plan_table_removals`, `removed_column`,
//! `backup_without_marker`, `removed_index`, `removed_relation`, with
//! `unsupported`, `serial_sequence` and `tableSqlName`. PostgreSQL and SQLite
//! both use them.
use crate::model::{quote, Column, Node};
use crate::pg::{column_definition, Catalog};
use crate::pg_writer::{
    column_sql_type, struct_add_column_sql, struct_alter_column_sql,
    struct_alter_column_with_conversion_sql, type_conversions,
};
use crate::sqlite_conversion::BACKUP_DEFAULT;
use crate::{invalid, Result};
use indexmap::IndexMap;
use postgres::Row;
use std::collections::BTreeSet;

/// Marks a PostgreSQL backup column; automatic column removal keeps it.
pub(crate) const BACKUP_COMMENT: &str = "asqueel:conversion-backup";

/// Python `PgAdapter.TYPE_COMPATIBILITY`.
const TYPE_COMPATIBILITY: &[(&str, &str)] = &[("serial4", "I")];

/// Python `TEXT_TYPES` of `_handle_dtype_change`.
const TEXT_TYPES: &[&str] = &["T", "A", "C", "X", "Z", "P"];

/// Python `item`: a column dictionary of the desired structure.
pub(crate) struct Item<'a> {
    pub schema_name: &'a str,
    pub table_name: &'a str,
    pub entity_name: &'a str,
    pub attributes: &'a Column,
    /// Python `self.ormStructure['root']['schemas'][schema]['tables'][table]['columns']`.
    pub orm_columns: &'a IndexMap<String, Node<Column>>,
    /// Python `item['_rebuilt']`.
    pub rebuilt: bool,
}

/// Python `item['attributes']` of a node of `self.sqlStructure`: the keys
/// that the type change and removal handlers read.
#[derive(Clone, Default)]
pub(crate) struct Attributes {
    pub dtype: String,
    pub size: Option<String>,
    pub notnull: bool,
    pub sqldefault: Option<String>,
    pub comment: Option<String>,
    pub index_name: Option<String>,
    pub constraint_type: Option<String>,
    pub constraint_name: Option<String>,
    pub related_schema: Option<String>,
    pub related_table: Option<String>,
}

/// Python `item` of a node of `self.sqlStructure`: a table, a column, an
/// index or a relation.
#[derive(Clone, Default)]
pub(crate) struct SqlItem {
    pub schema_name: String,
    pub table_name: String,
    pub entity_name: String,
    pub attributes: Attributes,
    /// Python `item['columns']` of a table.
    pub columns: Vec<SqlItem>,
    /// Python `item['relations']` of a table.
    pub relations: Vec<SqlItem>,
}

/// Python `table_dict`: the commands of one table, in executor order.
#[derive(Default)]
pub(crate) struct TableDict {
    pub pre_commands: Vec<String>,
    /// Python `table_dict['columns'][name]['command']`.
    pub columns: IndexMap<String, String>,
    /// Python `table_dict['indexes'][name]['command']`.
    pub indexes: IndexMap<String, String>,
    pub post_commands: Vec<String>,
}

/// Python `self.commands['db']['removals']`.
#[derive(Default)]
pub(crate) struct Removals {
    /// Python `removals['relations']`: dropped before every other command.
    pub relations: Vec<String>,
    /// Python `removals['tables']`: the removed tables, by (schema, table).
    pub tables: IndexMap<(String, String), SqlItem>,
    /// Python `removals['table_commands']`: dropped after every other command.
    pub table_commands: Vec<String>,
}

/// Python `self.db.adapter`: the dialect methods that the handlers call.
pub(crate) trait Adapter {
    /// Python `adapter.capabilities` (`BaseWriter.CAPABILITIES`).
    fn capabilities(&self) -> &'static [&'static str];

    /// Python `adapter.adaptSqlName`.
    fn adapt_sql_name(&self, name: &str) -> String {
        quote(name)
    }

    /// Python `adapter.struct_drop_index_sql` (`BaseWriter.drop_index_sql`).
    /// Rust statements carry no trailing semicolon.
    fn struct_drop_index_sql(
        &self,
        schema_name: &str,
        _table_name: &str,
        index_name: &str,
    ) -> String {
        format!(
            "DROP INDEX IF EXISTS {}.{}",
            quote(schema_name),
            quote(index_name)
        )
    }

    /// Python `adapter.struct_drop_constraint_sql`.
    fn struct_drop_constraint_sql(
        &self,
        constraint_name: &str,
        schema_name: &str,
        table_name: &str,
    ) -> Result<String>;

    /// Python `adapter.foreign_key_index`: the index that the dialect created
    /// for a foreign key, or None.
    fn foreign_key_index(
        &self,
        _schema_name: &str,
        _table_name: &str,
        _constraint_name: &str,
    ) -> Option<String> {
        None
    }

    /// Python `adapter.writer.drop_serial_sequence_sql`. Only DuckDB declares
    /// `serial_sequence`.
    fn drop_serial_sequence_sql(
        &self,
        _schema_name: &str,
        _table_name: &str,
        _column_name: &str,
    ) -> Result<String> {
        invalid("this dialect does not implement drop_serial_sequence_sql")
    }
}

/// Python `CommandBuilderMixin`: the state that the type change handlers use.
pub(crate) struct CommandBuilder<'a> {
    /// Python `self.db.adapter`.
    pub adapter: &'a dyn Adapter,
    pub force: bool,
    pub backup: bool,
    /// Python `self.skipped` warnings. Apply refuses a plan with skipped changes.
    pub skipped: Vec<String>,
    /// Python `self.sqlStructure`, as the type change handlers read it.
    pub sql_structure: &'a Catalog,
    /// Python `self.sqlStructure` tables, as the removal handlers read them.
    pub sql_tables: &'a [SqlItem],
    /// Python `self.commands['db']['removals']`.
    pub removals: Removals,
    /// Python `self.db.execute(sql).fetchone()`.
    pub execute: &'a mut dyn FnMut(&str) -> Result<Row>,
}

impl CommandBuilder<'_> {
    /// Python `record_skipped`.
    fn record_skipped(&mut self, capability: &str, context: &str) {
        let action = "skipped";
        self.skipped
            .push(format!("unsupported '{capability}': {action} {context}"));
    }

    /// Python `unsupported`: record a skipped change and return true if the
    /// dialect lacks `capability`.
    fn unsupported(&mut self, capability: &str, context: &str) -> bool {
        if self.adapter.capabilities().contains(&capability) {
            return false;
        }
        self.record_skipped(capability, context);
        true
    }

    /// Python `add_post_command`.
    fn add_post_command(table_dict: &mut TableDict, sql: String) {
        table_dict.post_commands.push(sql);
    }

    /// Python `added_column`.
    pub fn added_column(item: &Item, table_dict: &mut TableDict) -> Result<()> {
        let sql = struct_add_column_sql(&column_definition(item.entity_name, item.attributes)?);
        table_dict.columns.insert(item.entity_name.to_owned(), sql);
        Ok(())
    }

    /// Python `is_empty_column`, with `PgReader.is_empty_column`.
    fn is_empty_column(&mut self, item: &Item) -> Result<bool> {
        let sql = format!(
            "SELECT COUNT(*) = 0 AS is_empty FROM {}.{} WHERE {} IS NOT NULL",
            quote(item.schema_name),
            quote(item.table_name),
            quote(item.entity_name)
        );
        Ok((self.execute)(&sql)?.get(0))
    }

    /// Python `changed_column`, `size` and `dtype` branches.
    pub fn changed_column(
        &mut self,
        item: &mut Item,
        table_dict: &mut TableDict,
        changed_attribute: &str,
        oldvalue: Option<&str>,
        newvalue: Option<&str>,
    ) -> Result<()> {
        // Python first checks self.unsupported('alter_column_type'): PostgreSQL has it.
        let column_name = item.entity_name;
        if changed_attribute == "size" && !item.rebuilt {
            // A dtype change writes the new size too and can block the conversion.
            let before = self.actual(item).dtype.clone();
            let after = item.attributes.dtype.as_str();
            if before == after || TYPE_COMPATIBILITY.contains(&(before.as_str(), after)) {
                // PgWriter declares 'conversion_loss_rule'.
                // A shorter length or a smaller scale can lose values too.
                self.apply_type_conversion(item, table_dict, column_name, &before, after)?;
            }
        } else if changed_attribute == "dtype" {
            let (Some(oldvalue), Some(newvalue)) = (oldvalue, newvalue) else {
                return invalid("dtype change without dtype values");
            };
            self.handle_dtype_change(item, table_dict, column_name, oldvalue, newvalue)?;
        }
        Ok(())
    }

    /// Python `self.sqlStructure[...]['columns'][column]['attributes']`.
    fn actual(&self, item: &Item) -> &Attributes {
        &self.sql_structure.tables[&(item.schema_name.to_owned(), item.table_name.to_owned())]
            .columns[item.entity_name]
            .attributes
    }

    /// Python `_handle_dtype_change`.
    fn handle_dtype_change(
        &mut self,
        item: &mut Item,
        table_dict: &mut TableDict,
        column_name: &str,
        oldvalue: &str,
        newvalue: &str,
    ) -> Result<()> {
        if TYPE_COMPATIBILITY.contains(&(oldvalue, newvalue)) {
            return Ok(());
        }
        if oldvalue == "serial4" || newvalue == "serial4" {
            return invalid(
                "Changing to or from serial4 requires an explicit migration; \
                 automatic conversion is not supported",
            );
        }
        // Generic rule: any type -> text is always possible
        if TEXT_TYPES.contains(&newvalue) && !TEXT_TYPES.contains(&oldvalue) {
            let new_sql_type =
                column_sql_type(&item.attributes.dtype, item.attributes.size.as_deref())?;
            let command = if oldvalue == "O" {
                // Bytea requires special encoding
                let conversion_expression = format!("encode({}, 'hex')", quote(column_name));
                struct_alter_column_with_conversion_sql(
                    column_name,
                    &new_sql_type,
                    &conversion_expression,
                )
            } else {
                // Simple conversion (PostgreSQL does implicit cast)
                struct_alter_column_sql(column_name, &new_sql_type)
            };
            table_dict.columns.insert(column_name.to_owned(), command);
            return Ok(());
        }
        let conversion_key = (oldvalue, newvalue);
        if type_conversions(conversion_key).is_some() {
            self.apply_type_conversion(item, table_dict, column_name, oldvalue, newvalue)
        } else if self.is_empty_column(item)? {
            // Empty column: DROP + ADD (complete rebuild)
            let entity_name = item.entity_name;
            table_dict.columns.insert(
                format!("rem_{entity_name}"),
                format!("DROP COLUMN {}", quote(entity_name)),
            );
            Self::added_column(item, table_dict)?;
            item.rebuilt = true;
            Ok(())
        } else {
            invalid(format!(
                "Incompatible data type change in a non-empty column. Column {}.{} {oldvalue} {newvalue}",
                item.table_name, column_name
            ))
        }
    }

    /// Python `_apply_type_conversion`: a conversion of TYPE_CONVERSIONS, or a size-only change.
    ///
    /// Planning counts the lost values. A value is lost when the inverse
    /// conversion does not give back the original value. Without lost
    /// values the conversion runs in all modes. With lost values:
    ///
    /// - default mode: the change is skipped as `lossless_column_conversion`
    ///   and apply refuses the plan;
    /// - `force`: each lost value becomes NULL;
    /// - `backup`: as `force`, and `<column>_bck` keeps the original values
    ///   with the original type.
    ///
    /// A NOT NULL column or a used backup name blocks a lossy conversion.
    /// Before commit, a check compares the lost values with the planned count.
    fn apply_type_conversion(
        &mut self,
        item: &Item,
        table_dict: &mut TableDict,
        column_name: &str,
        oldvalue: &str,
        newvalue: &str,
    ) -> Result<()> {
        // A size-only change has no entry: it is a plain cast to the new type.
        let conversion_def = type_conversions((oldvalue, newvalue)).flatten();
        let schema_name = item.schema_name;
        let table_name = item.table_name;
        let full_table = format!("{}.{}", quote(schema_name), quote(table_name));
        let column = quote(column_name);
        let new_sql_type =
            column_sql_type(&item.attributes.dtype, item.attributes.size.as_deref())?;
        let actual_table =
            &self.sql_structure.tables[&(schema_name.to_owned(), table_name.to_owned())];
        let actual = &actual_table.columns[column_name].attributes;
        let old_sql_type = column_sql_type(&actual.dtype, actual.size.as_deref())?;
        let converted = match conversion_def {
            Some(conversion_def) => conversion_def.replace("{column_name}", &column),
            None => format!("{column}::{new_sql_type}"),
        };
        let exact = format!("({converted})::{old_sql_type} IS NOT DISTINCT FROM {column}");

        let row = (self.execute)(&format!(
            "SELECT count(*) FILTER (WHERE NOT ({exact})), \
             count(*) FILTER (WHERE {column} IS NULL) FROM {full_table}"
        ))?;
        let (lost, nulls): (i64, i64) = (row.get(0), row.get(1));

        if lost == 0 {
            let command = match conversion_def {
                Some(_) => {
                    struct_alter_column_with_conversion_sql(column_name, &new_sql_type, &converted)
                }
                None => struct_alter_column_sql(column_name, &new_sql_type),
            };
            table_dict.columns.insert(column_name.to_owned(), command);
            return Ok(());
        }

        let context = format!("{schema_name}.{table_name} ({column_name})");
        let backup_column_name = format!("{column_name}_bck");
        let used_names: BTreeSet<String> = actual_table
            .columns
            .keys()
            .chain(item.orm_columns.keys())
            .map(|name| name.to_lowercase())
            .collect();
        let problem = if actual.notnull || item.attributes.required()? {
            Some(format!(
                "{column_name}: NOT NULL prevents replacing incompatible values"
            ))
        } else if !self.force {
            Some("conversion would lose values".to_owned())
        } else if self.backup && used_names.contains(&backup_column_name.to_lowercase()) {
            Some(format!("{column_name}: backup column name already in use"))
        } else {
            None
        };
        if let Some(problem) = problem {
            self.record_skipped(
                "lossless_column_conversion",
                &format!("{context}: {problem}"),
            );
            return Ok(());
        }

        let (check, expected) = if self.backup {
            let backup = quote(&backup_column_name);
            table_dict.pre_commands.extend([
                format!("ALTER TABLE {full_table} ADD COLUMN {backup} {old_sql_type}"),
                format!("UPDATE {full_table} SET {backup} = {column}"),
                format!("COMMENT ON COLUMN {full_table}.{backup} IS '{BACKUP_COMMENT}'"),
            ]);
            (
                format!(
                    "SELECT count(*) FROM {full_table} WHERE {backup} IS NOT NULL AND {column} IS NULL"
                ),
                lost,
            )
        } else {
            (
                format!("SELECT count(*) FROM {full_table} WHERE {column} IS NULL"),
                lost + nulls,
            )
        };
        let message = format!("lost value count changed for {context}").replace('\'', "''");
        Self::add_post_command(
            table_dict,
            format!(
                "DO $asq$ BEGIN IF ({check}) <> {expected} THEN RAISE EXCEPTION '{message}'; \
                 END IF; END $asq$"
            ),
        );
        table_dict.columns.insert(
            column_name.to_owned(),
            struct_alter_column_with_conversion_sql(
                column_name,
                &new_sql_type,
                &format!("CASE WHEN {exact} THEN {converted} END"),
            ),
        );
        Ok(())
    }

    // -------------------------------------------------------------------
    // REMOVED handlers: entity removal
    // -------------------------------------------------------------------
    // Removal handlers run only with `allow_removals`. Tables, columns,
    // indexes and foreign keys are removed. Order of the removal statements:
    //   1. foreign keys (`removals.relations`), before everything else;
    //   2. columns and indexes, with the table commands;
    //   3. tables (`removals.table_commands`), last.

    /// Python `removals`: the removal commands of the database.
    pub fn removals(&mut self) -> &mut Removals {
        &mut self.removals
    }

    /// Python `removed_table`: queue a removed table; `plan_table_removals`
    /// orders the DROP TABLE commands.
    pub fn removed_table(&mut self, item: &SqlItem) {
        self.removals().tables.insert(
            (item.schema_name.clone(), item.table_name.clone()),
            item.clone(),
        );
    }

    /// Python `plan_table_removals`: order the DROP TABLE commands of the
    /// removed tables.
    ///
    /// A table is dropped after every removed table that references it.
    /// When the dialect cannot drop a foreign key, a removed table that a
    /// kept table references is skipped as `drop_constraint`.
    pub fn plan_table_removals(&mut self) -> Result<()> {
        let mut pending = self.removals().tables.clone();
        if pending.is_empty() {
            return Ok(());
        }
        let adapter = self.adapter;
        if !adapter.capabilities().contains(&"drop_constraint") {
            let sql_tables = self.sql_tables;
            for table in sql_tables {
                let (schema_name, table_name) = (&table.schema_name, &table.table_name);
                if pending.contains_key(&(schema_name.clone(), table_name.clone())) {
                    continue;
                }
                for relation in &table.relations {
                    let target = related(relation);
                    if pending.shift_remove(&target).is_some() {
                        self.record_skipped(
                            "drop_constraint",
                            &format!(
                                "table removal {}.{}: a foreign key of {schema_name}.{table_name} references it",
                                target.0, target.1
                            ),
                        );
                    }
                }
            }
        }
        while !pending.is_empty() {
            let referenced: BTreeSet<(String, String)> = pending
                .iter()
                .flat_map(|(key, item)| {
                    item.relations
                        .iter()
                        .map(related)
                        .filter(move |target| target != key)
                })
                .collect();
            let mut ready: Vec<(String, String)> = pending
                .keys()
                .filter(|key| !referenced.contains(*key))
                .cloned()
                .collect();
            if ready.is_empty() {
                // Removed tables that reference each other: drop their foreign keys first.
                if adapter.capabilities().contains(&"drop_constraint") {
                    let relations: Vec<SqlItem> = pending
                        .values()
                        .flat_map(|item| item.relations.iter().cloned())
                        .collect();
                    for relation in &relations {
                        self.removed_relation(relation)?;
                    }
                }
                ready = pending.keys().cloned().collect();
            }
            for key in ready {
                let Some(item) = pending.shift_remove(&key) else {
                    continue;
                };
                let command = format!("DROP TABLE {}", self.table_sql_name(&item));
                self.removals().table_commands.push(command);
                for column in &item.columns {
                    if self.serial_sequence(column) {
                        let command = adapter.drop_serial_sequence_sql(
                            &item.schema_name,
                            &item.table_name,
                            &column.entity_name,
                        )?;
                        self.removals().table_commands.push(command);
                    }
                }
            }
        }
        Ok(())
    }

    /// Python `removed_column`: the DROP COLUMN command of a removed column.
    pub fn removed_column(&mut self, item: &SqlItem, table_dict: &mut TableDict) -> Result<()> {
        if item.entity_name.ends_with("_bck")
            && (item.attributes.sqldefault.as_deref() == Some(BACKUP_DEFAULT)
                || item.attributes.comment.as_deref() == Some(BACKUP_COMMENT)
                || self.backup_without_marker(item))
        {
            return Ok(());
        }
        let entity_name = &item.entity_name;
        table_dict.columns.insert(
            entity_name.clone(),
            format!("DROP COLUMN {}", self.adapter.adapt_sql_name(entity_name)),
        );
        if self.serial_sequence(item) {
            let sql = self.adapter.drop_serial_sequence_sql(
                &item.schema_name,
                &item.table_name,
                entity_name,
            )?;
            Self::add_post_command(table_dict, sql);
        }
        Ok(())
    }

    /// Python `backup_without_marker`: true for a `<column>_bck` column on a
    /// dialect that stores no backup marker.
    ///
    /// MySQL and SQL Server store no column comment. A `_bck` column is kept
    /// while the table has its original column.
    fn backup_without_marker(&self, item: &SqlItem) -> bool {
        let capabilities = self.adapter.capabilities();
        if capabilities.contains(&"comments")
            || capabilities.contains(&"lossless_column_conversion")
        {
            return false;
        }
        let original = item.entity_name.trim_end_matches("_bck");
        self.sql_tables
            .iter()
            .find(|table| {
                table.schema_name == item.schema_name && table.table_name == item.table_name
            })
            .is_some_and(|table| {
                table
                    .columns
                    .iter()
                    .any(|column| column.entity_name == original)
            })
    }

    /// Python `removed_index`: the DROP INDEX command of a removed index.
    ///
    /// An index that belongs to a constraint is removed with the constraint.
    pub fn removed_index(&self, item: &SqlItem, table_dict: &mut TableDict) {
        if item.attributes.constraint_type.is_some() {
            return;
        }
        let name = item
            .attributes
            .index_name
            .as_deref()
            .unwrap_or(&item.entity_name);
        table_dict.indexes.insert(
            item.entity_name.clone(),
            self.adapter
                .struct_drop_index_sql(&item.schema_name, &item.table_name, name),
        );
    }

    /// Python `removed_relation`: the DROP of a removed foreign key, or a
    /// skipped `drop_constraint` change.
    pub fn removed_relation(&mut self, item: &SqlItem) -> Result<()> {
        let context = format!(
            "foreign key removal on {}.{} ({})",
            item.schema_name, item.table_name, item.entity_name
        );
        if self.unsupported("drop_constraint", &context) {
            return Ok(());
        }
        let adapter = self.adapter;
        let (schema_name, table_name) = (&item.schema_name, &item.table_name);
        let constraint_name = item
            .attributes
            .constraint_name
            .as_deref()
            .unwrap_or(&item.entity_name);
        let drop_sql =
            adapter.struct_drop_constraint_sql(constraint_name, schema_name, table_name)?;
        let command = format!("ALTER TABLE {}\n {drop_sql}", self.table_sql_name(item));
        self.removals().relations.push(command);
        if let Some(index_name) =
            adapter.foreign_key_index(schema_name, table_name, constraint_name)
        {
            let command = adapter.struct_drop_index_sql(schema_name, table_name, &index_name);
            self.removals().relations.push(command);
        }
        Ok(())
    }

    /// Python `serial_sequence`: true when the migration manages the sequence
    /// of this `serial` column.
    fn serial_sequence(&self, col: &SqlItem) -> bool {
        col.attributes.dtype == "serial" && self.adapter.capabilities().contains(&"serial_sequence")
    }

    /// Python `tableSqlName`: the qualified SQL name of a table.
    pub fn table_sql_name(&self, item: &SqlItem) -> String {
        format!(
            "{}.{}",
            self.adapter.adapt_sql_name(&item.schema_name),
            self.adapter.adapt_sql_name(&item.table_name)
        )
    }
}

/// Python `(relation['attributes']['related_schema'], relation['attributes']['related_table'])`.
fn related(relation: &SqlItem) -> (String, String) {
    (
        relation
            .attributes
            .related_schema
            .clone()
            .unwrap_or_default(),
        relation
            .attributes
            .related_table
            .clone()
            .unwrap_or_default(),
    )
}
