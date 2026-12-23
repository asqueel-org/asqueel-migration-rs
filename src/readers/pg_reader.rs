//! Python `readers.pg_reader`: PostgreSQL reader.
//!
//! The SQL text is the Python text with the driver placeholders of the
//! Rust driver: psycopg `%s` becomes `$1` and the escaped `%%` becomes `%`.

use crate::adapters::pg_adapter::make_conninfo;
use crate::exceptions::{Error, Result};
use crate::readers::base_reader::{BaseReader, BaseReaderFields, Programs, TableMap};
use crate::session::SharedSession;
use crate::sql::quote_identifier;
use crate::structures::{new_function_item, new_schema_item, new_trigger_item};
use postgres::types::{FromSql, Kind, ToSql, Type};
use postgres::{Client, NoTls, SimpleQueryMessage};
use serde_json::{json, Map, Value};

const DEFAULT_INDEX_METHOD: &str = "btree";

const PG_TYPES_DICT: &[(&str, &str)] = &[
    ("bigint", "L"),
    ("boolean", "B"),
    ("bytea", "O"),
    ("character varying", "A"),
    ("character", "C"),
    ("date", "D"),
    ("double precision", "R"),
    ("integer", "I"),
    ("jsonb", "jsonb"),
    ("money", "M"),
    ("numeric", "N"),
    ("real", "R"),
    ("smallint", "I"),
    ("text", "T"),
    ("time with time zone", "HZ"),
    ("time without time zone", "H"),
    ("timestamp with time zone", "DHZ"),
    ("timestamp without time zone", "DH"),
    ("tsvector", "TSV"),
    ("vector", "VEC"),
];

const SCHEMA_INFO_SQL: &str = r#"
    SELECT
        s.schema_name,
        t.table_name,
        c.column_name,
        CASE WHEN c.data_type = 'USER-DEFINED' THEN c.udt_name ELSE c.data_type END AS data_type,
        CASE WHEN c.udt_name = 'vector' THEN (
            SELECT NULLIF(a.atttypmod, -1) FROM pg_catalog.pg_attribute a
            WHERE a.attrelid = format('%I.%I', c.table_schema, c.table_name)::regclass
              AND a.attnum = c.ordinal_position
        ) ELSE c.character_maximum_length END,
        c.is_nullable,
        c.column_default,
        c.numeric_precision,
        c.numeric_scale,
        c.is_generated,
        c.generation_expression,
        CASE WHEN c.table_name IS NOT NULL THEN col_description(
            format('%I.%I', c.table_schema, c.table_name)::regclass,
            c.ordinal_position
        ) END AS comment,
        CASE WHEN t.table_name IS NOT NULL THEN obj_description(
            format('%I.%I', t.table_schema, t.table_name)::regclass,
            'pg_class'
        ) END AS table_comment
    FROM information_schema.schemata s
    LEFT JOIN information_schema.tables t
        ON s.schema_name = t.table_schema
    LEFT JOIN information_schema.columns c
        ON t.table_schema = c.table_schema AND t.table_name = c.table_name
    WHERE s.schema_name = ANY($1)
    ORDER BY s.schema_name, t.table_name, c.ordinal_position;
"#;

const PRIMARY_KEY_SQL: &str = r#"
    SELECT
        tc.constraint_schema AS schema_name,
        tc.table_name AS table_name,
        tc.constraint_name AS constraint_name,
        kcu.column_name AS column_name,
        kcu.ordinal_position AS ordinal_position
    FROM information_schema.table_constraints AS tc
    JOIN information_schema.key_column_usage AS kcu
        ON tc.constraint_name = kcu.constraint_name
        AND tc.constraint_schema = kcu.constraint_schema
        AND tc.table_name = kcu.table_name
    WHERE tc.constraint_type = 'PRIMARY KEY'
        AND tc.constraint_schema = ANY($1)
    ORDER BY kcu.ordinal_position;
"#;

const UNIQUE_CONSTRAINT_SQL: &str = r#"
    SELECT
        tc.constraint_schema AS schema_name,
        tc.table_name AS table_name,
        tc.constraint_name AS constraint_name,
        kcu.column_name AS column_name,
        kcu.ordinal_position AS ordinal_position
    FROM information_schema.table_constraints AS tc
    JOIN information_schema.key_column_usage AS kcu
        ON tc.constraint_name = kcu.constraint_name
        AND tc.constraint_schema = kcu.constraint_schema
        AND tc.table_name = kcu.table_name
    WHERE tc.constraint_type = 'UNIQUE'
        AND tc.constraint_schema = ANY($1)
    ORDER BY tc.constraint_name, kcu.ordinal_position;
"#;

