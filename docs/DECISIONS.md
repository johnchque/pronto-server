# Decisions and conventions

Why Pronto is built the way it is, and the rules for writing its code. The
first part says what was chosen, over what, and why. The second part is the
rules that follow from those choices, with checklists for common changes.

This file covers the 0.x series. A decision is not rewritten when it
changes: it gets a new entry saying what it replaces. Version 1.0.0 starts a
new file.

How the pieces fit together: [ARCHITECTURE.md](ARCHITECTURE.md). What was
built when: [ROADMAP.md](ROADMAP.md).

## Decisions

### 1. Rust, one small container, Postgres (Dec 2026, M0)

The server is one Rust binary (axum, sqlx) in a `FROM scratch` image (no
shell, no OS packages), plus Postgres. Anyone with Docker can run it, on a
small VPS, a Raspberry Pi or a free hosting plan. A compiled binary with no
runtime keeps memory and CPU use low, which matters on a 0.1 vCPU free
instance.

### 2. The database is the source of truth; files live on the devices (5 Dec 2026, M9)

**Before:** the server kept a Markdown vault as the truth, with a SQLite index
as a cache of it. That made the server handle file names, folders, atomic
writes, a trash folder and reconciling files on start, and it needed a
persistent disk.

**Now:** the server keeps rows in Postgres and still runs every rule
(filters, time zones, search, merging, permissions). Each app keeps its own
copy: Markdown files on the Mac and Android, browser storage on the web. Data
travels between them as items and mutations, never as files.

