# Pronto server

A self-hostable, open-source server for tasks, events and notes, synced
across your devices. Your data is a folder of plain Markdown files: open it in
any editor or in Obsidian, back it up, put it in git.

- **Projects** with their own docs, **tasks**, **events** and **notes**
- **Spaces** to share projects with someone else
- One server for every client: native Android, native macOS, web
- One small Docker container

Status: early. See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for the design
and roadmap, and [docs/VAULT_FORMAT.md](docs/VAULT_FORMAT.md) for the file format.

## Run

```sh
docker compose up --build
curl localhost:8080/api/v1/server
```

Or without Docker:

```sh
cargo run -p pronto-server          # data goes to ./data
```

| Variable          | Default        |                                   |
|-------------------|----------------|-----------------------------------|
| `PRONTO_DATA_DIR` | `./data`       | holds `vault/` and the databases  |
| `PRONTO_BIND`     | `0.0.0.0:8080` | listen address                    |
| `PRONTO_SIGNUP`   | `closed`       | `closed`: only the first user (admin) signs up; `open`: anyone |

## API (v1)

All under `/api/v1`. Authenticated endpoints take `Authorization: Bearer <token>`.
Errors look like `{"error": {"code": "…", "message": "…"}}`.

| Method & path               | Auth  | What it does                                        |
|-----------------------------|-------|-----------------------------------------------------|
| `GET /server`               | –     | Server info, signup mode, whether setup is needed  |
| `POST /auth/signup`         | –     | `{username, password, display_name?, device_name?}` → session |
| `POST /auth/login`          | –     | `{username, password, device_name?}` → session      |
| `POST /auth/logout`         | user  | Revoke the current token                            |
| `GET /me`                   | user  | Your account and the spaces you can access          |
| `POST /me/password`         | user  | `{current_password, new_password}`; logs out other devices |
| `GET /devices`              | user  | Your logged-in devices                              |
| `DELETE /devices/{id}`      | user  | Log a device out                                    |
| `GET /admin/users`          | admin | List users                                          |
| `POST /admin/users`         | admin | `{username, password, display_name?}` create a user |
| `GET /items`                | user  | List items; filters: `space_id`, `project_id` (or `none`), `kind`, `status`, `priority`, `tag`, `parent_id` |
| `POST /items`               | user  | Create: `{kind, title, space_id?, project_id?, …}`  |
| `GET /items/{id}`           | user  | One item, with its Markdown `body`                  |
| `PATCH /items/{id}`         | user  | Change fields; absent = keep, `null` = clear        |
| `DELETE /items/{id}`        | user  | Move to the space's `.trash/` (a task's subtasks too) |
| `GET /views/inbox`          | user  | Open tasks without a project                        |
| `GET /views/today`          | user  | Today's tasks and events, plus overdue tasks; `tz`, `date` |
| `GET /views/upcoming`       | user  | Day by day; `tz`, `start`, `days` (default 7)       |
| `GET /views/projects/{id}`  | user  | A project's page: sections, docs, sub-projects; `include_completed` |
| `GET /search?q=`            | user  | Full-text search; filters `kind`, `status`, `project_id`, `space_id`, `limit` |

A session is `{token, device, user}`. The token is shown only once.

An **item** is a project, task, event or note. Fields follow
[docs/VAULT_FORMAT.md](docs/VAULT_FORMAT.md) (`parent` is `parent_id` in the
API), plus `id`, `kind`, `title`, `space_id`, `project_id`, `path`, `extra`
(your own properties) and `updated_at`. Dates are `2026-12-05`,
`2026-12-05T09:00` (local) or `2026-12-05T09:00:00Z`. Setting a task's
`status` to `done` stamps `completed`.

**Views** take `tz` (e.g. `Europe/Berlin`, default UTC) so "today" is your
today. A task shows up on its `scheduled` date, else its `due` date; if that's
in the past it's overdue. **Search** matches every word, treats the last as a
prefix and ignores accents; `snippet` marks hits with `<mark>…</mark>`.

```sh
curl -X POST localhost:8080/api/v1/auth/signup -H 'content-type: application/json' \
  -d '{"username": "john", "password": "a-long-password", "device_name": "laptop"}'
curl localhost:8080/api/v1/me -H "Authorization: Bearer pronto_…"
curl -X POST localhost:8080/api/v1/items -H "Authorization: Bearer pronto_…" \
  -H 'content-type: application/json' \
  -d '{"kind": "task", "title": "Book flights", "due": "2027-02-01"}'
# → creates vault/john/Inbox/Book flights.md
```

## OpenAPI spec and generated clients

The API is described by an OpenAPI 3.1 spec generated from the code:

- served by every server at `GET /api/v1/openapi.json`
- checked in at [docs/openapi.json](docs/openapi.json) (a test fails if it's
  stale; refresh with `UPDATE_OPENAPI=1 cargo test --test openapi`)
- printed by `pronto openapi`

Generate a client for the native apps from `docs/openapi.json`:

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

```sh
cargo test                                         # everything, incl. API tests
cargo fmt --all && cargo clippy --all-targets -- -D warnings
```

CI (`.github/workflows/ci.yml`) runs format, clippy and tests, then builds the
Docker image and smoke-tests it.

| Crate                  | What it does                                         |
|------------------------|------------------------------------------------------|
| `crates/pronto-vault`  | The file format: parse/write Markdown + frontmatter, scan a vault |
| `crates/pronto-server` | The HTTP server (`pronto` binary)                     |
