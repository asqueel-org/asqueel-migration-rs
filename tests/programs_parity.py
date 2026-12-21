"""Compare the PostgreSQL features of Python 0.5.0 to 0.6.1 with the Rust port.

Run after `cargo build --example service`, with the Python reference
asqueel-migration 0.6.1 on the import path. PostgreSQL runs in a disposable
cluster: initdb and pg_ctl must be on PATH, pgvector must be installed, and
LC_ALL must name a valid locale.

The steps follow the Python suites tests/test_pg_programs.py,
tests/test_vec.py and tests/test_index_roundtrip.py: functions and their
overloads, table triggers, the backfill SQL, `program_prefix`, protected
removals, extensions before DDL, VEC(n), and index operator classes with
btree, HNSW and IVFFlat. The other dialects must refuse or skip the same
features with the same message.

Each step runs on the same database: Python first, then Rust on a restored
copy. Results and data must be equal. The data includes the functions, the
triggers and the extensions.
"""
import warnings
from pathlib import Path
from tempfile import TemporaryDirectory

import psycopg

from asqueel_migration import JsonStructureProducer

from pipeline_parity import Duckdb, Postgres, Sqlite, cluster
from service_parity import python_run, rust_run, twin

warnings.simplefilter("ignore", DeprecationWarning)


class ProgramPostgres(Postgres):
    """The PostgreSQL backend; the dump adds functions, triggers and extensions."""

    def __init__(self, server, schemas):
        super().__init__(server, schemas[0])
        self.schemas = list(schemas)

    def dump(self):
        base = super().dump()
        if base is None:
            return None
        with psycopg.connect(**self.connection()) as db:
            functions = db.execute("""SELECT n.nspname, p.proname, pg_get_functiondef(p.oid)
                FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace
                WHERE n.nspname = ANY(%s) AND p.prokind = 'f' ORDER BY 1, 2, 3""",
                                   (self.schemas,)).fetchall()
            triggers = db.execute("""SELECT c.relname, t.tgname, t.tgenabled, pg_get_triggerdef(t.oid)
                FROM pg_trigger t JOIN pg_class c ON c.oid = t.tgrelid
                JOIN pg_namespace n ON n.oid = c.relnamespace
                WHERE n.nspname = ANY(%s) AND NOT t.tgisinternal ORDER BY 1, 2""",
                                  (self.schemas,)).fetchall()
            extensions = db.execute("SELECT extname FROM pg_extension ORDER BY 1").fetchall()
        return base, functions, triggers, extensions


def program_model():
    """Python tests/test_pg_programs.py `model`."""
    return JsonStructureProducer({'db': 'demo', 'schemas': [
        {'name': 'app', 'tables': [{'name': 'posts', 'pkey': 'id',
            'columns': [{'name': 'id', 'dtype': 'I'}, {'name': 'value'}],
            'triggers': [{'name': 'set title', 'timing': 'BEFORE', 'events': ['UPDATE', 'INSERT'],
                          'arguments': ["a'b", ''], 'function_name': 'stamp', 'function_schema': 'logic',
                          'on_change_sql': "INSERT INTO app.posts VALUES (1, 'ok') ON CONFLICT DO NOTHING;"}]}]},
        {'name': 'logic', 'functions': [
            {'name': 'stamp', 'return_type': 'trigger',
             'body': "BEGIN NEW.value := TG_ARGV[0] || NEW.value; RETURN NEW; END;"},
            {'name': 'same', 'arguments': 'integer', 'language': 'sql', 'return_type': 'integer',
             'body': 'SELECT $1', 'volatility': 'immutable'},
            {'name': 'same', 'arguments': 'value text', 'identity_arguments': 'text', 'language': 'sql',
             'return_type': 'text', 'body': 'SELECT value'}]}
    ]}).get_json_struct()


def parts(structure):
    schemas = structure['root']['schemas']
    return schemas['logic']['functions'], schemas['app']['tables']['posts']['triggers']


