-- M14: one time model and calendar vocabulary (iCalendar / JSCalendar).
--
-- Dates become typed columns: a date plus an optional local time (no time:
-- all day), read in the item's `time_zone` (IANA; NULL = floating). Values
-- stored with an offset (`…Z`, `…+01:00`) become local time in the item's
-- zone: the event's `timezone`, else the space owner's `timezone` setting,
-- else UTC; that zone is then kept on the item, so the wall-clock time stays.
-- Instants (`created_at`, `completed_at`) are timestamptz. Event `end`
-- becomes `duration`; renames follow JSCalendar.

-- Helpers for this migration only (pg_temp disappears with the session).
CREATE FUNCTION pg_temp.has_offset(v text) RETURNS boolean LANGUAGE sql IMMUTABLE AS
$$ SELECT v ~ '(Z|z|[+-][0-9]{2}:?[0-9]{2})$' $$;

-- A stored value as local time in `zone`.
CREATE FUNCTION pg_temp.local_ts(v text, zone text) RETURNS timestamp LANGUAGE sql STABLE AS $$
    SELECT CASE
        WHEN v IS NULL THEN NULL
        WHEN length(v) = 10 THEN v::date::timestamp
        WHEN pg_temp.has_offset(v) THEN v::timestamptz AT TIME ZONE coalesce(zone, 'UTC')
        ELSE replace(v, ' ', 'T')::timestamp
    END
$$;

-- As an instant (local values read in UTC).
CREATE FUNCTION pg_temp.instant(v text) RETURNS timestamptz LANGUAGE sql STABLE AS $$
    SELECT CASE
        WHEN v IS NULL THEN NULL
        WHEN pg_temp.has_offset(v) THEN v::timestamptz
        ELSE pg_temp.local_ts(v, NULL) AT TIME ZONE 'UTC'
    END
$$;

-- The canonical text form of a recurrence id: `2026-12-05` or
-- `2026-12-05T09:00:00`.
CREATE FUNCTION pg_temp.canon(v text, zone text) RETURNS text LANGUAGE sql STABLE AS $$
    SELECT CASE
        WHEN v IS NULL THEN NULL
        WHEN length(v) = 10 THEN v
        ELSE to_char(pg_temp.local_ts(v, zone), 'YYYY-MM-DD"T"HH24:MI:SS')
    END
$$;

-- The constraints and indexes that name columns about to change.
ALTER TABLE items
    DROP CONSTRAINT items_check,           -- task-only columns
    DROP CONSTRAINT items_check2,          -- event-only columns
    DROP CONSTRAINT items_check3,          -- events have a start
    DROP CONSTRAINT items_duration_check,
    DROP CONSTRAINT items_repeat_kinds,
    DROP CONSTRAINT items_repeat_from_tasks,
    DROP CONSTRAINT items_occurrence_kinds,
    DROP CONSTRAINT items_skip_events,
    DROP CONSTRAINT items_series_events,
    DROP CONSTRAINT items_override_shape,
    DROP CONSTRAINT items_habit_columns,
    DROP CONSTRAINT items_habit_shape;
DROP INDEX items_overrides;
DROP INDEX tasks_open_dated;
DROP INDEX events_by_start;

ALTER TABLE items
    ADD COLUMN start_date               date,
    ADD COLUMN start_time               time,
    ADD COLUMN due_date                 date,
    ADD COLUMN due_time                 time,
    ADD COLUMN time_zone                text,
    ADD COLUMN duration_new             interval,
    ADD COLUMN estimated_duration       interval,
    ADD COLUMN completed_at             timestamptz,
    ADD COLUMN created_at               timestamptz,
    ADD COLUMN recurrence_id            text,
    ADD COLUMN excluded_recurrence_ids  text[],
    ADD COLUMN recurrence_dates         text[],
    ADD COLUMN uid                      text,
    ADD COLUMN starts_on                date;

