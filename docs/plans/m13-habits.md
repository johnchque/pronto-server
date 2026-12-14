# M13: Habits

**Status:** done (Dec 2026).

## Why

A habit tracker answers "did I do it today, and how am I doing over time?".
Repeating tasks (M12) answer "when is this due next?" and move on. A habit
needs a record per day, so it can show streaks, a calendar, and "2 of 3
this week".

## Decisions

- **Habits are a fifth kind of item** (`kind = 'habit'`): title, body
  (notes about the habit), tags, project, space (so "Walk the dog" can be
  shared), sync, search, ETags and conflict handling come for free.
- **Schedule:** either `repeat` (an RRULE, the same column and engine as
  tasks and events: "on certain days") or `times` per `period` (`week` /
  `month`: "3 times a week", any days). Exactly one; a new habit without one
  is daily.
- **Goal (optional):** an amount per day with a unit ("8 glasses"). A `done`
  check-in short of the goal is *partial*; `done` without an amount counts.
- **Check-ins reuse M12's `checkins` table** (one per item and day, id =
  UUIDv5 of `{item}/{day}`), synced through the change log. The day is a
  calendar date chosen by the device ("today" where you are).
- **Week start:** Monday by default, with a `week_start` setting (`monday` /
  `sunday`) next to `theme` and `timezone`.
- **Shared habits:** one check-in per habit and day, whoever did it
  (`by_user`). For personal goals, keep the habit in your personal space.
- **Skipped days** (sick, travelling) don't break a streak and don't count
  in the completion rate. For "times per period", they lower the period's
  target.
- **No "at most" habits yet** ("max 2 coffees"); later as a goal kind.
- **Schedule changes recompute history:** past streaks are judged by the
  current schedule; check-ins never change.
- **Roles:** contributors can check in, and remove only their own check-ins.
- **Latest edit wins** per check-in, by clock, like an item field. A removal
  leaves a delete marker; checking in again later works (same id).
- No jsonb: typed columns (`habit_times`, `habit_period`, `habit_goal`,
  `habit_unit`, `habit_start`, `archived`) in migration `0004_habits.sql`.

## Rules (`content/streaks.rs`, shared by every app)

- **Due:** rule days from `starts_on` (a start that doesn't match the rule,
  e.g. a Tuesday start of `BYDAY=MO`, isn't due); "times per period" habits
  every day of the period until the target is reached by the other days (so
  a habit done today still shows today). Archived habits are never due.
- **Streaks:** due days (or periods) done in a row. Today, or the current
  period, doesn't break a streak until it's over.
- **Stats:** done, partial, skipped, missed and rate = done ÷ (done +
  missed) over a range, in days or periods. An archived habit's history ends
  at its last check-in.
- Days are in the user's time zone (`tz`, else the `timezone` setting).

## API

| Request | |
|---|---|
| `GET/POST /habits`, `GET/PATCH/DELETE /habits/{id}` | Like the other kinds; lists filter by `archived` |
| `GET /habits/due?day=&tz=` | The habits due that day, each with its check-in and period progress |
| `GET /habits/{id}/checkins?from=&to=` | Check-ins in a range |
| `PUT /habits/{id}/checkins/{day}` | Set a day: `{state, amount?, note?}` |
| `DELETE /habits/{id}/checkins/{day}` | Remove it |
| `GET /habits/{id}/stats?from=&to=&tz=` | Streaks and stats |

Sync: pulls carry `checkins`; pushes accept `kind: "checkin"` mutations
(`fields`: `CheckinFields`).

## Markdown

`type: habit`, `habit:` (an RRULE or `3/week`), `goal`, `unit`, `starts`,
`archived: true`; check-ins in a `## Log` section at the end of the body.
See VAULT_FORMAT.md.

## Calendars

iCalendar has no habit type, so habits stay in Pronto's apps. The calendar
feed (M15) may show a habit as a recurring reminder; check-ins and streaks
never leave Pronto.

## Phases

1. Model and sync: the kind, migration, `/habits`, check-ins (REST, sync,
   roles), `week_start`. ✓
2. Rules: due days, `/habits/due`, streaks and stats, unit-tested. ✓
3. Markdown: properties and the `## Log`, import/export. ✓
4. Docs: CLIENT_GUIDE, VAULT_FORMAT, README, ARCHITECTURE. ✓
