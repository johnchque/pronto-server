# Client guide

Everything an app (Android, macOS, web, CLI) needs to talk to a Pronto
server correctly. The exact types are in [openapi.json](openapi.json); this
guide explains how to *use* them. Server internals are in ARCHITECTURE.md;
an app doesn't need them.

> **Stability:** the API is pre-1.0 and can still change. Changes are listed
> at the end of this file. `GET /api/v1/server` returns `api: 1`; a different
> number means an incompatible server.

## 1. Basics

- **Base URL:** whatever the user types, e.g. `https://pronto.example.eu`.
  Every path below is under `/api/v1`.
- **JSON** everywhere, UTF-8. Send `content-type: application/json` with
  bodies.
- **Auth:** `Authorization: Bearer <token>` on every request except
  `/server`, `/auth/signup` and `/auth/login`.
- **Errors** always look like
  `{"error": {"code": "invalid_credentials", "message": "…"}}`. Branch on
  `code` (stable); show `message` only as a fallback (it may change).
- **Request IDs:** every response has `x-request-id`. Send your own (e.g. a
  UUID) to match app logs with server logs.
- **Generate the client** from `openapi.json` instead of writing models by
  hand, e.g. for Android:
  ```sh
  npx @openapitools/openapi-generator-cli generate -i openapi.json -g kotlin \
    -o out --additional-properties=serializationLibrary=kotlinx_serialization,packageName=app.pronto.api
  ```
  For Swift, Apple's `swift-openapi-generator` works with the same file.

| Status | Meaning | What the app should do |
|---|---|---|
| 400 | Invalid input (`invalid_body`, `invalid_query`, `title_required`, …) | Show the problem; don't retry unchanged |
| 401 | Token missing, revoked or invalid | Go to login (the device was logged out) |
| 403 | Not allowed (`admin_only`, `signup_closed`, `owner_only`, `delete_not_allowed`, wrong current password) | Explain |
| 404 | Doesn't exist **or isn't yours** | Treat as gone |
| 409 | `username_taken`, `already_member`, `last_owner` | Explain |
| 412 | `edit_conflict`: the item changed since you loaded it | Reload it, show the latest version |
| 413 | `payload_too_large`: request body too big (a sync push over 16 MB) | Send fewer mutations at once |
| 429 | `too_many_attempts` (login), with `Retry-After` seconds | Wait |
| 503 | `busy` (too many logins at once), with `Retry-After` seconds | Wait, then retry |
| 5xx / network | Server or connection problem | Retry later; offline-first apps just keep queueing |

## 2. Connecting and accounts

1. `GET /server` → `{name: "pronto", version, api, signup, setup_required}`.
   Check `name == "pronto"` and `api == 1`.
   - `setup_required: true`: no account exists yet. Signup is allowed now,
     **even when `signup` is `closed`**: offer to create the first account,
     which becomes the admin.
   - `signup: "closed"` and `setup_required: false`: only the admin can
     create accounts (`POST /admin/users`); show login only. A signup
     attempt answers `403 signup_closed`.
   - `signup: "open"`: anyone can sign up.
2. `POST /auth/signup` or `POST /auth/login` with
   `{username, password, device_name}` → `{token, device, user}`.
   - Use a recognizable `device_name` ("Pixel 9", "MacBook"). It appears in
     the device list and in conflict copies.
   - **The token is shown once.** Store it securely: Android Keystore /
     EncryptedSharedPreferences, macOS Keychain.
   - Rules: username 3–32 characters (`a-z 0-9 _ -`, lowercased); password
     at least 8 characters.
3. **One token = one device.** The device id (`device.id`) is your device's
   identity for sync. Logging out (`POST /auth/logout`) revokes it; logging
   in again creates a new device.
4. `GET /me` → `{user, spaces}`. Each space is `{id, name, role, personal}`;
   your personal space comes first. Every item has a `space_id`.

Other account endpoints: `GET /devices`, `DELETE /devices/{id}` (log a lost
phone out), `POST /me/password` (logs out every other device), and
`GET/POST /admin/users` for admins.

**Settings** are per person and the same on every device:

- `GET /me/settings` → `{theme, time_zone, week_start, updated_at, etag}`.
  - `theme`: `system` (default; follow the device), `light` or `dark`.
  - `time_zone`: an IANA name (`Europe/Berlin`), or `null` when not set.
  - `week_start`: `monday` (default) or `sunday`: for "times a week"
    habits, and your week views.
