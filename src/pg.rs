//! Additive structure-1.0 migrations on a PostgreSQL connection.
use crate::command_builder::{Adapter, Attributes, CommandBuilder, Item, SqlItem, TableDict};
use crate::model::{hashed_name, list, literal, quote, Column, Dialect, Index, Relation};
use crate::pg_writer::alter_table_commands;
use crate::{invalid, ConversionMode, Plan, Result, Structure};
use indexmap::IndexMap;
use postgres::{Client, Config, GenericClient, IsolationLevel, NoTls, Row};
use std::collections::{BTreeMap, BTreeSet};

/// Python `PgAdapter`: the PostgreSQL methods that the handlers call.
pub(crate) struct PgAdapter;

impl Adapter for PgAdapter {
    /// Python `PgWriter.CAPABILITIES`.
    fn capabilities(&self) -> &'static [&'static str] {
        &[
            "extensions",
            "event_triggers",
            "comments",
            "serial4",
            "foreign_keys",
            "table_constraints",
            "fk_deferrable",
            "index_where",
            "index_method",
            "index_tablespace",
            "index_with_options",
            "alter_column_type",
            "drop_constraint",
            "add_constraint",
            "conversion_loss_rule",
        ]
    }

    /// Python `PgWriter.drop_constraint_sql`.
    fn struct_drop_constraint_sql(
        &self,
        constraint_name: &str,
        _schema_name: &str,
        _table_name: &str,
    ) -> Result<String> {
        Ok(format!(
            "DROP CONSTRAINT IF EXISTS {}",
            quote(constraint_name)
        ))
    }
}

fn full(schema: &str, table: &str) -> String {
    format!("{}.{}", quote(schema), quote(table))
}

fn declared(c: &Column) -> Result<String> {
    // These types share the same canonical spelling and size rules with SQLite.
    if matches!(
        c.dtype.as_str(),
        "A" | "C" | "N" | "I" | "L" | "T" | "D" | "DHZ" | "B" | "R" | "jsonb"
    ) {
        let ty = c.declared_type()?;
        if c.dtype == "C" && c.size.is_none() {
            return Ok("character(1)".into());
        }
        if c.dtype == "N" {
            if let Some(precision) = c.size.as_deref().filter(|s| !s.contains(',')) {
                return Ok(format!("numeric({precision},0)"));
            }
        }
        return Ok(ty);
    }
    let name = match c.dtype.as_str() {
        "O" => "bytea",
        "DH" => "timestamp without time zone",
        "H" => "time without time zone",
        "HZ" => "time with time zone",
        "DT" => "interval",
        "M" => "money",
        "TSV" => "tsvector",
        "serial" => "bigserial",
        "serial4" => "serial",
        other => return invalid(format!("unsupported PostgreSQL type {other}")),
    };
    if c.size.is_some() || (serial(c) && c.sqldefault.is_some()) {
        return invalid(format!("invalid size or default for {}", c.dtype));
    }
    Ok(name.into())
}

fn serial(c: &Column) -> bool {
    matches!(c.dtype.as_str(), "serial" | "serial4")
}

pub(crate) fn column_definition(name: &str, c: &Column) -> Result<String> {
    let mut sql = format!("{} {}", quote(name), declared(c)?);
    if let Some(d) = &c.sqldefault {
        if !literal(d) {
            return invalid(format!("{name}: expected a literal default"));
        }
        sql.push_str(&format!(" DEFAULT {d}"));
    }
    if c.required()? {
        sql.push_str(" NOT NULL");
    }
    Ok(sql)
}

#[derive(Default)]
pub(crate) struct Catalog {
    schemas: BTreeSet<String>,
    objects: BTreeSet<(String, String)>,
    pub(crate) tables: BTreeMap<(String, String), StoredTable>,
    /// Python `self.sqlStructure` tables of the desired schemas, in read order.
    sql_tables: Vec<SqlItem>,
}

