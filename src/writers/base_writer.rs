//! Python `writers.base_writer`: the abstract base of the SQL writers.
//!
//! Python `BaseWriter` is a class with class constants, abstract methods and
//! methods with a body. Here it is a trait: the constants are methods, the
//! abstract methods have no body and the other methods are default methods.
//! The Python `execute` method of the writers is not called by the migrator
//! and is not ported.

use crate::exceptions::{Error, Result};
use crate::sql::quote_identifier;
use serde_json::{Map, Value};

/// Python `TYPE_CONVERSIONS`: `(old dtype, new dtype)` to the conversion
/// expression, or `None` for a plain cast.
pub type TypeConversions = &'static [((&'static str, &'static str), Option<&'static str>)];

/// Python `BaseWriter.NUMERIC_SIZE_WITHOUT_SIZE`.
pub const NUMERIC_SIZE_WITHOUT_SIZE: &str = "38,10";

pub trait BaseWriter {
    /// Python class name, for the messages of the methods without a body.
    fn type_name(&self) -> &'static str;

    /// Python `TYPE_CONVERSIONS`.
    fn type_conversions(&self) -> TypeConversions {
        &[]
    }

    /// Python `TEXT_SIZE_STORED`.
    fn text_size_stored(&self) -> bool {
        true
    }

