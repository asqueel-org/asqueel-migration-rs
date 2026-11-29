"""Cross-language contract for lossless SQLite conversions. Run after cargo build."""
import json
import sqlite3
import subprocess
import tempfile
import os
from pathlib import Path

from importlib.resources import files

from asqueel_migration import MigrationExecutionError, UnsupportedMigration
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
    try:
        run(language, 'apply', path, both_file)
    except (MigrationExecutionError, subprocess.CalledProcessError):
        pass
    else:
        raise AssertionError('accepted an orphan after rebuilding the parent')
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
    query = (PROJECT / 'src/sqlite_conversion.sql').read_text()
    assert files('asqueel_migration').joinpath('schemas/sqlite_conversion.sql').read_text() == query
    js = Path(os.environ.get("ASQUEEL_JS", PROJECT.parent / "asqueel-js"))
    assert query in (js / "src/sqlite-conversion.js").read_text()
    with tempfile.TemporaryDirectory() as tmp:
        for lang in LANGUAGES:
            check(Path(tmp),lang)
    print('Python, Rust and JS passed lossless round trips, cross-adoption and rejection with unchanged schema/data.')