#[derive(Default)]
pub(crate) struct StoredTable {
    pub(crate) columns: IndexMap<String, StoredColumn>,
    pk: Vec<String>,
    indexes: Vec<Vec<(String, bool)>>,
    /// Python reader indexes that do not belong to a constraint: name and columns.
    index_names: Vec<(String, Vec<String>)>,
    fks: Vec<ForeignKey>,
    populated: bool,
}
pub(crate) struct StoredColumn {
    format_type: String,
    /// Python reader: dtype and size of the column, as in the structure.
    pub(crate) attributes: Attributes,
    required: bool,
    default: Option<String>,
    generated: bool,
    identity: bool,
    unique: bool,
}

struct ForeignKey {
    /// Not compared: Python `ignore_constraint_name`.
    constraint_name: String,
    columns: Vec<String>,
    parent_schema: String,
    parent: String,
    targets: Vec<String>,
    update: String,
    delete: String,
    deferrable: bool,
    deferred: bool,
}

impl PartialEq for ForeignKey {
    fn eq(&self, other: &Self) -> bool {
        self.columns == other.columns
            && self.parent_schema == other.parent_schema
            && self.parent == other.parent
            && self.targets == other.targets
            && self.update == other.update
            && self.delete == other.delete
            && self.deferrable == other.deferrable
            && self.deferred == other.deferred
    }
}

impl From<&Relation> for ForeignKey {
    fn from(r: &Relation) -> Self {
        Self {
            constraint_name: r.constraint_name.clone().unwrap_or_default(),
            columns: r.columns.clone(),
            parent_schema: r.related_schema.clone(),
            parent: r.related_table.clone(),
            targets: r.related_columns.clone(),
            update: r.on_update.as_deref().unwrap_or("NO ACTION").into(),
            delete: r.on_delete.as_deref().unwrap_or("NO ACTION").into(),
            deferrable: r.deferrable.unwrap_or(false),
            deferred: r.initially_deferred.unwrap_or(false),
        }
    }
}

fn action(code: &str) -> &str {
    match code {
        "a" => "NO ACTION",
        "r" => "RESTRICT",
        "c" => "CASCADE",
        "n" => "SET NULL",
        "d" => "SET DEFAULT",
        _ => "unknown",
    }
}

/// Python `PG_TYPES_DICT` of the reader. An unknown type reads as `T`.
fn pg_types_dict(data_type: &str) -> &'static str {
    match data_type {
        "bigint" => "L",
        "boolean" => "B",
        "bytea" => "O",
        "character varying" => "A",
        "character" => "C",
        "date" => "D",
        "double precision" => "R",
        "integer" => "I",
        "jsonb" => "jsonb",
        "money" => "M",
        "numeric" => "N",
        "real" => "R",
        "smallint" => "I",
        "text" => "T",
        "time with time zone" => "HZ",
        "time without time zone" => "H",
        "timestamp with time zone" => "DHZ",
        "timestamp without time zone" => "DH",
        "tsvector" => "TSV",
        "vector" => "VEC",
        _ => "T",
    }
}

/// Python `PgReader.fetch_base_structure`: dtype and size of one column.
/// `format_type` carries the length, precision and scale in parentheses.
fn attributes(format_type: String, notnull: bool, default: Option<String>) -> Attributes {
    let (data_type, modifier) = match format_type.split_once('(') {
        Some((head, rest)) => {
            let (inner, tail) = rest.split_once(')').unwrap_or((rest, ""));
            (format!("{head}{tail}"), Some(inner.to_owned()))
        }
        None => (format_type, None),
    };
    let mut dtype = pg_types_dict(&data_type).to_owned();
    let mut size = None;
    if dtype == "N" {
        size = modifier;
    } else if dtype == "A" {
        match modifier {
            Some(length) => size = Some(format!("0:{length}")),
            None => dtype = "T".into(),
        }
    } else if dtype == "C" {
        size = modifier;
    }
    if default.is_some_and(|d| d.starts_with("nextval(")) {
        if dtype == "L" {
            dtype = "serial".into();
        } else if data_type == "integer" {
            dtype = "serial4".into();
        }
    }
    Attributes {
        dtype,
        size,
        notnull,
        ..Default::default()
    }
}

