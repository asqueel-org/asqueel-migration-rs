-- Parameters: schema, table, requested conversions, loss counts, desired column names,
-- backup flag. NULL counts request a read-only probe per column; {} selects strict conversion.
-- A column with lost values gets NULL for each lost value; with the backup flag it also gets
-- a <column>_bck copy. The caller substitutes the quoted catalog identifier. Everything else
-- is bound data.
WITH RECURSIVE
inputs(s,t,changes,losses,desired_names,keep) AS (VALUES(?,?,?,?,?,?)),
args AS (SELECT *, printf('"%w"."%w"',s,t) AS dest FROM inputs),
requested AS (
  SELECT value->>'name' AS name, value->>'type' AS newtype,
         value->>'affinity' AS affinity FROM args,json_each(changes)
),
columns_found AS (
  SELECT x.*, r.newtype, r.affinity,
         (SELECT value FROM json_each(losses) WHERE key=x.name) AS lost,
         printf('"%w_bck"',x.name) AS bck, printf('"%w"',x.name) AS q
  FROM args, pragma_table_xinfo(t,s) x LEFT JOIN requested r ON r.name=x.name
),
cols AS (
  SELECT c.*, coalesce(c.lost>0 AND a.keep,0) AS kept FROM columns_found c, args a
),
objects AS (
  SELECT m.name,m.type,m.sql FROM __CATALOG__ m,args WHERE m.tbl_name=t AND m.sql IS NOT NULL
  ORDER BY m.rowid
),
body AS (
  SELECT substr(sql,instr(sql,'(')) AS ddl FROM objects WHERE type='table'
),
-- Split at commas between table elements. Parentheses and quoted SQL text
-- (including commas in identifiers/defaults) must stay in their own clause.
scan(pos,depth,quoted) AS (
  SELECT 1,0,''
  UNION ALL
  SELECT pos+1,
    depth + CASE WHEN quoted<>'' THEN 0 WHEN substr(ddl,pos,1)='(' THEN 1
                 WHEN substr(ddl,pos,1)=')' THEN -1 ELSE 0 END,
    CASE WHEN quoted<>'' THEN CASE WHEN substr(ddl,pos,1)=quoted THEN '' ELSE quoted END
         WHEN substr(ddl,pos,1) IN ('"', char(39), char(96)) THEN substr(ddl,pos,1)
         WHEN substr(ddl,pos,1)='[' THEN ']' ELSE '' END
  FROM scan,body WHERE pos<=length(ddl)
),
bounds AS (
  SELECT pos, lead(pos) OVER (ORDER BY pos) AS stop FROM scan,body
  WHERE pos=1 OR (depth=1 AND quoted='' AND substr(ddl,pos,1) IN (',',')'))
),
clauses AS (
  SELECT pos,trim(substr(ddl,pos+1,stop-pos-1),char(9,10,13,32)) AS clause
  FROM bounds,body WHERE stop IS NOT NULL
),
spellings AS (
  SELECT name,type,newtype,q AS spelling FROM cols WHERE newtype IS NOT NULL
  UNION ALL SELECT name,type,newtype,name FROM cols WHERE newtype IS NOT NULL
  UNION ALL SELECT name,type,newtype,'['||name||']' FROM cols WHERE newtype IS NOT NULL
  UNION ALL SELECT name,type,newtype,char(96)||replace(name,char(96),char(96)||char(96))||char(96)
    FROM cols WHERE newtype IS NOT NULL
),
matches AS (
  SELECT pos,name,type,newtype,spelling,ltrim(substr(clause,length(spelling)+1),char(9,10,13,32)) AS rest
  FROM clauses,spellings WHERE substr(clause,1,length(spelling))=spelling COLLATE NOCASE
    AND instr(char(9,10,13,32),substr(clause,length(spelling)+1,1))>0
),
edits AS (
  SELECT pos,name,spelling||' '||newtype||substr(rest,length(type)+1) ||coalesce((SELECT ', '||bck||' '||cols.type||
    ' DEFAULT (NULL /* asqueel:conversion-backup */)' FROM cols WHERE cols.name=matches.name AND kept),'') AS replacement
  FROM matches WHERE substr(rest,1,length(type))=type COLLATE NOCASE
    AND (length(rest)=length(type) OR instr(char(9,10,13,32),substr(rest,length(type)+1,1))>0)
),
aliases AS (
  SELECT a FROM (SELECT 'rowid' AS a UNION ALL SELECT '_rowid_' UNION ALL SELECT 'oid')
  WHERE NOT EXISTS (SELECT 1 FROM cols WHERE name=a COLLATE NOCASE) LIMIT 1
),
-- Explicitly strip affinity from operands. In particular, SQLite compares an
-- integer with a real numerically without rounding the integer to a double.
values_to_check AS (
  SELECT *, 'o.'||q AS old, 'n.'||q AS stored, 'CAST(o.'||q||' AS '||affinity||')' AS projected
  FROM cols WHERE hidden=0 ORDER BY cid
),
candidates AS (
  SELECT *, stored AS candidate, 'stored' AS phase FROM values_to_check
  UNION ALL SELECT *, projected, 'projected' FROM values_to_check WHERE newtype IS NOT NULL
),
checks AS (
  SELECT *, CASE WHEN newtype IS NULL THEN
    'typeof('||old||')=typeof('||candidate||') AND (+'||old||' COLLATE BINARY) IS (+'||candidate||' COLLATE BINARY)'
  ELSE '('||old||' IS NULL AND '||candidate||' IS NULL) OR ('||old||' IS NOT NULL AND typeof('||candidate||') IN ('||
    CASE affinity WHEN 'TEXT' THEN '''text''' WHEN 'INTEGER' THEN '''integer'''
      WHEN 'REAL' THEN '''real''' ELSE '''integer'',''real''' END||') AND CASE typeof('||old||')'||
    ' WHEN ''text'' THEN (+'||old||' COLLATE BINARY) IS (CAST('||candidate||' AS TEXT) COLLATE BINARY)'||
    ' WHEN ''integer'' THEN CASE WHEN typeof('||candidate||')=''text'' THEN (+'||old||') IS CAST('||candidate||' AS INTEGER) ELSE (+'||old||') IS (+'||candidate||') END'||
    ' WHEN ''real'' THEN CASE WHEN typeof('||candidate||')=''text'' THEN (+'||old||') IS CAST('||candidate||' AS REAL) ELSE (+'||old||') IS (+'||candidate||') END ELSE 0 END)'
  END AS condition FROM candidates
),
-- Test the projection on the source value, then independently verify the actual
-- stored value and backup after INSERT (including SQLite affinity effects).
copy_columns AS (
  SELECT v.*, p.condition AS convertible,
         CASE WHEN v.lost>0 THEN 'CASE WHEN ('||p.condition||') THEN '||v.projected||' ELSE NULL END'
              ELSE coalesce(v.projected,v.old) END AS copied,
         CASE WHEN v.lost>0 THEN
           'CASE WHEN ('||p.condition||') THEN ('||a.condition||') ELSE '||v.stored||' IS NULL END'||
           CASE WHEN v.kept THEN
             ' AND typeof(n.'||v.bck||')=typeof('||v.old||') AND (+n.'||v.bck||' COLLATE BINARY) IS (+'||v.old||' COLLATE BINARY)'
           ELSE '' END
              ELSE a.condition END AS verified
  FROM values_to_check v JOIN checks a ON a.name=v.name AND a.phase='stored'
  LEFT JOIN checks p ON p.name=v.name AND p.phase='projected' ORDER BY v.cid
),
pieces AS (
  SELECT a AS rid,dest,s,t,
    (SELECT group_concat(q||CASE WHEN kept THEN ','||bck ELSE '' END,',') FROM copy_columns) AS names,
    (SELECT group_concat('+'||q||' AS '||q,',') FROM values_to_check) AS raw,
    (SELECT group_concat(copied||CASE WHEN kept THEN ','||old ELSE '' END,',') FROM copy_columns) AS converted,
    (SELECT group_concat('('||verified||')',' AND ') FROM copy_columns) AS exact,
    (SELECT group_concat('('||convertible||')',' AND ') FROM copy_columns WHERE lost IS NULL) AS preflight,
    'CREATE TABLE '||dest||' ('|| (SELECT group_concat(coalesce(replacement,clause),', ') FROM
      (SELECT clause,replacement FROM clauses LEFT JOIN edits USING(pos) ORDER BY pos))
      ||substr(ddl,(SELECT max(pos) FROM bounds)) AS create_sql
  FROM args,body LEFT JOIN aliases ON true
),
issues AS (
  SELECT 'unsupported table definition for lossless conversion' AS reason FROM args,body
  WHERE instr(t,'(') OR instr(ddl,'--') OR instr(replace(ddl,'/* asqueel:conversion-backup */',''),'/*') OR (SELECT rid FROM pieces) IS NULL
    OR EXISTS(SELECT 1 FROM pragma_table_list WHERE schema=s AND name=t AND (wr OR type<>'table'))
    OR EXISTS(SELECT 1 FROM cols WHERE hidden<>0 OR (newtype IS NOT NULL AND pk<>0))
    OR EXISTS(SELECT 1 FROM sqlite_temp_schema WHERE type='trigger' AND tbl_name=t COLLATE NOCASE)
    OR (SELECT count(*) FROM requested)<>(SELECT count(DISTINCT name) FROM edits)
    OR (SELECT count(*) FROM requested)<>(SELECT count(*) FROM edits)
    OR EXISTS(SELECT 1 FROM objects WHERE type<>'table' AND upper(sql) NOT GLOB 'CREATE INDEX *'
      AND upper(sql) NOT GLOB 'CREATE UNIQUE INDEX *' AND upper(sql) NOT GLOB 'CREATE TRIGGER *')
  UNION ALL SELECT name||': NOT NULL prevents replacing incompatible values' FROM cols
    WHERE lost>0 AND "notnull"
  UNION ALL SELECT c.name||': backup column name already in use' FROM cols c,args
    WHERE c.kept AND (EXISTS(SELECT 1 FROM cols WHERE name=(c.name||'_bck') COLLATE NOCASE)
      OR EXISTS(SELECT 1 FROM json_each(desired_names) WHERE value=(c.name||'_bck') COLLATE NOCASE))
),
script(ord,kind,sql) AS (
  SELECT 1,'probe','SELECT EXISTS(SELECT 1 FROM '||dest||' AS o WHERE NOT ('||preflight||'))' FROM pieces WHERE preflight IS NOT NULL
  UNION ALL SELECT 2,'sql','CREATE TEMP TABLE "__asq_verify" (ok INTEGER CONSTRAINT lossless_conversion NOT NULL)'
  UNION ALL SELECT 3,'sql','INSERT INTO temp.__asq_verify SELECT nullif((SELECT foreign_keys FROM pragma_foreign_keys)=0 AND NOT EXISTS(SELECT 1 FROM sqlite_temp_schema WHERE type=''trigger'' AND tbl_name='||quote(t)||' COLLATE NOCASE),0)' FROM args
  UNION ALL SELECT 4,'sql','INSERT INTO temp.__asq_verify SELECT nullif((SELECT group_concat(entry) FROM (SELECT quote(name)||quote(type)||quote(sql) AS entry FROM '||
    printf('"%w".sqlite_schema',s)||' WHERE tbl_name='||quote(t)||' AND sql IS NOT NULL ORDER BY rowid)) IS '||
    quote((SELECT group_concat(quote(name)||quote(type)||quote(sql)) FROM objects))||',0)' FROM args
  UNION ALL SELECT 5,'sql','CREATE TEMP TABLE "__asq_rows" AS SELECT +'||rid||' AS '||rid||','||raw||' FROM '||dest FROM pieces
  UNION ALL SELECT 6,'sql','CREATE TEMP TABLE "__asq_sequence" (seq)'
  UNION ALL SELECT 7,'sql','INSERT INTO temp.__asq_sequence SELECT seq FROM '||printf('"%w".sqlite_sequence',s)||' WHERE name='||quote(t)
    FROM args WHERE EXISTS(SELECT 1 FROM __CATALOG__ WHERE name='sqlite_sequence')
  UNION ALL SELECT 8,'sql','DROP TABLE '||dest FROM args
  UNION ALL SELECT 9,'sql',create_sql FROM pieces
  UNION ALL SELECT 10,'sql','INSERT OR ABORT INTO '||dest||' ('||rid||','||names||') SELECT o.'||rid||','||converted||' FROM temp.__asq_rows AS o' FROM pieces
  UNION ALL SELECT 11,'sql','INSERT INTO temp.__asq_verify SELECT nullif((SELECT count(*) FROM temp.__asq_rows)=(SELECT count(*) FROM '||dest||
    ') AND NOT EXISTS(SELECT 1 FROM temp.__asq_rows AS o LEFT JOIN '||dest||' AS n ON n.'||rid||'=o.'||rid||' WHERE n.'||rid||' IS NULL OR NOT ('||exact||')),0)' FROM pieces
  UNION ALL SELECT 11.5,'sql','INSERT INTO temp.__asq_verify SELECT nullif(count(*)='||lost||',0) FROM temp.__asq_rows AS o JOIN '||
    dest||' AS n ON n.'||rid||'=o.'||rid||' WHERE o.'||q||' IS NOT NULL AND n.'||q||' IS NULL' FROM cols,pieces WHERE lost>0
  UNION ALL SELECT 12,'sql','DELETE FROM '||printf('"%w".sqlite_sequence',s)||' WHERE name='||quote(t)||' AND EXISTS(SELECT 1 FROM temp.__asq_sequence)' FROM args WHERE EXISTS(SELECT 1 FROM __CATALOG__ WHERE name='sqlite_sequence')
  UNION ALL SELECT 13,'sql','INSERT INTO '||printf('"%w".sqlite_sequence',s)||'(name,seq) SELECT '||quote(t)||',seq FROM temp.__asq_sequence' FROM args WHERE EXISTS(SELECT 1 FROM __CATALOG__ WHERE name='sqlite_sequence')
  UNION ALL SELECT 14,'sql',substr(sql,1,k)||printf('"%w".',s)||substr(sql,k+1) FROM args,
    (SELECT sql,CASE WHEN upper(sql) GLOB 'CREATE UNIQUE INDEX *' THEN 20 WHEN type='index' THEN 13 ELSE 15 END AS k FROM objects WHERE type<>'table')
  UNION ALL SELECT 15,'sql','DROP TABLE temp.__asq_sequence'
  UNION ALL SELECT 16,'sql','DROP TABLE temp.__asq_rows'
  UNION ALL SELECT 17,'sql','DROP TABLE temp.__asq_verify'
)
SELECT kind,sql,column_name FROM (
  SELECT 0 AS ord,'blocked' AS kind,reason AS sql,NULL AS column_name FROM issues
  UNION ALL SELECT 1,'count','SELECT count(*) FROM '||dest||' AS o WHERE NOT ('||convertible||')',name
    FROM copy_columns,args WHERE convertible IS NOT NULL AND losses IS NULL
  UNION ALL SELECT ord,kind,sql,NULL FROM script,args WHERE losses IS NOT NULL
) ORDER BY ord