    /// Python `DEFAULT_NUMERIC_SIZE`.
    fn default_numeric_size(&self) -> Option<&'static str> {
        None
    }

    /// Python `ALTER_USING`.
    fn alter_using(&self) -> bool {
        false
    }

    /// Python `CAPABILITIES`.
    fn capabilities(&self) -> &'static [&'static str] {
        &[]
    }

    fn quote_identifier(&self, name: &str) -> String {
        quote_identifier(name)
    }

    fn drop_index_sql(
        &self,
        schema_name: &str,
        _table_name: &str,
        index_name: &str,
    ) -> Result<String> {
        Ok(format!(
            "DROP INDEX IF EXISTS {}.{};",
            self.quote_identifier(schema_name),
            self.quote_identifier(index_name)
        ))
    }

    fn rename_index_sql(
        &self,
        _schema_name: &str,
        _table_name: &str,
        _old_name: &str,
        _new_name: &str,
    ) -> Result<Option<String>> {
        Ok(None)
    }

    fn add_column_sql(&self, column_definition: &str) -> Result<String> {
        Ok(format!("ADD COLUMN {column_definition}"))
    }

    fn alter_table_commands(
        &self,
        schema_name: &str,
        table_name: &str,
        column_fragments: &[String],
    ) -> Result<Vec<String>> {
        let joined = column_fragments.join(",\n");
        Ok(vec![format!(
            "ALTER TABLE {}\n{joined};",
            self.table_fullname(schema_name, table_name)
        )])
    }

    fn column_sql_type(&self, dtype: &str, size: Option<&str>) -> Result<String>;

    #[allow(clippy::too_many_arguments)]
    fn column_sql_definition(
        &self,
        column_name: &str,
        dtype: &str,
        size: Option<&str>,
        notnull: bool,
        default: Option<&str>,
        extra_sql: Option<&str>,
        generated_expression: Option<&str>,
    ) -> Result<String>;

    fn table_fullname(&self, schema_name: &str, table_name: &str) -> String;

    fn create_db_sql(&self, dbname: &str, encoding: &str) -> Result<String>;

    fn create_schema_sql(&self, schema_name: &str) -> Result<String>;

    fn alter_column_sql(&self, column_name: &str, new_sql_type: &str) -> Result<String>;

    fn alter_column_with_conversion_sql(
        &self,
        column_name: &str,
        new_sql_type: &str,
        conversion_expression: &str,
    ) -> Result<String>;

    fn add_not_null_sql(&self, column_name: &str) -> Result<String>;

    fn drop_not_null_sql(&self, column_name: &str) -> Result<String>;

    fn constraint_sql(
        &self,
        constraint_name: &str,
        constraint_type: &str,
        columns: Option<&[String]>,
        check_clause: Option<&str>,
    ) -> Result<String>;

    fn drop_constraint_sql(&self, constraint_name: &str) -> Result<String>;

    #[allow(clippy::too_many_arguments)]
    fn foreign_key_sql(
        &self,
        fk_name: &str,
        columns: &[String],
        related_table: &str,
        related_schema: &str,
        related_columns: &[String],
        on_delete: Option<&str>,
        on_update: Option<&str>,
        deferrable: bool,
        initially_deferred: bool,
    ) -> Result<String>;

    /// `columns` is the Python dict of column to sort order, or a list of names.
    #[allow(clippy::too_many_arguments)]
    fn create_index_sql(
        &self,
        schema_name: &str,
        table_name: &str,
        columns: &Value,
        index_name: Option<&str>,
        unique: bool,
        method: Option<&str>,
        with_options: Option<&Map<String, Value>>,
        tablespace: Option<&str>,
        where_: Option<&str>,
        opclasses: Option<&Map<String, Value>>,
    ) -> Result<String>;

    fn drop_table_pkey_sql(&self, schema_name: &str, table_name: &str) -> Result<String>;

    fn add_table_pkey_sql(
        &self,
        schema_name: &str,
        table_name: &str,
        pkeys: &str,
    ) -> Result<String>;

    fn create_extension_sql(&self, extension_name: &str) -> Result<String>;

    /// Python `PgWriter.create_function_sql`. The migrator calls the
    /// program methods only for a dialect with the `functions` and
    /// `triggers` capabilities.
    fn create_function_sql(&self, _item: &Value, _replace: bool) -> Result<String> {
        Err(self.missing_program_method("create_function_sql"))
    }

    /// Python `PgWriter.alter_function_sql`.
    fn alter_function_sql(&self, _item: &Value) -> Result<String> {
        Err(self.missing_program_method("alter_function_sql"))
    }

    /// Python `PgWriter.drop_function_sql`.
    fn drop_function_sql(&self, _item: &Value) -> Result<String> {
        Err(self.missing_program_method("drop_function_sql"))
    }

    /// Python `PgWriter.drop_trigger_sql`.
    fn drop_trigger_sql(&self, _item: &Value) -> Result<String> {
        Err(self.missing_program_method("drop_trigger_sql"))
    }

    /// Python `PgWriter.create_trigger_sql`.
    fn create_trigger_sql(&self, _item: &Value) -> Result<String> {
        Err(self.missing_program_method("create_trigger_sql"))
    }

    /// Python `AttributeError` of a writer without the program methods.
    fn missing_program_method(&self, name: &str) -> Error {
        Error::SqlMigrationError(format!(
            "'{}' object has no attribute '{name}'",
            self.type_name()
        ))
    }

    fn count_check_sql(&self, _check: &str, _expected: i64, _message: &str) -> Result<String> {
        Err(Error::SqlMigrationError(format!(
            "{} does not implement count_check_sql",
            self.type_name()
        )))
    }

    fn conversion_cast_sql(
        &self,
        _expression: &str,
        _dtype: &str,
        _size: Option<&str>,
    ) -> Result<String> {
        Err(Error::SqlMigrationError(format!(
            "{} does not implement conversion_cast_sql",
            self.type_name()
        )))
    }

    fn exact_conversion_sql(
        &self,
        _column: &str,
        _converted: &str,
        _old_dtype: &str,
        _old_size: Option<&str>,
        _new_dtype: &str,
        _new_size: Option<&str>,
    ) -> Result<String> {
        Err(Error::SqlMigrationError(format!(
            "{} does not implement exact_conversion_sql",
            self.type_name()
        )))
    }

    fn set_lost_values_null_sql(
        &self,
        full_table: &str,
        column: &str,
        exact: &str,
    ) -> Result<Vec<String>> {
        Ok(vec![format!(
            "UPDATE {full_table} SET {column} = NULL WHERE NOT ({exact})"
        )])
    }

    fn change_column_type_sql(
        &self,
        _column_name: &str,
        _dtype: &str,
        _size: Option<&str>,
        _notnull: bool,
        _default: Option<&str>,
    ) -> Result<String> {
        Err(Error::SqlMigrationError(format!(
            "{} does not implement change_column_type_sql",
            self.type_name()
        )))
    }

    fn comment_on_column_sql(
        &self,
        schema_name: &str,
        table_name: &str,
        column_name: &str,
        comment: Option<&str>,
    ) -> Result<String>;

    fn comment_on_table_sql(
        &self,
        schema_name: &str,
        table_name: &str,
        comment: Option<&str>,
    ) -> Result<String>;

    /// Python `DuckdbWriter.create_serial_sequence_sql`. The other writers have
    /// no such method; the migrator calls it only with `serial_sequence`.
    fn create_serial_sequence_sql(
        &self,
        _schema_name: &str,
        _table_name: &str,
        _column_name: &str,
    ) -> Result<String> {
        Err(Error::SqlMigrationError(format!(
            "'{}' object has no attribute 'create_serial_sequence_sql'",
            self.type_name()
        )))
    }

    /// Python `DuckdbWriter.drop_serial_sequence_sql`.
    fn drop_serial_sequence_sql(
        &self,
        _schema_name: &str,
        _table_name: &str,
        _column_name: &str,
    ) -> Result<String> {
        Err(Error::SqlMigrationError(format!(
            "'{}' object has no attribute 'drop_serial_sequence_sql'",
            self.type_name()
        )))
    }

    /// Python `DuckdbWriter.serial_default`.
    fn serial_default(
        &self,
        _schema_name: &str,
        _table_name: &str,
        _column_name: &str,
    ) -> Result<String> {
        Err(Error::SqlMigrationError(format!(
            "'{}' object has no attribute 'serial_default'",
            self.type_name()
        )))
    }
}

/// Python `TYPE_CONVERSIONS.get((old, new))`: `None` when the pair is missing.
pub fn type_conversion(
    conversions: TypeConversions,
    old: &str,
    new: &str,
) -> Option<Option<&'static str>> {
    conversions
        .iter()
        .find(|((a, b), _)| *a == old && *b == new)
        .map(|(_, expression)| *expression)
}