- `PATCH /me/settings` with `{theme?, time_zone?, week_start?}`. Absent keeps a setting;
  `null` puts it back to the default. `If-Match` works as for items.
  Unknown zones are `400 invalid_time_zone`.
- Offline, change settings locally and send them with your next push (see
  Sync). Other devices get them in their next pull.
- Apply `theme` to the UI. When `time_zone` is `null`, use the device's zone.

## 3. The data

Five kinds of item, each with its own endpoints and type. Tasks and events
follow iCalendar (RFC 5545: `VTODO`, `VEVENT`), with field names from its
JSON form, JSCalendar (RFC 8984):

| Kind | Endpoints | Own fields |
|---|---|---|
| Project | `/projects` | `project_id` (parent project, for nesting), `color` (`#RRGGBB`), `sections` (ordered names) |
| Task | `/tasks` | `project_id`, `parent_id` (subtasks), `section`, `status` (`todo`/`done`/`cancelled`), `priority` (`low`/`medium`/`high`/`urgent`), `start`, `due`, `time_zone`, `estimated_duration`, `completed_at`, `recurrence_rule`, `recurrence_from`, `recurrence_id`, `uid` |
| Event | `/events` | `project_id`, `section`, `start` (required), `duration`, `time_zone`, `location`, `recurrence_rule`, `excluded_recurrence_ids`, `recurrence_dates`, `series_id`, `recurrence_id`, `uid` |
| Note | `/notes` | `project_id`, `section` |
| Habit | `/habits` | `project_id`, `section`, `recurrence_rule` or `times`+`period`, `goal`, `unit`, `starts_on`, `archived` (see "Habits") |

Every item also has `id` (UUID), `space_id`, `title`, `tags`, `extra`
(custom properties, any JSON), `created_at`, `updated_at`, `etag`, and
`body` (Markdown; only on single items, in sync, or with `include=body`).

### Dates and times

One naming rule: **`_at` is an instant in UTC** (`created_at`,
`completed_at`, `updated_at`: `2026-12-05T08:00:00Z`), **`_on` is a date**
(`starts_on`), and **no suffix is local** (`start`, `due`): an ISO 8601 date
or local date-time, read in the item's `time_zone`.

| Value | Example | Meaning |
|---|---|---|
| Date | `2026-12-05` | All day |
| Local date-time | `2026-12-05T09:00:00` | 09:00 in `time_zone`; with no `time_zone`, *floating*: 09:00 wherever the user is (most tasks) |
| Duration | `PT45M`, `PT1H30M`, `P1D`, `P3D` | ISO 8601, days and time only |

- **`time_zone`** is an IANA name (`Europe/Berlin`), stored in its canonical
  spelling. Use it for anything tied to a place (a meeting in Berlin);
  leave it `null` for floating times. Zoned times are shown in the viewer's
  zone; floating ones as they are.
- **Writes may send an instant** (`2026-12-05T08:00:00Z`, `…+01:00`) for
  `start` and `due`: it becomes local time in the item's `time_zone`, or, if
  it has none, in your `time_zone` setting (else UTC), which the item then
  takes, so the moment stays right. Responses always show local time.
- **A task's date** is `start` if set (when you plan to do it), else `due`
  (the deadline). A task is *overdue* when that date is before today.
- **An event** lasts from `start` for `duration`; the end is exclusive, as in
  iCalendar (`start: 2026-12-03`, `duration: P3D` is the 3rd, 4th and 5th).
  Without a duration an all-day event lasts a day (`P1D`) and a timed one is
  a moment (`PT0S`); responses always include it. An event covers every
  day it touches.
- **A task's length** is `estimated_duration` (PT1M–P7D), optional. With a
  `start` time, draw the task from `start` to `start + estimated_duration`;
  without a time it's an estimate. When it's `null`, use the app's own
  default (e.g. 15 minutes) for display, and don't send that default back:
  `null` means "not set".
- **`uid`** is the iCalendar `UID`: the `id` as text, unless the item came
  from another calendar (set it on create; it can't change).

**Rules the server enforces** (respond to the error codes):
- `title` is required and at most 500 characters.
- Events need a `start`.
- Durations: `estimated_duration` PT1M–P7D, `duration` up to P366D
  (`invalid_duration`); unknown zones are `invalid_time_zone`.
- `recurrence_rule` is an iCalendar RRULE like `FREQ=WEEKLY;BYDAY=MO`
  (`invalid_recurrence_rule` otherwise; see "Repeating tasks and events").
  The server stores it in canonical form (with `UNTIL` in the form the start
  needs), so read it back after writing.
- A repeating task needs `start` or `due` (`recurrence_needs_date`).
- Subtasks' parents must be tasks, and cycles are rejected (`parent_cycle`,
  `project_cycle`).
