# asqueel-migration-engine (Node.js and Bun)

The Node.js binding of the Rust engine of asqueel-migration. It is a native addon built with napi-rs. It loads in Node.js 18 and later and in Bun.

Do not call this package directly. asqueel-js selects it:

```js
import {databaseFor} from '@asqueel/asqueel-js/migration';

const db = await databaseFor('sqlite', {dbname: 'app.db'}, {engine: 'rust'});
await db.migrate(structure);
```

## Install

```bash
npm install @asqueel/asqueel-js asqueel-migration-engine
```

asqueel-js declares the engine as an optional peer dependency and imports it only when `engine: 'rust'` is given. It checks the version 0.5.x and the contract `asqueel-migration/1`. A missing or incompatible engine gives a `SqlMigrationError` with the install command. The browser build never imports the engine; the browser keeps the SQLite migrator of asqueel-js.

## API

- `runJob(job)`: runs one job on connections that the engine opens, on a worker thread. It returns a promise of the response, as JSON text.
- `MigrationRun`: runs one job on a connection of the caller. `next(null)` returns the first step; `next(reply)` sends the reply of the caller and returns the next step. The last step is `{"step": "result", "response": ...}`. The steps and replies follow the contract `asqueel-migration-session/1`.
- `VERSION`, `CONTRACT`, `SESSION_CONTRACT`.

asqueel-js answers the steps with `nodeSqliteSession` (node:sqlite), `bunSqliteSession` (bun:sqlite) or `pgSession` (pg). If the connection is in a transaction, the engine works in the savepoint `asqueel_migration` and does not commit.

## Build from source

```bash
npm install
npm run build
```

## Example

`example/migrate-sqlite.mjs` migrates a SQLite file, then a second file on a connection of the caller. It runs in Node.js and in Bun.
