# asqueel-migration-rs

Motore Rust per migrazioni additive SQLite e PostgreSQL da dichiarazioni Asqueel `structure-1.0`. Lavora sul catalogo reale del database e accetta anche una connessione già aperta dal chiamante.

```sh
cargo build
cargo run -- plan clienti.db tests/fixtures/customer_invoice.json
cargo run -- apply clienti.db tests/fixtures/customer_invoice.json
```

Il piano elenca i comandi in `statements` e gli impedimenti in `blocked`. Due liste vuote indicano uno schema allineato per le funzionalità supportate. Con SQLite, pianificare su un percorso assente lo tratta come un database vuoto. Applicare ricalcola il piano dentro una transazione `IMMEDIATE`, abilita le foreign key sulla connessione, controlla il catalogo e verifica i riferimenti prima del commit. In caso di errore esegue il rollback. La creazione iniziale del file precede la transazione.

### PostgreSQL

La CLI accetta un DSN con `dbname` esplicito e usa il database indicato nella connessione. Per esempio, con un server sul socket locale:

```sh
cargo run -- plan --postgres 'host=/tmp user=postgres dbname=clienti' tests/fixtures/customer_invoice_postgres.json
cargo run -- apply --postgres 'host=/tmp user=postgres dbname=clienti' tests/fixtures/customer_invoice_postgres.json
```

Il piano legge il catalogo in una transazione di sola lettura. Se il database manca, riporta anche `CREATE DATABASE`. L'applicazione lo crea tramite il database di manutenzione `postgres` e ricontrolla lo schema prima del commit del DDL. La creazione del database avviene in una fase separata e il database vuoto può restare se il DDL fallisce. La CLI usa il driver senza TLS. La libreria espone `pg::plan` e `pg::apply` su un `postgres::Client` già connesso e accetta il modello tramite `Structure::from_postgres_json`.

Questo primo backend gestisce schemi, tabelle ordinarie, colonne, chiavi primarie, relazioni anche tra schemi, indici B-tree semplici e chiavi `serial4` e `serial` (BIGSERIAL). Può aggiungere colonne su tabelle popolate. I cambi di tipo e di dimensione seguono il migratore Python: [src/command_builder.rs](src/command_builder.rs) traduce `changed_column`, `_handle_dtype_change` e `_apply_type_conversion` con gli stessi nomi. Le coppie di `PG_TYPE_CONVERSIONS` e i cambi della sola dimensione seguono la regola delle perdite descritta sotto, anche con `--force` e `--backup`. Su PostgreSQL la colonna di backup ha il commento `asqueel:conversion-backup`. Un cambio verso un tipo testo procede sempre. Un cambio senza conversione ricrea una colonna vuota e rifiuta una colonna popolata. Cambi di NOT NULL, default, chiave primaria o altri attributi bloccano l'applicazione. Restano fuori da questo primo perimetro, tra l'altro, estensioni, dichiarazioni UNIQUE/CHECK, indici parziali o a espressione e colonne generate.

La verifica PostgreSQL richiede `initdb` e `pg_ctl` sul PATH e un Python con `asqueel-migration[postgresql]`. Dopo `cargo build`, eseguire `python tests/postgres_parity.py`. Il test crea un cluster temporaneo con un socket Unix privato. Usa la fixture PostgreSQL di Asqueel per creare e aggiornare database reali con entrambi i migratori e ricontrollare i piani dopo aver inserito clienti e fatture.

### Primo perimetro SQLite

- Schema `main`, tabelle, chiavi primarie anche composte, foreign key immediate e indici ordinari anche multicolonna. Il confronto degli indici considera colonne e ordinamento.
- Aggiunta di colonne facoltative e di colonne obbligatorie con un default letterale. Con `{"dtype":"T","notnull":true,"sqldefault":"'attivo'"}` SQLite restituisce `attivo` anche per le righe già presenti. Una colonna facoltativa senza default assume `NULL`.
- Le tabelle e colonne estranee alla dichiarazione sono conservate. Le modifiche a default, nullabilità e chiave primaria su colonne esistenti bloccano l'applicazione. La prima versione esclude gli schemi allegati, le colonne generate, gli indici parziali e i vincoli UNIQUE dichiarati. Il piano Rust è locale a questa implementazione.

### Conversione di colonne popolate

Cambiando la dichiarazione di una colonna ordinaria fra testo (`T/A/C`), interi (`I/L`), reale (`R`) e numerico (`N`), il piano controlla i valori effettivi. Per esempio, da testo a intero `'42'` diventa `42`, `NULL` resta `NULL` e `'0042'` blocca l'intero piano perché il ritorno a testo perderebbe gli zeri. Anche un intero non rappresentabile esattamente in un reale viene rifiutato.

