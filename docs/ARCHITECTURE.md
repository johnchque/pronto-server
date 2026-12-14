# Pronto server — architecture

Pronto is a self-hostable server for tasks, events and notes. It is the single
backend for every client (native Android, native macOS, web). It is designed to
be run by anyone with Docker and Postgres, on a small EU VPS or a Raspberry Pi.

How to build on this design day to day: [CONVENTIONS.md](CONVENTIONS.md).
How to run it: [DEPLOY.md](DEPLOY.md).
Why it stores data in a database since M9: [decisions/0001](decisions/0001-database-storage.md).

## Principles

1. **File over app, on your devices.** Apps keep your data as plain Markdown
   files where that makes sense (the Mac and Android apps keep a *vault*
   in [the vault format](VAULT_FORMAT.md)), so you can open it in Obsidian or
   any editor. The server is a database that keeps every device in sync; it
   has no files. `pronto export` writes everything as a vault at any time.
2. **Offline-first clients.** Every client keeps a full local copy and syncs
   changes. The server is the meeting point, not a remote control.
3. **The server holds the rules.** Filters, time zones, search, merging and
   permissions run on the server, so every app agrees.
4. **Boring, documented contracts.** The HTTP API (OpenAPI, generated from
   code, explained in [CLIENT_GUIDE.md](CLIENT_GUIDE.md)) and the vault format
   are the two things clients depend on.

## Where data lives

```text
Postgres (PRONTO_DATABASE_URL)        THE DATA. Back this up (pg_dump).
  accounts      users, password hashes, device tokens, spaces + memberships,
                settings
  items         projects, tasks, events, notes (with full-text search)
  sync          change log (with delete markers), field clocks, per-device state

Each device                           its own copy: Markdown files (Mac,
                                      Android) or browser storage (web)
```

The server needs no data folder. Encryption at rest comes from the layer
below Postgres (an encrypted disk, or a managed database's storage
encryption) plus encrypted backups; the server can read the data while it
runs, because filtering, search and merging need it.

## Spaces and sharing

A **space** is a group of items with its own members, and the unit of access
control.

- Each user gets a **personal space** on signup. It's always private: nobody
  else can be added to it.
- A **shared space** (e.g. "Home") is created by anyone and has members with
  a role:
  - `owner`: everything, plus adding and removing members, roles, renaming
    and deleting the space (a space always keeps an owner);
  - `editor`: create, edit and delete items;
  - `contributor`: create and edit, but not delete, nor move things out
    (which would remove them for everyone else).
- Members are added by username (the account must exist; with closed signup
  the admin creates it).
- **Sharing a project = moving it into a shared space**, with everything in
  it (`PATCH` with `space_id`). Something inside a project or under a task
  moves with it, unless the same change takes it out.
- Moving between spaces leaves two change-log entries: `moved` for the old
  space, then `present` for the new one. Devices that only see the old space
  remove the item; devices that see both keep it. Joining or leaving a space
  changes the user's set of spaces, so their next pull is a full one.
- Deleting a shared space deletes everything in it (with delete markers).

Per-project permissions inside a space are deliberately out of scope: spaces
cover "share some projects with my partner" with one simple rule.

## Content model

Five kinds of item, each with its own API type:

- **project**: a container with its own metadata (color, sections) and an
  overview document in its body. Projects nest (`project_id`).
- **task**: something to do (status, start, due, estimated duration,
  priority, recurrence, subtasks); iCalendar `VTODO`.
- **event**: something that happens at a time (start, duration, location,
  recurrence); iCalendar `VEVENT`. Dates are local time in the item's
  `time_zone` (or floating); see plans/m14-standards.md.
- **note**: a document: meeting notes, references, anything to keep.
- **habit**: something to do regularly (a schedule, an optional goal),
  tracked with daily check-ins; the server computes what's due and the
  streaks.

Every item has a title, tags, a Markdown body, and `extra`: properties
Pronto doesn't interpret (e.g. extra frontmatter from a device's files),
kept as-is. An item belongs to one project or none.

## How a write flows

```text
device ──REST or sync push──▶ server ──▶ one transaction: write the row,
                                           log the change, stamp field clocks
                                      ──▶ tell other devices "pull" (SSE)
other devices ──pull──▶ changed items ──▶ each writes its own files / storage
```

## Sync

