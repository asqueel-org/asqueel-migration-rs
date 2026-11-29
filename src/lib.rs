//! Additive migrations for the main SQLite schema, driven by structure-1.0.
mod command_builder;
mod model;
pub mod pg;
mod pg_writer;
mod sqlite_conversion;

pub use model::Structure;
use model::{list, quote, Relation, Table};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use std::collections::BTreeMap;

/// SQLite affinity of a declared type that the conversion supports.
/// Python maps the dtype with `AFFINITIES`; this caller compares declared types.
fn affinity(declared: &str) -> Option<&'static str> {
    match declared.split('(').next()?.trim() {
        "integer" | "bigint" => Some("INTEGER"),
        "numeric" => Some("NUMERIC"),
        "real" => Some("REAL"),
        "text" | "character varying" | "character" => Some("TEXT"),
        _ => None,
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    #[error(transparent)]
    Postgres(#[from] postgres::Error),
}
pub type Result<T> = std::result::Result<T, Error>;

fn invalid<T>(reason: impl Into<String>) -> Result<T> {
    Err(Error::Invalid(reason.into()))
}

/// Handling of values that cannot round-trip through the requested type.
/// A value is lost when the inverse conversion does not give back the original value.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ConversionMode {
    /// A lost value blocks the migration.
    #[default]
    Strict,
    /// Each lost value becomes NULL. No backup column is made.
    Force,
    /// Each lost value becomes NULL. `<column>_bck` keeps the original values.
    Backup,
}

#[derive(Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct Plan {
    pub statements: Vec<String>,
    pub blocked: Vec<String>,
}

impl Plan {
    pub fn aligned(&self) -> bool {
        self.statements.is_empty() && self.blocked.is_empty()
    }
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Default)]
struct ForeignKey {
    parent: String,
    columns: Vec<String>,
    targets: Vec<Option<String>>,
    update: String,
    delete: String,
}

impl From<&Relation> for ForeignKey {
    fn from(r: &Relation) -> Self {
        Self {
            parent: r.related_table.clone(),
            columns: r.columns.clone(),
            targets: r.related_columns.iter().cloned().map(Some).collect(),
            update: r.on_update.as_deref().unwrap_or("NO ACTION").into(),
            delete: r.on_delete.as_deref().unwrap_or("NO ACTION").into(),
        }
    }
}

fn create_table(name: &str, t: &Table) -> Result<String> {
    let mut definitions = t
        .columns
        .iter()
        .map(|(c, n)| n.attributes.definition(c))
        .collect::<Result<Vec<_>>>()?;
    let pkeys = t.pkeys();
    if !pkeys.is_empty() {
        definitions.push(format!("PRIMARY KEY ({})", list(&pkeys)));
    }
    for (id, node) in &t.relations {
        let r = &node.attributes;
        let fk = ForeignKey::from(r);
        definitions.push(format!(
            "CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {} ({}) ON UPDATE {} ON DELETE {}",
            quote(r.constraint_name.as_deref().unwrap_or(id)),
            list(&r.columns),
            quote(&r.related_table),
            list(&r.related_columns),
            fk.update,
            fk.delete
        ));
    }
    Ok(format!(
        "CREATE TABLE main.{} ({})",
        quote(name),
        definitions.join(", ")
    ))
}

struct StoredColumn {
    dtype: String,
    required: bool,
    default: Option<String>,
    pk: u32,
    hidden: u32,
}

fn normalize_type(t: &str) -> String {
    let lower = t.trim().to_ascii_lowercase();
    let (base, width) = lower
        .split_once('(')
        .map_or((lower.as_str(), None), |(b, w)| (b, Some(w)));
    let canonical = match base.trim() {
        "char" => "character",
        "varchar" => "character varying",
        "timestamp without time zone" => "timestamp",
        "time without time zone" => "time",
        b => b,
    };
    width.map_or_else(
        || canonical.into(),
        |w| format!("{canonical}({}", w.replace(' ', "")),
    )
}