const FOREIGN_KEY_SQL: &str = r#"
    SELECT DISTINCT
        nsp1.nspname AS schema_name,
        cls1.relname AS table_name,
        con.conname AS constraint_name,
        att1.attname AS column_name,
        fk.ord AS ord,
        CASE con.confupdtype
            WHEN 'a' THEN 'NO ACTION'
            WHEN 'r' THEN 'RESTRICT'
            WHEN 'c' THEN 'CASCADE'
            WHEN 'n' THEN 'SET NULL'
            WHEN 'd' THEN 'SET DEFAULT'
        END AS on_update,
        CASE con.confdeltype
            WHEN 'a' THEN 'NO ACTION'
            WHEN 'r' THEN 'RESTRICT'
            WHEN 'c' THEN 'CASCADE'
            WHEN 'n' THEN 'SET NULL'
            WHEN 'd' THEN 'SET DEFAULT'
        END AS on_delete,
        nsp2.nspname AS related_schema,
        cls2.relname AS related_table,
        att2.attname AS related_column,
        CASE con.condeferrable WHEN TRUE THEN 'YES' ELSE 'NO' END AS deferrable,
        CASE con.condeferred WHEN TRUE THEN 'YES' ELSE 'NO' END AS initially_deferred
    FROM pg_constraint con
    JOIN pg_class cls1 ON cls1.oid = con.conrelid
    JOIN pg_namespace nsp1 ON nsp1.oid = cls1.relnamespace
    JOIN LATERAL UNNEST(con.conkey) WITH ORDINALITY AS fk(colnum, ord) ON TRUE
    JOIN pg_attribute att1 ON att1.attnum = fk.colnum AND att1.attrelid = con.conrelid
    JOIN pg_class cls2 ON cls2.oid = con.confrelid
    JOIN pg_namespace nsp2 ON nsp2.oid = cls2.relnamespace
    JOIN LATERAL UNNEST(con.confkey) WITH ORDINALITY AS ref(colnum, ord) ON fk.ord = ref.ord
    JOIN pg_attribute att2 ON att2.attnum = ref.colnum AND att2.attrelid = con.confrelid
    WHERE con.contype = 'f'
        AND nsp1.nspname = ANY($1)
    ORDER BY con.conname, ord;
"#;

const CHECK_CONSTRAINT_SQL: &str = r#"
    SELECT
        nsp.nspname AS schema_name,
        cls.relname AS table_name,
        con.conname AS constraint_name,
        pg_get_expr(con.conbin, con.conrelid) AS check_clause
    FROM pg_constraint con
    JOIN pg_class cls ON cls.oid = con.conrelid
    JOIN pg_namespace nsp ON nsp.oid = cls.relnamespace
    WHERE con.contype = 'c'
        AND nsp.nspname = ANY($1)
    ORDER BY con.conname;
"#;

const INDEXES_SQL: &str = r#"
    SELECT
        n.nspname AS schema_name,
        t.relname AS table_name,
        i.relname AS index_name,
        a.attname AS column_name,
        ix.indisunique AS is_unique,
        ix.indoption[pos.n] & 1 AS desc_order,
        am.amname AS index_method,
        spc.spcname AS tablespace,
        pg_get_expr(ix.indpred, t.oid) AS where_clause,
        i.reloptions AS with_options,
        pos.n AS ordinal_position,
        con.contype AS constraint_type,
        ix.indexprs IS NOT NULL AS expressions,
        ns.nspname, opc.opcname, opc.opcdefault, pg_opclass_is_visible(opc.oid)
    FROM pg_class t
    JOIN pg_index ix ON t.oid = ix.indrelid
    JOIN pg_class i ON i.oid = ix.indexrelid
    JOIN pg_am am ON i.relam = am.oid
    CROSS JOIN LATERAL generate_subscripts(ix.indkey, 1) AS pos(n)
    JOIN pg_attribute a ON a.attrelid = t.oid AND a.attnum = ix.indkey[pos.n]
    LEFT JOIN pg_opclass opc ON opc.oid = ix.indclass[pos.n]
    LEFT JOIN pg_namespace ns ON ns.oid = opc.opcnamespace
    JOIN pg_namespace n ON t.relnamespace = n.oid
    LEFT JOIN pg_tablespace spc ON i.reltablespace = spc.oid
    LEFT JOIN pg_constraint con ON con.conindid = i.oid
    WHERE t.relkind = 'r'
        AND n.nspname = ANY($1)
    ORDER BY n.nspname, t.relname, i.relname, ordinal_position;
"#;

