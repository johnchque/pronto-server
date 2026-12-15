# Conventions

How Pronto is built, so new code looks like existing code. The *why* behind
most of these is in [ARCHITECTURE.md](ARCHITECTURE.md); the file format the
apps (and import/export) use is in [VAULT_FORMAT.md](VAULT_FORMAT.md). When a convention changes, change it here
in the same commit.

## Ground rules

1. **The database is the source of truth; files live on the devices.** The
   server never writes content files. Devices keep their own copies and
   sync; `pronto export` turns the database into a vault at any time. The
   import/export code (`content/transfer.rs`) is the only server code that
   touches content files: import only reads, export only writes into a new
   or empty folder.
2. **The server never shapes screens.** No endpoints like `/today` or
   `/project-page`. Expose resources with filters; apps build screens from
   lists. Rules every app must agree on (which day a task falls on in a time
   zone, sort order) live on the server as filters and sorting.
3. **Never lose user data by accident.**
   - Text that loses a sync conflict is kept as a conflict note.
   - Properties Pronto doesn't interpret are kept in `extra`, as-is.
   - Deleting is final on the server (it leaves a marker, no content);
     undo and trash belong to the apps.
4. **Every write is one transaction**: the row, the change log entry and the
   field clocks are written together, or not at all.
5. **Every schema change is a new numbered migration** (`0002_….sql`, …)
   that upgrades a live database in place. `0001_init.sql` is the published
   baseline. Never edit a migration that has been applied anywhere: sqlx
   refuses to start when one changed.

## Code layout

```text
crates/pronto-server
  src/api/             HTTP only: auth, parameters, access checks, the spec.
  src/content/         the rules: validation, merging, sync, settings, import/export.
                       Knows nothing about HTTP. SQL for items lives in store.rs.
  src/model/           the data model (Kind, Status, Priority, When, durations).
  src/vault/           the Markdown format; only import/export uses it. No HTTP,
                       no database.
  src/accounts.rs      account queries (users, devices, spaces)
  migrations/          the database schema
  tests/               integration tests through HTTP
```

Dependencies point down only: `api` → `content` → `vault` → `model`
(`model` is used by everything; it depends on nothing in the crate).

## API

**Shape**
- Resource-oriented REST under `/api/v1`, with one collection per kind:
  `/projects`, `/tasks`, `/events`, `/notes`, `/habits`.
- **Dates and names follow iCalendar (RFC 5545), spelled as JSCalendar
  (RFC 8984) in snake_case** (`recurrence_rule`, `recurrence_id`, `uid`).
  Naming rule: `_at` is an instant in UTC (`created_at`), `_on` is a date
  (`starts_on`), no suffix is local (`start`, `due`): an ISO 8601 date or
  local date-time in the item's `time_zone` (IANA; `null` = floating).
  Lengths are ISO 8601 durations (`PT45M`). Never store offsets.
- Each kind has its own response type, create body and update body
  (`Task`, `CreateTask`, `TaskPatch`).
- Don't add a generic "item" type to the API. Only search mixes kinds, and its
  results are tagged with `kind`.
- Response schemas are flat. Shared fields come from the `resource!` macro,
  not `#[serde(flatten)]`, because flattening produces `allOf`, which client
  generators handle poorly.

**Lists**
- Responses are `{items, next_cursor}`. Clients pass `next_cursor` back as
  `cursor`; `limit` is 1–500, default 100. Cursors are opaque to clients.
- Bodies are left out unless the client sends `include=body`.
- Filters are query parameters:
  - `none` means "without", e.g. `project_id=none` or `section=none`.
  - Anything date-related takes `tz` (an IANA name, default UTC).
- Sort with `sort=` and a small enum per resource.

**Writes**
- Create and update bodies use `#[serde(deny_unknown_fields)]`.
- Updates follow JSON Merge Patch: an absent field is kept, `null` clears it.
  Clearable fields are `Nullable<T>`.
- Single-item responses carry an `ETag`. `PATCH` and `DELETE` honour
  `If-Match` (412 `edit_conflict` when the item changed); `GET` honours
  `If-None-Match` (304).

**Errors**
- Always `{"error": {"code": "...", "message": "..."}}`. `code` is stable
  snake_case that apps can branch on; `message` is for people.

| Status | When |
|---|---|
| 400 | Invalid input, including malformed or wrongly shaped JSON (`invalid_body`) and bad query parameters (`invalid_query`) |
| 401 | Missing or invalid token |
| 403 | Authenticated but not allowed (`admin_only`, `signup_closed`) |
| 404 | Doesn't exist, **or** you can't access it, **or** it's another kind (`/tasks/{a note's id}`). Never 403 for other people's content. |
| 409 | `username_taken` |
| 412 | `edit_conflict` (`If-Match` didn't match) |
| 429 | `too_many_attempts`, with `Retry-After` |

**OpenAPI**
- Every handler has a `#[utoipa::path]` and is registered with `routes!` in
  `api/mod.rs`, so the router and the spec can't drift apart.