// PRAGMA omits deferral. Only inspect unquoted SQL keywords.
fn ddl_keyword(sql: &str, keyword: &str) -> bool {
    let mut chars = sql.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' | '"' | '`' | '[' => {
                let close = if c == '[' { ']' } else { c };
                while let Some(next) = chars.next() {
                    if next == close && (c == '[' || chars.next_if_eq(&close).is_none()) {
                        break;
                    }
                }
            }
            '-' if chars.next_if_eq(&'-').is_some() => {
                chars.by_ref().take_while(|&v| v != '\n').for_each(drop);
            }
            '/' if chars.next_if_eq(&'*').is_some() => {
                while let Some(next) = chars.next() {
                    if next == '*' && chars.next_if_eq(&'/').is_some() {
                        break;
                    }
                }
            }
            c if c.is_alphanumeric() || c == '_' => {
                let mut word = String::from(c);
                while let Some(next) =
                    chars.next_if(|v| v.is_alphanumeric() || *v == '_' || *v == '$')
                {
                    word.push(next);
                }
                if word.eq_ignore_ascii_case(keyword) {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

fn existing_table(
    db: &Connection,
    name: &str,
    t: &Table,
    ddl: &str,
    mode: ConversionMode,
    plan: &mut Plan,
) -> Result<()> {
    let mut stmt = db.prepare(
        "SELECT name,type,\"notnull\",dflt_value,pk,hidden FROM pragma_table_xinfo(?1,'main')",
    )?;
    let columns = stmt
        .query_map([name], |r| {
            Ok((
                r.get::<_, String>(0)?,
                StoredColumn {
                    dtype: r.get(1)?,
                    required: r.get(2)?,
                    default: r.get(3)?,
                    pk: r.get(4)?,
                    hidden: r.get(5)?,
                },
            ))
        })?
        .collect::<rusqlite::Result<BTreeMap<_, _>>>()?;
    let mut pk: Vec<_> = columns.iter().filter(|(_, c)| c.pk > 0).collect();
    pk.sort_by_key(|(_, c)| c.pk);
    if !pk
        .iter()
        .map(|(n, _)| n.as_str())
        .eq(t.pkeys().iter().map(String::as_str))
    {
        plan.blocked
            .push(format!("{name}: primary key change requires a rebuild"));
    }
    // Python treats a single-column, unconditional UNIQUE as column metadata.
    // This first slice cannot change it, so report the mismatch before any DDL.
    let mut unique = db.prepare(
        "SELECT x.name FROM pragma_index_list(?1,'main') AS i
         JOIN pragma_index_xinfo(i.name,'main') AS x ON x.key
         WHERE i.[unique] AND NOT i.partial AND i.origin <> 'pk'
         GROUP BY i.name HAVING count(*) = 1 AND x.name IS NOT NULL",
    )?;
    let unique_columns = unique
        .query_map([name], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut conversions = Vec::new();
    let first_command = plan.statements.len();
    for (c, node) in &t.columns {
        let wanted = &node.attributes;
        if let Some(actual) = columns.get(c) {
            if unique_columns.contains(c)
                || actual.hidden != 0
                || actual.pk == 0 && actual.required != wanted.required()?
                || actual.default != wanted.sqldefault
            {
                plan.blocked
                    .push(format!("{name}.{c}: column definition differs"));
            } else if normalize_type(&actual.dtype) != wanted.declared_type()? {
                let declared = wanted.declared_type()?;
                match (
                    affinity(&normalize_type(&actual.dtype)),
                    affinity(&declared),
                ) {
                    (Some(_), Some(affinity)) if actual.pk == 0 => {
                        conversions.push(sqlite_conversion::Column {
                            name: c,
                            r#type: declared,
                            affinity,
                        })
                    }
                    _ => plan
                        .blocked
                        .push(format!("{name}.{c}: unsupported type conversion")),
                }
            }
        } else if columns.keys().any(|n| n.eq_ignore_ascii_case(c)) {
            plan.blocked
                .push(format!("{name}.{c}: column name collision"));
        } else {
            let needs_value = wanted.required()?
                && wanted
                    .sqldefault
                    .as_deref()
                    .is_none_or(|d| d.eq_ignore_ascii_case("NULL"));
            if needs_value
                && db.query_row(
                    &format!("SELECT EXISTS(SELECT 1 FROM main.{})", quote(name)),
                    [],
                    |r| r.get::<_, bool>(0),
                )?
            {
                plan.blocked.push(format!(
                    "{name}.{c}: a populated table needs a non-NULL default for a required column"
                ));
            } else {
                plan.statements.push(format!(
                    "ALTER TABLE main.{} ADD COLUMN {}",
                    quote(name),
                    wanted.definition(c)?
                ));
            }
        }
    }
    if !conversions.is_empty() {
        // Python SqlMigrator: backup implies force.
        let desired: Vec<&String> = t.columns.keys().collect();
        let (statements, _losses, problem) = sqlite_conversion::conversion_plan(
            db,
            "main",
            name,
            &conversions,
            &desired,
            mode != ConversionMode::Strict,
            mode == ConversionMode::Backup,
        )?;
        if let Some(problem) = problem {
            let changes: Vec<&str> = conversions.iter().map(|c| c.name).collect();
            plan.blocked.push(format!(
                "unsupported 'lossless_column_conversion': skipped main.{name} ({}): {problem}",
                changes.join(", ")
            ));
        }
        plan.statements
            .splice(first_command..first_command, statements);
    }
    let mut stmt = db.prepare("SELECT id,\"table\",\"from\",\"to\",on_update,on_delete FROM pragma_foreign_key_list(?1,'main') ORDER BY id,seq")?;
    let mut rows = stmt.query([name])?;
    let mut keys = BTreeMap::<u32, ForeignKey>::new();
    while let Some(r) = rows.next()? {
        let key = keys.entry(r.get(0)?).or_default();
        key.parent = r.get(1)?;
        key.columns.push(r.get(2)?);
        key.targets.push(r.get(3)?);
        key.update = r.get(4)?;
        key.delete = r.get(5)?;
    }
    for node in t.relations.values() {
        if !keys
            .values()
            .any(|fk| *fk == ForeignKey::from(&node.attributes))
        {
            plan.blocked
                .push(format!("{name}: foreign key change requires a rebuild"));
        }
    }
    // PRAGMA does not expose FK timing. Refuse to certify it until modeled.
    if !t.relations.is_empty() && ddl_keyword(ddl, "DEFERRABLE") {
        plan.blocked
            .push(format!("{name}: foreign key deferral is not supported"));
    }
    Ok(())
}

fn indexes(db: &Connection, name: &str, t: &Table, plan: &mut Plan) -> Result<()> {
    let mut stmt =
        db.prepare("SELECT name,\"unique\",partial FROM pragma_index_list(?1,'main')")?;
    let actual = stmt
        .query_map([name], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, bool>(1)?,
                r.get::<_, bool>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for node in t.indexes.values() {
        let i = &node.attributes;
        let desired = i
            .columns
            .iter()
            .map(|(c, d)| {
                (
                    Some(c.clone()),
                    d.as_deref() == Some("DESC"),
                    String::from("BINARY"),
                )
            })
            .collect::<Vec<_>>();
        let mut found = false;
        for (idx, unique, partial) in &actual {
            if *unique || *partial {
                continue;
            }
            let mut stmt = db.prepare(
                "SELECT name,desc,coll FROM pragma_index_xinfo(?1,'main') WHERE key ORDER BY seqno",
            )?;
            let signature = stmt
                .query_map([idx], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            if signature == desired {
                found = true;
                break;
            }
        }
        if found {
            continue;
        }
        if db.query_row(
            "SELECT EXISTS(SELECT 1 FROM main.sqlite_schema WHERE name=? COLLATE NOCASE)",
            [&i.index_name],
            |r| r.get::<_, bool>(0),
        )? {
            plan.blocked
                .push(format!("{}: index name already in use", i.index_name));
        } else {
            let cols = i
                .columns
                .iter()
                .map(|(c, d)| format!("{} {}", quote(c), d.as_deref().unwrap_or("ASC")))
                .collect::<Vec<_>>();
            plan.statements.push(format!(
                "CREATE INDEX main.{} ON {} ({})",
                quote(&i.index_name),
                quote(name),
                cols.join(", ")
            ));
        }
    }
    Ok(())
}

pub fn plan(db: &Connection, desired: &Structure) -> Result<Plan> {
    plan_with_mode(db, desired, ConversionMode::Strict)
}

pub fn plan_with_mode(db: &Connection, desired: &Structure, mode: ConversionMode) -> Result<Plan> {
    let mut plan = Plan::default();
    for (name, t) in desired.tables()? {
        let object = db
            .query_row(
                "SELECT type,name,sql FROM main.sqlite_schema WHERE name=? COLLATE NOCASE",
                params![name],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                    ))
                },
            )
            .optional()?;
        match object {
            None => plan.statements.push(create_table(name, t)?),
            Some((kind, actual, Some(ddl))) if kind == "table" && actual == *name => {
                existing_table(db, name, t, &ddl, mode, &mut plan)?
            }
            _ => {
                plan.blocked.push(format!("{name}: object name collision"));
                continue;
            }
        }
        indexes(db, name, t, &mut plan)?;
    }
    Ok(plan)
}

/// Replan under the write lock, apply atomically, and verify before commit.
pub fn apply(db: &mut Connection, desired: &Structure) -> Result<Plan> {
    apply_with_mode(db, desired, ConversionMode::Strict)
}

pub fn apply_with_mode(
    db: &mut Connection,
    desired: &Structure,
    mode: ConversionMode,
) -> Result<Plan> {
    if !db.is_autocommit() {
        return invalid("apply requires an idle SQLite connection");
    }
    db.pragma_update(None, "foreign_keys", true)?;
    let preview = plan_with_mode(db, desired, mode)?;
    let rebuild = rebuilding(&preview);
    if rebuild {
        db.pragma_update(None, "foreign_keys", false)?;
    }
    let result = apply_locked(db, desired, rebuild, mode);
    if rebuild {
        db.pragma_update(None, "foreign_keys", true)?;
    }
    result
}

fn rebuilding(plan: &Plan) -> bool {
    plan.statements
        .iter()
        .any(|s| s.starts_with("CREATE TEMP TABLE \"__asq_verify\" ("))
}

fn apply_locked(
    db: &mut Connection,
    desired: &Structure,
    rebuild: bool,
    mode: ConversionMode,
) -> Result<Plan> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let before = plan_with_mode(&tx, desired, mode)?;
    if !before.blocked.is_empty() {
        return invalid(before.blocked.join("\n"));
    }
    if rebuilding(&before) && !rebuild {
        return invalid("schema changed before conversion; retry");
    }
    for sql in &before.statements {
        tx.execute(sql, [])?;
    }
    if !plan(&tx, desired)?.aligned() {
        return invalid("schema did not converge");
    }
    if tx.prepare("PRAGMA main.foreign_key_check")?.exists([])? {
        return invalid("foreign key violations");
    }
    tx.commit()?;
    Ok(before)
}