fn read_table(db: &mut impl GenericClient, oid: u32) -> Result<StoredTable> {
    let mut t = StoredTable::default();
    for row in db.query(
        "SELECT a.attname, format_type(a.atttypid,a.atttypmod), a.attnotnull,
        pg_get_expr(d.adbin,d.adrelid), a.attgenerated <> '', a.attidentity <> '',
        EXISTS(SELECT 1 FROM pg_index i WHERE i.indrelid=a.attrelid AND i.indisunique
          AND NOT i.indisprimary AND i.indpred IS NULL AND i.indnkeyatts=1 AND i.indkey[0]=a.attnum),
        col_description(a.attrelid,a.attnum)
        FROM pg_attribute a LEFT JOIN pg_attrdef d ON d.adrelid=a.attrelid AND d.adnum=a.attnum
        WHERE a.attrelid=$1 AND a.attnum>0 AND NOT a.attisdropped ORDER BY a.attnum",
        &[&oid],
    )? {
        let mut column_attributes = attributes(row.get(1), row.get(2), row.get(3));
        column_attributes.sqldefault = row.get(3);
        column_attributes.comment = row.get(7);
        t.columns.insert(
            row.get(0),
            StoredColumn {
                attributes: column_attributes,
                format_type: row.get(1),
                required: row.get(2),
                default: row.get(3),
                generated: row.get(4),
                identity: row.get(5),
                unique: row.get(6),
            },
        );
    }
    for row in db.query(
        "SELECT c.contype::text,
        ARRAY(SELECT a.attname::text FROM unnest(c.conkey) WITH ORDINALITY k(num,pos)
          JOIN pg_attribute a ON a.attrelid=c.conrelid AND a.attnum=k.num ORDER BY k.pos),
        n.nspname,p.relname,
        ARRAY(SELECT a.attname::text FROM unnest(c.confkey) WITH ORDINALITY k(num,pos)
          JOIN pg_attribute a ON a.attrelid=c.confrelid AND a.attnum=k.num ORDER BY k.pos),
        c.confupdtype::text,c.confdeltype::text,c.condeferrable,c.condeferred,c.conname::text
        FROM pg_constraint c LEFT JOIN pg_class p ON p.oid=c.confrelid
        LEFT JOIN pg_namespace n ON n.oid=p.relnamespace WHERE c.conrelid=$1
        AND (c.contype='p' OR (c.contype='f' AND c.convalidated AND c.confmatchtype='s'))",
        &[&oid],
    )? {
        if row.get::<_, String>(0) == "p" {
            t.pk = row.get(1);
        } else {
            t.fks.push(ForeignKey {
                constraint_name: row.get(9),
                columns: row.get(1),
                parent_schema: row.get(2),
                parent: row.get(3),
                targets: row.get(4),
                update: action(row.get(5)).into(),
                delete: action(row.get(6)).into(),
                deferrable: row.get(7),
                deferred: row.get(8),
            });
        }
    }
    // Exclude partial, expression, unique, INCLUDE and non-default operator/collation indexes.
    let mut indexes = BTreeMap::<u32, Vec<(String, bool)>>::new();
    for row in db.query("SELECT i.indexrelid,a.attname,i.indoption[k.pos::int-1]::int
        FROM pg_index i JOIN pg_class idx ON idx.oid=i.indexrelid JOIN pg_am am ON am.oid=idx.relam
        CROSS JOIN LATERAL unnest(i.indkey) WITH ORDINALITY k(num,pos)
        JOIN pg_attribute a ON a.attrelid=i.indrelid AND a.attnum=k.num
        WHERE i.indrelid=$1 AND am.amname='btree' AND i.indisvalid AND i.indisready
          AND NOT i.indisunique AND i.indpred IS NULL AND i.indexprs IS NULL AND i.indnatts=i.indnkeyatts
          AND NOT EXISTS (SELECT 1 FROM generate_series(0,i.indnkeyatts-1) s
            JOIN pg_opclass op ON op.oid=i.indclass[s] JOIN pg_attribute col
            ON col.attrelid=i.indrelid AND col.attnum=i.indkey[s]
            WHERE NOT op.opcdefault OR i.indcollation[s]<>col.attcollation OR i.indoption[s] NOT IN (0,3))
        ORDER BY i.indexrelid,k.pos",&[&oid])? {
        indexes.entry(row.get(0)).or_default().push((row.get(1),row.get::<_,i32>(2)==3));
    }
    t.indexes = indexes.into_values().collect();
    // Python PgReader: every index that does not belong to a constraint. A
    // single-column UNIQUE index is column metadata. Expression indexes are
    // not read.
    for row in db.query(
        "SELECT idx.relname::text,
        ARRAY(SELECT a.attname::text FROM unnest(i.indkey) WITH ORDINALITY k(num,pos)
          JOIN pg_attribute a ON a.attrelid=i.indrelid AND a.attnum=k.num
          WHERE k.pos<=i.indnkeyatts ORDER BY k.pos)
        FROM pg_index i JOIN pg_class idx ON idx.oid=i.indexrelid
        WHERE i.indrelid=$1 AND i.indexprs IS NULL
          AND NOT EXISTS (SELECT 1 FROM pg_constraint c WHERE c.conindid=i.indexrelid AND c.conrelid=i.indrelid)
          AND NOT (i.indisunique AND i.indpred IS NULL AND i.indnkeyatts=1)
        ORDER BY idx.relname",
        &[&oid],
    )? {
        t.index_names.push((row.get(0), row.get(1)));
    }
    Ok(t)
}

