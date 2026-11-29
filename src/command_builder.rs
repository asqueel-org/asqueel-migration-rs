//! Port of the PostgreSQL type change handlers of `command_builder.py` in the
//! Python migrator (reference: asqueel-migration 7d5a0ac): `changed_column`
//! (`size` and `dtype` branches), `_handle_dtype_change`, `_apply_type_conversion`,
//! `added_column`, `is_empty_column`, `record_skipped` and `add_post_command`.
//! The other branches of `changed_column` have no Rust counterpart yet: the
//! caller blocks those changes.
use crate::model::{quote, Column, Node};
use crate::pg::{column_definition, Catalog};
use crate::pg_writer::{
    column_sql_type, struct_add_column_sql, struct_alter_column_sql,
    struct_alter_column_with_conversion_sql, type_conversions,
};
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

/// Python `actual_table['columns'][column]['attributes']`.
pub(crate) struct Attributes {
    pub dtype: String,
    pub size: Option<String>,
    pub notnull: bool,
}

/// Python `table_dict`: the commands of one table, in executor order.
#[derive(Default)]
pub(crate) struct TableDict {
    pub pre_commands: Vec<String>,
    /// Python `table_dict['columns'][name]['command']`.
    pub columns: IndexMap<String, String>,
    pub post_commands: Vec<String>,
}

/// Python `CommandBuilderMixin`: the state that the type change handlers use.
pub(crate) struct CommandBuilder<'a> {
    pub force: bool,
    pub backup: bool,
    /// Python `self.skipped` warnings. Apply refuses a plan with skipped changes.
    pub skipped: Vec<String>,
    /// Python `self.sqlStructure`.
    pub sql_structure: &'a Catalog,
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
}