- Unknown fields are rejected (`invalid_body`), so a typo never passes
  silently.

**Completing a task:** set `status: "done"`. The server stamps
`completed_at`; setting `todo` clears it. A repeating task works
differently; see below.

### Repeating tasks and events

`recurrence_rule` is an iCalendar RRULE (RFC 5545), the same as Apple and
Google Calendar use. Supported: `FREQ` (`DAILY`, `WEEKLY`, `MONTHLY`,
`YEARLY`), `INTERVAL`, `COUNT` or `UNTIL`, `BYDAY` (`MO`, `1MO`, `-1FR`),
`BYMONTHDAY` (`15`, `-1`), `BYMONTH`, `BYSETPOS` (`-1`: the last of the
matching days), `WKST`. Anything else gets `invalid_recurrence_rule`. Rules
run in local time: a date repeats as dates, a time at that wall-clock time
(09:00 stays 09:00 across daylight saving time).

**A repeating task is one task that moves on.**
- `recurrence_id` is the rule date the open task stands for. The server sets
  it (from `start`, else `due`) and re-anchors it when `recurrence_rule`
  changes.
- Moving `start`/`due` moves only this occurrence: completing it goes to the
  next date of the rule, not a week after the moved date.
- Completing it (`status: "done"`) or skipping it (`status: "cancelled"`)
  records a **check-in** for that day and moves the task to the next
  occurrence: it comes back as `status: "todo"`, `completed_at: null`, with
  a new `start` (or `due`), and `due` shifted by the same number of days.
  When the rule has ended (`COUNT`, `UNTIL`), the task stays completed.
- `recurrence_from`: `schedule` (default) follows the rule; `completion`
  counts from the day it was done (e.g. `FREQ=DAILY;INTERVAL=3`: three days
  after you last watered the plants).
- **Send `recurrence_id` with the status**, especially from sync:
  `{"status": "done", "recurrence_id": "2027-01-04"}`. Two devices
  completing the same occurrence then move the task on once, not twice. A
  `recurrence_id` before the current one records that day without moving the
  task (a late tick). `recurrence_id` without `status` gets
  `recurrence_id_needs_status`.
- After completing, show the task the server returns (or the next pull).
  Offline, you may move it on locally; the pull corrects it.