fn read_catalog(db: &mut impl GenericClient, desired: &Structure) -> Result<Catalog> {
    let mut catalog = Catalog::default();
    for (schema, model) in desired.schemas(Dialect::Postgres)? {
        if db
            .query_opt("SELECT 1 FROM pg_namespace WHERE nspname=$1", &[schema])?
            .is_none()
        {
            continue;
        }
        catalog.schemas.insert(schema.clone());
        for row in db.query(
            "SELECT c.relname,c.relkind::text,c.oid,
             EXISTS(SELECT 1 FROM pg_inherits h WHERE h.inhrelid=c.oid OR h.inhparent=c.oid) FROM pg_class c
            JOIN pg_namespace n ON n.oid=c.relnamespace WHERE n.nspname=$1 ORDER BY c.relname",
            &[schema],
        )? {
            let name: String = row.get(0);
            let kind: String = row.get(1);
            let key = (schema.clone(), name.clone());
            if kind == "r" && !row.get::<_, bool>(3) {
                let mut stored = read_table(db, row.get(2))?;
                catalog.sql_tables.push(sql_item(schema, &name, &stored));
                if let Some(t) = model.tables.get(&name) {
                    if t.columns.iter().any(|(n, c)| {
                        !stored.columns.contains_key(n) && !serial(&c.attributes)
                            && c.attributes.sqldefault.as_deref().is_none_or(|v| v.eq_ignore_ascii_case("NULL"))
                    }) {
                        stored.populated = db
                            .query_one(
                                &format!("SELECT EXISTS(SELECT 1 FROM {})", full(schema, &name)),
                                &[],
                            )?
                            .get(0);
                    }
                }
                catalog.tables.insert(key.clone(), stored);
            }
            catalog.objects.insert(key);
        }
    }
    Ok(catalog)
}

