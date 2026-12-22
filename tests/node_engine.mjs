// Run one migration call through the asqueel-js engine module, in Node.js or Bun.
// Arguments: asqueel-js folder, then one JSON job on stdin:
// {backend, connection, schemas, op, structure, flags, mode}, mode "native" or "session".
// The session mode opens the caller connection: node:sqlite or bun:sqlite, or pg.
// Prints the result, or {error, type, attributes}.
import {readFileSync} from 'node:fs';
import {pathToFileURL} from 'node:url';
import {resolve} from 'node:path';

const source = process.argv[2];
const engine = await import(pathToFileURL(resolve(source, 'src/migration/engine.js')).href);
const job = JSON.parse(readFileSync(0, 'utf8'));
const isBun = typeof Bun !== 'undefined';
let connection = null;
let close = async () => {};
if (job.mode === 'session') {
    if (job.backend === 'sqlite') {
        if (isBun) {
            const {Database} = await import('bun:sqlite');
            const db = new Database(job.connection.dbname);
            connection = engine.bunSqliteSession(db);
            close = async () => db.close();
        } else {
            const {DatabaseSync} = await import('node:sqlite');
            const db = new DatabaseSync(job.connection.dbname);
            connection = engine.nodeSqliteSession(db);
            close = async () => db.close();
        }
    } else {
        const {default: pg} = await import(pathToFileURL(resolve(source, 'node_modules/pg/lib/index.js')).href);
        const {dbname, ...rest} = job.connection;
        const client = new pg.Client({...rest, database: dbname});
        await client.connect();
        connection = engine.pgSession(client);
        close = () => client.end();
    }
}
const importEngine = () => import(pathToFileURL(resolve(source, 'node_modules/@asqueel/asqueel-migration-engine/index.js')).href);
let output;
try {
    const database = await engine.databaseFor(job.backend, job.connection,
        {applicationSchemas: job.schemas, connection, engine: 'rust', importEngine});
    const flags = job.flags;
    const options = {allowRemovals: flags.allow_removals ?? false, force: flags.force ?? false,
        backup: flags.backup ?? false};
    output = job.op === 'migration_plan'
        ? await database.migrationPlan(job.structure, {...options, analyze: flags.analyze ?? false})
        : await database.migrate(job.structure, {...options, expectedPlan: flags.expected_plan ?? null});
} catch (error) {
    const attributes = {};
    for (const [key, name] of [['errors', 'errors'], ['phase', 'phase'], ['rolledBack', 'rolled_back'],
        ['partialStatePossible', 'partial_state_possible']])
        if (error[key] !== undefined) attributes[name] = error[key];
    // engine_parity.driver_fields: what a driver error carries. JavaScript has no
    // Python args tuple; binding_parity.normal drops that key.
    const driverFields = value => value?.driver === undefined ? (value ?? null)
        : {module: value.driver, class: value.name, str: value.message, sqlstate: value.sqlstate ?? null,
            sqlite_errorcode: value.driver === 'sqlite3' ? value.code : null};
    output = {error: error.message, type: error.constructor.name, attributes,
        driver: error.driver !== undefined ? driverFields(error) : null,
        original_error: driverFields(error.originalError)};
} finally {
    await close();
}
process.stdout.write(JSON.stringify(output));
