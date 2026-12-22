"""Cross-language contract for lossless SQLite conversions. Run after cargo build."""
import json
import sqlite3
import subprocess
import tempfile
from pathlib import Path


from asqueel_migration import UnsupportedMigration
from asqueel_migration.exceptions import SqlMigrationError
from parity import LANGUAGES, PROJECT, run


def model(path, dtype):
    data = json.loads((PROJECT / 'tests/fixtures/customer_invoice.json').read_text())
    customer = data['root']['schemas']['main']['tables']['customer']
    customer['columns']['name']['attributes']['dtype'] = dtype
    # Dropping the parent table with foreign keys enabled would delete invoices.
    fk = next(iter(data['root']['schemas']['main']['tables']['invoice']['relations'].values()))
    fk['attributes']['on_delete'] = 'CASCADE'
    path.write_text(json.dumps(data))


def snapshot(path):
    with sqlite3.connect(path) as db:
        objects = db.execute('SELECT type,name,sql FROM sqlite_schema ORDER BY name').fetchall()
        rows = db.execute('SELECT rowid,id,name,typeof(name) FROM customer ORDER BY rowid').fetchall()
        invoices = db.execute('SELECT * FROM invoice ORDER BY id').fetchall()
        assert not db.execute('PRAGMA foreign_key_check').fetchall()
    return objects, rows, invoices


def snapshot_with_orphans(path):
    """Schema, rows and the orphans that PRAGMA foreign_key_check reports."""
    with sqlite3.connect(path) as db:
        schema = db.execute('SELECT type,name,sql FROM sqlite_schema ORDER BY name').fetchall()
        customers = db.execute('SELECT *, typeof(name), typeof(__ins_user) FROM customer ORDER BY rowid').fetchall()
        invoices = db.execute('SELECT id, customer_id, total FROM invoice ORDER BY rowid').fetchall()
        orphans = db.execute('PRAGMA foreign_key_check').fetchall()
    return schema, customers, invoices, orphans