/// Python reader item of one table: its columns and relations.
fn sql_item(schema: &str, name: &str, stored: &StoredTable) -> SqlItem {
    let columns = stored
        .columns
        .iter()
        .map(|(column, c)| SqlItem {
            schema_name: schema.to_owned(),
            table_name: name.to_owned(),
            entity_name: column.clone(),
            attributes: c.attributes.clone(),
            ..Default::default()
        })
        .collect();
    let relations = stored
        .fks
        .iter()
        .map(|fk| relation_item(schema, name, fk))
        .collect();
    SqlItem {
        schema_name: schema.to_owned(),
        table_name: name.to_owned(),
        entity_name: name.to_owned(),
        columns,
        relations,
        ..Default::default()
    }
}

/// Python `new_relation_item` of a stored foreign key.
fn relation_item(schema: &str, name: &str, fk: &ForeignKey) -> SqlItem {
    SqlItem {
        schema_name: schema.to_owned(),
        table_name: name.to_owned(),
        entity_name: hashed_name(schema, name, &fk.columns, "fk"),
        attributes: Attributes {
            constraint_name: Some(fk.constraint_name.clone()),
            related_schema: Some(fk.parent_schema.clone()),
            related_table: Some(fk.parent.clone()),
            ..Default::default()
        },
        ..Default::default()
    }
}

fn matches_column(c: &Column, actual: &StoredColumn, pk: bool) -> Result<bool> {
    let ty = declared(c)?;
    let sequence = actual
        .default
        .as_deref()
        .is_some_and(|s| s.starts_with("nextval("));
    if actual.generated
        || actual.identity
        || actual.unique
        || actual.required != (pk || serial(c) || c.required()?)
    {
        return Ok(false);
    }
    if serial(c) {
        return Ok(sequence
            && actual.format_type
                == if c.dtype == "serial" {
                    "bigint"
                } else {
                    "integer"
                });
    }
    if actual.format_type != ty {
        return Ok(false);
    }
    if sequence {
        return Ok(c.dtype == "I" && c.sqldefault.is_none());
    }
    Ok(match (c.sqldefault.as_deref(), actual.default.as_deref()) {
        (None, None) => true,
        (Some(w), Some(a)) => {
            w == a
                || (ty == "boolean" && w.eq_ignore_ascii_case(a))
                || (w.starts_with('\'')
                    && a == format!("{w}::{}", ty.split('(').next().unwrap_or(&ty)))
        }
        _ => false,
    })
}

/// Rust scope: only a type change converts a column. A change of NOT NULL,
/// default, identity, generation or uniqueness still blocks the plan.
fn type_change_only(c: &Column, actual: &StoredColumn, pk: bool) -> Result<bool> {
    Ok(!serial(c)
        && !actual.generated
        && !actual.identity
        && !actual.unique
        && actual.required == (pk || c.required()?)
        && c.sqldefault.is_none()
        && actual.default.is_none())
}

fn index_signature(i: &Index) -> Vec<(String, bool)> {
    i.columns
        .iter()
        .map(|(c, d)| (c.clone(), d.as_deref() == Some("DESC")))
        .collect()
}

