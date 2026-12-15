# 0001: The server stores data in a database (M9)

**Status:** accepted and done (5 Dec 2026). This is a decision record: it
explains why and how the change was made, and is kept as it was. Where later
work changed details (e.g. `pronto-vault` was merged into the server, the
store was renamed from `Index` to `Store`), the living docs are current.

All five phases done. How to run it: [DEPLOY.md](../DEPLOY.md).
Reviewed against current documentation and practice in December 2026 (see
[Research notes](#research-notes)).

## Why

Until now the server kept a Markdown vault as the source of truth, with
`index.db` as a cache of it. That made the server responsible for file
names, folders, atomic writes, `.trash`, re-reading files before every write
and reconciling on start, and it needed a persistent disk for the files.

From M9 on, **files live on the devices; the server is a database that keeps
every device in sync.**

```text
 Android phone ─┐                          ┌─ Android tablet
 (Markdown files)│  push/pull (M7 protocol) │ (Markdown files)
                 ├──────►  Pronto server  ◄─┤
 Mac app ───────┘     rules + merging       └─ Web app
 (Markdown vault)     Postgres (rows)          (browser storage)
```

## What we agreed

- **Devices keep the files.** Each app keeps its own local copy, as Markdown
  files in the [vault format](../VAULT_FORMAT.md) (Mac, Android) or local
  storage (web). Apps work fully offline, also with no server configured.
- **The server keeps rows, not files.** Projects, tasks, events and notes are
  rows in Postgres. The server still understands them and still runs every
  rule: list filters and time zones, search, per-field merging, conflict
  copies, permissions.
- **Data travels as data.** Devices exchange the same mutations and items as
  in M7; each device writes its own files from them. The server doesn't
  know about file names or folders.
- **Ids and timestamps are made on the device.** Every item gets a UUID (v7)
  when it's created, and every edit gets a timestamp (HLC), even before a
  server is connected. Connecting the first time uploads everything into the
  user's personal space. Items created separately on two devices stay
  separate (two projects called "Work" are two projects).
- **Deletes remove the row.** The server keeps only a small marker (id,
  space, sequence number, no content), so devices that were offline learn
  about the delete and never upload the item again. Markers are cleared after
  a retention period; a device away longer does one full sync. Restoring
  deleted things is each app's job (e.g. the Mac app keeps its own
  `.trash`).
- **Encrypted at rest, readable by the server.** The database disk and the
  backups are encrypted. The server reads content while running, because
  filtering, search, merging and permissions need it. This isn't end-to-end
  encryption; that would need a server that can't read the data, moving all
  rules into the apps.
- **Postgres** is the only database: it also works with managed databases
  (e.g. Aiven's free plan) and with app hosts that have no disk (e.g. Koyeb's
  free instance). Self-hosters get a Postgres container in `compose.yaml`.
- **User settings live on the server** and sync like items: theme and time
  zone to start with. Settings are per person, also in shared spaces.
- **No lock-in.** `pronto export` writes a full Markdown vault from the
  database; `pronto import` loads one.

## Technical decisions

These come from the research notes below.

| Topic | Decision |
| --- | --- |
| Postgres version | Supported: **17 and newer**. `compose.yaml` and CI use **18**, the current stable line that managed providers offer. PostgreSQL 19 (released 19 Nov 2026) is tested in CI too, and becomes the default once providers offer it. Nothing in the schema needs 18+: ids come from the apps or from Rust (`Uuid::now_v7()`), not from Postgres' `uuidv7()`. |
| Driver | **sqlx 0.9** (released May 2026; needs Rust 1.94, which we use). Upgrade from 0.8 as part of Phase 1, since every query is touched anyway. |
| Column types | `uuid` for ids. `timestamptz` for instants (`updated_at`, account timestamps). `created` stays text like the other item dates (it can be a date). Item dates (`due`, `scheduled`, `start`, `end`) stay **text**, because a date or a floating time (`2026-12-05T09:00`) is not an instant. `text[]` for tags, `jsonb` for `extra`. Typed columns plus `CHECK`s per kind, as in today's index. |
| Change log ordering | Postgres sequence numbers can **commit out of order**: a transaction that took seq 10 can commit after one that took seq 11, and a device that already pulled 11 would never see 10. Every write transaction first takes **one transaction-level advisory lock** (`pg_advisory_xact_lock`), then takes its sequence number, and holds the lock until it commits. Writes are serialized, so sequence order is commit order. This is correct with several server instances too. The "xid8 + snapshot xmin" alternative was rejected: it stalls behind long transactions, and recent reports show it can still skip changes. One writer at a time is plenty for personal and family servers. |
| Tests | **`#[sqlx::test]`**: each test gets its own fresh database on the Postgres in `DATABASE_URL`, with migrations applied, and it is dropped after a successful run. `TestServer` takes the pool it's given. Locally the Postgres runs in OrbStack; CI uses a Postgres service container. |
| Migrations | `sqlx::migrate!`, applied on start. sqlx takes an advisory lock while migrating, so two instances starting together don't race. Every change is a new migration; `0001` is the baseline. |
| Search | Full-text search on a **stored generated `tsvector` column** with an explicit text search configuration `pronto`: a copy of `simple` (no stemming, fine for mixed languages) with the `unaccent` dictionary in front, as shown in the PostgreSQL `unaccent` docs. This replaced the planned immutable wrapper function: `to_tsvector('pronto', …)` is already immutable, and `ts_headline('pronto', …)` then marks the original accented words in snippets. A GIN index on it, title weighted above tags above body (A/B/C), results ranked with `ts_rank` and snippets from `ts_headline`. As today, the last word matches as a prefix (`word:*`) so results appear while typing. **`pg_trgm`** on titles is added only if typo-tolerant title search is needed later. |
| Deleted items | Markers keep the item id, space, kind and sequence number. The server stores the **oldest sequence it still has history for**. A cursor older than that gets `reset: true` (a full sync), the same way an epoch change does today. That's the usual practice: pick a maximum offline age, and devices away longer resync fully. |
| Encryption at rest | Community Postgres has **no built-in transparent encryption** (TDE). It comes from the layer below: managed databases (Aiven etc.) encrypt their storage by default; on a VPS, an encrypted disk (LUKS) or the provider's encrypted volumes. Backups are encrypted (e.g. `age`) before they leave the machine. No column-level encryption (pgcrypto): the server needs the key anyway, and encrypted bodies couldn't be searched. Third-party TDE (Percona `pg_tde`) is possible for self-hosters but not required. |
| Connections | `PRONTO_DATABASE_URL` with TLS (`sslmode=verify-full`) for managed databases, which also require SCRAM logins (MD5 passwords are deprecated). A small pool, configurable with `PRONTO_DATABASE_MAX_CONNECTIONS` (default 5), because free plans allow few connections. |
| Live updates | `/sync/events` keeps its in-process notifications. If several server instances ever run, they switch to Postgres `LISTEN`/`NOTIFY`. Not part of M9. |

## What changes for apps

- `path` disappears from the API. Apps decide their own file layout.
- `GET`/`PATCH /me/settings`, and settings in sync pulls.
- Lists use the user's `timezone` setting when `tz` is not sent.
- A pull can answer `reset: true` because the device was away longer than
  the marker retention. Apps already handle `reset` (full resync).
- Everything else (resources, filters, ETags, the sync protocol, conflict
  rules) stays as it is.

Each of these gets an entry under *Changes* in [CLIENT_GUIDE.md](../CLIENT_GUIDE.md).

## What sharing (M11) gets from this

- Moving a project into a shared space changes the space on its rows,
  instead of moving folders on disk.
- Permissions are a membership check on rows.
- Losing access already works: the sync cursor holds a fingerprint of the
  spaces a user can see, so the next pull resets and the app removes that
  space's local files.
- Still to decide in M11: who may invite and remove people, and whether
  members can delete or only edit.

## Phases

Each phase leaves the server working, with CI green
(fmt, clippy, all tests).

### Phase 1: Postgres store ✅

Done 5 Dec 2026. 122 tests pass on Postgres 18 and 19; the Docker image was
built and smoke-tested with `compose.yaml`. Notes:

- `items.tags` is `text[]`, with a lowercased `tag_keys` array (GIN index)
  for case-insensitive tag filters, and `tags_text` for search.
- Search snippets may leave out punctuation at the edges of the excerpt
  (a `ts_headline` difference from SQLite's `snippet`).
- Account creation takes its own advisory lock, so two simultaneous first
  signups can't both become admin (SQLite serialized this on its own).
- The ordering test (`pulls_never_skip_changes_from_concurrent_writers`)
  runs two server instances on one database. With the lock removed it
  failed about 1 run in 6; with it, 10 of 10 passed.
- "Oldest retained sequence" in `meta` moved to Phase 2, where markers are
  cleared.

The largest phase. The database replaces `pronto.db` and `index.db` as the
place the server reads and writes. For this phase the server still writes
files too, so the existing tests keep passing during the move.

- **Setup:**
  - sqlx 0.9 with the `postgres` feature
  - `PRONTO_DATABASE_URL`, `PRONTO_DATABASE_MAX_CONNECTIONS`
  - migrations in `migrations/` (`0001_init.sql`), with `unaccent`
    created in it
- **Accounts:** users, devices, spaces and members move over as they are,
  with `uuid` and `timestamptz` columns.
- **Items:** the typed `items` table as decided above, with its `CHECK`s and
  partial indexes.
- **Search:** the generated `tsvector`, the `pronto` search configuration
  and the GIN index; `search` rewritten with `ts_rank` and `ts_headline`.
- **Sync tables:** `changes`, `field_clocks`, `sync_clients` and `meta`
  (epoch). Every write runs in one transaction
  that starts with the advisory lock.
- **Tests:** `#[sqlx::test]` for every integration test; `TestServer` built
  from the pool. CI gets a Postgres 18 service (and 19 in a second job).
- **Dev setup:** a `compose.dev.yaml` (or a line in the README) that starts
  Postgres for local tests.

**Done when:** every existing test passes on Postgres, SQLite is gone from
the code and dependencies, and a test proves pulls never skip a change when
writes run concurrently.

### Phase 2: the server stops writing files ✅

Done 5 Dec 2026. 119 tests pass (file-only tests removed, new ones for
cascading deletes, cleared markers, extra properties and titles); the Docker
image runs with no data folder. Notes:

- Items point to their space by id (`space_id`, a foreign key); spaces no
  longer have a folder. The server needs no data directory, and the
  Docker image has no volume.
- Saving an item, logging the change and stamping field clocks happen in one
  transaction (`Index::save`). Before, they were separate steps.
- Deleting a project deletes everything under it (nested projects, their
  items, subtasks) in one transaction, found with a recursive query.
- Cycle checks for nested projects and subtasks are recursive queries too
  (with `CYCLE` protection against loops).
- Clearing markers keeps `max_seq` from going backwards (a bug the new test
  caught: a recent cursor briefly looked "from the future").
- The daily clearing task holds only a weak reference to the app, so it
  stops when the app does (tests were slowed by 30 s before this).
- Titles are stored as written (tidied whitespace, ≤ 500 characters), with no
  file-name rules; duplicates are fine.
- The showcase no longer shows paths or "moved to trash".

- Remove the vault from the server: `content::blocking`, atomic file writes,
  `.trash`, title-to-file-name mapping, project folders, moving folders,
  reconcile on start, duplicate-id fixing, the file-based ETag.
- **ETags** come from the row (a version number bumped on every write).
- **Deletes** remove the row (and a project's contents, a task's subtasks)
  and keep markers. `PRONTO_TOMBSTONE_DAYS` (default 180) decides when old
  markers and their history are cleared; a cursor from before that gets
  `reset: true`. The oldest sequence still covered is kept in `meta`. A
  daily background job does the clearing.
- `path` leaves the API and the OpenAPI spec.
- Conflict copies stay: still a note next to the original, linked with
  `extra.conflict_of`.
- `pronto-vault` stays as a library, used only by import and export (and as
  the reference for the apps' file code).

**Done when:** the server runs with no data directory at all, tests check
rows instead of files, and the spec has no `path`.

### Phase 3: import and export ✅

Done 5 Dec 2026. 126 tests pass, including a round trip (vault → import →
export → import → export gives the same files byte for byte). Checked with the
real binary and through `docker compose run`. Notes:

- Import never writes to the vault. Files without an `id`, and copies that
  share one, get a UUIDv5 of their path, so a second import updates the same
  items (this replaced "write the id back into the file").
- All top-level folders go into the user's personal space until M11.
- Properties that don't apply to the kind (e.g. `due` on a note) are kept in
  `extra` with a note in the report, instead of being dropped.
- Skipped, with a reason: unparseable files, events without `start`, ids that
  were deleted (deleted ids stay deleted) or belong to another space.
- A dangling `parent` is dropped with a note.
- Export refuses a folder that isn't empty; files get stable names (sorted by
  title, then id), and tasks always carry `status` so Obsidian queries work.
- There was no existing data to move: the local `data/vault` was empty.

- `pronto import <vault-dir> --user <name>`: reads a vault with
  `pronto-vault::scan` and creates the items in that user's spaces, keeping
  their ids. Running it twice doesn't duplicate anything.
- `pronto export <dir> [--user <name>]`: writes every space as a vault in the
  [vault format](../VAULT_FORMAT.md). Importing an export gives the same data.
- Both are subcommands of the server binary, so they work inside the Docker
  image (`docker compose run pronto export /backup`).

**Done when:** a round-trip test (vault → import → export → same content)
passes, and your current data has moved into the database.

### Phase 4: user settings ✅

Done 5 Dec 2026. 131 tests pass (5 new for settings). Notes:

- `user_settings` has typed `theme`/`timezone` columns and one clock per
  setting. A change takes its number from `change_seq`, so a pull includes
  the settings when that number is after the cursor (and always on a full
  sync); the cursor then moves past it, so they're sent once.
- Pushes carry settings as a separate `settings` field (`{at, fields}`), not
  as a mutation: merging by clock already makes resending harmless, so no
  mutation id is needed. Its result says `applied`, `partial`, `superseded`
  or `rejected`.
- `null` puts a setting back to its default (`theme` → `system`), following
  merge-patch like everything else.
- The event stream says `{"settings": true}` to the user's own devices.
- Lists and filters without `tz` use the setting, else UTC.

- A `user_settings` row per user with typed columns: `theme` (`system`,
  `light` or `dark`; default `system`) and `timezone` (IANA name, validated;
  default unset, meaning UTC on the server and the device's zone in apps).
  Typed columns, not key/value pairs, so the API gets an exact schema like
  every other resource.
- `GET`/`PATCH /me/settings` (merge patch, `deny_unknown_fields`, ETag).
- Settings sync: each setting has a clock, so the same "latest edit wins"
  rule applies, and changes show up in pulls (and on `/sync/events`).
- List and search endpoints use `timezone` when `tz` is missing.

**Done when:** changing the time zone on one device shows up on another after
a sync, and `/tasks?date_to=…` without `tz` uses it.

### Phase 5: deployment and docs ✅

Done 5 Dec 2026. Notes:

- `pronto healthcheck`: the image has no shell or curl, so its
  `HEALTHCHECK` runs the binary. `docker compose up --wait` now waits for
  both containers to be healthy; CI runs exactly that.
- `PRONTO_DATABASE_CA`: managed databases like Aiven sign with their own
  CA. With it, `sslmode=verify-full` works; tested against a local Postgres
  with a private CA (accepted with the CA, refused without).
- `deploy/backup.sh`: `pg_dump`, encrypted with `age`, newest 14 kept.
  Tested: backup, wipe everything, restore; data and logins came back.
- A Caddy add-on for HTTPS on a VPS was started but dropped: not needed for
  Koyeb (which provides HTTPS), and it didn't work at the first try.
  DEPLOY.md describes the VPS option, marked as untested.
- Koyeb + Aiven can't be tested from here; DEPLOY.md says which parts were
  tested.

- `compose.yaml`:
  - Pronto plus Postgres 18 (named volume)
  - health checks for both, with Pronto starting only once Postgres is
    healthy
  - the database password from a secret or `.env`, never in the file
- The Docker image is built and smoke-tested locally (OrbStack) and in CI.
- A short `docs/DEPLOY.md`:
  - a VPS with `docker compose`, an encrypted disk, and Caddy for HTTPS
  - Koyeb's free instance with Aiven's free Postgres
  - backups: a nightly `pg_dump`, encrypted, kept off the machine; restores
    tested; `pronto export` for a readable copy
- Docs:
  - [ARCHITECTURE.md](../ARCHITECTURE.md): storage, sync, roadmap
  - [CONVENTIONS.md](../CONVENTIONS.md): rules and checklists; file-system rules
    go, database rules come in
  - [VAULT_FORMAT.md](../VAULT_FORMAT.md): now the format for devices and
    import/export
  - [CLIENT_GUIDE.md](../CLIENT_GUIDE.md): changes for apps
  - README, CLAUDE.md

**Done when:** `docker compose up` on a clean machine gives a working server,
and the docs describe the database design only.

## Decided

- **Marker retention:** 180 days by default (`PRONTO_TOMBSTONE_DAYS`).
- **Settings:** only `theme` and `timezone` at first. The default task
  length (15 minutes) stays an app default for now.

## Research notes

What was checked, and what it changed in this plan:

- **PostgreSQL 19** was released on 19 Nov 2026 (REPACK, parallel
  autovacuum, `WAIT FOR LSN`). Too new for most managed providers, so 18
  stays the default and 19 is tested in CI.
  ([release](https://postgresql.org/about/news/postgresql-19-released-3449),
  [notes](https://www.postgresql.org/docs/19/release-19.html))
- **PostgreSQL 18** has a built-in `uuidv7()`. Not needed, since ids are made
  by the apps.
  ([docs](https://www.postgresql.org/docs/18/functions-uuid.html))
- **sqlx 0.9.0** (6 May 2026) changes the migration trait and the advisory
  lock guard, and requires Rust 1.94.
  ([announcement](https://github.com/launchbadge/sqlx/discussions/4271),
  [`#[sqlx::test]`](https://docs.rs/sqlx/0.9.0/sqlx/attr.test.html))
- **Sequences commit out of order.** This is a known trap for change logs and
  outboxes. It changed the plan from "a sequence plus a lock" to "the lock is
  taken before the sequence number and held until commit".
  ([Sequin](https://blog.sequinstream.com/postgres-sequences-can-commit-out-of-order/),
  [Event-Driven.io](https://event-driven.io/en/ordering_in_postgres_outbox/),
  [skip report](https://github.com/TheAfricanDreamLab/credsync/issues/74))
- **unaccent** is not immutable, so it can't be called directly in a
  generated column. Putting it in a text search configuration (as the
  unaccent docs show) avoids that. Use a `simple`-based configuration for
  mixed languages, and name it explicitly in the generated column.
  ([unaccent](https://www.postgresql.org/docs/19/unaccent.html),
  [tables and indexes](https://www.postgresql.org/docs/19/textsearch-tables.html))
- **Encryption at rest:** community Postgres has no TDE. Use disk or provider
  encryption plus encrypted backups; pgcrypto only for specific fields.
  ([Crunchy Data](https://crunchydata.com/blog/data-encryption-in-postgres-a-guidebook),
  [PostgreSQL wiki](https://wiki.postgresql.org/wiki/Transparent_Data_Encryption),
  [Percona pg_tde](https://www.percona.com/blog/the-pg_tde-extension-is-now-ready-for-production/))
- **Deleted items in sync:** keep markers for a maximum offline age, and
  devices away longer resync fully. That's the common choice in sync
  engines, since cleaning up markers is the hard part.
  ([Turso](https://turso.tech/blog/building-local-first-apps-the-complete-guide-to-offline-first-database-sync),
  [PowerSync compaction](https://docs.powersync.com/usage/lifecycle-maintenance/compacting-buckets))