**Why:** a much simpler server, and it runs on hosts with no disk and on
managed databases (Koyeb + Aiven's free plans). "File over app" still holds,
on the devices: `pronto export` writes a full vault at any time, so there is
no lock-in.

### 3. Offline-first sync with push and pull (Dec 2026, M7)

Every app keeps a full local copy, works offline, and syncs: it pushes
numbered mutations and pulls changes since a cursor. This is the model used
by Replicache and Todoist's Sync API. A Server-Sent Events stream says "pull
now". Ids are UUIDv7, made on the device, so an item created offline needs no
id mapping later. Retried pushes apply once, because the server remembers the
last mutation it applied for each device.

### 4. Conflicts merge per field; text is never lost (Dec 2026, M7)

Every field remembers when it was last written, with a hybrid logical clock
(HLC). Edits to different fields all survive. For the same field, the later
edit wins, whichever device syncs first. Clocks more than 60 s ahead of the
server are pulled back, so a device with a wrong clock can't win forever.

When two devices change the same body, the losing text is saved as a
"conflict" note next to the original. **Rejected for now:** a three-way text
merge. Obsidian Sync's automatic merging is known to duplicate or lose text,
and a careful merge is a project of its own.

### 5. Change numbers are drawn under a lock (5 Dec 2026, M9)

Postgres sequences can commit out of order: a transaction holding number 10
can commit after the one holding 11, and a device that already pulled 11
would never see 10. So every write takes one advisory lock first, then draws
its number, and keeps the lock until it commits. Writes are serialized, and
number order is commit order.

**Rejected:** the "xid8 + snapshot" approach. It stalls behind long
transactions, and it has been reported to still skip changes. One writer at
a time is plenty for personal and family servers.

### 6. Deletes are final on the server and leave markers (5 Dec 2026, M9)

A delete removes the row and keeps a marker (id, space, kind, change number,
no content), so devices that were offline learn about it. Markers are
cleared after 180 days (`PRONTO_TOMBSTONE_DAYS`); a device away longer does
one full sync. This is the usual choice in sync engines. Undo and trash
belong to the apps.

### 7. The server never shapes screens (Dec 2026, M6)

The API serves resources (`/tasks`, `/events`, …) with filters, sorting and
pagination. There is no `/today` or `/project-page`: each app builds its
screens from lists, and offline apps run the same queries on their local
copy. Rules every app must agree on (which day a task falls on in a time
zone, sort order) live on the server as filters.

### 8. A typed API per kind, one table in storage (Dec 2026, M6)

Each kind (project, task, event, note, habit) has its own API type, create
body and update body, so generated clients get exact types. Only search and
sync mix kinds, tagged with `kind`. In storage, all kinds share one `items`
table, with `CHECK` constraints and indexes per kind, because they share most
fields and are queried together (search, project contents, the change log).
The API and the storage are shaped independently.

### 9. Spaces are the unit of sharing (Dec 2026, M11)

Everything belongs to a space: a private personal space, or a shared one
with members as `owner`, `editor` or `contributor`. Contributors can create
and edit but not delete, nor move things out (which would remove them for
everyone else). Sharing a project means moving it into a shared space.
**Rejected:** permissions per project. Spaces cover "share some projects
with my partner" with one simple rule.

### 10. Encrypted at rest, readable by the server (5 Dec 2026, M9)

Encryption comes from the layer below Postgres (an encrypted disk, or the
managed database's storage) plus encrypted backups. The server can read the
data while it runs, because filtering, search, merging and permissions need
it. **Rejected:** end-to-end encryption, which would move every rule into the
apps. Also rejected: column encryption (pgcrypto), since the server would
hold the key anyway and encrypted bodies can't be searched.

### 11. Search runs in Postgres (5 Dec 2026, M9)

Full-text search uses a stored `tsvector` column with a text search
configuration based on `simple` (no stemming, fine for mixed languages) and
`unaccent`. The title counts more than tags, and tags more than the body. The
last word matches as a prefix, so results appear while typing. Typo-tolerant
search (`pg_trgm`) can be added if it's needed.

### 12. Dates follow iCalendar, with JSCalendar's names (14 Dec 2026, M14)

Pronto will connect to Apple Calendar and Google Calendar, so its data has to
map to iCalendar (RFC 5545) without lossy conversions. Times are local,
in an IANA `time_zone`, or *floating* without one (09:00 wherever you are,
which is right for most tasks). Lengths are ISO 8601 durations, and instants
(`…_at`) are UTC. Offsets are never stored. Names follow JSCalendar
(RFC 8984) in snake_case: `recurrence_rule`, `recurrence_id`, `uid`. Events
have a `duration`, not an `end`.

The change broke the API for apps, so all the renames were made at once. The
list is in [plans/m14-standards.md](plans/m14-standards.md#changes-for-apps).

### 13. Our own recurrence engine; completing a task moves it on (Dec 2026, M12)

Recurrence rules follow RFC 5545, with an engine written for Pronto on
`jiff`. The common `rrule` crate is built on chrono, which Pronto dropped
(decision 15). Completing a repeating task moves the same task to its next
date, as in Todoist, and records a *check-in* (done or skipped) for the day.
A repeating event is one series: its occurrences are computed, a skipped one
is listed in `excluded_recurrence_ids` (iCal `EXDATE`), and a changed one is
a separate event that points back to it (iCal `RECURRENCE-ID`).

### 14. Habits are a fifth kind of item (Dec 2026, M13)

A habit needs a record per day, for streaks and "2 of 3 this week".
Making it an item gives sharing, sync, search and conflict handling for
free, and it reuses M12's recurrence engine and check-ins. Streaks and stats
are computed on the server, so every app shows the same numbers. Skipped
days (sick, travelling) don't break a streak.

### 15. `jiff` for dates and time zones (5 Dec 2026, M10)

RustSec declared `chrono` and `chrono-tz` unmaintained (December 2026).
`jiff` was chosen over `time` because it has IANA time zones built in, so one
library does both. The time zone data is compiled into the binary, because
the image has no zone files.

### 16. Accounts: closed signup, a token per device (Dec 2026, M1, M10)

Signup is closed by default: the first account becomes the admin, who
creates the others. Each device gets its own revocable token, and only its
hash is stored. Passwords use Argon2id, which is slow on purpose; at most 2
password checks run at once (`PRONTO_MAX_PASSWORD_HASHES`), so a flood of
logins can't take all of a small instance's CPU.

### 17. Two health checks (5 Dec 2026, M10)

`/healthz` answers while the process runs, and is the restart check.
`/readyz` also checks the database, and is for monitoring. If the database
being down made the platform restart Pronto, a database outage would turn
into a restart loop.

### 18. One instance per database, for now (Dec 2026)

Change numbers are already correct with several instances (decision 5). But
some checks (`If-Match`, cycle checks, the per-field merge) read and then
write under an in-process lock, and live events are in-process too. Running
several instances later means one database transaction per write and events
through Postgres `LISTEN`/`NOTIFY`. That work is in the
[enterprise readiness plan](plans/enterprise-readiness.md).

### 19. AGPL, with sign-off and no CLA (Dec 2026)

Pronto is under AGPL-3.0-or-later: anyone offering a modified Pronto as a
service must share their changes. Contributors sign off their commits under
the Developer Certificate of Origin. A CLA would only help with relicensing,
which isn't planned. The apps are separate programs and may use other
licenses.

## Conventions

### Ground rules

1. **The database is the source of truth.** The server never writes content
   files. The import/export code (`content/transfer.rs`) is the only server
   code that touches them: import only reads, and export only writes into a
   new or empty folder.
2. **Resources with filters, never screens** (decision 7).
3. **Never lose user data by accident.** Text that loses a conflict becomes a
   conflict note. Properties Pronto doesn't interpret are kept in `extra`, as
   they are.
4. **Every write is one transaction:** the row, the change log entry and the
   field clocks are written together, or not at all.
5. **Every schema change is a new numbered migration** (`0002_….sql`, …)
   that upgrades a live database in place. `0001_init.sql` is the published
   baseline. Never edit a migration that has been applied anywhere: sqlx
   refuses to start when one changed. Try a new one on a scratch database
   that has the old schema and some rows, since the tests start from empty
   databases.

### API

- REST under `/api/v1`, one collection per kind. Each kind has its own
  response type, create body and update body (`Task`, `CreateTask`,
  `TaskPatch`). No generic "item" type in the API.
- Names and dates as in decision 12. The suffix says what a value is: `_at`
  is a UTC instant (`created_at`), `_on` is a date (`starts_on`), and no
  suffix means local time (`start`, `due`).
- Response schemas are flat. Shared fields come from the `resource!` macro,
  not `#[serde(flatten)]`, because flattening produces `allOf`, which client
  generators handle poorly.
- Lists return `{items, next_cursor}`, with `limit` 1–500 (default 100).
  Bodies only with `include=body`. In filters, `none` means "without"
  (`project_id=none`). Anything date-related takes `time_zone`.
- Create and update bodies use `#[serde(deny_unknown_fields)]`. Updates
  follow JSON Merge Patch: an absent field is kept, `null` clears it
  (`Nullable<T>`).
- Single items carry an `ETag`. `PATCH` and `DELETE` honour `If-Match`
  (`412 edit_conflict`); `GET` honours `If-None-Match` (`304`).
- Errors are always `{"error": {"code", "message"}}`. `code` is stable
  snake_case that apps branch on. A `404` means "doesn't exist, or isn't
  yours, or is another kind": never `403` for other people's content.
- Every handler has a `#[utoipa::path]` and is registered with `routes!`, so
  the router and the spec can't drift apart. `operationId`s are camelCase
  verb + noun (`listTasks`); protected operations declare
  `security(("token" = []))`. Refresh the spec with
  `UPDATE_OPENAPI=1 cargo test --test openapi`; CI fails if it's stale.
- **Apps are built from [CLIENT_GUIDE.md](CLIENT_GUIDE.md).** A change to how
  the API behaves (endpoints, fields, error codes, sync rules) updates the
  guide in the same change. Breaking changes are listed in that milestone's
  plan.

### Server code

- **Every write goes through `Content`.** Public `Content` methods take
  `Content::write_lock` (so the checks they make still hold when they write)
  and call the `*_inner` methods. Those stamp field clocks and notify
  listeners. `Store::save` and `Store::delete` log the change in the same
  transaction, and `Store::save` also writes a task's check-ins. Never write
  items or check-ins any other way.
- Transactions that log a change start with `Store::begin_write`, which takes
  the change-log lock (decision 5).
- Typed columns, with `CHECK` constraints for what applies to each kind. Item
  dates stay `text` in their written form, since a date or floating time
  isn't an instant. `patch::apply` rejects fields that don't apply to a kind
  (`field_not_allowed`).
- Values are always bound (`$1`, `push_bind`). SQL built at runtime may only
  combine constants from the same file, marked with `AssertSqlSafe`.
- Validation errors are `ContentError::invalid("code", "message")`, which the
  API turns into a `400` with that code.
- Logging with `tracing`. Never log tokens, passwords, query strings or note
  content.
- Configuration comes from `PRONTO_*` environment variables, documented in
  `config.rs` and [DEPLOY.md](DEPLOY.md).
- `rustfmt.toml` (width 120); clippy passes with `-D warnings`.

### Tests

- Test behaviour through HTTP with `tests/common` (`TestServer`). Tests are
  `#[sqlx::test]` functions, each with a fresh database on the Postgres in
  `DATABASE_URL` (`docker compose -f compose.dev.yaml up -d`). Pure logic
  (the file format, date rules) gets unit tests next to the code.
- Every bug fix gets a test that fails without the fix.
- Before calling something done, run what CI runs: `cargo fmt --all
  --check`, `cargo clippy --all-targets --locked -- -D warnings`,
  `cargo test --locked`.
- UI changes (the showcase, later the apps) are checked in a real browser or
  device.

### Checklists

**Adding a property** (e.g. `estimate` on tasks):

1. A new migration: the column, and a `CHECK` for the other kinds.
2. `content/mod.rs`: the `Item` field (and `Item::new`).
3. `content/store.rs`: `COLUMNS`, `Row`, `into_item`, `upsert_row`.
4. `content/patch.rs`: the `ItemPatch` field, `apply` with `check_kind`, and
   for sync: `FIELDS`, `ItemPatch::fields` and `drop_field`.
5. `api/resources.rs`: the field in the `resource!` response and in the
   `write_bodies!` create and update bodies.
6. The vault format: its properties table in
   [ARCHITECTURE.md](ARCHITECTURE.md#properties), and in `vault/document.rs`
   the `Document` field, `KNOWN_PROPERTIES`, `parse`, `to_markdown` and a
   round-trip test.
7. Tests, the spec, and [CLIENT_GUIDE.md](CLIENT_GUIDE.md).

**Adding a filter:** a `Filter` field and `push_filter` in `store.rs` (plus
an exact Rust check if it depends on time zones), the query-parameter struct
and handler in `api/lists.rs`, and a test in `tests/lists.rs`.

**Adding an endpoint:** a handler with `#[utoipa::path]`, registered with
`routes!`, using the error shape above and a camelCase `operationId`; tests
through HTTP; the spec refreshed; the endpoint table in
[CLIENT_GUIDE.md](CLIENT_GUIDE.md#8-endpoints). Another kind of resource reuses
`member_endpoints!` (`api/items.rs`).