/// Python `PgReader.fetch_programs`: ordinary functions.
const FUNCTIONS_SQL: &str = r#"
            SELECT n.nspname, p.proname, oidvectortypes(p.proargtypes),
                   pg_get_function_arguments(p.oid), pg_get_function_result(p.oid),
                   l.lanname, p.prosrc, p.provolatile, p.prosecdef
            FROM pg_proc p JOIN pg_namespace n ON n.oid=p.pronamespace
            JOIN pg_language l ON l.oid=p.prolang
            WHERE n.nspname=ANY($1) AND p.prokind='f' AND l.lanname IN ('sql','plpgsql')
              AND p.proconfig IS NULL AND NOT p.proisstrict AND NOT p.proleakproof
              AND p.proparallel='u' AND p.procost=100 AND (NOT p.proretset OR p.prorows=1000)
              AND p.prosrc <> '' AND NOT EXISTS (
                SELECT FROM pg_depend d WHERE d.classid='pg_proc'::regclass
                AND d.objid=p.oid AND d.deptype='e')
            ORDER BY 1,2,3
        "#;

/// Python `PgReader.fetch_programs`: user triggers.
const TRIGGERS_SQL: &str = r#"
            SELECT n.nspname, c.relname, t.tgname, t.tgtype, f.nspname, p.proname,
                   t.tgenabled, t.tgargs, CASE WHEN t.tgqual IS NOT NULL
                        THEN pg_get_triggerdef(t.oid, true) END
            FROM pg_trigger t JOIN pg_proc p ON p.oid=t.tgfoid
            JOIN pg_class c ON c.oid=t.tgrelid JOIN pg_namespace n ON n.oid=c.relnamespace
            JOIN pg_namespace f ON f.oid=p.pronamespace
            WHERE n.nspname=ANY($1) AND NOT t.tgisinternal AND t.tgconstraint=0
              AND t.tgparentid=0 AND t.tgattr=''::int2vector AND t.tgtype & 64=0
              AND t.tgoldtable IS NULL AND t.tgnewtable IS NULL
              AND NOT EXISTS (SELECT FROM pg_depend d WHERE d.classid='pg_trigger'::regclass
                              AND d.objid=t.oid AND d.deptype='e')
            ORDER BY 1,2,3
        "#;

const EXTENSIONS_SQL: &str = r#"
    SELECT
        e.extname AS extension_name,
        e.extversion AS version,
        e.extrelocatable AS relocatable,
        e.extconfig AS config_tables,
        e.extcondition AS conditions,
        n.nspname AS schema_name
    FROM pg_extension e
    JOIN pg_namespace n ON e.extnamespace = n.oid
    ORDER BY e.extname;
"#;

const EVENT_TRIGGERS_SQL: &str = r#"
    SELECT
        evtname AS trigger_name,
        evtevent AS event,
        evtowner::regrole AS owner,
        obj_description(oid, 'pg_event_trigger') AS description,
        evtfoid::regprocedure AS function_name,
        evtenabled AS enabled_state,
        evttags AS event_tags
    FROM pg_event_trigger
    ORDER BY trigger_name;
"#;

/// One value of a psycopg result row, as the Python object psycopg returns.
///
/// It accepts every PostgreSQL type. A domain reads as its base type.
pub struct PgValue(pub Value);

impl<'a> FromSql<'a> for PgValue {
    fn from_sql(
        ty: &Type,
        raw: &'a [u8],
    ) -> std::result::Result<Self, Box<dyn std::error::Error + Sync + Send>> {
        if let Kind::Domain(base) = ty.kind() {
            return PgValue::from_sql(base, raw);
        }
        if let Kind::Array(_) = ty.kind() {
            let items = Vec::<PgValue>::from_sql(ty, raw)?;
            return Ok(PgValue(Value::Array(
                items.into_iter().map(|item| item.0).collect(),
            )));
        }
        let value = match *ty {
            Type::BOOL => Value::Bool(bool::from_sql(ty, raw)?),
            Type::INT2 => Value::from(i16::from_sql(ty, raw)?),
            Type::INT4 => Value::from(i32::from_sql(ty, raw)?),
            Type::INT8 => Value::from(i64::from_sql(ty, raw)?),
            Type::OID => Value::from(u32::from_sql(ty, raw)?),
            Type::FLOAT4 => Value::from(f32::from_sql(ty, raw)? as f64),
            Type::FLOAT8 => Value::from(f64::from_sql(ty, raw)?),
            Type::CHAR => Value::from(((i8::from_sql(ty, raw)? as u8) as char).to_string()),
            // Python `bytes`: a sequence of ints.
            Type::BYTEA => Value::from(raw.to_vec()),
            Type::JSON | Type::JSONB => {
                let text = if *ty == Type::JSONB { &raw[1..] } else { raw };
                serde_json::from_slice(text)?
            }
            _ => Value::from(<&str as FromSql>::from_sql(ty, raw)?),
        };
        Ok(PgValue(value))
    }

