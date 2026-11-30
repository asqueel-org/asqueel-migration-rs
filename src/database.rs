//! Python `database`: the abstract adapter and database interfaces.
//!
//! Python `BaseAdapter` declares the `struct_*` methods abstract, and every
//! bundled adapter implements each of them as one call to the writer method
//! of the same name without `struct_`. Here these calls are the default
//! methods of the trait. An adapter overrides a method only where its
//! Python class does something else.

use crate::exceptions::Result;
use crate::readers::BaseReader;
use crate::writers::base_writer::TypeConversions;
use crate::writers::BaseWriter;
use serde_json::{Map, Value};

pub trait BaseAdapter {
    /// Python `type(adapter).__name__`.
    fn type_name(&self) -> &'static str;

    /// Python `adapter.writer`.
    fn writer(&self) -> &dyn BaseWriter;

    /// Python `TYPE_CONVERSIONS`: every adapter takes the one of its writer.
    fn type_conversions(&self) -> TypeConversions {
        self.writer().type_conversions()
    }

    /// Python `TYPE_COMPATIBILITY`.
    fn type_compatibility(&self) -> &'static [(&'static str, &'static str)] {
        &[]
    }

    /// Python `supports_atomic_ddl`.
    fn supports_atomic_ddl(&self) -> bool {
        false
    }

    /// Python `createDbSql`.
    fn create_db_sql(&self, dbname: &str, encoding: &str) -> Result<String> {
        self.writer().create_db_sql(dbname, encoding)
    }

    /// Python `createSchemaSql`.
    fn create_schema_sql(&self, schema_name: &str) -> Result<String> {
        self.writer().create_schema_sql(schema_name)
    }

    /// Python `columnSqlType`.
    fn column_sql_type(&self, dtype: &str, size: Option<&str>) -> Result<String> {
        self.writer().column_sql_type(dtype, size)
    }

    /// Python `columnSqlDefinition`.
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
    ) -> Result<String> {
        self.writer().column_sql_definition(
            column_name,
            dtype,
            size,
            notnull,
            default,
            extra_sql,
            generated_expression,
        )
    }

    /// Python `adaptSqlName`.
    fn adapt_sql_name(&self, name: &str) -> String {
        self.writer().quote_identifier(name)
    }

    fn struct_constraint_sql(
        &self,
        constraint_name: &str,
        constraint_type: &str,
        columns: Option<&[String]>,
        check_clause: Option<&str>,
    ) -> Result<String> {
        self.writer()
            .constraint_sql(constraint_name, constraint_type, columns, check_clause)
    }

    #[allow(clippy::too_many_arguments)]
    fn struct_foreign_key_sql(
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
    ) -> Result<String> {
        self.writer().foreign_key_sql(
            fk_name,
            columns,
            related_table,
            related_schema,
            related_columns,
            on_delete,
            on_update,
            deferrable,
            initially_deferred,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn struct_create_index_sql(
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
    ) -> Result<String> {
        self.writer().create_index_sql(
            schema_name,
            table_name,
            columns,
            index_name,
            unique,
            method,
            with_options,
            tablespace,
            where_,
        )
    }

    fn struct_drop_index_sql(
        &self,
        schema_name: &str,
        table_name: &str,
        index_name: &str,
    ) -> Result<String> {
        self.writer()
            .drop_index_sql(schema_name, table_name, index_name)
    }

    fn struct_rename_index_sql(
        &self,
        schema_name: &str,
        table_name: &str,
        old_name: &str,
        new_name: &str,
    ) -> Result<Option<String>> {
        self.writer()
            .rename_index_sql(schema_name, table_name, old_name, new_name)
    }

    fn struct_create_extension_sql(&self, extension_name: &str) -> Result<String> {
        self.writer().create_extension_sql(extension_name)
    }

    fn struct_comment_on_column_sql(
        &self,
        schema_name: &str,
        table_name: &str,
        column_name: &str,
        comment: Option<&str>,
    ) -> Result<String> {
        self.writer()
            .comment_on_column_sql(schema_name, table_name, column_name, comment)
    }

    fn struct_comment_on_table_sql(
        &self,
        schema_name: &str,
        table_name: &str,
        comment: Option<&str>,
    ) -> Result<String> {
        self.writer()
            .comment_on_table_sql(schema_name, table_name, comment)
    }

    fn struct_drop_table_pkey_sql(&self, schema_name: &str, table_name: &str) -> Result<String> {
        self.writer().drop_table_pkey_sql(schema_name, table_name)
    }

    fn struct_add_table_pkey_sql(
        &self,
        schema_name: &str,
        table_name: &str,
        pkeys: &str,
    ) -> Result<String> {
        self.writer()
            .add_table_pkey_sql(schema_name, table_name, pkeys)
    }

    /// The Python `**kwargs` (`schema_name`, `table_name`) are not read by
    /// any adapter and are not ported.
    fn struct_alter_column_sql(&self, column_name: &str, new_sql_type: &str) -> Result<String> {
        self.writer().alter_column_sql(column_name, new_sql_type)
    }

    fn struct_alter_column_with_conversion_sql(
        &self,
        column_name: &str,
        new_sql_type: &str,
        conversion_expression: &str,
    ) -> Result<String> {
        self.writer().alter_column_with_conversion_sql(
            column_name,
            new_sql_type,
            conversion_expression,
        )
    }

    fn struct_add_not_null_sql(&self, column_name: &str) -> Result<String> {
        self.writer().add_not_null_sql(column_name)
    }

    fn struct_drop_not_null_sql(&self, column_name: &str) -> Result<String> {
        self.writer().drop_not_null_sql(column_name)
    }

    fn struct_drop_constraint_sql(&self, constraint_name: &str) -> Result<String> {
        self.writer().drop_constraint_sql(constraint_name)
    }

    fn struct_add_column_sql(&self, column_definition: &str) -> Result<String> {
        self.writer().add_column_sql(column_definition)
    }

    fn struct_alter_table_commands(
        &self,
        schema_name: &str,
        table_name: &str,
        column_fragments: &[String],
    ) -> Result<Vec<String>> {
        self.writer()
            .alter_table_commands(schema_name, table_name, column_fragments)
    }

    fn struct_is_empty_column(
        &mut self,
        schema_name: &str,
        table_name: &str,
        column_name: &str,
    ) -> Result<bool> {
        self.reader()
            .is_empty_column(schema_name, table_name, column_name)
    }

    fn conversion_refusal(
        &mut self,
        _schema_name: &str,
        _table_name: &str,
        _column_name: &str,
    ) -> Result<Option<String>> {
        Ok(None)
    }

    fn foreign_key_index(
        &mut self,
        _schema_name: &str,
        _table_name: &str,
        _constraint_name: &str,
    ) -> Result<Option<String>> {
        Ok(None)
    }

    /// Python `reader` property: the reader, created at the first use.
    fn reader(&mut self) -> &mut dyn BaseReader;

    /// Python `capabilities` property: every adapter returns `writer.CAPABILITIES`.
    fn capabilities(&self) -> &'static [&'static str] {
        self.writer().capabilities()
    }

    /// Python `execute(sql, autoCommit=False, manager=False)`.
    fn execute(&mut self, sql: &str, auto_commit: bool, manager: bool) -> Result<()>;
}

pub trait Database {
    /// Python `adapter` property.
    fn adapter(&mut self) -> &mut dyn BaseAdapter;

    /// Python `adapter` property, for the calls that do not change it.
    fn adapter_ref(&self) -> &dyn BaseAdapter;

    fn get_dbname(&self) -> String;

    /// Python `connection_params(manager=False)` of the concrete databases.
    fn connection_params(&self, manager: bool) -> Map<String, Value>;

    /// Python `execute(sql)` followed by `fetchall()` on the cursor.
    fn execute(&mut self, sql: &str, parameters: &[Value]) -> Result<Vec<Vec<Value>>>;

    /// Python `commit()` of the concrete databases.
    fn commit(&mut self) -> Result<()>;

    /// Python `closeConnection()` of the concrete databases.
    fn close_connection(&mut self);

    /// Python `getApplicationSchemas`.
    fn get_application_schemas(&self) -> Vec<String>;

    /// Python `readOnlySchemas`.
    fn read_only_schemas(&self) -> Vec<String>;

    /// Python `getTenantSchemas`.
    fn get_tenant_schemas(&self) -> Result<Vec<String>>;
}