def vec_model(size=None, indexes=None):
    """Python tests/test_vec.py `model`."""
    columns = [{'name': 'embedding', 'dtype': 'VEC', 'size': size},
               {'name': 'other', 'dtype': 'VEC'}]
    return JsonStructureProducer({
        'db': 'example', 'extensions': ['vector'],
        'schemas': [{'name': 'app', 'tables': [{'name': 'items', 'columns': columns, 'indexes': indexes or []}]}]
    }).get_json_struct()


def opclass_model(opclasses, schema='alfa'):
    """Python tests/test_index_roundtrip.py `opclass_model`."""
    return JsonStructureProducer({'db': 'example', 'schemas': [
        {'name': schema, 'tables': [{'name': 'invoice', 'columns': [
            {'name': 'id', 'dtype': 'I'}, {'name': 'title', 'dtype': 'T'},
            {'name': 'search', 'dtype': 'TSV'}],
            'indexes': [
                {'name': 'by_title', 'columns': {'title': None, 'id': 'DESC'},
                 'method': 'btree', 'opclasses': opclasses},
                {'columns': ['id']}, {'columns': ['search'], 'method': 'gin'},
            ]}]}
    ]}).get_json_struct()


def unique_opclass_model(opclasses):
    return JsonStructureProducer({'db': 'example', 'schemas': [
        {'name': 'alfa', 'tables': [{'name': 'invoice', 'columns': [
            {'name': 'title', 'dtype': 'T'}], 'indexes': [
            {'name': 'by_title', 'columns': ['title'], 'unique': True, 'opclasses': opclasses}]}]}
    ]}).get_json_struct()


def reviewed(backend, label, structure, **flags):
    """Plan in Rust, then migrate in both engines with that reviewed plan."""
    plan = rust_run(backend, "migration_plan", structure, flags)
    assert "error" not in plan, (label, plan)
    return twin(backend, label, "migrate", structure, expected_plan=plan, **flags)


def lifecycle(backend):
    backend.reset()
    schema = program_model()
    funcs, triggers = parts(schema)
    twin(backend, "programs on a missing database", "migration_plan", schema)
    reviewed(backend, "programs created", schema)
    twin(backend, "programs aligned", "migration_plan", schema)
    funcs['same(text)']['attributes'].update(volatility='STABLE', security='DEFINER')
    reviewed(backend, "function volatility and security", schema)
    funcs['stamp()']['attributes']['body'] = 'BEGIN RETURN NEW; END;'
    reviewed(backend, "function body, backfill runs", schema)
    triggers['set title']['attributes'].update(events=['INSERT'], condition='new.id > 0', enabled='D')
    reviewed(backend, "trigger condition and disabled", schema)
    triggers.clear()
    funcs.pop('stamp()')
    twin(backend, "removals without allow_removals", "migration_plan", schema)
    reviewed(backend, "removals with allow_removals", schema, allow_removals=True)


def atomic_hook(backend):
    backend.reset()
    schema = program_model()
    funcs, triggers = parts(schema)
    trigger = triggers.pop('set title')
    twin(backend, "table without trigger", "migrate", schema)
    triggers['set title'] = trigger
    trigger['on_change_sql'] = 'SELECT 1 / 0'
    twin(backend, "failing backfill rolls back", "migrate", schema)
    twin(backend, "trigger still planned", "migration_plan", schema)
    trigger.pop('on_change_sql')
    twin(backend, "trigger without backfill", "migrate", schema)
    del schema['root']['schemas']['logic']['functions']
    del schema['root']['schemas']['app']['tables']['posts']['triggers']
    twin(backend, "undeclared programs are unmanaged", "migration_plan", schema, allow_removals=True)


def scope(backend):
    backend.reset()
    schema = program_model()
    funcs, triggers = parts(schema)
    triggers['set title']['attributes'].update(events=['TRUNCATE'], for_each='STATEMENT', timing='AFTER')
    funcs['stamp()']['attributes']['body'] = 'BEGIN RETURN NULL; END;'
    twin(backend, "statement trigger", "migrate", schema)
    schema['root']['program_prefix'] = 'stamp'
    funcs.clear()
    triggers.clear()
    twin(backend, "program_prefix scope plan", "migration_plan", schema, allow_removals=True)
    twin(backend, "program_prefix keeps the dependent trigger", "migrate", schema, allow_removals=True)
    twin(backend, "program_prefix warning", "migration_plan", schema)