    fn from_sql_null(
        _ty: &Type,
    ) -> std::result::Result<Self, Box<dyn std::error::Error + Sync + Send>> {
        Ok(PgValue(Value::Null))
    }

    fn accepts(_ty: &Type) -> bool {
        true
    }
}

/// The values of one result row.
pub fn row_values(row: &postgres::Row) -> Result<Vec<Value>> {
    (0..row.len())
        .map(|index| {
            row.try_get::<_, PgValue>(index)
                .map(|value| value.0)
                .map_err(Error::from)
        })
        .collect()
}

/// Python `psycopg.connect` with the error taxonomy of `PgReader.connect`.
pub fn psycopg_connect(connection_params: &Map<String, Value>, dbname: &str) -> Result<Client> {
    Client::connect(&make_conninfo(connection_params), NoTls).map_err(|error| {
        let error = match error.as_db_error() {
            Some(db_error) => format!("{error}: {db_error}"),
            None => error.to_string(),
        };
        if error.to_lowercase().contains("does not exist") {
            Error::NonExistingDbException(dbname.to_string())
        } else {
            Error::SqlConnectionException {
                dbname: dbname.to_string(),
                original_error: error,
            }
        }
    })
}

/// Python psycopg text value of a `text[]` column: `{a,b,"c d"}`.
fn text_array(text: &str) -> Value {
    let body = text.trim_start_matches('{').trim_end_matches('}');
    let mut items = Vec::new();
    if body.is_empty() {
        return Value::Array(items);
    }
    let mut current = String::new();
    let mut quoted = false;
    let mut chars = body.chars();
    while let Some(character) = chars.next() {
        match character {
            '"' => quoted = !quoted,
            '\\' if quoted => current.extend(chars.next()),
            ',' if !quoted => items.push(Value::from(std::mem::take(&mut current))),
            _ => current.push(character),
        }
    }
    items.push(Value::from(current));
    Value::Array(items)
}

pub struct PgReader {
    fields: BaseReaderFields,
    pub connection_params: Map<String, Value>,
    conn: Option<Client>,
    /// Python `_borrowed is not None`: `conn` belongs to the caller and
    /// `connect` and `close` keep it.
    borrowed: bool,
    /// The caller session: every query goes through it, `conn` stays empty.
    session: Option<SharedSession>,
}

impl PgReader {
    pub fn new(connection_params: Map<String, Value>) -> Self {
        PgReader {
            fields: BaseReaderFields::default(),
            connection_params,
            conn: None,
            borrowed: false,
            session: None,
        }
    }

    /// A reader on the caller session.
    pub fn with_session(connection_params: Map<String, Value>, session: SharedSession) -> Self {
        PgReader {
            fields: BaseReaderFields::default(),
            connection_params,
            conn: None,
            borrowed: true,
            session: Some(session),
        }
    }

    /// Python `PgReader(connection_params, connection=connection)`. Rust
    /// moves the connection into the reader; `connection_mut` lends it back
    /// and `into_connection` returns it.
    pub fn with_connection(connection_params: Map<String, Value>, connection: Client) -> Self {
        PgReader {
            fields: BaseReaderFields::default(),
            connection_params,
            conn: Some(connection),
            borrowed: true,
            session: None,
        }
    }

    /// The borrowed connection.
    pub fn connection_mut(&mut self) -> Result<&mut Client> {
        self.conn
            .as_mut()
            .ok_or_else(|| Error::SqlMigrationError("the reader is not connected".to_string()))
    }

    /// Give the borrowed connection back to its owner.
    pub fn into_connection(self) -> Option<Client> {
        self.conn
    }

    pub fn dbname(&self) -> String {
        self.connection_params
            .get("dbname")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    }

    fn fetch(&mut self, sql: &str, params: Option<&[String]>) -> Result<Vec<Vec<Value>>> {
        if let Some(session) = &self.session {
            let parameters: Vec<Value> = params
                .map(|schemas| vec![json!(schemas)])
                .unwrap_or_default();
            return session.borrow_mut().query(sql, &parameters);
        }
        let conn = self
            .conn
            .as_mut()
            .ok_or_else(|| Error::SqlMigrationError("the reader is not connected".to_string()))?;
        let rows = match params {
            Some(schemas) => {
                let schemas = schemas.to_vec();
                conn.query_typed(sql, &[(&schemas as &(dyn ToSql + Sync), Type::TEXT_ARRAY)])?
            }
            None => conn
                .query(sql, &[])
                .map_err(|error| crate::driver_error::pg_error(error, sql))?,
        };
        rows.iter().map(row_values).collect()
    }
}

impl BaseReader for PgReader {
    fn fields(&mut self) -> &mut BaseReaderFields {
        &mut self.fields
    }

    fn reads_generated_expressions(&self) -> bool {
        true
    }

