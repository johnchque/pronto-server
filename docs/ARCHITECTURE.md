# Pronto server — architecture

Pronto is a self-hostable server for tasks, events and notes. It is the single
backend for every client (native Android, native macOS, web). It is designed to
be run by anyone, in one Docker container, on a small EU VPS or a Raspberry Pi.

How to build on this design day to day: [CONVENTIONS.md](CONVENTIONS.md).

## Principles

1. **File over app.** Your data is a folder of plain Markdown files (the *vault*).
   Everything else the server stores about content is a cache that can be
   deleted and rebuilt from the vault.
2. **Offline-first clients.** Every client keeps a full local copy and syncs
   changes. The server is the meeting point, not a remote control.
3. **One container.** API, sync push and the web app are served by one binary.
4. **Boring, documented contracts.** The vault format (`VAULT_FORMAT.md`) and
   the HTTP API (OpenAPI, generated from code) are the two things clients
   depend on.

## Data on disk

```text
/data/
  vault/                 THE DATA. Markdown + attachments. Back this up.
    john/                a space (personal space of user "john")
    ana/
    john-and-ana/        a shared space
Postgres (PRONTO_DATABASE_URL)
  accounts               users, password hashes, device tokens, spaces +
                         memberships. Back this up.
  items, search          a queryable copy of the vault, kept across restarts
                         and reconciled with vault/ on start
  sync                   change log, field clocks, per-device state
```

| Store       | Holds                                  | Lose it?                        |
|-------------|----------------------------------------|---------------------------------|
| `vault/`    | all content                            | data loss                       |
| Postgres    | accounts, item copy, sync bookkeeping  | users re-register; devices do a full sync |

> **M6.5 in progress** ([plan](M6.5_DATABASE.md)): Postgres replaced the two
> SQLite files (phase 1). In phase 2 the database becomes the source of
> truth, the server stops writing files, and the files live on the devices.

Rule: **if a piece of content isn't in the vault, it's cache.**

## Spaces and sharing

A **space** is a top-level folder of the vault and the unit of access control.

- Each user gets a personal space on signup.
- A shared space has several members (e.g. you and your partner), all of whom
  can read and edit everything in it.
- "Share this project" = move the project folder into a shared space. Moving is
  safe because every file carries a stable `id`.

Per-project permissions inside a space are deliberately out of scope: spaces
cover "share some projects with my partner" with one simple rule, and map
cleanly onto folders (you can sync just one space to a laptop with Syncthing).

## Content model

Everything is a Markdown file with frontmatter. See `VAULT_FORMAT.md`.

- **project**: a folder that contains a `type: project` file (`_project.md`).
  That file holds the project's metadata and its body is the overview doc.
  Folders are named with a slug set once at creation, so renaming a project
  never moves files. Projects nest by nesting folders.
- **task**: something to do (status, due, scheduled, duration, priority, repeat, subtasks).
- **event**: something that happens at a time (start, end, location).
- **note**: any other Markdown: docs, meeting notes, references. A file with no
  frontmatter is a note, so anything you drop into the vault just works.

An item belongs to the nearest enclosing project folder, or to no project.

## How a write flows

```text
client ──HTTP──▶ server ──▶ write .md atomically (temp file + rename)
                        ──▶ update index.db, log the change, stamp field clocks
                        ──▶ push "changes available" to other devices (SSE)

editor/Obsidian/git ──▶ file changes ──▶ watcher (phase 2) parses file,
                        diffs against index, appends changed fields to sync log
```

The server ignores watcher events caused by its own writes (content hash).

## Sync