fn build(
    desired: &Structure,
    catalog: &Catalog,
    mode: ConversionMode,
    allow_removals: bool,
    execute: &mut dyn FnMut(&str) -> Result<Row>,
) -> Result<Plan> {
    let mut plan = Plan::default();
    // Python SqlMigrator: backup implies force.
    let mut builder = CommandBuilder {
        adapter: &PgAdapter,
        force: mode != ConversionMode::Strict,
        backup: mode == ConversionMode::Backup,
        skipped: Vec::new(),
        sql_structure: catalog,
        sql_tables: &catalog.sql_tables,
        removals: Default::default(),
        execute,
    };
    let mut relations = Vec::new();
    let mut occupied = catalog.objects.clone();
    for (schema, model) in desired.schemas(Dialect::Postgres)? {
        if !catalog.schemas.contains(schema) {
            plan.statements
                .push(format!("CREATE SCHEMA {}", quote(schema)));
        }
        for (name, t) in &model.tables {
            let key = (schema.clone(), name.clone());
            let table = full(schema, name);
            let old = catalog.tables.get(&key);
            let pk = t.pkeys();
            if old.is_none() && !occupied.insert(key) {
                plan.blocked
                    .push(format!("{table}: existing object is not an ordinary table"));
                continue;
            }
            let mut table_dict = TableDict::default();
            if let Some(old) = old {
                if pk != old.pk {
                    plan.blocked.push(format!("{table}: primary key differs"));
                }
                for (n, node) in &t.columns {
                    let c = &node.attributes;
                    let mut item = Item {
                        schema_name: schema,
                        table_name: name,
                        entity_name: n,
                        attributes: c,
                        orm_columns: &t.columns,
                        rebuilt: false,
                    };
                    if let Some(a) = old.columns.get(n) {
                        if matches_column(c, a, pk.contains(n))? {
                            continue;
                        }
                        // Python diff: one changed_column event per changed attribute.
                        let actual = &a.attributes;
                        let dtype_changed = actual.dtype != c.dtype;
                        let size_changed = actual.size != c.size;
                        if !type_change_only(c, a, pk.contains(n))?
                            || !(dtype_changed || size_changed)
                        {
                            plan.blocked
                                .push(format!("{table}.{}: column definition differs", quote(n)));
                            continue;
                        }
                        if dtype_changed {
                            builder.changed_column(
                                &mut item,
                                &mut table_dict,
                                "dtype",
                                Some(&actual.dtype),
                                Some(&c.dtype),
                            )?;
                        }
                        if size_changed {
                            builder.changed_column(
                                &mut item,
                                &mut table_dict,
                                "size",
                                actual.size.as_deref(),
                                c.size.as_deref(),
                            )?;
                        }
                    } else if old.populated
                        && c.required()?
                        && !serial(c)
                        && c.sqldefault
                            .as_deref()
                            .is_none_or(|s| s.eq_ignore_ascii_case("NULL"))
                    {
                        plan.blocked.push(format!(
                            "{table}.{}: populated table requires a non-NULL default",
                            quote(n)
                        ));
                    } else {
                        CommandBuilder::added_column(&item, &mut table_dict)?;
                    }
                }
                // Python diff: 'removed' events, skipped without allow_removals.
                if allow_removals {
                    removed_events(&mut builder, schema, name, t, old, &mut table_dict)?;
                }
            } else {
                let mut defs = t
                    .columns
                    .iter()
                    .map(|(n, c)| column_definition(n, &c.attributes))
                    .collect::<Result<Vec<_>>>()?;
                if !pk.is_empty() {
                    defs.push(format!("PRIMARY KEY ({})", list(&pk)));
                }
                plan.statements
                    .push(format!("CREATE TABLE {table} ({})", defs.join(", ")));
            }
            // Python executor order: pre_commands, column fragments, indexes, post_commands.
            plan.statements.append(&mut table_dict.pre_commands);
            if !table_dict.columns.is_empty() {
                let column_fragments: Vec<String> = table_dict.columns.values().cloned().collect();
                plan.statements
                    .extend(alter_table_commands(&table, &column_fragments));
            }
            for node in t.indexes.values() {
                let i = &node.attributes;
                let sig = index_signature(i);
                if old.is_some_and(|o| o.indexes.contains(&sig)) {
                    continue;
                }
                if !occupied.insert((schema.clone(), i.index_name.clone())) {
                    plan.blocked.push(format!(
                        "{}: index name in use",
                        full(schema, &i.index_name)
                    ));
                    continue;
                }
                let cols = sig
                    .iter()
                    .map(|(c, desc)| format!("{}{}", quote(c), if *desc { " DESC" } else { "" }))
                    .collect::<Vec<_>>();
                plan.statements.push(format!(
                    "CREATE INDEX {} ON {table} ({})",
                    quote(&i.index_name),
                    cols.join(", ")
                ));
            }
            for (id, node) in &t.relations {
                let r = &node.attributes;
                let fk = ForeignKey::from(r);
                if old.is_some_and(|o| o.fks.contains(&fk)) {
                    continue;
                }
                if old.is_some_and(|o| o.fks.iter().any(|f| f.columns == fk.columns)) {
                    plan.blocked.push(format!("{table}: foreign key differs"));
                    continue;
                }
                relations.push(format!("ALTER TABLE {table} ADD CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {} ({}) ON UPDATE {} ON DELETE {}{}{}",
                    quote(r.constraint_name.as_deref().unwrap_or(id)),list(&r.columns),full(&r.related_schema,&r.related_table),
                    list(&r.related_columns),fk.update,fk.delete,if fk.deferrable {" DEFERRABLE"}else{""},if fk.deferred {" INITIALLY DEFERRED"}else{""}));
            }
            plan.statements.extend(table_dict.indexes.into_values());
            plan.statements.append(&mut table_dict.post_commands);
        }
    }
    if allow_removals {
        // Python diff: a table of the managed schemas that the structure does not have.
        for item in &catalog.sql_tables {
            let removed = desired
                .schemas(Dialect::Postgres)?
                .iter()
                .any(|(schema, model)| {
                    *schema == item.schema_name && !model.tables.contains_key(&item.table_name)
                });
            if removed {
                builder.removed_table(item);
            }
        }
        builder.plan_table_removals()?;
    }
    plan.statements.extend(relations);
    // Python executor: removed foreign keys first, removed tables last.
    let removals = std::mem::take(&mut builder.removals);
    plan.statements.splice(0..0, removals.relations);
    plan.statements.extend(removals.table_commands);
    plan.blocked.append(&mut builder.skipped);
    Ok(plan)
}