    fn connect(&mut self) -> Result<()> {
        if self.borrowed {
            return Ok(());
        }
        let dbname = self.dbname();
        self.conn = Some(psycopg_connect(&self.connection_params, &dbname)?);
        Ok(())
    }

    fn close(&mut self) {
        if self.borrowed {
            return;
        }
        if let Some(conn) = self.conn.take() {
            let _ = conn.close();
        }
    }

    fn fetch_base_structure(&mut self, schemas: &[String]) -> Result<Vec<Map<String, Value>>> {
        let mut columns = Vec::new();
        for row in self.fetch(SCHEMA_INFO_SQL, Some(schemas))? {
            let [schema_name, table_name, column_name, data_type, char_max_length, is_nullable, column_default, numeric_precision, numeric_scale, is_generated, generation_expression, comment, table_comment] =
                <[Value; 13]>::try_from(row)
                    .map_err(|_| Error::SqlMigrationError("row size".to_string()))?;
            let mut col: Map<String, Value> = json!({
                "_pg_schema_name": schema_name,
                "_pg_table_name": table_name,
                "name": column_name,
                "dtype": data_type.clone(),
                "length": char_max_length,
                "_pg_is_nullable": is_nullable,
                "sqldefault": column_default,
                "_pg_numeric_precision": numeric_precision,
                "_pg_numeric_scale": numeric_scale,
                "comment": comment,
                "_pg_table_comment": table_comment,
                "generated_expression": if is_generated.as_str() == Some("ALWAYS") { generation_expression } else { Value::Null },
            })
            .as_object()
            .cloned()
            .unwrap_or_default();
            if col["sqldefault"]
                .as_str()
                .is_some_and(|default| !default.is_empty() && default.starts_with("nextval("))
            {
                let default = col.shift_remove("sqldefault").unwrap_or(Value::Null);
                col.insert("_pg_default".to_string(), default);
            }
            if data_type.as_str() == Some("citext") {
                col.insert("sql_type".into(), Value::from("citext"));
            }
            let dtype = PG_TYPES_DICT
                .iter()
                .find(|(name, _)| Some(*name) == col["dtype"].as_str())
                .map(|(_, code)| *code)
                .unwrap_or("T");
            let mut dtype = dtype.to_string();
            col["dtype"] = Value::from(dtype.clone());
            if dtype == "N" {
                let precision = col
                    .shift_remove("_pg_numeric_precision")
                    .unwrap_or(Value::Null);
                let scale = col.shift_remove("_pg_numeric_scale").unwrap_or(Value::Null);
                if !precision.is_null() && !scale.is_null() {
                    col.insert(
                        "size".to_string(),
                        Value::from(format!("{precision},{scale}")),
                    );
                } else if !precision.is_null() {
                    col.insert("size".to_string(), Value::from(format!("{precision}")));
                }
            } else if dtype == "A" {
                let size = col.shift_remove("length").unwrap_or(Value::Null);
                if crate::python::python_bool(&size) {
                    col.insert("size".to_string(), Value::from(format!("0:{size}")));
                } else {
                    dtype = "T".to_string();
                    col["dtype"] = Value::from("T");
                }
            } else if dtype == "C" || dtype == "VEC" {
                let size = col.shift_remove("length").unwrap_or(Value::Null);
                if !size.is_null() {
                    col.insert("size".to_string(), Value::from(size.to_string()));
                }
            }
            if crate::python::python_bool_opt(col.get("_pg_default")) {
                if dtype == "L" {
                    col["dtype"] = Value::from("serial");
                } else if data_type.as_str() == Some("integer") {
                    col["dtype"] = Value::from("serial4");
                }
            }
            columns.push(col);
        }
        Ok(columns)
    }

    fn same_generated_expression(
        &mut self,
        schema_name: &str,
        table_name: &str,
        wanted: &str,
        stored: &str,
    ) -> Result<bool> {
        let target = format!(
            "{}.{}",
            quote_identifier(schema_name),
            quote_identifier(table_name)
        );
        self.connect()?;
        let plan = self.fetch(
            &format!("EXPLAIN (VERBOSE, FORMAT JSON, COSTS OFF) SELECT ({wanted}), ({stored}) FROM {target}"),
            None,
        );
        self.close();
        let Ok(plan) = plan else {
            return Ok(false);
        };
        let output = &plan[0][0][0]["Plan"]["Output"];
        let output = output.as_array().cloned().unwrap_or_default();
        Ok(output.len() == 2 && output[0] == output[1])
    }