Devices are offline-first: each keeps a full local copy and syncs with a
push/pull protocol (the model used by Replicache and Todoist's Sync API).
Code: `content/sync.rs` (rules), `api/sync.rs` (HTTP).

- **Pull** `GET /sync?cursor=…`: items changed since the cursor, in their
  current state (with bodies), plus deleted ids. The change log keeps only
  each item's latest change, so a device that was away for a month gets one
  entry per changed item. No cursor, or a cursor the server can't continue
  (rebuilt index, the user's spaces changed, cursor ahead of the log), gives
  `reset: true` and a full snapshot.
- **Push** `POST /sync`: numbered mutations (create / update / delete) with
  the time each edit was made. The server records the last mutation id
  applied per device, so retried pushes apply once. Each mutation gets its
  own result; invalid ones are rejected without blocking the rest.
- **Events** `GET /sync/events`: a Server-Sent Events stream saying "pull now".
- **Ids** are UUIDv7 made by the device, so offline creates need no mapping.

**Conflicts** are resolved per field, latest edit wins, using hybrid logical
clocks (`content/hlc.rs`):

- Every field remembers when it was last written. Edits to different fields
  all survive; for the same field, the later edit wins regardless of which
  device syncs first. Re-sending the same edit changes nothing.
- Device clocks may be wrong: timestamps more than 60 s ahead of the server
  are pulled back to the server's time, so no device wins forever.
- Edits through the REST API and edits found in files (Obsidian, while the
  server was off) are stamped with the server's clock.
- **Text is never lost**: when two devices edit the same body concurrently,
  the losing text is saved as a note "<title> (conflict from <device>)" with
  `conflict_of` pointing at the original. (Obsidian Sync's automatic merging
  is known to duplicate or lose text; a careful three-way merge may come
  later.)
- **Delete wins**: edits to a deleted item are dropped and its id isn't
  reused. The file stays in `.trash/`.

**Restarts**: the database (with the change log, clocks and per-device
state) survives restarts. On start, the server compares it with the vault and turns
every difference (files edited, added, moved or removed while it was off)
into changes devices will pull.

## API design

Resource-oriented REST under `/api/v1`: `/projects`, `/tasks`, `/events`,
`/notes` (plus `/search`), each with its own typed schema so generated
clients get exact types. Lists take filters, sorting and cursor pagination;
the server applies date rules (which day a task falls on in your time zone)
so every client agrees, but it never shapes screens: Today, Upcoming or a
project page are built by each app from plain lists. With offline sync (M5)
the apps run the same queries on their local copy.

In storage all four kinds are one `items` table (single-table inheritance,
with `CHECK` constraints and partial indexes per kind), because they share
most fields and are queried together (search, project contents, folder
moves, the sync log). The API and the storage are shaped independently.

## Schemas before 1.0

Until version 1.0 is tagged, database schemas change without migrations:

- The database has a single setup file (`migrations/0001_init.sql`) that is
  edited in place. If it changes, the server refuses to start with a message
  to drop and recreate the database. The vault is never affected.
- A recreated or restored database has a new sync *epoch*, so devices do one
  full sync.

From 1.0 on, every schema change ships as a new, numbered migration.

## Auth

- Users with Argon2id password hashes. Failed logins are rate-limited per
  username; unknown users and wrong passwords are indistinguishable.
- Each device gets its own revocable bearer token (`pronto_…`, 256 bits). Only
  its SHA-256 hash is stored. Changing the password logs out other devices.
- Signup is `closed` by default: only the first user can sign up and becomes
  admin; the admin creates other accounts. `PRONTO_SIGNUP=open` allows anyone.
- Signing up creates the personal space `vault/<username>/`, adopting the
  folder if it already exists.
- Invite links to add your partner to a server and a shared space.
- OIDC can come later for people who already run an identity provider.

## Crates

| Crate           | Role                                                            |
|-----------------|-----------------------------------------------------------------|
| `pronto-vault`  | The vault format: parse/write Markdown + frontmatter, scan a vault, resolve spaces and projects, atomic writes. No server dependencies. |
| `pronto-server` | Axum HTTP server: auth, API, sync, index, watcher, serves the web app. |

## Roadmap

Each milestone ends with something usable and tested.

### Phase 1: a server you can use with curl

| # | Milestone | Done when |
|---|-----------|-----------|
| M0 | ✅ Foundation: vault format, scanner, server skeleton, Docker | `docker compose up` serves `/api/v1/server` |
| M1 | ✅ Accounts: `pronto.db` + migrations, signup/login, per-device tokens, personal space on signup | Log in from two devices, revoke one |
| M2 | ✅ Content API: index (`index.db`) rebuilt from the vault, CRUD for projects/tasks/events/notes, writes go to Markdown | Create a task with curl, see the `.md` file appear |
| M3 | ✅ Views + search: inbox, today, upcoming, per-project, FTS5 search, filters (the view endpoints became list filters in M4.6) | "What's due this week?" is one request |
| M4 | ✅ Developer experience: OpenAPI spec, CI (tests + image build), API integration tests | Kotlin/Swift clients generate from the spec |
| M4.5 | ✅ Hardening: file I/O off the async threads, request ids + logs + timeouts + compression + security headers, ETag / If-Match | Two devices can't silently overwrite each other |
| M4.6 | ✅ Resource API (`/projects`, `/tasks`, `/events`, `/notes`) with typed schemas, filters and pagination; typed index schema | Clients get exact types and build their own screens |

### Phase 2: multi-device

| # | Milestone | Done when |
|---|-----------|-----------|
| M5 | ✅ Sync: persistent index reconciled on start, change log, per-field clocks (HLC), pull/push, conflict copies for text, SSE events | Offline edits on two devices merge correctly |
| M6 | ✅ First client (Android or macOS) on top of M1–M5 | Daily use on one device + web/curl |
| M6.5 | Server stores data in Postgres; files live on the devices; deletes leave markers; user settings; import/export. Plan: [M6.5_DATABASE.md](M6.5_DATABASE.md) | Two devices sync with no files on the server |
| M7 | Sharing: shared spaces, invites, move project between spaces | Your partner edits a shared project |

### Phase 3: file over app, fully

| # | Milestone | Done when |
|---|-----------|-----------|
| M8 | Live file watcher: edits from Obsidian/editors/git sync to all devices | Edit a file in Obsidian, see it on the phone |
| M9 | Recurring tasks (RRULE), reminders, attachments | Weekly task regenerates on completion |
| M10 | Second native client + web app served by the server | All three clients on one server |

### Later

iCalendar feed / CalDAV, three-way merge for note bodies, OIDC login,
`/metrics`, backups helper, import from Todoist.