/// Python diff: the 'removed' events of an existing table, in the order of
/// its keys: columns, indexes, relations. An index or a relation is the same
/// entity when it has the same columns (Python `hashed_name`).
fn removed_events(
    builder: &mut CommandBuilder,
    schema: &str,
    name: &str,
    t: &crate::model::Table,
    old: &StoredTable,
    table_dict: &mut TableDict,
) -> Result<()> {
    let item = |entity_name: String, attributes: Attributes| SqlItem {
        schema_name: schema.to_owned(),
        table_name: name.to_owned(),
        entity_name,
        attributes,
        ..Default::default()
    };
    for (column, stored) in &old.columns {
        if !t.columns.contains_key(column) {
            builder.removed_column(&item(column.clone(), stored.attributes.clone()), table_dict)?;
        }
    }
    for (index_name, columns) in &old.index_names {
        let kept = t
            .indexes
            .values()
            .any(|node| node.attributes.columns.keys().eq(columns.iter()));
        if !kept {
            let attributes = Attributes {
                index_name: Some(index_name.clone()),
                ..Default::default()
            };
            builder.removed_index(
                &item(hashed_name(schema, name, columns, "idx"), attributes),
                table_dict,
            );
        }
    }
    for fk in &old.fks {
        let kept = t
            .relations
            .values()
            .any(|node| node.attributes.columns == fk.columns);
        if !kept {
            builder.removed_relation(&relation_item(schema, name, fk))?;
        }
    }
    Ok(())
}

fn setup(db: &mut impl GenericClient) -> Result<()> {
    db.batch_execute("SET LOCAL search_path=pg_catalog; SET LOCAL standard_conforming_strings=on")?;
    Ok(())
}

/// Python `self.db.execute(sql).fetchone()` on the plan transaction.
fn fetchone(db: &mut impl GenericClient) -> impl FnMut(&str) -> Result<Row> + '_ {
    move |sql| Ok(db.query_one(sql, &[])?)
}

/// Compare the managed catalog in one read-only snapshot.
pub fn plan(db: &mut Client, desired: &Structure) -> Result<Plan> {
    plan_with_mode(db, desired, ConversionMode::Strict, false)
}