- `operationId`s are camelCase verb + noun (`listTasks`, `updateProject`).
  Every operation has a tag; protected ones declare `security(("token" = []))`.
- After API changes, refresh the spec with
  `UPDATE_OPENAPI=1 cargo test --test openapi`. CI fails if it's stale.
- **Apps are built from [CLIENT_GUIDE.md](CLIENT_GUIDE.md) in separate
  projects.** Any change to how the API behaves (endpoints, fields, error
  codes, sync rules) updates that guide in the same change, including an
  entry under its *Changes* heading.

## Server code

- **Writes take `Content::write_lock`**, so the checks an operation makes
  (parents, projects, cycles) still hold when it writes.
- **The database (Postgres):**
  - The schema is in `migrations/` (`0001_init.sql` plus later ones), with typed columns
    (`uuid`, `timestamptz`, `text[]`, `jsonb`). Item dates stay `text`
    in their written form, since a date or floating time isn't an instant.
  - `CHECK` constraints enforce what applies to each kind.
  - `patch::apply` rejects fields that don't apply to the item's kind
    (`field_not_allowed`), so rows never carry them.
  - Values are always bound (`$1`, `push_bind`). SQL built at runtime may
    only combine constants from the same file, and is marked with
    `AssertSqlSafe`.
  - Transactions that log a change start with `Store::begin_write`, which
    takes the change-log advisory lock before a sequence number is drawn.
    Otherwise numbers can commit out of order and pulls would skip changes.
- **Every write is a sync change.** Public `Content` methods take the lock
  and call the `*_inner` methods, which stamp field clocks (with the server
  clock, or the device's time for pushed mutations) and notify listeners.
  `Store::save` and `Store::delete` log the change (and stamp clocks) in the
  same transaction; `Store::save` also writes a task's check-ins, so a
  completion and the task moving on commit together. Never write items or
  check-ins any other way.
- **Changing the schema** means a new migration file. Try it on a scratch
  database that already has the old schema and some rows (the tests start
  from empty databases, so they don't show what an upgrade does to data).
- **Validation errors** are `ContentError::invalid("code", "message")`, which
  the API turns into 400 with that code.
- **Logging:**
  - Use `tracing` for everything.
  - Never log tokens, passwords, query strings or note content.
  - Request lines carry the request ID automatically.
- **Configuration** comes from `PRONTO_*` environment variables, documented in
  `config.rs`, the README and `docs/DEPLOY.md`.
- **Formatting:** `rustfmt.toml` (width 120). Clippy must pass with
  `-D warnings`.

## Tests

- **Test behaviour through HTTP**, using `tests/common` (`TestServer`).
  Tests are `#[sqlx::test]` functions: each gets a fresh database
  (`pool: PgPool`) on the Postgres in `DATABASE_URL` (start it with
  `docker compose -f compose.dev.yaml up -d`); `s.pool` is there for the
  rare check that needs SQL. Pure logic, such as the file format and the
  date rules, gets unit tests next to the code.
- **Every bug fix gets a test** that fails without the fix.
- **Before calling something done**, run what CI runs:
  ```sh
  cargo fmt --all --check
  cargo clippy --all-targets --locked -- -D warnings
  cargo test --locked
  ```
- **UI changes** (the showcase, and later the apps) must be checked in a real
  browser or device. A syntax check doesn't catch rendering bugs.

## Checklists

**Adding a property** (e.g. `estimate` on tasks):
1. A new migration: the column, and a `CHECK` for other kinds.
2. `content/mod.rs`: the `Item` field (and `Item::new`).
3. `content/store.rs`: `COLUMNS`, `Row`, `into_item`, `upsert_row`.
4. `content/patch.rs`: the `ItemPatch` field, `apply` with `check_kind`,
   and sync: add it to `FIELDS`, `ItemPatch::fields` and `drop_field`.
5. `api/resources.rs`: the field in the `resource!` response and in the
   `write_bodies!` create and update bodies.
6. The file format, for the apps and import/export:
   - `docs/VAULT_FORMAT.md`: the properties table
   - `vault/document.rs`: the `Document` field,
     `KNOWN_PROPERTIES`, `parse`, `to_markdown`, and a round-trip test
7. Tests, `UPDATE_OPENAPI=1 cargo test --test openapi`, `CLIENT_GUIDE.md`
   (with a *Changes* entry), and the README if it changes how the API is used.

**Adding a filter:** a `Filter` field and `push_filter` in `store.rs` (plus an
exact Rust check if it depends on time zones), the query-parameter struct and
handler in `api/lists.rs`, a test in `tests/lists.rs`.

**Adding an endpoint:**
- A handler with `#[utoipa::path]`, registered with `routes!`, using the
  error shape and status codes above and a camelCase `operationId`.
- Tests through HTTP.
- Refresh the spec.
- If it's another kind of resource, reuse `member_endpoints!` (`api/items.rs`).