-- The zone each task or event is read in.
UPDATE items i SET time_zone = coalesce(
    i.timezone,
    CASE WHEN pg_temp.has_offset(coalesce(i.start_at, i.scheduled, i.due, ''))
           OR pg_temp.has_offset(coalesce(i.due, '')) THEN
        coalesce(
            (SELECT st.timezone
               FROM spaces sp
               JOIN user_settings st ON st.user_id = coalesce(
                   sp.personal_of,
                   (SELECT m.user_id FROM space_members m
                     WHERE m.space_id = sp.id AND m.role = 'owner' ORDER BY m.user_id LIMIT 1))
              WHERE sp.id = i.space_id),
            'UTC')
    END)
WHERE i.kind IN ('task', 'event');

UPDATE items i SET
    start_date = pg_temp.local_ts(coalesce(i.start_at, i.scheduled), i.time_zone)::date,
    start_time = CASE WHEN length(coalesce(i.start_at, i.scheduled)) > 10
                      THEN pg_temp.local_ts(coalesce(i.start_at, i.scheduled), i.time_zone)::time END,
    due_date   = pg_temp.local_ts(i.due, i.time_zone)::date,
    due_time   = CASE WHEN length(i.due) > 10 THEN pg_temp.local_ts(i.due, i.time_zone)::time END,
    estimated_duration = CASE WHEN i.duration IS NOT NULL THEN make_interval(mins => i.duration) END,
    completed_at = pg_temp.instant(i.completed),
    created_at   = coalesce(pg_temp.instant(i.created), i.updated_at),
    recurrence_id = pg_temp.canon(i.occurrence, i.time_zone),
    excluded_recurrence_ids = (SELECT array_agg(pg_temp.canon(s, i.time_zone) ORDER BY 1) FROM unnest(i.skip) s),
    starts_on = i.habit_start::date;

-- Events: `end` (inclusive for all-day) becomes a duration.
UPDATE items i SET duration_new = CASE
    WHEN i.end_at IS NULL THEN NULL
    WHEN i.start_time IS NULL THEN
        CASE WHEN pg_temp.local_ts(i.end_at, i.time_zone)::date >= i.start_date
             THEN make_interval(days => pg_temp.local_ts(i.end_at, i.time_zone)::date - i.start_date + 1) END
    WHEN length(i.end_at) = 10 THEN
        CASE WHEN i.end_at::date >= i.start_date
             THEN (i.end_at::date + 1)::timestamp - (i.start_date + i.start_time) END
    ELSE
        CASE WHEN pg_temp.local_ts(i.end_at, i.time_zone) >= i.start_date + i.start_time
             THEN pg_temp.local_ts(i.end_at, i.time_zone) - (i.start_date + i.start_time) END
    END
WHERE i.kind = 'event';

ALTER TABLE items
    DROP COLUMN due, DROP COLUMN scheduled, DROP COLUMN duration, DROP COLUMN completed,
    DROP COLUMN start_at, DROP COLUMN end_at, DROP COLUMN timezone, DROP COLUMN occurrence,
    DROP COLUMN skip, DROP COLUMN created, DROP COLUMN habit_start;
ALTER TABLE items RENAME COLUMN duration_new TO duration;
ALTER TABLE items RENAME COLUMN repeat TO recurrence_rule;
ALTER TABLE items RENAME COLUMN repeat_from TO recurrence_from;
ALTER TABLE items ALTER COLUMN created_at SET NOT NULL;

