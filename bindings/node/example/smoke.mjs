// Check an installed @asqueel/asqueel-migration-engine addon without asqueel-js.
//
// The script loads the addon, checks its version and contracts, then runs a
// migration on a new SQLite file and on a caller connection inside a
// transaction. CI runs it in Node.js and Bun on every addon it builds.
//
// Run:  node smoke.mjs   (or: bun smoke.mjs)
import assert from 'node:assert/strict';
import {mkdtempSync} from 'node:fs';
import {createRequire} from 'node:module';
import {tmpdir} from 'node:os';
import {join} from 'node:path';

const require = createRequire(import.meta.url);
const engine = require(process.env.ENGINE_PATH ?? '@asqueel/asqueel-migration-engine');

const column = (name, attributes) => ({entity: 'column', entity_name: name, schema_name: 'main', table_name: 'items',
    column_name: name, attributes});
const structure = {root: {entity: 'db', entity_name: 'example', extensions: {}, event_triggers: {}, schemas: {main: {
    entity: 'schema', entity_name: 'main', schema_name: 'main', tables: {items: {
        entity: 'table', entity_name: 'items', schema_name: 'main', table_name: 'items',
        attributes: {pkeys: 'id'}, constraints: {}, indexes: {}, relations: {},
        columns: {id: column('id', {dtype: 'L', notnull: '_auto_'}), big: column('big', {dtype: 'L'})}}}}}}};
const job = (path, op) => JSON.stringify({backend: 'sqlite', connection: {dbname: path}, application_schemas: ['main'],
    request: {contract: engine.CONTRACT, op, structure, options: {}}});

async function openSqlite(path) {
    if (process.versions.bun) {
        const {Database} = await import('bun:sqlite');
        const database = new Database(path);
        return {
            query: (sql, parameters) => database.prepare(sql).values(...parameters),
            exec: sql => database.run(sql), close: () => database.close(),
        };
    }
    const {DatabaseSync} = await import('node:sqlite');
    const database = new DatabaseSync(path);
    return {
        query: (sql, parameters) => {
            const statement = database.prepare(sql);
            const names = statement.columns().map(item => item.name);
            return statement.all(...parameters).map(row => names.map(name => row[name]));
        },
        exec: sql => database.exec(sql),
        close: () => database.close(),
    };
}

assert.match(engine.VERSION, /^0\.5\./);
assert.equal(engine.CONTRACT, 'asqueel-migration/1');
assert.equal(engine.SESSION_CONTRACT, 'asqueel-migration-session/1');
const folder = mkdtempSync(join(tmpdir(), 'asqueel-smoke-'));
(await openSqlite(join(folder, 'own.db'))).close();
let response = JSON.parse(await engine.runJob(job(join(folder, 'own.db'), 'migrate')));
assert.ok(response.ok && response.result.remaining.empty, JSON.stringify(response));

const caller = await openSqlite(join(folder, 'caller.db'));
caller.exec('BEGIN');
const run = new engine.MigrationRun(job(join(folder, 'caller.db'), 'migrate'));
let step = JSON.parse(run.next(null));
while (step.step !== 'result') {
    let reply;
    if (step.step === 'query') reply = {rows: caller.query(step.sql, step.parameters)};
    else if (step.step === 'batch') {
        caller.exec(step.sql);
        reply = {done: true};
    } else reply = {in_transaction: true};
    step = JSON.parse(run.next(JSON.stringify(reply)));
}
assert.ok(step.response.ok, JSON.stringify(step.response));
caller.exec('COMMIT');
caller.close();
response = JSON.parse(await engine.runJob(JSON.stringify({backend: 'sqlite', connection: {dbname: 'x'},
    request: {contract: 'asqueel-migration/0', op: 'catalog'}})));
assert.equal(response.error.type, 'ContractError');
console.log(`@asqueel/asqueel-migration-engine ${engine.VERSION}: ok (${process.versions.bun ? 'bun' : 'node'})`);