SQLite ricostruisce la tabella nella transazione con istruzioni brevi: [src/sqlite_conversion.rs](src/sqlite_conversion.rs) traduce `conversion_plan()` del migratore Python con gli stessi nomi. La ricostruzione conserva il testo `CREATE TABLE` salvato, cambia solo i tipi dichiarati, conserva l'ordine delle colonne e i rowid e confronta ogni riga copiata con l'originale prima del commit. La copia temporanea richiede spazio proporzionale alla tabella e la transazione occupa il lock di scrittura. La conversione riguarda tabelle ordinarie con rowid accessibile e dichiarazione leggibile, con SQLite 3.37+ (`pragma_table_list`). Sono esclusi cambi di tipo della chiave primaria, tabelle con colonne generate e definizioni con commenti SQL. Il servizio segnala una conversione incompatibile nel piano.

### Modalità backup

Attivare il backup sul piano e sull'applicazione della conversione.

| Linguaggio | Opzione |
| --- | --- |
| Rust, CLI | `cargo run -- plan --backup clienti.db modello.json` e `cargo run -- apply --backup clienti.db modello.json` |
| Rust, libreria | `plan_with_mode` e `apply_with_mode` con `ConversionMode::Backup` |
| Python | `plan_migration(..., backup=True)` e `apply_migration(..., expected_plan=..., backup=True)` |
| JavaScript | `planSQLite(db, modello, {backup: true})` e `migrateSQLite(db, modello, {backup: true})` |

Se almeno un valore è incompatibile, SQLite conserva tutti i valori originari della colonna in `nomecolonna_bck`, con il tipo dichiarato originale. Nella colonna convertita, solo i valori incompatibili diventano `NULL`. Ogni colonna della stessa tabella è valutata individualmente. Se tutti i valori sono convertibili, il backup è superfluo e la conversione procede direttamente. Un backup precedente viene conservato anche alle esecuzioni successive. Se serve un nuovo backup con un nome già presente nel database o dichiarato nel modello, oppure il campo deve restare `NOT NULL`, la migrazione si ferma.

### Modalità force

Con `--force` in Rust (`ConversionMode::Force`), `force=True` in Python o `{force: true}` in JavaScript, la conversione procede anche con valori incompatibili. Ogni valore incompatibile diventa `NULL` e non viene creata nessuna colonna `nomecolonna_bck`. Un campo `NOT NULL` ferma la migrazione anche in questa modalità. `--backup` include `--force`.

### Rimozioni

Con `--allow-removals` in Rust (quarto argomento `allow_removals` di `plan_with_mode`, `apply_with_mode` e `pg::migrate_target`) o `allow_removals=True` in Python, il piano rimuove tabelle, colonne, indici e foreign key che il modello non dichiara. Senza l'opzione non rimuove niente. L'ordine segue il migratore Python 0.4.0: prima le foreign key, poi colonne e indici con i comandi della tabella, infine le tabelle. Una tabella rimossa cade dopo le tabelle rimosse che la referenziano. Nessun comando usa `CASCADE`. Le colonne `nomecolonna_bck` con il marcatore di backup restano. SQLite non può rimuovere una foreign key: registra `drop_constraint` in `blocked` e salta anche una tabella rimossa che una tabella mantenuta referenzia. [src/command_builder.rs](src/command_builder.rs) traduce `removed_table`, `plan_table_removals`, `removed_column`, `removed_index` e `removed_relation` con gli stessi nomi.

```sh
python tests/removals.py
```

Lo script confronta Python e Rust su SQLite e su un cluster PostgreSQL temporaneo: comandi, cambi saltati, dati dopo l'applicazione e piano successivo.

### Verifica incrociata

La fixture `customer_invoice.json` proviene da `asqueel/tests/cached_fetch/fixtures/reference_migration_sqlite.json`. Il test apre file temporanei condivisi fra gli eseguibili e usa i migratori Python e JavaScript originali. Richiede un ambiente Python con il checkout modificato di `asqueel-migration` basato su 0.3.5, Node con `node:sqlite` e un checkout di `asqueel-js` con le dipendenze installate. Impostare `ASQUEEL_JS` se il checkout si trova fuori dalla directory sorella.

```sh
cargo test
cargo build
python tests/parity.py
python tests/conversions.py
python tests/backups.py
```

Ogni linguaggio crea lo schema iniziale e ciascuno dei tre può aggiornarlo dopo l'inserimento delle righe. Tutti leggono lo stesso file e devono produrre un piano vuoto sia prima sia dopo l'aggiornamento. Il test controlla dati, default su righe esistenti e nuove, chiavi esterne e seconda applicazione.
