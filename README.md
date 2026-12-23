# Pronto server

A self-hostable, open-source server for tasks, events and notes, synced
across your devices. The apps keep your data as plain Markdown files on your
devices (open them in any editor or in Obsidian); the server keeps everything
in Postgres and keeps every device in sync.

- **Projects** with their own docs, **tasks**, **events** and **notes**
- **Habits** with daily check-ins, streaks and stats, the same in every app
- **Repeating tasks and events** (iCalendar RRULE): a done task comes back on its next date, with its history kept; one meeting of a series can be moved or skipped
- **Shared spaces** with roles (owner, editor, contributor) to share projects with someone else
- One server for every client: native Android, native macOS, web
- One small Docker container, plus Postgres

Status: early. See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for the design
and roadmap, [docs/CLIENT_GUIDE.md](docs/CLIENT_GUIDE.md) for building an app,
and [docs/VAULT_FORMAT.md](docs/VAULT_FORMAT.md) for the file format.

## Run

Pronto needs Postgres (17 or newer). `compose.yaml` runs both:

```sh
cp .env.example .env            # once; set POSTGRES_PASSWORD (openssl rand -hex 24)
docker compose up -d --build    # waits for Postgres, then serves on :8080
curl localhost:8080/api/v1/server
```

Health checks: `GET /healthz` answers while the process runs (use it for
restarts); `GET /readyz` also checks the database (use it for monitoring).

**Deploying it** (Koyeb + Aiven, a VPS, HTTPS, backups, encryption,
upgrades): [docs/DEPLOY.md](docs/DEPLOY.md).

Or without Docker for Pronto itself, using the development database:

```sh
docker compose -f compose.dev.yaml up -d            # Postgres on localhost:5433
PRONTO_DATABASE_URL=postgres://pronto:pronto@localhost:5433/pronto \
  cargo run -p pronto-server
```

| Variable                          | Default        |                                   |
|-----------------------------------|----------------|-----------------------------------|
| `PRONTO_DATABASE_URL`             | (required)     | Postgres URL; add `?sslmode=verify-full` for a managed database |
| `PRONTO_DATABASE_CA`              | (none)         | PEM of the database's CA, for managed databases with their own CA (Aiven) |
| `PRONTO_DATABASE_MAX_CONNECTIONS` | `5`            | connection pool size              |
| `PRONTO_TOMBSTONE_DAYS`           | `180`          | how long delete markers are kept; devices offline longer do a full sync |
| `PRONTO_MAX_PASSWORD_HASHES`      | `2`            | password checks running at once; more wait, then get `503 busy` |
| `PRONTO_BIND`                     | `0.0.0.0:8080` | listen address                    |
| `PRONTO_SIGNUP`                   | `closed`       | `closed`: only the first user (admin) signs up; `open`: anyone |

## API (v1)