ALTER TABLE items
    ADD CONSTRAINT items_task_columns CHECK (kind = 'task' OR (parent_id IS NULL AND status IS NULL
        AND priority IS NULL AND due_date IS NULL AND due_time IS NULL AND estimated_duration IS NULL
        AND completed_at IS NULL AND recurrence_from IS NULL)),
    ADD CONSTRAINT items_task_status CHECK (kind <> 'task' OR status IS NOT NULL),
    ADD CONSTRAINT items_event_columns CHECK (kind = 'event' OR (duration IS NULL AND location IS NULL
        AND series_id IS NULL AND excluded_recurrence_ids IS NULL AND recurrence_dates IS NULL)),
    ADD CONSTRAINT items_event_start CHECK (kind <> 'event' OR start_date IS NOT NULL),
    ADD CONSTRAINT items_dated_kinds CHECK (kind IN ('task', 'event') OR (start_date IS NULL AND start_time IS NULL
        AND time_zone IS NULL AND recurrence_id IS NULL AND uid IS NULL)),
    ADD CONSTRAINT items_times_have_dates CHECK ((start_time IS NULL OR start_date IS NOT NULL)
        AND (due_time IS NULL OR due_date IS NOT NULL)),
    ADD CONSTRAINT items_recurrence_kinds CHECK (kind IN ('task', 'event', 'habit') OR recurrence_rule IS NULL),
    ADD CONSTRAINT items_durations CHECK (
        (estimated_duration IS NULL OR estimated_duration BETWEEN interval '1 minute' AND interval '7 days')
        AND (duration IS NULL OR duration BETWEEN interval '0' AND interval '366 days')),
    -- An override is one changed occurrence: it names it, and doesn't repeat.
    ADD CONSTRAINT items_override_shape CHECK (series_id IS NULL OR (recurrence_id IS NOT NULL
        AND recurrence_rule IS NULL AND excluded_recurrence_ids IS NULL AND recurrence_dates IS NULL)),
    ADD CONSTRAINT items_habit_columns CHECK (kind = 'habit' OR (habit_times IS NULL AND habit_period IS NULL
        AND habit_goal IS NULL AND habit_unit IS NULL AND starts_on IS NULL AND NOT archived)),
    ADD CONSTRAINT items_habit_shape CHECK (kind <> 'habit' OR (
        starts_on IS NOT NULL
        AND (habit_times IS NULL) = (habit_period IS NULL)
        AND (recurrence_rule IS NULL) <> (habit_times IS NULL)
        AND (habit_unit IS NULL OR habit_goal IS NOT NULL)));

CREATE UNIQUE INDEX items_overrides ON items(series_id, recurrence_id) WHERE series_id IS NOT NULL;
CREATE INDEX tasks_open_dated ON items(space_id, (coalesce(start_date, due_date))) WHERE kind = 'task' AND status = 'todo';
CREATE INDEX events_by_start ON items(space_id, start_date) WHERE kind = 'event';

-- Sync clocks follow the renamed fields. An item may already have a clock
-- under the new name (apps sent every field, e.g. `start` on tasks): keep the
-- later of the two (the text form sorts like the clock).
INSERT INTO field_clocks (item_id, field, clock)
SELECT item_id, CASE field
    WHEN 'scheduled' THEN 'start'
    WHEN 'end' THEN 'duration'
    WHEN 'duration_minutes' THEN 'estimated_duration'
    WHEN 'completed' THEN 'completed_at'
    WHEN 'timezone' THEN 'time_zone'
    WHEN 'repeat' THEN 'recurrence_rule'
    WHEN 'repeat_from' THEN 'recurrence_from'
    WHEN 'skip' THEN 'excluded_recurrence_ids'
    END, clock
FROM field_clocks
WHERE field IN ('scheduled', 'end', 'duration_minutes', 'completed', 'timezone', 'repeat', 'repeat_from', 'skip')
ON CONFLICT (item_id, field) DO UPDATE
    SET clock = greatest(field_clocks.clock COLLATE "C", excluded.clock COLLATE "C");
DELETE FROM field_clocks
WHERE field IN ('scheduled', 'end', 'duration_minutes', 'completed', 'timezone', 'repeat', 'repeat_from', 'skip');

-- Settings: `time_zone`, and their clocks in a table like item fields have.
CREATE TABLE setting_clocks (
    user_id uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    field   text NOT NULL,
    clock   text NOT NULL,
    PRIMARY KEY (user_id, field)
);
INSERT INTO setting_clocks (user_id, field, clock)
    SELECT user_id, 'theme', theme_clock FROM user_settings WHERE theme_clock IS NOT NULL
    UNION ALL SELECT user_id, 'time_zone', timezone_clock FROM user_settings WHERE timezone_clock IS NOT NULL
    UNION ALL SELECT user_id, 'week_start', week_start_clock FROM user_settings WHERE week_start_clock IS NOT NULL;
ALTER TABLE user_settings
    DROP COLUMN theme_clock, DROP COLUMN timezone_clock, DROP COLUMN week_start_clock;
ALTER TABLE user_settings RENAME COLUMN timezone TO time_zone;