Devices are offline-first: each keeps a full local copy and syncs with a
push/pull protocol (the model used by Replicache and Todoist's Sync API).
Code: `content/sync.rs` (rules), `api/sync.rs` (HTTP).

- **Pull** `GET /sync?cursor=…`: items changed since the cursor, in their
  current state (with bodies), plus deleted ids. The change log keeps only
  each item's latest change, so a device that was away for a month gets one
  entry per changed item. No cursor, or a cursor the server can't continue
  (restored database, the user's spaces changed, a cursor ahead of the log,
  or one older than the delete-marker retention), gives `reset: true` and a
  full snapshot.
- **Push** `POST /sync`: numbered mutations (create / update / delete) with
  the time each edit was made. The server records the last mutation id
  applied per device, so retried pushes apply once. Each mutation gets its
  own result; invalid ones are rejected without blocking the rest.
- **Events** `GET /sync/events`: a Server-Sent Events stream saying "pull now".
- **Ids** are UUIDv7 made by the device, so offline creates need no mapping.
- **Ordering**: every write that logs a change takes an advisory lock before
  drawing its change number, so numbers become visible in order and pulls
  never skip a change.

**Conflicts** are resolved per field, latest edit wins, using hybrid logical
clocks (`content/hlc.rs`):

- Every field remembers when it was last written. Edits to different fields
  all survive; for the same field, the later edit wins regardless of which
  device syncs first. Re-sending the same edit changes nothing.
- Device clocks may be wrong: timestamps more than 60 s ahead of the server
  are pulled back to the server's time, so no device wins forever.
- Edits through the REST API are stamped with the server's clock.
- **Text is never lost**: when two devices edit the same body concurrently,
  the losing text is saved as a note "<title> (conflict from <device>)" with
  `conflict_of` pointing at the original. (Obsidian Sync's automatic merging
  is known to duplicate or lose text; a careful three-way merge may come
  later.)
- **Delete wins**: edits to a deleted item are dropped and its id isn't
  reused. Deleting a project deletes everything in it; deleting a task
  deletes its subtasks.

**Settings** (`theme`, `time_zone`, `week_start`) are per user and sync the same way: each
setting has its own clock (latest edit wins), a change takes a change
number from the same sequence as items, pulls include the settings when
they changed after the cursor, pushes may carry a settings change, and
`/sync/events` sends `{"settings": true}`.

**Deletes** remove the rows and leave a marker (id, space, kind, change
number; no content) so devices that were offline learn about them. Markers
older than `PRONTO_TOMBSTONE_DAYS` (default 180) are cleared on start and
daily; a device away longer does one full sync. Restoring deleted things is
each app's job (e.g. the Mac app keeps its own `.trash`).

## API design

Resource-oriented REST under `/api/v1`: `/projects`, `/tasks`, `/events`,
`/notes` (plus `/search`), each with its own typed schema so generated
clients get exact types. Lists take filters, sorting and cursor pagination;
the server applies date rules (which day a task falls on in your time zone)
so every client agrees, but it never shapes screens: Today, Upcoming or a
project page are built by each app from plain lists. With offline sync (M7)
the apps run the same queries on their local copy.

In storage all five kinds are one `items` table (single-table inheritance,
with `CHECK` constraints and partial indexes per kind), because they share
most fields and are queried together (search, project contents, the sync
log). The API and the storage are shaped independently.

## Schema changes

Every schema change ships as a new, numbered migration in `migrations/`,
applied on start, so a deployed database upgrades in place with its data.
(Before M11 the first file was edited in place; since there's a deployed
server with real data, that's no longer done.)

A recreated or restored database has a new sync *epoch*, so devices do one
full sync.

## Auth

- Users with Argon2id password hashes. Failed logins are rate-limited per
  username; unknown users and wrong passwords are indistinguishable.
- Each device gets its own revocable bearer token (`pronto_…`, 256 bits). Only
  its SHA-256 hash is stored. Changing the password logs out other devices.
- Signup is `closed` by default: only the first user can sign up and becomes
  admin; the admin creates other accounts. `PRONTO_SIGNUP=open` allows anyone.
- Signing up creates the user's personal space.
- Invite links to add your partner to a server and a shared space.
- OIDC can come later for people who already run an identity provider.

## Crates

| Crate           | Role                                                            |
|-----------------|-----------------------------------------------------------------|
One crate, `pronto-server` (binary `pronto`):

| Module | Role |
|---|---|
| `api/` | HTTP: routes, auth extraction, parameters, access checks, the OpenAPI spec |
| `content/` | the rules: validation, merging, sync, settings, import/export; `store.rs` holds the SQL |
| `model/` | the data model shared by all of the above: `Kind`, `Status`, `Priority`, `When`, durations |
| `vault/` | the Markdown format (docs/VAULT_FORMAT.md), used only by import/export |
| `accounts.rs`, `auth.rs` | users, devices, spaces; passwords, tokens, login limits |

The apps implement the vault format in their own language (Kotlin, Swift),
following VAULT_FORMAT.md; `vault/` is the server's implementation of it.

## Running one instance (today)

Run **one** Pronto instance per database. Change numbers are correct with
several (the change-log lock), but some checks are not yet: `If-Match`, the
parent/project cycle checks and the per-field merge read first and write
afterwards, protected by an in-process lock. Live events are in-process too.
To run several instances later: make each write one transaction that takes
the database lock before reading (and drop the in-process lock), and send
events through Postgres `LISTEN`/`NOTIFY`.

## Roadmap

Each milestone ends with something usable and tested. Milestones were
renumbered to whole numbers in December 2026; git history and the first
lines of migrations 0002–0004 use the old numbers (M4.5 → M5, M4.6 → M6,
M5 → M7, M6 → M8, M6.5 → M9, M6.6 → M10, M7 → M11, M8 → M12, M8.5 → M13,
M8.6 → M15, M9 → M16, M10 → M17).

### Phase 1: a server you can use with curl

| # | Milestone | Done when |
|---|-----------|-----------|
| M0 | ✅ Foundation: vault format, scanner, server skeleton, Docker | `docker compose up` serves `/api/v1/server` |
| M1 | ✅ Accounts: `pronto.db` + migrations, signup/login, per-device tokens, personal space on signup | Log in from two devices, revoke one |
| M2 | ✅ Content API: index (`index.db`) rebuilt from the vault, CRUD for projects/tasks/events/notes, writes go to Markdown | Create a task with curl, see the `.md` file appear |
| M3 | ✅ Views + search: inbox, today, upcoming, per-project, FTS5 search, filters (the view endpoints became list filters in M6) | "What's due this week?" is one request |
| M4 | ✅ Developer experience: OpenAPI spec, CI (tests + image build), API integration tests | Kotlin/Swift clients generate from the spec |
| M5 | ✅ Hardening: file I/O off the async threads, request ids + logs + timeouts + compression + security headers, ETag / If-Match | Two devices can't silently overwrite each other |
| M6 | ✅ Resource API (`/projects`, `/tasks`, `/events`, `/notes`) with typed schemas, filters and pagination; typed index schema | Clients get exact types and build their own screens |

### Phase 2: multi-device

| # | Milestone | Done when |
|---|-----------|-----------|
| M7 | ✅ Sync: persistent index reconciled on start, change log, per-field clocks (HLC), pull/push, conflict copies for text, SSE events | Offline edits on two devices merge correctly |
| M8 | ✅ First client (Android or macOS) on top of M1–M7 | Daily use on one device + web/curl |
| M9 | ✅ Server stores data in Postgres; files live on the devices; deletes leave markers; user settings; import/export. Decision: [0001](decisions/0001-database-storage.md) | Two devices sync with no files on the server |
| M10 | Hardening after the architecture review: limit concurrent password hashing, end event streams on shutdown, admin password reset, dependency checks in CI, `/readyz`, spec discriminator; then account deletion and data download. Plan: [plans/m10-hardening.md](plans/m10-hardening.md) | The free instance survives a login flood, deploys don't hang, nobody is locked out for good |

### Phase 3: sharing and richer items

| # | Milestone | Done when |
|---|-----------|-----------|
| M11 | ✅ Sharing: shared spaces, members by username with roles (owner, editor, contributor), moving projects between spaces | Your partner edits a shared project |
| M12 | ✅ Recurring tasks and events: `RRULE` as RFC 5545 defines it (the subset Pronto uses, on jiff), one server rule for the next date and for what completing a recurring task does, and **single occurrences**: change or delete only one (stored like iCal's `EXDATE` and `RECURRENCE-ID`), or "this and following". Lists expand occurrences within their date range. Calendar compatibility depends on this: see [plans/m15-calendars.md](plans/m15-calendars.md) | A weekly task comes back for next week when completed; one meeting of a weekly series can be moved or skipped |
| M13 | ✅ Habits: a `habit` kind with a schedule and optional goal, daily check-ins (synced), streaks and stats as server rules. Plan: [plans/m13-habits.md](plans/m13-habits.md) | Check in on the phone, see the streak on the Mac |
| M14 | ✅ Consistency and standards alignment: one time model (local time + IANA zone, ISO 8601 durations, UTC instants), calendar vocabulary (`recurrence_rule`, `recurrence_id`, `uid`), `BYSETPOS`/`RDATE`, internal cleanups. Breaking for apps, once. Plan: [plans/m14-standards.md](plans/m14-standards.md) | Every date and rule maps to iCalendar and JSCalendar without lossy conversions |
| M15 | Calendars: a private feed for Apple and Google Calendar (read-only, `webcal://`), and importing other calendars into Pronto by their iCal address. Plan: [plans/m15-calendars.md](plans/m15-calendars.md) | Pronto items show in Apple and Google Calendar; your Google events show in Pronto |
| M16 | Reminders: stored on items (e.g. "15 minutes before"); each app schedules its own local notifications. No server push for now | A reminder set on the phone rings on the Mac too |
| M17 | Attachments. Needs a storage decision first: Postgres (simple, small files) or EU object storage (photos, PDFs) | A photo on a task syncs to every device |

### Enterprise readiness

Audit log, token lifetime, metrics, SSO, signed releases, and running
several instances: what a company expects before relying on Pronto. Plan:
[plans/enterprise-readiness.md](plans/enterprise-readiness.md).

### Apps

Built in their own repositories, from [CLIENT_GUIDE.md](CLIENT_GUIDE.md):
Android (in progress), macOS (with a local vault it watches, so edits in
Obsidian sync), and web.

### Later

CalDAV (two-way with Apple Calendar and Reminders; see the calendar plan),
three-way merge for note bodies, server push notifications, import from
Todoist. (OIDC login, `/metrics` and several server instances are in the
enterprise readiness plan.)
