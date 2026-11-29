"""Exercise each producer's backup and its adoption by all three SQLite engines."""
import json
from pathlib import Path
import sqlite3
import subprocess
import tempfile

from asqueel_migration import UnsupportedMigration
from conversions import model
from parity import LANGUAGES, run


def write_version(path, template, **types):
    db = json.loads(template.read_text())
    cols = db['root']['schemas']['main']['tables']['customer']['columns']
    for name, dtype in types.items():
        cols[name]['attributes']['dtype'] = dtype
    path.write_text(json.dumps(db))


def assert_rejected(language, path, desired):
    assert run(language, 'plan', path, desired, backup=True)[1]
    try:
        run(language, 'apply', path, desired, backup=True)
    except (UnsupportedMigration, subprocess.CalledProcessError):
        return
    raise AssertionError(f'{language} accepted a conflicting backup')


def check(root, language):
    start, changed = root/'original.json', root/'converted.json'
    model(start, 'T')
    write_version(changed, start, name='I', __ins_user='I', __mod_user='I')
    dbfile = root/f'{language}.db'
    run(language, 'apply', dbfile, start)
    with sqlite3.connect(dbfile) as db:
        db.executemany('INSERT INTO customer(rowid,id,name,__ins_user,__mod_user) VALUES(?,?,?,?,?)', [
            (9,'a','42','0007','4'), (12,'b','0042','5',None),
            (22,'c',b'12',None,'3'), (40,'d',None,'-1','0')])
        db.execute("INSERT INTO invoice(id,customer_id) VALUES (1,'a')")
    # A newly declared ordinary column also owns its name, regardless of case.
    conflict = json.loads(changed.read_text())
    cols = conflict['root']['schemas']['main']['tables']['customer']['columns']
    cols['NAME_BCK'] = {**cols['name'], 'entity_name':'NAME_BCK', 'column_name':'NAME_BCK'}
    reserved = root/'reserved.json'
    reserved.write_text(json.dumps(conflict))
    assert_rejected(language, dbfile, reserved)
    assert run(language, 'plan', dbfile, changed)[1]
    assert run(language, 'plan', dbfile, changed, backup=True) == (True, [])
    assert run(language, 'apply', dbfile, changed, backup=True) == (True, [])
    for observer in LANGUAGES:
        for enabled in (False, True):
            assert run(observer, 'plan', dbfile, changed, backup=enabled) == (False, [])
            assert run(observer, 'apply', dbfile, changed, backup=enabled) == (False, [])
    with sqlite3.connect(dbfile) as db:
        names = [row[1] for row in db.execute('PRAGMA table_xinfo(customer)')]
        assert '__mod_user_bck' not in names
        assert db.execute('SELECT rowid,name,name_bck,__ins_user,__ins_user_bck,__mod_user FROM customer ORDER BY rowid').fetchall() == [
            (9,42,'42',None,'0007',4), (12,None,'0042',5,'5',None),
            (22,None,b'12',None,None,3), (40,None,None,-1,'-1',0)]
        assert db.execute('SELECT customer_id FROM invoice').fetchall() == [('a',)]
        db.execute("INSERT INTO customer(id,name) VALUES ('e',9223372036854775807)")
        assert db.execute("SELECT name_bck FROM customer WHERE id='e'").fetchone() == (None,)

    # A second incompatible conversion must never overwrite the first backup.
    second = root/'again.json'
    write_version(second, changed, name='R')
    assert_rejected(language, dbfile, second)
    with sqlite3.connect(dbfile) as db:
        assert db.execute("SELECT name_bck FROM customer WHERE id='b'").fetchone() == ('0042',)
    # A lossless conversion may coexist with the older backup.
    with sqlite3.connect(dbfile) as db:
        db.execute("UPDATE customer SET name=12 WHERE id='e'")
    assert run(language, 'apply', dbfile, second, backup=True) == (True, [])
    for observer in LANGUAGES:
        assert run(observer, 'plan', dbfile, second) == (False, [])

    # A required destination cannot represent NULL.
    required = json.loads(start.read_text())
    required['root']['schemas']['main']['tables']['customer']['columns']['name']['attributes']['notnull'] = True
    initial, final = root/'required.json', root/'required_change.json'
    initial.write_text(json.dumps(required))
    write_version(final, initial, name='I')
    other = root/f'{language}-required.db'
    run(language, 'apply', other, initial)
    with sqlite3.connect(other) as db:
        db.execute("INSERT INTO customer(id,name) VALUES ('x','abc')")
    assert_rejected(language, other, final)
    with sqlite3.connect(other) as db:
        assert db.execute('SELECT name FROM customer').fetchall() == [('abc',)]
        assert 'name_bck' not in [r[1] for r in db.execute('PRAGMA table_xinfo(customer)')]


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as tmp:
        for engine in LANGUAGES:
            check(Path(tmp), engine)
    print('3 backup producers × 3 readers passed, including strict retries, partial loss, collisions and NOT NULL.')