All under `/api/v1`. Authenticated endpoints take `Authorization: Bearer <token>`.
Errors look like `{"error": {"code": "…", "message": "…"}}`; the status codes
and what apps should do are listed in
[CLIENT_GUIDE.md](docs/CLIENT_GUIDE.md#1-basics). Under heavy load, login and
signup may answer `503 busy` with `Retry-After`.

| Method & path               | Auth  | What it does                                        |
|-----------------------------|-------|-----------------------------------------------------|
| `GET /server`               | –     | Server info, signup mode, whether setup is needed  |
| `POST /auth/signup`         | –     | `{username, password, display_name?, device_name?}` → session |
| `POST /auth/login`          | –     | `{username, password, device_name?}` → session      |
| `POST /auth/logout`         | user  | Revoke the current token                            |
| `GET /me`                   | user  | Your account and the spaces you can access          |
| `POST /me/password`         | user  | `{current_password, new_password}`; logs out other devices |
| `GET/PATCH /me/settings`    | user  | Your settings on every device: `theme` (`system`/`light`/`dark`), `timezone` (IANA; lists use it when no `tz` is sent) |
| `GET /devices`              | user  | Your logged-in devices                              |
| `DELETE /devices/{id}`      | user  | Log a device out                                    |
| `POST /spaces`              | user  | `{name}`: create a shared space (you're its owner)  |
| `GET/PATCH/DELETE /spaces/{id}` | member/owner | A space with its members; rename; delete with everything in it |
| `POST /spaces/{id}/members` | owner | `{username, role}`: add someone (`owner`, `editor`, `contributor`) |
| `PATCH/DELETE /spaces/{id}/members/{user_id}` | owner | Change a role; remove someone (or yourself: leave) |
| `GET /admin/users`          | admin | List users                                          |
| `POST /admin/users`         | admin | `{username, password, display_name?}` create a user |
| `GET /projects`, `/tasks`, `/events`, `/notes`, `/habits` | user | List, with filters, sorting and pagination (below) |
| `POST /{collection}`        | user  | Create one: `{title, space_id?, project_id?, …}`   |
| `GET /{collection}/{id}`    | user  | One, with its Markdown `body`                       |
| `PATCH /{collection}/{id}`  | user  | Change fields; absent = keep, `null` = clear; `space_id` moves it (and everything under it) to another space |
| `DELETE /{collection}/{id}` | user  | Delete it (a project with its contents, a task with its subtasks) |
| `GET/PUT/DELETE /tasks/{id}/checkins…` | user | A repeating task's history: days done or skipped; correct a day |
| `GET /tasks/{id}/occurrences?to=` | user | A repeating task's next dates                  |
| `GET /habits/due`           | user  | The habits due today (or `day=`), with their check-ins |
| `PUT/DELETE /habits/{id}/checkins/{day}` | user | Check in for a day (`{state, amount?, note?}`), or undo it |
| `GET /habits/{id}/stats`    | user  | Current and longest streak, rate, done/missed counts |
| `GET /search?q=`            | user  | Full-text search; filters `kind`, `status`, `project_id`, `space_id`, `limit` |

A session is `{token, device, user}`. The token is shown only once.

Each resource has its own type, following iCalendar with JSCalendar's names:
a **Task** has `status`, `priority`, `start`, `due`, `time_zone`,
`estimated_duration`, `completed_at`, `parent_id`; an **Event** has `start`
(required), `duration`, `time_zone`, `location`; both can repeat
(`recurrence_rule`, an RRULE) and have a `uid`. A **Project** has `color` and
`sections`; a **Note** has neither; a **Habit** has a schedule and a goal.
All have `id`, `title`, `space_id`, `project_id`, `tags`, `extra` (your own
properties), `etag`, `created_at` and `updated_at`. Dates are ISO 8601:
`2026-12-05` (all day) or `2026-12-05T09:00:00`, local in the item's
`time_zone` (floating without one); durations are `PT45M`, `P1D`; instants
(`…_at`) are UTC. Setting a task's `status` to `done` stamps `completed_at`.
Unknown fields are rejected (`400 invalid_body`), so typos never pass
silently.

**Lists** return `{items, next_cursor}`; pass `next_cursor` back as `cursor`
(`limit` 1–500, default 100). Bodies are left out unless `include=body`.
The server doesn't decide what screens look like; the apps build them from
lists. For example:

| Screen | Requests |
|---|---|
| Inbox | `GET /tasks?status=todo&project_id=none` |
| Today (+ overdue) | `GET /tasks?status=todo&to=<today>&time_zone=…` and `GET /events?from=<today>&to=<today>&time_zone=…` |
| This week | `GET /tasks?status=todo&from=<mon>&to=<sun>&time_zone=…` |
| A project | `GET /projects/{id}` + `GET /tasks?project_id={id}` (and `/events`, `/notes`, `/projects`) |
| A section | `GET /tasks?project_id={id}&section=Packing` (`section=none` for unsectioned) |

A task's date is `start`, else `due`; date bounds use the zone in
`time_zone` (default: your `time_zone` setting, else UTC) so "today" is your today. Task sorting: `sort=date`
(default), `priority`, `created` or `title`. **Search** returns items of any
kind, tagged with `kind`; it matches every word, treats the last as a prefix
and ignores accents; `snippet` marks hits with `<mark>…</mark>`.

**Edit conflicts:** every item has an `etag` (also sent as the `ETag`
header). Send it back as `If-Match` on `PATCH`/`DELETE`; if the item changed
in the meantime (e.g. on another device) you get
`412 edit_conflict` instead of overwriting it. `GET` with `If-None-Match`
answers `304` when nothing changed.

**Sync** (for offline-first apps; details in
[ARCHITECTURE.md](docs/ARCHITECTURE.md#sync)):

| Method & path       | What it does |
|---------------------|--------------|
| `GET /sync?cursor=` | Changes since your cursor (full snapshot without one, `reset: true`): `changed` items with bodies, `deleted` ids, next `cursor`, `has_more`, your `last_mutation_id`, the server `clock`, and your `settings` when they changed |
| `POST /sync`        | `{mutations: [{id, op, kind, item_id, at, seen?, space_id?, fields?}], settings?: {at, fields}}`: edits made on the device, each with its own result (`applied`, `partial`, `superseded`, `deleted`, `duplicate`, `rejected`). Up to 16 MB; bigger gets `413 payload_too_large`, so send fewer at once |
| `GET /sync/events`  | Server-Sent Events: a `changes` event (`{"space_id"}`, `{"settings": true}` or `{}`) means "pull now" |

A client loop: keep an outbox of mutations (ids 1, 2, 3…, `at` from a
hybrid logical clock with your device id), push it, then pull until
`has_more` is false, drop outbox entries up to `last_mutation_id`, and
advance your clock past `clock`. Conflicts merge per field (latest edit
wins); concurrent text edits keep the losing text as a "(conflict from …)"
note.

Every response carries an `x-request-id` (yours is kept if you send one),
which also appears on the server's log line for that request.

```sh
curl -X POST localhost:8080/api/v1/auth/signup -H 'content-type: application/json' \
  -d '{"username": "john", "password": "a-long-password", "device_name": "laptop"}'
curl localhost:8080/api/v1/me -H "Authorization: Bearer pronto_…"
curl -X POST localhost:8080/api/v1/tasks -H "Authorization: Bearer pronto_…" \
  -H 'content-type: application/json' \
  -d '{"title": "Book flights", "due": "2027-02-01"}'
```

## Import and export Markdown

Your data is never locked in. `pronto export` writes everything (or one
user's spaces) as a folder of Markdown files in the
[vault format](docs/VAULT_FORMAT.md), ready for Obsidian or a backup;
`pronto import` loads such a folder into a user's personal space.

```sh
pronto export ./backup/2026-12-05                 # all spaces; the folder must be new or empty
pronto export ./mine --user john                  # one user's spaces
pronto import ./my-vault --user john              # the account must exist (sign up first)
```

With Docker Compose (the container runs as an unprivileged user, so give it
yours when it writes to your disk):

```sh
docker compose run --rm -v ./my-vault:/vault:ro pronto import /vault --user john
docker compose run --rm --user "$(id -u):$(id -g)" -v ./backup:/backup pronto export /backup/2026-12-05
```

- Import only reads the files. Ids in the files are kept; files without one
  (and copies sharing one) get an id derived from their path, so importing
  the same folder again updates those items instead of duplicating them.
- Each top-level folder of the vault is read as a space; until shared spaces
  exist (M11) they all go into the user's personal space.
- Files that can't be imported (broken YAML, an event without `start`, an id
  that was deleted or belongs to someone else) are listed and skipped.
  Properties that don't apply to an item's kind are kept in `extra`.
- Export puts projects in folders (`_project.md` holds the project), other
  items in their project's folder or in `Inbox/`. Exporting the same data
  twice gives the same files.

## Try it in a browser

[examples/showcase](examples/showcase) is a small web page that uses the API
(login, Inbox, Today, Upcoming, projects, search, editing):

```sh
docker compose up -d --build          # the server on :8080 (see Run)
node examples/showcase/serve.mjs      # → http://localhost:5173
```

## Building an app

Read [docs/CLIENT_GUIDE.md](docs/CLIENT_GUIDE.md): auth, data, lists,
errors, and the sync algorithm step by step, with the exact types in
[docs/openapi.json](docs/openapi.json).

## OpenAPI spec and generated clients

The API is described by an OpenAPI 3.1 spec generated from the code:

- served by every server at `GET /api/v1/openapi.json`
- checked in at [docs/openapi.json](docs/openapi.json) (a test fails if it's
  stale; refresh with `UPDATE_OPENAPI=1 cargo test --test openapi`)
- printed by `pronto openapi`

Apps can write their models by hand and check them against
`docs/openapi.json` in a test (what the Android app does: generators handle
"absent vs `null`" in updates poorly), or generate a client from it:

```sh
# Android (Kotlin + kotlinx.serialization), with openapi-generator (needs Java)
npx @openapitools/openapi-generator-cli generate -i docs/openapi.json -g kotlin \
  -o out/kotlin --additional-properties=serializationLibrary=kotlinx_serialization,packageName=app.pronto.api

# macOS (Swift): Apple's swift-openapi-generator as a SwiftPM build plugin.
# In the app package, add docs/openapi.json plus an
# openapi-generator-config.yaml with `generate: [types, client]`.
```

The base URL is the server's address (e.g. `https://pronto.example.eu`); paths
already include `/api/v1`. Protected operations use bearer auth (`token`).

## Develop

Read [docs/CONVENTIONS.md](docs/CONVENTIONS.md) before changing code: it
describes how the API, storage and tests are built here, with checklists.
How to send changes: [CONTRIBUTING.md](CONTRIBUTING.md). Security problems:
report them privately, see [SECURITY.md](SECURITY.md).

```sh
docker compose -f compose.dev.yaml up -d           # Postgres for the tests
cargo test                                         # everything, incl. API tests
cargo fmt --all && cargo clippy --all-targets -- -D warnings
```

Each API test gets its own fresh database (`#[sqlx::test]`) on the server in
`DATABASE_URL`, which `.cargo/config.toml` points at the development
database. CI (`.github/workflows/ci.yml`) runs format, clippy and tests
against Postgres 18 and 19, checks dependencies with `cargo-deny`
(`deny.toml`: security advisories, unmaintained crates, licenses), then builds
the Docker image and smoke-tests it with `docker compose`. On `main` (and
version tags `v*`) it then publishes the image to
`ghcr.io/<owner>/<repo>`; `deploy.yml` can deploy it to Koyeb
([DEPLOY.md](docs/DEPLOY.md#4-deploy-from-github-actions)). Dependabot opens
weekly pull requests for Rust crates, GitHub Actions and the Docker image.

All code is in `crates/pronto-server` (the `pronto` binary); its modules
are described in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md#crates).

## License

Pronto is free software under the [GNU Affero General Public License,
version 3 or later](LICENSE). You may use, run, change and share it,
also commercially. If you offer a modified Pronto to others over a network,
you must make your changes available to them under the same license.
Running it for yourself (modified or not) asks nothing of you.

