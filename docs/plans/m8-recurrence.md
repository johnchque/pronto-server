# M8: Recurring tasks and events

**Status:** done (Dec 2026). Overrides from vault import aren't checked
against their series (the API checks them).

## Decisions

- **Completing a repeating task advances the same task** to its next date,
  like Todoist. Each completion (or skip) is recorded as a **check-in**:
  `(item, day, state done/skipped, by_user, at)`. The same table holds habit
  check-ins later (M8.5), so habits reuse both the engine and the history.
- **Two ways to repeat a task:** on a fixed schedule (`repeat`, an RRULE;
  the default) or counted from completion (`repeat_from: completion`, e.g.
  `FREQ=DAILY;INTERVAL=3` = 3 days after it was last done; only `FREQ` and
  `INTERVAL` count then). Calendars only understand the fixed kind.
- **Lists:** with a date range, a repeating **event** appears once per
  occurrence in the range; a repeating **task** appears once, at its current
  date. `GET /tasks/{id}/occurrences?from=…&to=…` previews a task's next dates.
- **RFC 5545 rules on jiff**, written for Pronto (the common Rust `rrule`
  crate is built on chrono, which was removed in M6.6). Supported: `FREQ`
  (DAILY, WEEKLY, MONTHLY, YEARLY), `INTERVAL`, `COUNT`, `UNTIL`, `BYDAY`
  (with ordinals like `2MO`, `-1FR` for monthly and yearly), `BYMONTHDAY`
  (also negative), `BYMONTH`, `WKST`. Others are rejected (`invalid_repeat`).
  The start (DTSTART) is always the first occurrence.

## Tasks

- `occurrence`: the rule date the open task stands for. Set when `repeat`
  is set (to the task's date: `scheduled`, else `due`) and moved on by
  completing. Moving the task's date moves only this occurrence; the next
  one still follows the rule from `occurrence`.
- **Completing** (`status: done`) or **skipping** (`status: cancelled`) a
  repeating task: records a check-in for `occurrence` (done or skipped), then
  moves the task to the next occurrence and stays `todo`. `due` keeps its
  distance from the occurrence. With `COUNT`/`UNTIL` used up, it's
  completed for real.
- Completions from sync should send `occurrence` (the one the device saw): a
  check-in that already exists changes nothing, so two devices completing
  the same occurrence offline advance it once. A completion for a past
  occurrence records its check-in without advancing.
- To stop repeating: set `repeat` to null (then complete it). Changing
  `repeat` re-anchors `occurrence` to the task's date.
- A repeating task needs a date (`repeat_needs_date`).

## Events

- A **series** is an event with `repeat`. Its occurrences are computed, not
  stored.
- **Skip one occurrence:** `skip` (a list of original starts) on the series,
  like iCal's `EXDATE`.
- **Change one occurrence:** an **override**, a separate event with
  `series_id` and `occurrence` (the original start it replaces), like iCal's
  `RECURRENCE-ID`. Deleting the override brings the original back.
- **This and following:** end the series (`UNTIL` before that occurrence)
  and create a new series from it; apps do it with two requests.
- Deleting a series deletes its overrides.
- Expansion follows the start's form: dates stay dates, floating times stay
  floating, instants repeat in the event's `timezone` (DST-correct), else in
  their offset.

## Check-ins

- Table `checkins (id, item_id, day, state, amount, note, by_user, at,
  clock)`, one per item and day; `id` is a UUIDv5 of `(item_id, day)`.
- Synced through the change log (`kind = checkin`): pulls carry a
  `checkins` list. In M8 only the server writes them (by completing); habits
  (M8.5) add writing them directly. Deleting an item deletes its check-ins;
  devices drop them with the item. Moving an item moves its check-ins.
- `GET /tasks/{id}/checkins?from=…&to=…` for history.

## Vault format

`repeat_from`, `occurrence`, `skip`, `series`, and `done`/`skipped` lists
(check-in days) as properties; import and export round-trip them.

## Phases

1. Rule engine (`model/recurrence.rs`), unit-tested against RFC 5545
   examples. ✓
2. Tasks: `occurrence`, `repeat_from`, completing and skipping, check-ins
   with sync, `/occurrences`, `/checkins`. ✓
3. Events: expansion in lists, `skip`, overrides. ✓
4. Vault format, import/export. ✓
5. Docs: CLIENT_GUIDE (section + Changes), VAULT_FORMAT, README,
   ARCHITECTURE. ✓