/// As [`plan`], with the handling of lost values that `mode` selects.
/// `allow_removals` removes the tables, columns, indexes and foreign keys
/// that the structure does not have.
pub fn plan_with_mode(
    db: &mut Client,
    desired: &Structure,
    mode: ConversionMode,
    allow_removals: bool,
) -> Result<Plan> {
    let mut tx = db
        .build_transaction()
        .isolation_level(IsolationLevel::RepeatableRead)
        .read_only(true)
        .start()?;
    setup(&mut tx)?;
    let catalog = read_catalog(&mut tx, desired)?;
    let p = build(
        desired,
        &catalog,
        mode,
        allow_removals,
        &mut fetchone(&mut tx),
    )?;
    tx.commit()?;
    Ok(p)
}

/// Apply the complete DDL unit and verify convergence before committing.
pub fn apply(db: &mut Client, desired: &Structure) -> Result<Plan> {
    apply_with_mode(db, desired, ConversionMode::Strict, false)
}

/// As [`apply`], with the options of [`plan_with_mode`].
pub fn apply_with_mode(
    db: &mut Client,
    desired: &Structure,
    mode: ConversionMode,
    allow_removals: bool,
) -> Result<Plan> {
    let mut tx = db.transaction()?;
    setup(&mut tx)?;
    tx.query_one("SELECT pg_advisory_xact_lock(1909237021,1)", &[])?;
    let catalog = read_catalog(&mut tx, desired)?;
    let p = build(
        desired,
        &catalog,
        mode,
        allow_removals,
        &mut fetchone(&mut tx),
    )?;
    if !p.blocked.is_empty() {
        return invalid(p.blocked.join("\n"));
    }
    for sql in &p.statements {
        tx.execute(sql, &[])?;
    }
    let catalog = read_catalog(&mut tx, desired)?;
    if !build(
        desired,
        &catalog,
        mode,
        allow_removals,
        &mut fetchone(&mut tx),
    )?
    .aligned()
    {
        return invalid("PostgreSQL schema did not converge");
    }
    tx.commit()?;
    Ok(p)
}

/// CLI entry point. Database creation uses the maintenance database outside target DDL.
pub fn migrate_target(
    config: &Config,
    desired: &Structure,
    execute: bool,
    mode: ConversionMode,
    allow_removals: bool,
) -> Result<Plan> {
    desired.schemas(Dialect::Postgres)?;
    let name = config.get_dbname().ok_or_else(|| {
        crate::Error::Invalid("expected an explicit dbname in the PostgreSQL connection".into())
    })?;
    if name.is_empty() || name.len() > 63 || name.contains('\0') {
        return invalid("invalid PostgreSQL database name (maximum 63 bytes)");
    }
    match config.connect(NoTls) {
        Ok(mut db) => {
            if execute {
                apply_with_mode(&mut db, desired, mode, allow_removals)
            } else {
                plan_with_mode(&mut db, desired, mode, allow_removals)
            }
        }
        Err(e) if e.code() == Some(&postgres::error::SqlState::INVALID_CATALOG_NAME) => {
            let create = format!("CREATE DATABASE {} TEMPLATE template0", quote(name));
            let mut manager = config.clone();
            manager.dbname("postgres");
            let mut maintenance = manager.connect(NoTls)?;
            let mut empty = Catalog::default();
            empty.schemas.insert("public".into());
            // A new database has no column to convert.
            let mut preview = build(desired, &empty, mode, allow_removals, &mut |_| {
                invalid("a new database has no column to convert")
            })?;
            preview.statements.insert(0, create.clone());
            if !execute {
                return Ok(preview);
            }
            if !preview.blocked.is_empty() {
                return invalid(preview.blocked.join("\n"));
            }
            let created = match maintenance.execute(&create, &[]) {
                Ok(_) => true,
                Err(e) if e.code() == Some(&postgres::error::SqlState::DUPLICATE_DATABASE) => false,
                Err(e) => return Err(e.into()),
            };
            let mut p =
                apply_with_mode(&mut config.connect(NoTls)?, desired, mode, allow_removals)?;
            if created {
                p.statements.insert(0, create);
            }
            Ok(p)
        }
        Err(e) => Err(e.into()),
    }
}