    fn fetch_constraints(&mut self, schemas: &[String]) -> Result<TableMap> {
        let mut constraints = TableMap::new();
        for row in self.fetch(PRIMARY_KEY_SQL, Some(schemas))? {
            let table_key = (text(&row[0]), text(&row[1]));
            let (constraint_name, column_name) = (row[2].clone(), row[3].clone());
            let table = constraints.entry(table_key).or_default();
            if !table.contains_key("PRIMARY KEY") {
                table.insert(
                    "PRIMARY KEY".to_string(),
                    json!({"constraint_name": constraint_name, "constraint_type": "PRIMARY KEY", "columns": []}),
                );
            }
            push(&mut table["PRIMARY KEY"]["columns"], column_name);
        }
        for row in self.fetch(UNIQUE_CONSTRAINT_SQL, Some(schemas))? {
            let table_key = (text(&row[0]), text(&row[1]));
            let (constraint_name, column_name) = (text(&row[2]), row[3].clone());
            let unique = getitem_map(constraints.entry(table_key).or_default(), "UNIQUE");
            if unique.get(&constraint_name).is_none() {
                unique[&constraint_name] = json!({"constraint_name": constraint_name, "constraint_type": "UNIQUE", "columns": []});
            }
            push(&mut unique[&constraint_name]["columns"], column_name);
        }
        for row in self.fetch(FOREIGN_KEY_SQL, Some(schemas))? {
            let [schema_name, table_name, constraint_name, column_name, _ord, on_update, on_delete, related_schema, related_table, related_column, deferrable, initially_deferred] =
                <[Value; 12]>::try_from(row)
                    .map_err(|_| Error::SqlMigrationError("row size".to_string()))?;
            let table_key = (text(&schema_name), text(&table_name));
            let constraint_name = text(&constraint_name);
            let foreign_keys =
                getitem_map(constraints.entry(table_key).or_default(), "FOREIGN KEY");
            if foreign_keys.get(&constraint_name).is_none() {
                foreign_keys[&constraint_name] = json!({
                    "constraint_name": constraint_name,
                    "constraint_type": "FOREIGN KEY",
                    "columns": [],
                    "on_update": on_update,
                    "on_delete": on_delete,
                    "related_schema": related_schema,
                    "related_table": related_table,
                    "deferrable": deferrable.as_str() == Some("YES"),
                    "initially_deferred": initially_deferred.as_str() == Some("YES"),
                    "related_columns": [],
                });
            }
            let fk = &mut foreign_keys[&constraint_name];
            push(&mut fk["columns"], column_name);
            push(&mut fk["related_columns"], related_column);
        }
        for row in self.fetch(CHECK_CONSTRAINT_SQL, Some(schemas))? {
            let table_key = (text(&row[0]), text(&row[1]));
            let (constraint_name, check_clause) = (text(&row[2]), row[3].clone());
            let checks = getitem_map(constraints.entry(table_key).or_default(), "CHECK");
            checks[&constraint_name] = json!({"constraint_name": constraint_name, "constraint_type": "CHECK", "check_clause": check_clause});
        }
        Ok(constraints)
    }

    fn fetch_indexes(&mut self, schemas: &[String]) -> Result<TableMap> {
        self.fields.index_opclasses.clear();
        let mut indexes = TableMap::new();
        for row in self.fetch(INDEXES_SQL, Some(schemas))? {
            let [schema_name, table_name, index_name, column_name, is_unique, desc_order, index_method, tablespace, where_clause, with_options, _ordinal_position, constraint_type, expressions, namespace, opclass, default_class, visible] =
                <[Value; 17]>::try_from(row)
                    .map_err(|_| Error::SqlMigrationError("row size".to_string()))?;
            let table_key = (text(&schema_name), text(&table_name));
            let index_name = text(&index_name);
            let table = indexes.entry(table_key).or_default();
            if !table.contains_key(&index_name) {
                table.insert(
                    index_name.clone(),
                    json!({
                        "unique": is_unique,
                        "method": if index_method.as_str() != Some(DEFAULT_INDEX_METHOD) { index_method } else { Value::Null },
                        "tablespace": tablespace,
                        "where": where_clause,
                        "with_options": {},
                        "columns": {},
                        "constraint_type": constraint_type,
                        "expressions": expressions,
                    }),
                );
            }
            let sort_order = if crate::python::python_bool(&desc_order) {
                Value::from("DESC")
            } else {
                Value::Null
            };
            table[&index_name]["columns"][text(&column_name)] = sort_order;
            if let Some(opclass) = opclass.as_str().filter(|name| !name.is_empty()) {
                let qualified = format!("{}.{opclass}", text(&namespace));
                let canonical = if crate::python::python_bool(&visible) {
                    opclass.to_string()
                } else {
                    qualified.clone()
                };
                let key = (
                    text(&schema_name),
                    text(&table_name),
                    index_name.clone(),
                    text(&column_name),
                );
                self.fields
                    .index_opclasses
                    .insert(key, (qualified, canonical.clone()));
                if !crate::python::python_bool(&default_class) {
                    let entry = &mut table[&index_name];
                    if entry.get("opclasses").is_none() {
                        entry["opclasses"] = json!({});
                    }
                    entry["opclasses"][text(&column_name)] = Value::from(canonical);
                }
            }
            if let Some(options) = with_options
                .as_array()
                .filter(|options| !options.is_empty())
            {
                for option in options {
                    let option = text(option);
                    let parts: Vec<&str> = option.split('=').collect();
                    let [key, value] = parts.as_slice() else {
                        return Err(Error::ValueError(format!(
                            "too many values to unpack (expected 2): {option}"
                        )));
                    };
                    table[&index_name]["with_options"][key.trim()] = Value::from(value.trim());
                }
            }
        }
        Ok(indexes)
    }

