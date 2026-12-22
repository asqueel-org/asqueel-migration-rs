# @asqueel/asqueel-migration-engine (Node.js and Bun)

The Node.js binding of the Rust engine of asqueel-migration. It is a native addon built with napi-rs. It loads in Node.js 22 and later and in Bun. A 64-bit integer beyond 2^53 stays exact: it goes as a BigInt.

Do not call this package directly. asqueel-js selects it:

```js
import {databaseFor} from '@asqueel/asqueel-js/migration';

const db = await databaseFor('sqlite', {dbname: 'app.db'}, {engine: 'rust'});
await db.migrate(structure);
```

## Install

```bash
npm install @asqueel/asqueel-js @asqueel/asqueel-migration-engine
```

asqueel-js declares the engine as an optional peer dependency and imports it only when `engine: 'rust'` is given. It checks the version 0.5.x and the contract `asqueel-migration/1`. A missing or incompatible engine gives a `SqlMigrationError` with the install command. The browser build never imports the engine; the browser keeps the SQLite migrator of asqueel-js.

## API

- `runJob(job)`: runs one job on connections that the engine opens, on a worker thread. It returns a promise of the response, as JSON text.
- `MigrationRun`: runs one job on a connection of the caller. `next(null)` returns the first step; `next(reply)` sends the reply of the caller and returns the next step. The last step is `{"step": "result", "response": ...}`. The steps and replies follow the contract `asqueel-migration-session/1`.
- `VERSION`, `CONTRACT`, `SESSION_CONTRACT`.

asqueel-js answers the steps with `nodeSqliteSession` (node:sqlite), `bunSqliteSession` (bun:sqlite) or `pgSession` (pg). If the connection is in a transaction, the engine works in the savepoint `asqueel_migration` and does not commit.

## Platforms

| Platform | npm package with the addon |
| --- | --- |
| macOS arm64 | `@asqueel/asqueel-migration-engine-darwin-arm64` |
| Linux x86_64 (glibc 2.35 or later) | `@asqueel/asqueel-migration-engine-linux-x64-gnu` |

The main package selects the addon of the platform. The workflow `.github/workflows/bindings.yml` builds each addon in release mode, packs it with the main package, installs both in a new project and runs `example/smoke.mjs` in Node.js and Bun. Only release builds are distributed.

## Build from source

```bash
npm install
npm run build
```

The linker of Xcode 27.1 (`ld-27037`) writes an addon that macOS refuses to load ("mis-aligned LINKEDIT string pool"). Link with `rust-lld` and the macOS 14.4 SDK instead:

```bash
SDKROOT=/Library/Developer/CommandLineTools/SDKs/MacOSX14.4.sdk \
RUSTFLAGS="-C link-arg=-fuse-ld=$(rustc --print sysroot)/lib/rustlib/aarch64-apple-darwin/bin/gcc-ld/ld64.lld" \
npm run build
```

`node -e "require('./index.js')"` shows at once whether the addon loads.

## Example

`example/migrate-sqlite.mjs` migrates a SQLite file, then a second file on a connection of the caller. It runs in Node.js and in Bun.
