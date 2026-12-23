# M14: Consistency and standards alignment

**Status:** Done on the server (14 Dec 2026); the Android and Mac apps still
have to follow (phase 6). Done **before M15** (calendars), which builds on it.
Breaking changes for apps were made once, together, and are listed in
[Changes for apps](#changes-for-apps). Where the result
differs from the plan below, see "As built".

## Why

Three milestones in a row (M11, M12, M13) left small inconsistencies between
kinds, and the time model grew from a file format rather than from the
standards calendars use. Pronto will connect to Apple and Google Calendar,
so its data should map to them **without conversions that can go wrong**.

## Standards we follow

| Standard | For |
|---|---|
| **ISO 8601 / RFC 3339** | Dates (`2026-12-05`), local date-times (`2026-12-05T09:00:00`), instants in UTC (`…Z`), durations (`PT45M`, `P1D`) |
| **RFC 9557** (IXDTF) | Its guidance: named IANA zones, not fixed offsets, for anything that repeats or is shown in local time |
| **RFC 5545** (iCalendar) | `RRULE`, `EXDATE`, `RDATE`, `RECURRENCE-ID`, `UID`, `VEVENT`/`VTODO` meaning: the calendar feed and import speak it |
| **RFC 8984 JSCalendar** (2.0 in its final IETF stage, Dec 2026) | The JSON vocabulary for calendar data: `start` + `timeZone` + `duration`, `recurrenceId`, `estimatedDuration`, `due`. Our field names follow it, in snake_case |
| **ISO 8601 weeks** | Monday as the default first day (`week_start` setting) |

We don't adopt JSCalendar's full object model (nested `recurrenceRules`
objects, overrides as patches inside the series). Pronto stores overrides as
their own rows (like iCal and the Google Calendar API do), which suits
per-field sync, and keeps `RRULE` as a string, which every calendar reads.

## Part A: internal consistency (no API change)

1. ✓ **One way to declare keyword enums.** `Theme`, `WeekStart`,
   `CheckinState` and `Role` move onto `keyword_enum!`; same parsing for all.
2. ✓ **Rules per kind** (`content/rules.rs`). Split `repeat_rules`, `habit_rules` and
   `attach_override` into `task_rules`, `event_rules`, `habit_rules`, called
   from one place in create and update.
3. ✓ **One check-in list handler** (`api/checkins.rs`), generic over the kind (tasks and habits).
4. ✓ **One "kind" enum for the change log and the API:** `model::SyncKind`
   (`Entity` is gone).
5. ✓ **One answer for a stored rule that can't be read:** `Item::rule()`
   logs a warning and treats the item as not repeating, everywhere.
6. ✓ **Settings clocks like item clocks** (in phase 3's migration, so the
   schema changes once): a `setting_clocks (user_id, field, clock)` table
   instead of a `*_clock` column per setting.

## Part B: the time model (breaking)

Today a time is one of three string forms (date, floating, or an instant with
a fixed offset), stored as text. Instants with offsets drift across daylight
saving time when they repeat, events and tasks use different fields, and the
all-day `end` is inclusive while iCal's is exclusive.

**After:**

| Field | Meaning | Calendar |
|---|---|---|
| `start` | Tasks and events. An ISO date (all day) or a local date-time, no offset | `DTSTART` / JSCalendar `start` |
| `due` | Tasks. Same forms as `start` | `DUE` |
| `time_zone` | Tasks and events: an IANA name; `null` = floating (the same wall-clock time anywhere) | `TZID` / `timeZone` |
| `duration` | Events: ISO 8601 duration (`PT1H30M`; all-day: `P1D`, `P3D`) | `DURATION` / `duration` |
| `estimated_duration` | Tasks: ISO 8601 duration | `estimatedDuration` |
| `created_at`, `updated_at`, `completed_at` | Instants, always UTC `…Z` | `CREATED`, `LAST-MODIFIED`, `COMPLETED` (UTC in iCal too) |

- **Naming rule:** `_at` = an instant in UTC; `_on` = a date
  (`starts_on`); no suffix = a local date or date-time read with
  `time_zone`.
- **Tasks' `scheduled` becomes `start`**, as in iCal (`DTSTART` of a
  `VTODO`) and JSCalendar. Tasks and events then share `start`,
  `time_zone`, and the date rules.