def return_type(backend):
    backend.reset()
    schema = program_model()
    twin(backend, "return type base", "migrate", schema)
    funcs, _ = parts(schema)
    funcs['same(integer)']['attributes'].update(return_type='bigint', body='SELECT $1::bigint')
    twin(backend, "return type change protected", "migration_plan", schema)
    reviewed(backend, "return type change with removals", schema, allow_removals=True)


def unmodeled(backend):
    backend.reset()
    schema = program_model()
    twin(backend, "unmodeled base", "migrate", schema)
    backend.execute("""
        CREATE FUNCTION logic.protected() RETURNS integer LANGUAGE sql
            SET search_path TO pg_catalog AS 'SELECT 1';
        CREATE FUNCTION logic."other(name)"() RETURNS integer LANGUAGE sql AS 'SELECT 2';
    """)
    twin(backend, "unmodeled settings and quoted name", "migrate", schema, allow_removals=True)


def vectors(backend):
    backend.reset()
    twin(backend, "extension before the vector table", "migration_plan", vec_model('1024'))
    reviewed(backend, "VEC(1024) created", vec_model('1024'))
    reviewed(backend, "VEC(1024) -> VEC(3) on an empty table", vec_model('3'))
    backend.execute("INSERT INTO app.items (embedding) VALUES ('[1,2,3]'), (NULL)")
    reviewed(backend, "VEC(3) -> VEC", vec_model(None))
    reviewed(backend, "VEC -> VEC(3), dimensions match", vec_model('3'))
    for size in ('2', '4'):
        twin(backend, f"VEC(3) -> VEC({size}) is exact", "migration_plan", vec_model(size), analyze=True)
        twin(backend, f"VEC(3) -> VEC({size}) migrate", "migrate", vec_model(size))
    backend.reset()
    twin(backend, "VEC unconstrained", "migrate", vec_model(None))
    backend.execute("INSERT INTO app.items (embedding) VALUES ('[1,2,3]'), ('[1,2]')")
    for mode in ({}, {'force': True}, {'backup': True}):
        name = next(iter(mode)) if mode else "strict"
        twin(backend, f"mixed dimensions, {name}", "migration_plan", vec_model('3'), **mode)
        twin(backend, f"mixed dimensions analysis, {name}", "migration_plan", vec_model('3'),
             analyze=True, **mode)
        plan = rust_run(backend, "migration_plan", vec_model('3'), mode)
        twin(backend, f"mixed dimensions refused, {name}", "migrate", vec_model('3'),
             expected_plan=plan["plan_id"], **mode)


def vector_indexes(backend):
    for method, options in (('hnsw', {'m': 16, 'ef_construction': 64}), ('ivfflat', {'lists': 4})):
        backend.reset()
        previous = None
        for opclass in ('vector_cosine_ops', 'vector_l2_ops'):
            desired = vec_model('3', [{
                'columns': ['embedding'], 'method': method, 'with_options': options,
                'opclasses': {'embedding': opclass}, 'name': 'by_embedding',
            }])
            twin(backend, f"{method} {opclass} plan", "migration_plan", desired)
            if previous:
                twin(backend, f"{method} {opclass} old plan is stale", "migrate", desired,
                     expected_plan=previous)
            reviewed(backend, f"{method} {opclass}", desired)
            previous = twin(backend, f"{method} {opclass} aligned", "migration_plan", desired)["plan_id"]
        twin(backend, f"{method} without opclasses", "migration_plan", vec_model('3', [{
            'columns': ['embedding'], 'method': method, 'with_options': options, 'name': 'by_embedding',
        }]))


