// Migrate a SQLite file with the Rust engine, then on a connection of the caller.
//
// Install:  npm install @asqueel/asqueel-js @asqueel/asqueel-migration-engine
// Run:      node migrate-sqlite.mjs   (or: bun migrate-sqlite.mjs)
import {mkdtempSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {bunSqliteSession, databaseFor, nodeSqliteSession} from '@asqueel/asqueel-js/migration';

const column = (name, dtype) => ({entity: 'column', entity_name: name, schema_name: 'main', table_name: 'items',
    column_name: name, attributes: {dtype}});
const structure = {root: {entity: 'db', entity_name: 'example', extensions: {}, event_triggers: {}, schemas: {main: {
    entity: 'schema', entity_name: 'main', schema_name: 'main', tables: {items: {
        entity: 'table', entity_name: 'items', schema_name: 'main', table_name: 'items',
        attributes: {pkeys: 'id'}, constraints: {}, indexes: {}, relations: {},
        columns: {id: column('id', 'L'), label: column('label', 'T')}}}}}}};

const folder = mkdtempSync(join(tmpdir(), 'asqueel-'));

async function openSqlite(path) {
    if (process.versions.bun) {
        const {Database} = await import('bun:sqlite');
        const database = new Database(path);
        return {database, session: bunSqliteSession(database), exec: sql => database.run(sql)};
    }
    const {DatabaseSync} = await import('node:sqlite');
    const database = new DatabaseSync(path);
    return {database, session: nodeSqliteSession(database), exec: sql => database.exec(sql)};
}

// 1. The engine opens its own connections.
const own = join(folder, 'example.db');
(await openSqlite(own)).database.close();
let db = await databaseFor('sqlite', {dbname: own}, {applicationSchemas: ['main'], engine: 'rust'});
const plan = await db.migrationPlan(structure, {analyze: true});
console.log(plan.sql);
const result = await db.migrate(structure, {expectedPlan: plan.plan_id});
console.log('verified:', result.verified, 'remaining empty:', result.remaining.empty);

// 2. The engine works on the connection of the caller, inside its transaction.
const caller = await openSqlite(join(folder, 'caller.db'));
caller.exec('BEGIN');
db = await databaseFor('sqlite', {dbname: join(folder, 'caller.db')},
    {applicationSchemas: ['main'], engine: 'rust', connection: caller.session});
await db.migrate(structure);
console.log('caller transaction still open:', await caller.session.inTransaction());
caller.exec('COMMIT');
caller.database.close();
