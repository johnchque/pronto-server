# Architecture

Pronto is a self-hostable server for tasks, events, notes and habits. It is
the one backend for every app (native Android, native macOS, web), and runs
as one container plus Postgres.

This file explains how it is structured: the data, sharing, writes, sync,
accounts, the code, and the Markdown format the apps keep. Why it is built
this way: [DECISIONS.md](DECISIONS.md). How apps use the API:
[CLIENT_GUIDE.md](CLIENT_GUIDE.md). Running it: [DEPLOY.md](DEPLOY.md).

## Principles

1. **File over app, on your devices.** The Mac and Android apps keep your
   data as plain Markdown files (a *vault*, see [Vault format](#vault-format)),
   so you can open it in Obsidian or any editor. The server is a database
   that keeps every device in sync; it has no files.
2. **Offline-first apps.** Every app keeps a full local copy and syncs. The
   server is the meeting point, not a remote control.
3. **The server holds the rules.** Filters, time zones, search, merging,
   streaks and permissions run on the server, so every app agrees.
4. **Two documented contracts:** the HTTP API ([openapi.json](openapi.json),
   generated from the code) and the vault format.

## Where data lives

```text
Postgres (PRONTO_DATABASE_URL)        THE DATA. Back this up.
  accounts      users, password hashes, device tokens, spaces + members, settings
  items         projects, tasks, events, notes, habits (with full-text search)
  checkins      days a repeating task or a habit was done or skipped
  sync          change log (with delete markers), field clocks, per-device state

Each device                           its own copy: Markdown files (Mac,
                                      Android) or browser storage (web)
```

All five kinds live in one `items` table, with `CHECK` constraints and
indexes per kind. The schema is in `migrations/`, applied on start:
`0001_init.sql` is the baseline, and every change is a new numbered file, so
a deployed database upgrades in place. A recreated or restored database has
a new sync *epoch*, so devices do one full sync.

## Content model

| Kind | What it is |
| --- | --- |
| project | a container with a color, ordered sections, and an overview document in its body. Projects nest. |
| task | something to do: status, priority, start, due, estimated duration, subtasks, repeats (iCalendar `VTODO`) |
| event | something at a time: start, duration, location, repeats (iCalendar `VEVENT`) |
| note | a document: meeting notes, references, anything to keep |
| habit | something done regularly: a schedule, an optional goal, daily check-ins, streaks |

Every item has an id (UUIDv7), a space, a title, tags, a Markdown body, and
`extra`: properties Pronto doesn't interpret (e.g. extra frontmatter from a
device's files), kept as they are. An item belongs to one project or none.

Dates are local time in the item's `time_zone`, or floating without one;
instants (`…_at`) are UTC. A repeating task moves to its next date when it's
done, and records a check-in for the day. A repeating event's occurrences
are computed from its rule; changing one occurrence creates a separate event
that points back to the series.

## Spaces and sharing

A **space** is a group of items with its own members, and the unit of access
control.

- Each user gets a **personal space** on signup. Nobody else can be added to
  it.
- A **shared space** (e.g. "Home") has members, added by username, each with
  a role:
  - `owner`: everything, plus members, roles, renaming and deleting the
    space (a space always keeps an owner);
  - `editor`: create, edit and delete items;
  - `contributor`: create and edit, but not delete, nor move things out.
- **Sharing a project = moving it into a shared space**, with everything in
  it.
- A move leaves two change-log entries: `moved` for the old space, then
  `present` for the new one. Devices that only see the old space remove the
  item; devices that see both keep it. Joining or leaving a space makes the
  user's next pull a full one.
- Deleting a shared space deletes everything in it.

## How a write flows

```text
device ──REST or sync push──▶ server ──▶ one transaction: write the row,
                                           log the change, stamp field clocks
                                      ──▶ tell other devices "pull" (SSE)
other devices ──pull──▶ changed items ──▶ each writes its own files / storage
```

Every write, from the REST API, a sync push or an import, goes through the
same code (`Content`), in one transaction.

## Sync

The protocol from an app's side, step by step, is in
[CLIENT_GUIDE.md](CLIENT_GUIDE.md#6-sync-offline-first-apps). On the server
(`content/sync.rs` for the rules, `api/sync.rs` for HTTP):

- **Pull** (`GET /sync?cursor=`): items changed since the cursor, in their
  current state, plus deleted ids. The change log keeps only each item's
  latest change, so a device away for a month gets one entry per changed
  item. A cursor the server can't continue (no cursor, a restored database,
  changed spaces, one older than the delete markers) gives `reset: true` and
  a full snapshot.
- **Push** (`POST /sync`): numbered mutations, each with the time the edit
  was made. Each gets its own result; invalid ones are rejected without
  blocking the rest. Retries apply once.
- **Events** (`GET /sync/events`): a Server-Sent Events stream saying "pull
  now".
- **Ordering:** every write takes an advisory lock before drawing its change
  number, so pulls never skip a change.
- **Conflicts:** per field, latest edit wins, by hybrid logical clock
  (`content/hlc.rs`). Edits through REST are stamped with the server's clock;
  device clocks more than 60 s ahead are pulled back. When two devices edit
  the same body, the losing text becomes a note
  `<title> (conflict from <device>)`. Edits to a deleted item are dropped.
- **Settings** (`theme`, `time_zone`, `week_start`) are per user and sync the
  same way, one clock per setting.
- **Deletes** remove the row and leave a marker (no content). Markers older
  than `PRONTO_TOMBSTONE_DAYS` (180) are cleared on start and daily.
  Deleting a project deletes everything in it; deleting a task deletes its
  subtasks.

## Accounts

- Passwords are hashed with Argon2id, with at most 2 checks at once. Failed
  logins are limited per username, and an unknown user looks the same as a
  wrong password.
- Each device gets its own revocable token (`pronto_…`, 256 bits); only its
  SHA-256 hash is stored. Changing the password logs out the other devices.
- Signup is `closed` by default: the first user signs up and becomes admin,
  and the admin creates the other accounts. `PRONTO_SIGNUP=open` lets anyone
  sign up.

## Code

One crate, `crates/pronto-server` (the `pronto` binary):

```text
src/api/             HTTP only: routes, auth, parameters, access checks, the OpenAPI spec
src/content/         the rules: validation, merging, sync, recurrence, streaks,
                     settings, import/export. No HTTP. Item SQL is in store.rs.
src/model/           the data model: Kind, Status, Priority, When, durations, recurrence rules
src/vault/           the Markdown format, used only by import/export. No HTTP, no database.
src/accounts.rs      users, devices, spaces
src/auth.rs          passwords, tokens, login limits
migrations/          the database schema
tests/               integration tests through HTTP
```

Dependencies point down only: `api` → `content` → `vault` → `model`.
`model` depends on nothing else in the crate.

The apps implement the vault format in their own language (Kotlin, Swift);
`vault/` is the server's implementation, and its tests are useful examples.

## Running one instance

Run **one** Pronto instance per database. Change numbers are correct with
several, but some checks (`If-Match`, cycle checks, the per-field merge) and
the live events are in-process. See [DECISIONS.md](DECISIONS.md) (18).

## Vault format

How Pronto data looks as Markdown files: in the apps' local copies and in
`pronto export` / `pronto import`. This is the contract for every app that
keeps files, so a vault written by one app reads correctly in another and in
a text editor. It reads naturally in Obsidian (properties work with Bases
and Dataview).

### Layout

```text
vault/
  <space>/                       one folder per space
    Inbox/                       default home for items without a project
      Call dentist.md
    work/                        a project folder…
      _project.md                …because this file has `type: project`
      Fix login bug.md           task in project "Work"
      Sprint review.md           event in project "Work"
      Docs/Architecture.md       note in project "Work" (any depth)
      website/                   nested project
        _project.md
        Launch.md
    attachments/…                non-Markdown files are kept, not read
```

- A **project** is a Markdown file with `type: project`. Its folder is the
  project folder; its frontmatter holds the project's properties, and its
  body is the project's overview. Pronto names it `_project.md`, but any name
  works (e.g. a folder note `Home/Home.md`).
- A new project's folder is a **slug** of its title (`Trip to Lisbon` →
  `trip-to-lisbon`, clashes → `trip-to-lisbon-2`). It keeps that name when
  the project is renamed. Moving a project into another one moves its
  folder.
- An item belongs to the **nearest project folder above it**, or to no
  project. Pronto puts new items without a project in `Inbox/`, but files can
  go anywhere. Moving a file between project folders moves the item.
- Folders and files starting with `.` (`.obsidian`, `.git`, `.trash`) are
  ignored.
- When an app deletes an item, it moves the file (or a project's folder) to
  `<space>/.trash/`, like Obsidian, so it can be restored.
- An app adds an `id` to files that have none (touching only that line). If
  two files share an id, the oldest keeps it and the copy gets a new one.

### Files

UTF-8 Markdown, optionally starting with YAML frontmatter between `---`
lines.

```markdown
---
id: 0193a1f2-7c4e-7b3a-9d10-5f2e8c1a4b6d
type: task
status: todo
priority: high
due: 2026-12-05
start: 2026-12-04T09:00:00
estimated_duration: 1h30m
tags:
  - errands
created_at: 2026-12-02T22:40:00Z
---
Bring the insurance card.

- [ ] checklist items in the body are just Markdown
```

**Title.** A project's title is its `title` property (Pronto always writes
it), else the folder name. For other items it's the **file name** without
`.md`, and renaming the item renames the file. Characters that can't be in
file names (`/ \ : * ? " < > | # ^ [ ]`) are replaced; if that changes the
title, the real one is kept in a `title` property. Two items with the same
title in one folder get `Title (2).md`.

### Properties

Names follow the API. Files written before M14 used older names
(`scheduled`, `timezone`, `repeat`, `repeat_from`, `occurrence`, `skip`,
`completed`, `created`, a task's `duration`, an event's inclusive `end`):
they are still read, and Pronto writes the new names.

| Property | Applies to | Value |
| --- | --- | --- |
| `id` | all | UUID (v7 when made by Pronto). Missing → an app assigns one and writes it back; `pronto import`, which never writes, derives one from the file's path. |
| `type` | all | `project` · `task` · `event` · `note` · `habit`. Missing → `note`. |
| `title` | all | Always for projects; otherwise only when the file name can't hold the title. |
| `status` | task | `todo` (default) · `done` · `cancelled` |
| `priority` | task | `urgent` · `high` · `medium` · `low`. Missing → none. |
| `start` | task, event | a date (all day) or local date-time. Tasks: when you plan to work on it. |
| `due` | task | the deadline (date or local date-time) |
| `time_zone` | task, event | IANA zone, e.g. `Europe/Berlin`. Missing → floating local time. |
| `duration` | event | `1h`, `90m`, `3d`, or ISO 8601 (`PT1H30M`). The end is `start + duration`. Missing → a day for all-day events, else zero. |
| `estimated_duration` | task | `45m`, `2h`, `1h30m` (a plain number is minutes; at most a week) |
| `completed_at` | task | when it was done or cancelled (`…Z`) |
| `recurrence_rule` | task, event | an iCalendar RRULE, e.g. `FREQ=WEEKLY;BYDAY=MO`. A repeating task needs `start` or `due`. |
| `recurrence_from` | task | `schedule` (default) · `completion`: the next date counts from the day it was done |
| `recurrence_id` | task, event | Repeating task: the rule date the open task stands for. Changed occurrence of an event: the original start it replaces. |
| `excluded_recurrence_ids` | event | starts of a repeating event that don't happen (iCal EXDATE) |
| `recurrence_dates` | event | extra one-off occurrences (iCal RDATE) |
| `series` | event | `id` of the repeating event this one changes one occurrence of |
| `uid` | task, event | the iCalendar UID, when it isn't the `id` (items from other calendars) |
| `done`, `skipped` | task | repeating task: days it was done or skipped, e.g. `[2027-01-04, 2027-01-11]` |
| `parent` | task | `id` of the parent task (subtasks) |
| `section` | task, event, note, habit | section name inside the project |
| `location` | event | free text |
| `color` | project | `#RRGGBB` |
| `sections` | project | section names, in display order |
| `tags` | all | list of strings (Obsidian `tags`) |
| `created_at` | all | when it was created (`…Z`) |
| `habit` | habit | the schedule: an RRULE or times per period (`3/week`, `10/month`). Missing → daily. |
| `goal`, `unit` | habit | an amount per day and its unit, e.g. `8` `glasses` |
| `starts` | habit | the first day it counts. Missing → `created_at`, else the first logged day. |
| `archived` | habit | `true`: paused or finished; kept, never due |

**Unknown properties are kept** when Pronto rewrites a file, so you can add
your own.

**Dates:** `2026-12-05` (all day); `2026-12-05T09:00:00` (local, in
`time_zone`, floating without one; `…T09:00` is read too); instants
`2026-12-02T22:40:00Z`. An instant written by hand in `start` or `due` is
read as local time in `time_zone` (UTC if the file has none).

### Body

Free Markdown: the description of a task or event, the document itself for
notes and projects. A habit's check-ins are a `## Log` section at the end of
its body, one line per day, oldest first: `done` or `skipped`, an optional
amount, and an optional note after a colon.

```markdown
---
type: habit
habit: 3/week
goal: 30
unit: minutes
starts: 2026-11-30
---
Easy pace, after work.

## Log
- 2026-11-30 done 35: by the river
- 2026-12-02 skipped: sick
- 2026-12-03 done
```

If a log line can't be read, import leaves the whole log in the body
(nothing is lost) and reports the line.

### Import and export

`pronto export` writes everything (or one user's spaces) as a vault, ready
for Obsidian or a backup; `pronto import` loads a vault into a user's
personal space.

```sh
pronto export ./backup/2026-12-05                 # all spaces; the folder must be new or empty
pronto export ./mine --user john                  # one user's spaces
pronto import ./my-vault --user john              # the account must exist (sign up first)

# with Docker Compose (give the container your user when it writes to your disk)
docker compose run --rm -v ./my-vault:/vault:ro pronto import /vault --user john
docker compose run --rm --user "$(id -u):$(id -g)" -v ./backup:/backup pronto export /backup/2026-12-05
```

- Import only reads. Ids in the files are kept; files without one (and
  copies sharing one) get an id derived from their path, so importing the
  same folder again updates those items instead of duplicating them.
- Every top-level folder is read as a space, and all of them go into the
  user's personal space.
- Files that can't be imported (broken YAML, an event without `start`, an id
  that was deleted or belongs to someone else) are listed and skipped.
  Properties that don't apply to an item's kind are kept in `extra`.
- Export puts projects in folders and other items in their project's folder
  or `Inbox/`. Exporting the same data twice gives the same files.