- History: `GET /tasks/{id}/checkins?from&to` → `[{id, item_id, day, state:
  done|skipped, by_user, recorded_at, …}]`, oldest first. Correct it with
  `PUT`/`DELETE /tasks/{id}/checkins/{day}` (doesn't move the task). A
  check-in's `id` is derived from the task and day, so it's the same on
  every device.
- `GET /tasks/{id}/occurrences?to=<day>&limit=`: the next dates (the current
  one first), e.g. to draw an "Upcoming" view. A task counted from
  completion has only its current one.

**A repeating event is a series.**
- In lists with `from`/`to`, the server **expands** it: one entry per
  occurrence in the range, all with the series' `id`, each with its own
  `start` and `recurrence_id` (its original start), and the series'
  `duration`. Without a range, and in sync, you get the series as stored:
  expand it locally for your calendar the same way.
- `excluded_recurrence_ids`: original starts of occurrences that don't
  happen (iCal `EXDATE`). `recurrence_dates`: extra one-off occurrences
  (iCal `RDATE`). Sending either replaces the list.
- To change one occurrence, create an **override**: `POST /events` with
  `series_id` (the series) and `recurrence_id` (the original start it
  replaces) plus the event's fields (`start`, `title`, …). Lists show the
  override instead of that occurrence. It's a normal event you can edit or
  delete (deleting brings the original back), but its `series_id` and
  `recurrence_id` can't change (`invalid_override`). Deleting the series
  deletes its overrides.
- To change "this and following", end the series (`UNTIL`) and create a new
  one.

### Habits

A habit is something to do regularly ("Drink water", "Run"), tracked day by
day with **check-ins**. The server owns the rules (what's due, streaks), so
every app shows the same numbers; draw them however you like.

- **Schedule**, exactly one: `recurrence_rule`, an RRULE for "on certain days"
  (`FREQ=WEEKLY;BYDAY=MO,WE,FR`), or `times` + `period` for "3 a week" or
  "10 a month", on any days. A new habit without one is daily. To switch,
  clear the other in the same change: `{"times": 3, "period": "week",
  "recurrence_rule": null}`. Errors: `invalid_habit`, `invalid_recurrence_rule`.
- **Goal** (optional): `goal` per day with a `unit` ("8 glasses"). A day is
  done when its check-in reaches the goal; a smaller `amount` is *partial*.
  `done` without an amount counts as done.
- `starts_on`: the first day it counts. **Send the user's today** when
  creating (the default is today in UTC). `archived: true` pauses or ends
  it: kept with its history, never due.
- **Check-ins**, one per habit and day:
  - `PUT /habits/{id}/checkins/{day}` with `{state: done|skipped, amount?,
    note?}` sets the day (replacing it). `day` is the calendar day where the
    user is. `skipped` is a rest day (sick, travelling): it doesn't break
    the streak. A day more than one day ahead of UTC is
    `checkin_in_future`.
  - `DELETE /habits/{id}/checkins/{day}` removes it (contributors: only
    their own, else `403 delete_not_allowed`).
  - `GET /habits/{id}/checkins?from&to` for a calendar.
  - In a shared space, there's one check-in per day, whoever did it
    (`by_user`).
- **Today:** `GET /habits/due?time_zone=<zone>` (or `day=`) → `{day, items: [{habit,
  checkin, progress}]}`: the habits due that day, with that day's check-in
  (a habit done today still shows, ticked). `progress` is `{done, target}`
  for "times per period" habits: the target drops with skipped days.
- **Stats:** `GET /habits/{id}/stats?time_zone=&from=&to=` → `current_streak`,
  `longest_streak`, `streak_unit` (`day`, or `week`/`month` for "times per
  period"), and for the range `done`, `partial`, `skipped`, `missed`,
  `rate` (done ÷ (done + missed), `null` if nothing was due). Today (the
  current period) doesn't break a streak until it's over.
- **Offline:** push check-ins as mutations with `kind: "checkin"`, `op:
  "update"` (set) or `"delete"`, `item_id` = the check-in id (UUIDv5 of
  `"{item_id}/{day}"` in namespace `1c4e7b2a-9f30-4d61-8a5e-0b7c2d94e613`),
  and `fields` = `{item_id, day, state, amount?, note?}` (`CheckinFields`). The
  same works for a repeating task's check-ins.
  The latest edit of a day wins, like an item field. Compute streaks
  locally with the rules above while offline, and trust the server's once
  online.

### Sharing (spaces)

Every item lives in a **space** (`space_id`). `GET /me` lists yours, each
with your `role` and `personal`.

- Your **personal space** is private, always. To share, create a **shared
  space** and move projects into it.
- Roles in a shared space:
  - `owner`: everything, plus members, roles, renaming and deleting the space;
  - `editor`: create, edit and delete;
  - `contributor`: create and edit; deleting, or moving something out of
    the space, answers `403 delete_not_allowed`. Hide those actions for them.

| Request | |
|---|---|
| `POST /spaces` `{name}` | Create a shared space; you're its owner |
| `GET /spaces/{id}` | `{id, name, personal, role, members: [{user_id, username, display_name, role}]}` |
| `PATCH /spaces/{id}` `{name}` | Rename (owners) |
| `DELETE /spaces/{id}` | Delete it **with everything in it** (owners) |
| `POST /spaces/{id}/members` `{username, role}` | Add an existing account (owners); `400 unknown_user`, `409 already_member` |
| `PATCH /spaces/{id}/members/{user_id}` `{role}` | Change a role (owners) |
| `DELETE /spaces/{id}/members/{user_id}` | Remove someone (owners), or leave (your own id) |

A space always keeps an owner (`409 last_owner`). Personal spaces can't get
members (`400 personal_space`).

**Moving** an item: `PATCH` it with `{"space_id": "…"}` (or a sync `update`
with that field). It takes everything under it along: a project's contents,
a task's subtasks. Something inside a project or under a task can't move on
its own (`400 move_with_parent`) unless the same change sets `project_id` or
`parent_id` to null. A space you're not in answers `404`.

**What your device sees:**
- Joining or leaving a space, or a role change, makes your next pull a full
  sync (`reset: true`). The event stream says `{"spaces": true}`.
- An item moved out of all your spaces arrives in `deleted`: remove it
  locally. Moved between two of your spaces, it arrives in `changed` with
  its new `space_id` (never also in `deleted`).
- Keep the local copy per space, e.g. one folder per space in your vault
  (see VAULT_FORMAT.md), so moving a project moves its folder.

## 4. Reading: lists, filters, screens

`GET /{collection}` returns `{items, next_cursor}`. Pass `next_cursor` back as
`cursor` until it's `null` (`limit` 1–500, default 100).

| Parameter | Collections | Notes |
|---|---|---|
| `space_id` | all | default: all your spaces |
| `project_id` | all | an id, or `none` (no project; for projects: top level) |
| `section` | tasks, events, notes | a name, or `none` |
| `parent_id` | tasks | an id, or `none` (top-level tasks) |
| `status`, `priority` | tasks | |
| `tag` | all | case-insensitive, `#` optional |
| `from`, `to` | tasks, events | inclusive days. Tasks: by the task's date (undated ones excluded). Events: those covering any day in the range; repeating events once per occurrence |
| `time_zone` | tasks, events | IANA zone (`Europe/Berlin`). Without it: your `time_zone` setting, else UTC. **Send the zone your screens use**, so a traveller's phone and the server agree |
| `sort` | tasks: `date` (default), `priority`, `created`, `title`; notes: `title`, `updated` | |
| `include=body` | all | add Markdown bodies |

**The server returns lists; the app decides the screens:**

| Screen | Requests |
|---|---|
| Inbox | `GET /tasks?status=todo&project_id=none` |
| Today | `GET /tasks?status=todo&to=<today>&time_zone=<zone>`: split into overdue (date < today) and today; plus `GET /events?from=<today>&to=<today>&time_zone=<zone>` |
| Upcoming (2 weeks) | tasks `status=todo&to=<today+13>`, events `from=<today>&to=<today+13>`, grouped by day |
| Project page | `GET /projects/{id}` (overview in `body`), then tasks/events/notes/projects with `project_id={id}`; group by `section` in the order of `project.sections` (unlisted sections after, unsectioned first) |
| Search | `GET /search?q=…` → `[{item, snippet}]`, where `item` has a `kind` field to pick the type and `snippet` marks matches with `<mark>…</mark>` |

An **offline-first app runs these same queries on its local copy** (section
5) and only uses the REST lists when it has no local data.

## 5. Writing

**Online (REST):**
- `POST /{collection}` with `{title, …fields, space_id?}` creates an item.
  Without `space_id` it goes to the project's space, else your personal
  space.
- `PATCH /{collection}/{id}` changes fields: absent fields are kept, `null`
  clears.
- `DELETE /{collection}/{id}` deletes.

**Conflict safety:** single-item responses carry `ETag: "<etag>"` (also the
`etag` field).
- Send it back as `If-Match` on `PATCH`/`DELETE`. If someone changed the item
  meanwhile (e.g. on another device) you get
  `412 edit_conflict` instead of overwriting their change: reload and show it.
- `GET` with `If-None-Match` answers `304` when unchanged.

**Offline-first apps write through sync instead** (next section), which
merges instead of refusing.

## 6. Sync (offline-first apps)

The app keeps a full local copy, works offline, and syncs in the background.
Three endpoints:

- `GET /sync?cursor=&limit=` → `{reset, changed, deleted, cursor, has_more,
  last_mutation_id, clock, settings}`
- `POST /sync` with `{mutations: [...], settings?}` → `{results, settings,
  last_mutation_id, clock}`
- `GET /sync/events`: a Server-Sent Events stream; a `changes` event means
  "pull now"

### Local storage

- **items:** the latest known server state of every item (any kind), keyed
  by `id`, including `body` and `etag`. Your screens query this.
- **outbox:** pending mutations, in order.
- **sync state:** `cursor`, the next mutation id (starts at 1, per device,
  never reused), your HLC state (`last_ms`, `counter`), and `seen` (the
  server `clock` from the last pull).
- **settings:** the last known `theme`, `time_zone` and `week_start`, plus any local change
  not pushed yet (with the HLC time it was made).

### Making an edit

1. Apply it to local `items` right away, so the UI updates instantly.
2. Append a mutation to the outbox:
   ```json
   { "id": 42, "op": "update", "kind": "task", "item_id": "…",
     "at": "<hlc.now()>", "seen": "<last server clock>",
     "fields": { "priority": "high" } }
   ```
   - `op`: `create` (fields as in `CreateTask` and the like, `title`
     required; optional `space_id`), `update` (fields as in `TaskPatch`;
     **only the fields the user changed**, because that's what lets
     concurrent edits merge), or `delete` (no fields).
   - New items get an id made on the device: **UUIDv7**.
   - `at` is when the edit was made, from your hybrid logical clock (below),
     not when it's sent.
3. Trigger a sync (debounced, e.g. 1–2 s).

### A sync round

1. **Push** the outbox in order, at most 500 per request. Each mutation gets a
   result:
   - `applied`: written
   - `partial`: some fields had newer edits; their names are in `ignored`
   - `superseded`: every field had a newer edit, nothing written
   - `deleted`: the item was deleted elsewhere; the delete wins
   - `duplicate`: applied earlier (this was a retry)
   - `rejected`: invalid, see `error`; log it and drop it, since the pull
     brings the true state

   On a network error or 5xx, keep everything and retry later: pushing again
   is safe.

   A push body may be up to 16 MB. If you get `413 payload_too_large`, send
   fewer mutations
   per request (e.g. halve the batch) and continue.

   A pending settings change goes in the same request:
   `"settings": {"at": "<hlc>", "fields": {"theme": "dark"}}`. Its result is
   in `settings`: `applied`, `partial` or `superseded` (names in `ignored`),
   or `rejected` (see `error`). Like item fields, the latest edit wins per
   setting, and sending it again is harmless. Clear the pending change once
   you have a result.
2. **Pull** with your cursor, repeating while `has_more`:
   - `reset: true`: replace all local items with the snapshot (the following
     pages continue it). This happens on first sync, when your spaces
     changed, after the server's database was restored, or when your cursor
     is older than the server keeps delete markers (180 days by default).
   - Upsert every item in `changed` (pick the type by `kind`), upsert every
     check-in in `checkins` (by `id`), and remove every id in `deleted`
     (its `kind` says whether it's an item or a `checkin`).
   - If `settings` isn't `null`, store it (it's always there on a full sync).
   - Save `cursor`.
3. **Drop** outbox entries with id ≤ `last_mutation_id`.
4. **Re-apply** the remaining outbox entries on top of the pulled state
   (edits made during the round), so the UI keeps showing them.
5. **Clock:** call `hlc.receive(clock)` and store `clock` as `seen`.

**When to sync:** on app start and foreground, after local edits (debounced),
on each `changes` event, and every few minutes as a fallback.

**Events:**
- Connect `GET /sync/events` with the `Authorization` header (OkHttp's SSE or
  Ktor on Android, `URLSession` bytes on macOS).
- Reconnect with backoff when it drops.
- Every event is named `changes`. Its `data` is a JSON object, the
  `SyncEvent` schema in the spec: `{"space_id": "…"}` (items changed),
  `{"settings": true}`, or `{}` (the server fell behind and can't say what).
  Lines starting with `:` are keep-alives; ignore them. Whatever the
  payload, just pull.

### How conflicts resolve (so the UI can match)

- **Per field, the later edit wins**, by `at`, whichever device syncs first.
  Edits to different fields of the same item all survive.
- **Text is never lost:** if two devices changed the same `body`, the losing
  text arrives as a new **note** titled `<title> (conflict from <device>)`,
  with `extra.conflict_of` = the original's id. Consider surfacing these
  ("1 conflict to review").
- **Delete wins** over concurrent edits.
- The server pulls back timestamps more than 60 s ahead of its own clock,
  so a wrong phone clock can't win forever.

### Hybrid logical clock (HLC)

Format: `<unix ms, 16 digits>-<counter, 4 digits>-<node>`, e.g.
`0001764720000000-0000-<device id>`. Values compare as plain strings. Use
your device id as `node`.

```kotlin
class Hlc(private val node: String, var lastMs: Long = 0, var counter: Int = 0) {
    @Synchronized fun now(): String {
        val wall = System.currentTimeMillis()
        if (wall > lastMs) { lastMs = wall; counter = 0 } else counter++
        return format(lastMs, counter)
    }
    @Synchronized fun receive(remote: String) {          // after each sync
        val (ms, c) = remote.split("-", limit = 3).let { it[0].toLong() to it[1].toInt() }
        if (ms > lastMs || (ms == lastMs && c > counter)) { lastMs = ms; counter = c }
    }
    // Locale.ROOT: some locales would otherwise write non-ASCII digits.
    private fun format(ms: Long, c: Int) = String.format(java.util.Locale.ROOT, "%016d-%04d-%s", ms, c, node)
}
```
Persist `lastMs` and `counter` so the clock never goes backwards across app
restarts.

## 7. Testing against a server

```sh
# in the server repo
docker compose -f compose.dev.yaml up -d   # Postgres on localhost:5433
PRONTO_DATABASE_URL=postgres://pronto:pronto@localhost:5433/pronto \
  cargo run -p pronto-server               # http://localhost:8080
node examples/showcase/serve.mjs           # optional web UI on :5173 to compare
```

- The Android emulator reaches the host at `http://10.0.2.2:8080`. Allow
  cleartext HTTP for that host in debug builds only.
- Real deployments use HTTPS.
- To start from scratch: `docker compose -f compose.dev.yaml down -v`, then
  up again.

## 8. Not there yet

- **Reminders** (M16) and **attachments** (M17).

## Changes

Newest first. Server work that changes anything above must add an entry.

- **M14 (standards alignment), breaking.** Dates and recurrence follow
  iCalendar, with JSCalendar's names (see "Dates and times"). Update every
  model at once:
  - **Times are local.** `start`/`due` are a date or a local date-time
    (always with seconds: `2026-12-05T09:00:00`), read in the item's new
    `time_zone`; no offsets in responses. Writes may still send an instant
    (`…Z`), which becomes local time in `time_zone` (or your setting).
    Existing items were converted; ones that had offsets got a `time_zone`.
  - **Renamed fields:** tasks `scheduled` → `start`, `duration_minutes`
    (number) → `estimated_duration` (ISO 8601, `PT45M`), `completed` →
    `completed_at`; events `timezone` → `time_zone`, `end` → `duration`
    (ISO 8601; the end is now `start + duration`, exclusive); all kinds
    `created` → `created_at` (UTC instant); `repeat` → `recurrence_rule`,
    `repeat_from` → `recurrence_from`, `occurrence` → `recurrence_id`,
    `skip` → `excluded_recurrence_ids`; check-ins `at` → `recorded_at`.
  - **New fields:** tasks and events have `uid` (iCalendar UID); tasks
    have `time_zone`; events have `recurrence_dates` (iCal RDATE).
  - **Settings:** `timezone` → `time_zone`; error `invalid_timezone` →
    `invalid_time_zone`.
  - **Query parameters:** `tz` → `time_zone`; tasks' `date_from`/`date_to`
    → `from`/`to`.
  - **Error codes:** `invalid_repeat` → `invalid_recurrence_rule`,
    `repeat_needs_date` → `recurrence_needs_date`, `occurrence_needs_status`
    → `recurrence_id_needs_status`; new `invalid_uid`.
  - **Check-ins:** a repeating task's history can be corrected with
    `PUT`/`DELETE /tasks/{id}/checkins/{day}`; sync check-in mutations take
    `fields.item_id` (was `habit_id`) and work for tasks too.
  - `recurrence_rule` accepts `BYSETPOS` (e.g. the last weekday of the
    month: `FREQ=MONTHLY;BYDAY=MO,TU,WE,TH,FR;BYSETPOS=-1`). `UNTIL` is
    stored in the form RFC 5545 requires for the start: a date for all-day
    items, UTC (`…Z`) in a time zone, local when floating.
  - Sync clocks were renamed with the fields, so pending edits merge as
    before once the app sends the new names. A full sync after updating is
    simplest.

- **M13 (habits):**
  - A fifth kind, `habit`, at `/habits` (and in search, sync and `AnyItem`
    with `kind: habit`).
  - Check-ins: `GET /habits/{id}/checkins`, `PUT`/`DELETE
    /habits/{id}/checkins/{day}`; sync pushes accept `kind: checkin`.
  - `GET /habits/due`, `GET /habits/{id}/stats`.
  - Settings: `week_start` (`monday`/`sunday`).
  - Sync `kind` (push and `deleted`) can be `habit`.
  - New error codes: `invalid_habit`, `invalid_checkin`,
    `checkin_in_future`.

- **M12 (recurrence):**
  - `repeat` is validated (`invalid_repeat`) and stored in canonical form.
    A repeating task needs a date (`repeat_needs_date`).
  - Tasks: `repeat_from`, `occurrence`. Completing or skipping a repeating
    task records a check-in and moves the task to its next occurrence
    instead of closing it. Updates accept `occurrence` with `status`.
  - Events: `skip`, `series_id`, `occurrence`; overrides via `POST /events`
    with `series_id` + `occurrence`. Date-range lists expand series.
  - New endpoints: `GET /tasks/{id}/checkins`, `GET /tasks/{id}/occurrences`.
  - Sync pulls carry `checkins`; `deleted` entries can have `kind: checkin`.
  - New error codes: `invalid_override`, `occurrence_needs_status`,
    `not_repeating`, `repeat_needs_date`.

- **M11 (sharing):**
  - Shared spaces: `POST/GET/PATCH/DELETE /spaces`, members with
    `POST/PATCH/DELETE /spaces/{id}/members`.
  - `role` in `GET /me` is now `owner`, `editor` or `contributor` (was
    `owner`/`member`; old `member`s became `editor`).
  - Contributors get `403 delete_not_allowed` for deletes and moves out.
  - Update bodies and sync updates accept `space_id` to move an item (and
    everything under it); `400 move_with_parent` for something inside a
    project or under a task.
  - Pulls never list one item in both `changed` and `deleted`. Items moved
    out of your spaces come as `deleted`.
  - Events: `{"spaces": true}` when your spaces change.
  - New error codes: `owner_only`, `delete_not_allowed`, `unknown_user`,
    `already_member`, `last_owner`, `personal_space`, `move_with_parent`.
- **M10 (hardening):**
  - Login, signup and password changes can answer `503 busy` with
    `Retry-After` when the server is flooded with logins: wait and retry.
  - The spec declares `kind` as the discriminator of `AnyItem` (search and
    sync), with a mapping to `Project`, `Task`, `Event`, `Note`.
  - When the server stops or redeploys, `/sync/events` ends cleanly;
    reconnect with backoff as before.
  - `updated_at` and the account timestamps have at most microsecond
    precision (e.g. `…T20:27:00.127088Z`), the same whether you get an item
    from a write or read it later. Parse them as RFC 3339 and don't rely on
    the number of fraction digits.
  - Time zone names are matched case-insensitively (`europe/berlin` works),
    and the server's time zone data is built in.
- **Review (Dec 2026):** a sync push may be up to 16 MB (other requests
  2 MB); a bigger push gets `413 payload_too_large` (in the spec), so send
  fewer mutations at once. The event payload is now in the spec as
  `SyncEvent`. The guide spells out that the first signup works while
  signup is `closed`.
- **M9 phase 4 (settings):** `GET`/`PATCH /me/settings` (`theme`,
  `timezone`); `settings` in pulls (when changed, and on full syncs) and in
  pushes; `{"settings": true}` events. Lists without `tz` use the
  `timezone` setting instead of UTC.
- **M9 phase 2 (no files on the server):**
  - `path` is gone from every item: the server has no files, and your app
    decides where its own files go (see VAULT_FORMAT.md for the layout).
  - Spaces have no `folder` any more (`GET /me`).
  - `space_id` in create bodies and sync mutations is typed as a UUID; a
    malformed one is `400 invalid_body`.
  - Deletes are final on the server (no `.trash/`); undo is up to the app.
  - ETags are short version numbers (opaque, as before).
  - The `409 file_unreadable` error no longer exists.
  - A pull can answer `reset: true` when your cursor is older than the
    delete-marker retention (`PRONTO_TOMBSTONE_DAYS`, 180 by default).
  - The database schema changed: sign up again on a fresh database, and
    devices do a full sync.
- **M9 phase 1 (Postgres):** user, device and space ids are typed as
  UUIDs in the spec (same strings as before). Search snippets may leave out
  punctuation at the edges of the excerpt.
- **After M8:** tasks have `duration_minutes` (optional; in files
  `duration: 1h30m`). The index schema changed, so devices get one
  `reset: true` pull after upgrading.
- **M7:** added `/sync` (pull, push, events).
- **M6:** `/items` and `/views` replaced by `/projects`, `/tasks`,
  `/events`, `/notes`; lists return `{items, next_cursor}`.
- **M5:** `etag`, `ETag`/`If-Match`/`If-None-Match`, `x-request-id`.