- **Events' `end` becomes `duration`.** No more inclusive/exclusive end:
  a three-day all-day event is `start: 2026-12-05, duration: P3D`. Every
  occurrence of a repeating event has the same duration by definition.
- **Input is lenient, output is canonical.** Writes may send an RFC 3339
  instant (`…Z`, `…+01:00`); the server turns it into local time in
  `time_zone` (or the user's zone setting, else UTC). Responses always use
  the canonical form.
- **Typed columns, not text:** `start_date date` + `start_time time` (no
  time: all day), the same for `due`, `time_zone text`, `duration` and
  `estimated_duration` as `interval`, `completed_at`/`created_at` as
  `timestamptz`. Date filters and indexes use `start_date`/`due_date`
  directly (no computed UTC column: a day of slack each side, then the
  exact zone rules in Rust). `habit_start` becomes `starts_on date`.
- **`UNTIL` is normalised as RFC 5545 requires:** a date for all-day
  series, UTC (`…Z`) for series with a `time_zone`, local for floating
  ones.
- **Settings:** `timezone` becomes `time_zone`.
- **Query parameters:** `time_zone` (was `tz`); every range is `from`/`to`
  (inclusive ISO dates; tasks' `date_from`/`date_to` go); a single day is
  `day`.

## Part C: recurrence vocabulary and completeness (breaking)

| Was | Becomes | Calendar |
|---|---|---|
| `repeat` | `recurrence_rule` (an RRULE string, as today) | `RRULE` |
| `repeat_from` | `recurrence_from` (`schedule`/`completion`) | Pronto only |
| `occurrence` | `recurrence_id` (tasks: the current one; overrides and expanded entries: the original start) | `RECURRENCE-ID` / `recurrenceId` |
| `skip` | `excluded_recurrence_ids` | `EXDATE` |
| — | `recurrence_dates`: extra one-off dates (events only; see "As built") | `RDATE` |
| `series_id` | `series_id` (kept; like Google's `recurringEventId`) | same `UID` + `RECURRENCE-ID` |

- **Rule engine:** add `BYSETPOS` ("last weekday of the month", common in
  Google and Outlook) and `RDATE`, so imported calendars keep their rules.
  `BYWEEKNO`/`BYYEARDAY`/hourly stay unsupported; on import they're expanded
  into single events (M15).
- **`uid`** on tasks and events: defaults to the `id`; events imported from
  calendars keep their source `UID` (rarely a UUID). The feed writes `uid`.
- **Task check-ins become correctable:** the check-in endpoints and sync
  `kind: checkin` accept repeating tasks too, not just habits, so a mistaken
  "done" can be removed from the history.
- Habits keep `recurrence_rule` (renamed with the rest) or `times` per
  `period`, which has no iCal equivalent.

## Part D: unchanged on purpose

- **Status** (`todo`/`done`/`cancelled`) and **priority** (four levels):
  clearer for apps than iCal's codes; the feed maps them (status to
  `NEEDS-ACTION`/`COMPLETED`/`CANCELLED`, priority urgent 1, high 3,
  medium 5, low 9).
- **Overrides as separate rows** (see above).
- **The vault format stays human-friendly:** it accepts `45m` and `PT45M`,
  and writes `45m`. Its property names follow the API renames (`start`,
  `time_zone`, `recurrence_rule`, …), with the old names still read on
  import.
- **API path** stays `/api/v1` (one client, before 1.0); the break is
  announced in *Changes*.

## Migration

One migration (`0005_…`) for Parts B and C together, so apps break once:

- Text dates become typed columns. Instants with an offset become local time
  in the item's `time_zone`, else the owner's `timezone` setting, else UTC
  (with `time_zone` set to that zone, so the wall-clock time stays).
- Events' `end` becomes `duration` (all-day: +1 day for the exclusive end).
- Tasks' `scheduled` becomes `start`, `duration_minutes` becomes
  `estimated_duration`.
- Column renames (`repeat` → `recurrence_rule`, `skip` → …).
- Field clocks are renamed with the fields, so sync's per-field history
  carries over.
- To try on a copy of the production database before deploying
  ([DECISIONS.md](../DECISIONS.md#ground-rules), rule 5).

## Phases

1. ✓ **Part A** (internal; the 176 tests are the safety net). Item 6 moves
   into phase 3's migration.
2. ✓ **Rule engine:** `BYSETPOS` (tested against RFC 5545's examples) and
   `UNTIL` normalisation on every write. `RDATE` comes with its field
   (`recurrence_dates`) in phase 3.
3. ✓ **Parts B and C** with the migration (`0005_standards.sql`), API,
   sync, lists, habit rules and tests (`tests/standards.rs`) in one change;
   spec refreshed (57 operations).
4. ✓ **Vault format** and import/export (old property names still read).
5. ✓ **Docs:** CLIENT_GUIDE (a "Dates and times" section rewritten around the
   naming rule, and one entry listing every rename, now in
   [Changes for apps](#changes-for-apps)), VAULT_FORMAT,
   ARCHITECTURE, the M15 plan's mapping table (simpler afterwards: no
   end-date conversion, `uid`, `RDATE`).
6. **Android app** updated from [Changes for apps](#changes-for-apps).

## As built

- **`recurrence_dates` (RDATE) is on events only.** A repeating task moves
  on to its next date, and the rule is computed from where the task stands;
  moving it to an extra date off the rule would re-anchor the rule there
  (a monthly rule from the 4th would continue on the 20th). Supporting it
  would mean storing the series' original start and counting `COUNT`
  differently, for something task apps don't offer. Imported calendars use
  RDATE on events, which is supported.
- **Local times always carry seconds** (`2026-12-05T09:00:00`), as
  JSCalendar's `LocalDateTime`; `2026-12-05T09:00` is still accepted.
- **Responses always include an event's `duration`**: `P1D` for all-day
  events without one, `PT0S` for timed ones.
- **`uid`** is set on create only; an update with it is rejected.
- **New error codes:** `invalid_time_zone` (was `invalid_timezone`),
  `invalid_recurrence_rule`, `recurrence_needs_date`,
  `recurrence_id_needs_status`, `invalid_uid`.
- **Check-in API:** `CheckinView.at` is `recorded_at`; sync check-in fields
  take `item_id` (was `habit_id`), for habits and repeating tasks.
- **Migration** tried on a scratch database with sample data of every kind
  (offset times, inclusive ends, skips, settings clocks): all converted as
  intended. Deployed after a fix (an item could already have a clock
  under a new field name; the later clock is kept).
- **Merged into the baseline:** before publishing, migrations 0001–0005
  became one `0001_init.sql` (15 Dec 2026), checked identical to the
  result of the five (`pg_dump --schema-only`).

## Changes for apps

**Breaking for apps.** Dates and recurrence follow
iCalendar, with JSCalendar's names (see the client guide's [Dates and times](../CLIENT_GUIDE.md#dates-and-times)). Update every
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

## Decisions (confirmed 14 Dec 2026)

1. **Events have `duration`, not `end`.**
2. **JSCalendar-style names:** `recurrence_rule`, `recurrence_id`,
   `recurrence_from`, `excluded_recurrence_ids`, `recurrence_dates`.
3. **The query parameter is `time_zone`** (was `tz`).

## Sources

- [RFC 9557: Date and Time on the Internet: Timestamps with Additional Information](https://www.rfc-editor.org/rfc/rfc9557)
- [RFC 8984: JSCalendar](https://datatracker.ietf.org/doc/rfc8984/)
- [draft-ietf-calext-jscalendarbis (JSCalendar 2.0)](https://datatracker.ietf.org/doc/draft-ietf-calext-jscalendarbis/)
- RFC 5545 (iCalendar), ISO 8601