    fn fetch_extensions(&mut self) -> Result<Map<String, Value>> {
        let mut extensions = Map::new();
        for row in self.fetch(EXTENSIONS_SQL, None)? {
            let [extension_name, version, relocatable, config_tables, conditions, schema_name] =
                <[Value; 6]>::try_from(row)
                    .map_err(|_| Error::SqlMigrationError("row size".to_string()))?;
            extensions.insert(
                text(&extension_name),
                json!({
                    "version": version,
                    "relocatable": relocatable,
                    "config_tables": if config_tables.is_null() { json!([]) } else { config_tables },
                    "conditions": if conditions.is_null() { json!([]) } else { conditions },
                    "schema_name": schema_name,
                }),
            );
        }
        Ok(extensions)
    }

    /// The query uses the text format of psycopg: `regrole` and
    /// `regprocedure` read as their names, not as their OIDs.
    fn fetch_event_triggers(&mut self) -> Result<Map<String, Value>> {
        if self.session.is_some() {
            // The session gives the text format of the driver of the caller.
            let mut event_triggers = Map::new();
            for row in self.fetch(EVENT_TRIGGERS_SQL, None)? {
                let cell = |index: usize| row.get(index).cloned().unwrap_or(Value::Null);
                let event_tags = match row.get(6) {
                    Some(Value::Array(items)) => Value::Array(items.clone()),
                    Some(Value::String(text)) => text_array(text),
                    _ => json!([]),
                };
                event_triggers.insert(
                    text(&cell(0)),
                    json!({
                        "event": cell(1),
                        "owner": cell(2),
                        "description": cell(3),
                        "function_name": cell(4),
                        "enabled_state": cell(5),
                        "event_tags": event_tags,
                    }),
                );
            }
            return Ok(event_triggers);
        }
        let conn = self
            .conn
            .as_mut()
            .ok_or_else(|| Error::SqlMigrationError("the reader is not connected".to_string()))?;
        let mut event_triggers = Map::new();
        for message in conn.simple_query(EVENT_TRIGGERS_SQL)? {
            let SimpleQueryMessage::Row(row) = message else {
                continue;
            };
            let cell = |index: usize| row.get(index).map(Value::from).unwrap_or(Value::Null);
            let event_tags = row.get(6).map(text_array).unwrap_or_else(|| json!([]));
            event_triggers.insert(
                row.get(0).unwrap_or_default().to_string(),
                json!({
                    "event": cell(1),
                    "owner": cell(2),
                    "description": cell(3),
                    "function_name": cell(4),
                    "enabled_state": cell(5),
                    "event_tags": event_tags,
                }),
            );
        }
        Ok(event_triggers)
    }

    /// Read ordinary functions and user triggers, excluding extension members.
    fn fetch_programs(&mut self, schemas: &[String]) -> Result<Option<Programs>> {
        let functions = self.fetch(FUNCTIONS_SQL, Some(schemas))?;
        let triggers = self.fetch(TRIGGERS_SQL, Some(schemas))?;
        Ok(Some((functions, triggers)))
    }

