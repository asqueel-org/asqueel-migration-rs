use crate::{invalid, Error, Result};
use indexmap::IndexMap;
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Structure {
    format_version: Option<String>,
    root: Root,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Root {
    entity: String,
    entity_name: String,
    schemas: BTreeMap<String, Schema>,
    #[serde(default)]
    extensions: BTreeMap<String, Value>,
    #[serde(default)]
    event_triggers: BTreeMap<String, Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Schema {
    entity: String,
    entity_name: String,
    schema_name: Option<String>,
    pub tables: IndexMap<String, Table>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Table {
    entity: String,
    entity_name: String,
    schema_name: Option<String>,
    table_name: Option<String>,
    attributes: TableAttributes,
    pub columns: IndexMap<String, Node<Column>>,
    #[serde(default)]
    pub relations: IndexMap<String, Node<Relation>>,
    #[serde(default)]
    pub indexes: IndexMap<String, Node<Index>>,
    #[serde(default)]
    constraints: BTreeMap<String, Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TableAttributes {
    pkeys: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Node<T> {
    entity: String,
    entity_name: String,
    schema_name: Option<String>,
    table_name: Option<String>,
    column_name: Option<String>,
    pub attributes: T,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Column {
    pub dtype: String,
    pub size: Option<String>,
    notnull: Option<Value>,
    pub sqldefault: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Relation {
    pub columns: Vec<String>,
    pub related_columns: Vec<String>,
    pub related_table: String,
    pub related_schema: String,
    pub constraint_name: Option<String>,
    constraint_type: Option<String>,
    pub deferrable: Option<bool>,
    pub initially_deferred: Option<bool>,
    pub on_update: Option<String>,
    pub on_delete: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Index {
    pub columns: IndexMap<String, Option<String>>,
    pub index_name: String,
}

pub(crate) fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Python `structures.hashed_name`: `{obj_type}_{hash8}`, from the MD5 of
/// `{schema}_{table}_{columns}_{obj_type}`.
pub(crate) fn hashed_name(schema: &str, table: &str, columns: &[String], obj_type: &str) -> String {
    use md5::{Digest, Md5};
    let columns_str = columns.join("_");
    let identifier = format!("{schema}_{table}_{columns_str}_{obj_type}");
    let digest = Md5::digest(identifier.as_bytes());
    let hash_suffix: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    format!("{obj_type}_{}", &hash_suffix[..8])
}

pub(crate) fn list(names: &[String]) -> String {
    names
        .iter()
        .map(|n| quote(n))
        .collect::<Vec<_>>()
        .join(", ")
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && !name.contains('\0')
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Dialect {
    Sqlite,
    Postgres,
}

impl Dialect {
    fn valid_name(self, name: &str) -> bool {
        valid_name(name) && (self == Self::Sqlite || name.len() <= 63)
    }
}

impl Structure {
    pub fn from_json(json: &str) -> Result<Self> {
        let model: Self = serde_json::from_str(json)?;
        model.tables()?;
        Ok(model)
    }

    pub fn from_postgres_json(json: &str) -> Result<Self> {
        let model: Self = serde_json::from_str(json)?;
        model.schemas(Dialect::Postgres)?;
        Ok(model)
    }

    pub(crate) fn tables(&self) -> Result<&IndexMap<String, Table>> {
        let schemas = self.schemas(Dialect::Sqlite)?;
        if schemas.len() != 1 || !schemas.contains_key("main") {
            return invalid("SQLite requires only the main schema");
        }
        Ok(&schemas["main"].tables)
    }

    pub(crate) fn schemas(&self, dialect: Dialect) -> Result<&BTreeMap<String, Schema>> {
        if self.format_version.as_deref().is_some_and(|v| v != "1.0")
            || self.root.entity != "db"
            || !valid_name(&self.root.entity_name)
            || !self.root.extensions.is_empty()
            || !self.root.event_triggers.is_empty()
        {
            return invalid("expected structure-1.0 without extensions or event triggers");
        }
        for (schema_name, schema) in &self.root.schemas {
            if !dialect.valid_name(schema_name)
                || schema.entity != "schema"
                || schema.entity_name != *schema_name
                || schema
                    .schema_name
                    .as_ref()
                    .is_some_and(|s| s != schema_name)
            {
                return invalid(format!("invalid schema {schema_name}"));
            }
            for (name, t) in &schema.tables {
                t.validate(schema_name, name, dialect)?;
                for relation in t.relations.values() {
                    let r = &relation.attributes;
                    let target = self
                        .root
                        .schemas
                        .get(&r.related_schema)
                        .and_then(|s| s.tables.get(&r.related_table))
                        .ok_or_else(|| {
                            Error::Invalid(format!(
                                "unknown referenced table {}.{}",
                                r.related_schema, r.related_table
                            ))
                        })?;
                    if r.related_columns
                        .iter()
                        .any(|c| !target.columns.contains_key(c))
                    {
                        return invalid(format!("{name}: unknown referenced column"));
                    }
                }
            }
        }
        Ok(&self.root.schemas)
    }
}

impl Table {
    pub fn pkeys(&self) -> Vec<String> {
        self.attributes
            .pkeys
            .as_deref()
            .unwrap_or("")
            .split(',')
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .map(str::to_owned)
            .collect()
    }

    fn validate(&self, schema: &str, name: &str, dialect: Dialect) -> Result<()> {
        if self.entity != "table"
            || !dialect.valid_name(name)
            || self.entity_name != name
            || self.schema_name.as_deref().is_some_and(|s| s != schema)
            || self.table_name.as_deref().is_some_and(|s| s != name)
            || self.columns.is_empty()
            || !self.constraints.is_empty()
        {
            return invalid(format!(
                "{name}: invalid table or unsupported table constraints"
            ));
        }
        if self.pkeys().iter().any(|c| !self.columns.contains_key(c)) {
            return invalid(format!("{name}: unknown primary key column"));
        }
        for (col, node) in &self.columns {
            if !dialect.valid_name(col) {
                return invalid(format!("invalid column name {col}"));
            }
            node.validate("column", schema, name, col)?;
            match dialect {
                Dialect::Sqlite => node.attributes.definition(col)?,
                Dialect::Postgres => crate::pg::column_definition(col, &node.attributes)?,
            };
        }
        for (key, node) in &self.indexes {
            node.validate("index", schema, name, key)?;
            let i = &node.attributes;
            if !dialect.valid_name(&i.index_name)
                || i.columns.is_empty()
                || i.columns.iter().any(|(c, order)| {
                    !self.columns.contains_key(c)
                        || !matches!(order.as_deref(), None | Some("ASC" | "DESC"))
                })
            {
                return invalid(format!("{name}.{key}: invalid index"));
            }
        }
        for (key, node) in &self.relations {
            node.validate("relation", schema, name, key)?;
            let r = &node.attributes;
            if (dialect == Dialect::Sqlite
                && (r.related_schema != "main"
                    || r.deferrable.is_some()
                    || r.initially_deferred.is_some()))
                || (r.initially_deferred == Some(true) && r.deferrable != Some(true))
                || !dialect.valid_name(r.constraint_name.as_deref().unwrap_or(key))
                || r.columns.is_empty()
                || r.columns.len() != r.related_columns.len()
                || r.columns.iter().any(|c| !self.columns.contains_key(c))
                || r.constraint_type
                    .as_deref()
                    .is_some_and(|s| s != "FOREIGN KEY")
                || [r.on_delete.as_deref(), r.on_update.as_deref()]
                    .into_iter()
                    .flatten()
                    .any(|a| {
                        !matches!(
                            a,
                            "NO ACTION" | "CASCADE" | "RESTRICT" | "SET NULL" | "SET DEFAULT"
                        )
                    })
            {
                return invalid(format!("{name}.{key}: invalid foreign key"));
            }
        }
        Ok(())
    }
}

impl<T> Node<T> {
    fn validate(&self, entity: &str, schema: &str, table: &str, name: &str) -> Result<()> {
        if !valid_name(name)
            || self.entity != entity
            || self.entity_name != name
            || self.schema_name.as_deref().is_some_and(|s| s != schema)
            || self.table_name.as_deref().is_some_and(|s| s != table)
            || self
                .column_name
                .as_deref()
                .is_some_and(|c| c != name || entity != "column")
        {
            return invalid(format!("inconsistent {entity} metadata for {table}.{name}"));
        }
        Ok(())
    }
}

impl Column {
    pub fn declared_type(&self) -> Result<String> {
        let base = match self.dtype.as_str() {
            "A" => "character varying",
            "B" => "boolean",
            "C" => "character",
            "D" => "date",
            "DH" => "timestamp",
            "DHZ" => "timestamp with time zone",
            "H" => "time",
            "I" => "integer",
            "L" => "bigint",
            "N" => "numeric",
            "O" => "blob",
            "R" => "real",
            "T" => "text",
            "jsonb" => "jsonb",
            dtype => return invalid(format!("unsupported SQLite dtype {dtype}")),
        };
        let Some(size) = &self.size else {
            return Ok(base.into());
        };
        let width = size.strip_prefix("0:").unwrap_or(size);
        let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        let valid = match self.dtype.as_str() {
            "A" => size.starts_with("0:") && digits(width),
            "C" => digits(size),
            "N" => size.split(',').count() <= 2 && size.split(',').all(digits),
            _ => false,
        };
        if !valid {
            return invalid(format!("unsupported size {size} for {}", self.dtype));
        }
        Ok(format!("{base}({width})"))
    }

    pub fn required(&self) -> Result<bool> {
        match &self.notnull {
            None => Ok(false),
            Some(Value::Bool(true)) => Ok(true),
            Some(Value::String(s)) if s == "_auto_" => Ok(true),
            _ => invalid("invalid notnull value"),
        }
    }

    pub fn definition(&self, name: &str) -> Result<String> {
        let mut definition = format!("{} {}", quote(name), self.declared_type()?);
        if let Some(default) = &self.sqldefault {
            if !literal(default) {
                return invalid(format!("{name}: expected a literal SQLite default"));
            }
            definition.push_str(&format!(" DEFAULT {default}"));
        }
        if self.required()? {
            definition.push_str(" NOT NULL");
        }
        Ok(definition)
    }
}

// An ADD COLUMN on a populated SQLite table accepts literal defaults.
pub(crate) fn literal(s: &str) -> bool {
    if let Some(body) = s.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
        return !body.contains('\0') && !body.replace("''", "").contains('\'');
    }
    ["TRUE", "FALSE", "NULL"]
        .iter()
        .any(|v| s.eq_ignore_ascii_case(v))
        || (s
            .bytes()
            .all(|b| b.is_ascii_digit() || b".+-eE".contains(&b))
            && s.parse::<f64>().is_ok_and(|v| v.is_finite()))
}
