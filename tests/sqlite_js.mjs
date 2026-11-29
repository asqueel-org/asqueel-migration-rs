// Run the public JavaScript migrator against the very same file as Python/Rust.
import {readFileSync} from 'node:fs';
import {pathToFileURL} from 'node:url';
import {resolve} from 'node:path';

const [source, op, file, model, flag] = process.argv.slice(2);
const load = part => import(pathToFileURL(resolve(source, 'src', part)).href);
const {openNodeSQLite} = await load('adapters/node-sqlite.js');
const {planSQLite, migrateSQLite} = await load('sqlite.js');
const db = openNodeSQLite(file);
try {
    const desired = JSON.parse(readFileSync(model, 'utf8'));
    const options = {backup: flag === '--backup'};
    const result = op === 'plan' ? await planSQLite(db, desired, options) : await migrateSQLite(db, desired, options);
    console.log(JSON.stringify({statements: result.statements ?? result.executed, blocked: result.blocked ?? []}));
} finally { await db.close(); }