def check(root, language):
    models = {t: root / f'{t}.json' for t in ('T', 'I', 'R')}
    for dtype, file in models.items():
        model(file, dtype)
    path = root / f'{language}.db'
    run(language,'apply',path,models['T'])
    with sqlite3.connect(path) as db:
        db.execute('PRAGMA foreign_keys=ON')
        db.executemany('INSERT INTO customer(rowid,id,name) VALUES(?,?,?)',
                       [(9,'a','42'), (17,'b',None), (80,'c','-9223372036854775808'), (81,'d','9223372036854775807')])
        db.execute("INSERT INTO invoice(id,customer_id,total) VALUES(2,'a',24.5)")
    before = snapshot(path)
    assert run(language,'apply',path,models['I']) == (True,[])
    after = snapshot(path)
    assert after[1] == [(rid, key, None if value is None else int(value), 'null' if value is None else 'integer')
                        for rid,key,value,_ in before[1]]
    assert before[2] == after[2] and before[2]
    assert [o for o in after[0] if o[1]!='customer'] == [o for o in before[0] if o[1]!='customer']
    for observer in LANGUAGES:
        assert run(observer,'plan',path,models['I']) == (False,[])
    # 2**63-1 cannot be represented by a double. Check the entire DB on failure.
    reject(language, path, models['R'])
    assert run(language,'apply',path,models['T']) == (True,[])
    assert snapshot(path)[1:] == before[1:]
    for bad in ['0042','42.5','12kg','', '9223372036854775808', 'ß', b'42']:
        with sqlite3.connect(path) as db:
            db.execute('UPDATE customer SET name=? WHERE id=?',(bad,'a'))
        reject(language, path, models['I'])


    # Two columns convert in one rebuild. Force a failure after the copy using
    # an existing orphan, and verify all original values and the schema survive.
    both = json.loads(models['I'].read_text())
    both['root']['schemas']['main']['tables']['customer']['columns']['__ins_user']['attributes']['dtype'] = 'R'
    both_file = root / 'both.json'
    both_file.write_text(json.dumps(both))
    with sqlite3.connect(path) as db:
        db.execute("UPDATE customer SET name='42', __ins_user='0.25'")
        db.execute("INSERT INTO invoice(id,customer_id) VALUES (999,'missing')")
    # Python 0.6.1: the rebuild runs inside SqliteAdapter._transaction(rebuild=True).
    # Its exit runs PRAGMA foreign_key_check before COMMIT, finds the orphan,
    # rolls back and raises SqlMigrationError itself, not MigrationExecutionError.
    before = snapshot_with_orphans(path)
    # The orphan is the invoice row with id 999 (foreign_key_check reports its rowid).
    orphan_ids = [int(row[0]) for row in before[2] if str(row[0]) == '999']
    assert [o[0] for o in before[3]] == ['invoice'] and orphan_ids == [999], before[3]
    message = 'Foreign key violation after conversion in main'
    try:
        run(language, 'apply', path, both_file)
    except SqlMigrationError as error:
        assert language == 'python' and type(error) is SqlMigrationError, (language, type(error))
        assert str(error) == message, str(error)
        assert error.__cause__ is None and error.__context__ is None, repr(error.__context__)
    except subprocess.CalledProcessError as error:
        assert language != 'python', language
        if language == 'rust':
            assert json.loads(error.stdout)['error'] == message, error.stdout
        else:
            # asqueel-js applies SQLite migrations with its own src/sqlite.js, not a
            # translation of 0.6.1: it checks the same orphans with another message.
            assert 'Error: Foreign key violations after the migration\n' in error.stderr, error.stderr
    else:
        raise AssertionError('accepted an orphan after rebuilding the parent')
    assert snapshot_with_orphans(path) == before, 'the rebuild was not rolled back'
    with sqlite3.connect(path) as db:
        assert db.execute("SELECT DISTINCT name,typeof(name),__ins_user,typeof(__ins_user) FROM customer").fetchall() == [('42','text','0.25','text')]
        assert db.execute('SELECT count(*) FROM invoice').fetchone() == (2,)
        db.execute('DELETE FROM invoice WHERE id=999')
    assert run(language,'apply',path,both_file) == (True,[])
    with sqlite3.connect(path) as db:
        assert db.execute("SELECT DISTINCT name,typeof(name),__ins_user,typeof(__ins_user) FROM customer").fetchall() == [(42,'integer',0.25,'real')]
        assert db.execute('SELECT count(*) FROM invoice').fetchone() == (1,)
    for observer in LANGUAGES:
        assert run(observer,'plan',path,both_file) == (False,[])

    real = json.loads(both_file.read_text())
    real['root']['schemas']['main']['tables']['customer']['columns']['__ins_user']['attributes']['dtype'] = 'I'
    integral = root / 'integral.json'
    integral.write_text(json.dumps(real))
    reject(language, path, integral)
    with sqlite3.connect(path) as db:
        assert db.execute('SELECT DISTINCT __ins_user FROM customer').fetchall() == [(0.25,)]
        db.execute('UPDATE customer SET __ins_user=3.0')
    assert run(language,'apply',path,integral) == (True,[])
    with sqlite3.connect(path) as db:
        assert db.execute('SELECT DISTINCT __ins_user, typeof(__ins_user) FROM customer').fetchall() == [(3,'integer')]


def reject(language, path, desired):
    before = snapshot(path)
    assert run(language,'plan',path,desired)[1], (language, desired)
    try:
        run(language,'apply',path,desired)
    except (UnsupportedMigration,subprocess.CalledProcessError):
        pass
    else:
        raise AssertionError(f'{language} accepted a lossy conversion')
    assert snapshot(path) == before


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as tmp:
        for lang in LANGUAGES:
            check(Path(tmp),lang)
    print('Python, Rust and JS passed lossless round trips, cross-adoption and rejection with unchanged schema/data.')