def btree_opclasses(backend):
    backend.reset()
    twin(backend, "btree opclass created", "migrate", opclass_model({'title': 'pg_catalog.text_pattern_ops'}))
    twin(backend, "qualified spelling aligned", "migration_plan",
         opclass_model({'title': 'pg_catalog.text_pattern_ops'}))
    twin(backend, "visible spelling and explicit default", "migration_plan",
         opclass_model({'title': 'text_pattern_ops', 'id': 'int4_ops'}))
    twin(backend, "other schema rebuilds", "migration_plan", opclass_model({'title': 'other.text_pattern_ops'}))
    twin(backend, "opclass removed", "migrate", opclass_model({}))
    twin(backend, "opclass removed aligned", "migration_plan", opclass_model({}))
    backend.reset()
    for opclasses in ({}, {'title': 'text_pattern_ops'}, {}):
        twin(backend, f"unique index {opclasses or 'default'}", "migrate", unique_opclass_model(opclasses))
        twin(backend, f"unique index {opclasses or 'default'} aligned", "migration_plan",
             unique_opclass_model(opclasses))


def rejected(backend, label, structure):
    """A validation error. The text of a formal JSON Schema error comes from the
    validator library, so only its path is compared; every other line is equal."""
    python = python_run(backend, "migration_plan", structure, {})
    rust = rust_run(backend, "migration_plan", structure, {})
    assert "error" in python and "error" in rust, (label, python, rust)

    def lines(error):
        return [line.split(": ")[1] if line.startswith("schema: ") else line
                for line in error.splitlines()]

    assert lines(python["error"]) == lines(rust["error"]), (label, python["error"], rust["error"])
    print(f"  {backend.name:8} {label:46} {'rejected':14} {rust['error'].splitlines()[-1][:80]}")


def invalid(backend):
    bad_values = [{'search': 'text_ops'}, {'title': 'x.y.z'}, {'title': 'x; DROP TABLE t'},
                  {'title': 'x.'}, {'title': '"name"'}, {'title': ''}, {'title': None},
                  {'title': 'x' * 64}, [], 'text_ops']
    for bad in bad_values:
        raw = opclass_model({})
        indexes = raw['root']['schemas']['alfa']['tables']['invoice']['indexes']
        next(iter(indexes.values()))['attributes']['opclasses'] = bad
        rejected(backend, f"invalid opclasses {str(bad)[:20]}", raw)
    schema = program_model()
    funcs, triggers = parts(schema)
    funcs['same(integer)']['attributes']['security'] = 'BAD'
    triggers['set title']['attributes']['events'] = ['TRUNCATE']
    rejected(backend, "invalid security and events", schema)
    schema = program_model()
    schema['root']['program_prefix'] = 'zz'
    rejected(backend, "programs outside program_prefix", schema)
    schema = program_model()
    schema['root']['program_prefix'] = ' '
    rejected(backend, "blank program_prefix", schema)
    for size in (0, 16001, '3.5', True, [3]):
        raw = vec_model('3')
        raw['root']['schemas']['app']['tables']['items']['columns']['embedding']['attributes']['size'] = size
        rejected(backend, f"invalid VEC size {size!r}", raw)


def unsupported(backend):
    """The dialects without the features skip programs and refuse VEC and opclasses."""
    backend.reset()
    backend.schemas = ['app', 'logic']
    twin(backend, "programs skipped", "migration_plan", program_model())
    backend.schemas = ['app']
    twin(backend, "VEC refused", "migration_plan", vec_model('3'))
    backend.schemas = ['alfa']
    twin(backend, "opclasses refused", "migration_plan", opclass_model({'title': 'text_pattern_ops'}))


def main():
    with TemporaryDirectory(prefix="asqpp-", dir="/tmp") as tmp:
        root = Path(tmp)
        with cluster(root) as server:
            programs = ProgramPostgres(server, ['app', 'logic'])
            for steps in (lifecycle, atomic_hook, scope, return_type, unmodeled):
                steps(programs)
            vector = ProgramPostgres(server, ['app'])
            vectors(vector)
            vector_indexes(vector)
            alfa = ProgramPostgres(server, ['alfa'])
            btree_opclasses(alfa)
            invalid(ProgramPostgres(server, ['app', 'logic', 'alfa']))
        unsupported(Sqlite(root))
        unsupported(Duckdb(root))
    print("Python and Rust agree on the PostgreSQL features of 0.5.0 to 0.6.1.")


if __name__ == "__main__":
    main()