    fn process_programs(&mut self, data: Programs) -> Result<()> {
        let (functions, triggers) = data;
        for row in functions {
            let [schema, name, identity, args, result, lang, body, volatility, definer] =
                <[Value; 9]>::try_from(row)
                    .map_err(|_| Error::SqlMigrationError("row size".to_string()))?;
            let volatility = match volatility.as_str() {
                Some("i") => "IMMUTABLE",
                Some("s") => "STABLE",
                Some("v") => "VOLATILE",
                _ => {
                    return Err(Error::SqlMigrationError(format!(
                        "KeyError: {}",
                        crate::python::python_repr(&volatility)
                    )))
                }
            };
            let security = if crate::python::python_bool(&definer) {
                "DEFINER"
            } else {
                "INVOKER"
            };
            let mut attributes = Map::new();
            attributes.insert("identity_arguments".to_string(), identity);
            attributes.insert("arguments".to_string(), args);
            attributes.insert("return_type".to_string(), result);
            attributes.insert("language".to_string(), lang);
            attributes.insert("body".to_string(), body);
            attributes.insert("volatility".to_string(), Value::from(volatility));
            attributes.insert("security".to_string(), Value::from(security));
            let schema = text(&schema);
            let item = new_function_item(&schema, &text(&name), Some(attributes));
            let owner = self
                .fields
                .json_schemas()
                .entry(schema.clone())
                .or_insert_with(|| new_schema_item(&schema));
            if owner.get("functions").is_none() {
                owner["functions"] = json!({});
            }
            let entity_name = text(&item["entity_name"]);
            owner["functions"][entity_name] = item;
        }
        for row in triggers {
            let [schema, table, name, flags, namespace, function, enabled, args, definition] =
                <[Value; 9]>::try_from(row)
                    .map_err(|_| Error::SqlMigrationError("row size".to_string()))?;
            let (schema, table) = (text(&schema), text(&table));
            let Some(owner) = self
                .fields
                .json_schemas()
                .get_mut(&schema)
                .and_then(|owner| owner.get_mut("tables"))
                .and_then(|tables| tables.get_mut(&table))
            else {
                continue;
            };
            let flags = flags.as_i64().unwrap_or_default();
            let events = [
                (4, "INSERT"),
                (8, "DELETE"),
                (16, "UPDATE"),
                (32, "TRUNCATE"),
            ];
            let mut attrs = Map::new();
            attrs.insert(
                "timing".to_string(),
                Value::from(if flags & 2 != 0 { "BEFORE" } else { "AFTER" }),
            );
            attrs.insert(
                "for_each".to_string(),
                Value::from(if flags & 1 != 0 { "ROW" } else { "STATEMENT" }),
            );
            attrs.insert(
                "events".to_string(),
                json!(events
                    .iter()
                    .filter(|(bit, _)| flags & bit != 0)
                    .map(|(_, event)| *event)
                    .collect::<Vec<_>>()),
            );
            attrs.insert("function_schema".to_string(), namespace);
            attrs.insert("function_name".to_string(), function);
            attrs.insert("enabled".to_string(), enabled);
            // Python `bytes(args).decode().split('\x00')[:-1]`.
            let bytes: Vec<u8> = args
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .map(|byte| byte.as_u64().unwrap_or_default() as u8)
                        .collect()
                })
                .unwrap_or_default();
            let decoded = String::from_utf8(bytes)
                .map_err(|error| Error::SqlMigrationError(error.to_string()))?;
            let mut arguments: Vec<&str> = decoded.split('\0').collect();
            arguments.pop();
            attrs.insert("arguments".to_string(), json!(arguments));
            if let Some(definition) = definition.as_str().filter(|text| !text.is_empty()) {
                // Python `definition.split(' WHEN (', 1)[1].rsplit(') EXECUTE ', 1)[0]`.
                let after_when = definition
                    .split_once(" WHEN (")
                    .map(|(_, rest)| rest)
                    .ok_or_else(|| {
                        Error::SqlMigrationError("IndexError: list index out of range".to_string())
                    })?;
                let condition = after_when
                    .rsplit_once(") EXECUTE ")
                    .map_or(after_when, |(head, _)| head);
                attrs.insert("condition".to_string(), Value::from(condition));
            }
            let name = text(&name);
            if owner.get("triggers").is_none() {
                owner["triggers"] = json!({});
            }
            owner["triggers"][&name] = new_trigger_item(&schema, &table, &name, Some(attrs), None);
        }
        Ok(())
    }

    fn is_empty_column(
        &mut self,
        schema_name: &str,
        table_name: &str,
        column_name: &str,
    ) -> Result<bool> {
        let sql = format!(
            "\n            SELECT COUNT(*) = 0 AS is_empty\n            FROM {}.{}\n            WHERE {} IS NOT NULL\n        ",
            quote_identifier(schema_name),
            quote_identifier(table_name),
            quote_identifier(column_name)
        );
        self.connect()?;
        let rows = self.fetch(&sql, None);
        self.close();
        let rows = rows?;
        Ok(rows
            .first()
            .is_some_and(|row| row[0].as_bool() == Some(true)))
    }
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}

fn push(list: &mut Value, value: Value) {
    if let Value::Array(items) = list {
        items.push(value);
    }
}

/// Python `defaultdict(dict)` item access on the per-table dict.
fn getitem_map<'a>(table: &'a mut Map<String, Value>, key: &str) -> &'a mut Value {
    table
        .entry(key.to_string())
        .or_insert_with(|| Value::Object(Map::new()))
}
