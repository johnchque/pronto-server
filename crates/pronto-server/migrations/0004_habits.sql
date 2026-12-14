-- M8.5: habits, a fifth kind of item. A habit's schedule is either `repeat`
-- (an RRULE, as for tasks and events: "on certain days") or `habit_times`
-- per `habit_period` ("3 times a week"). Check-ins go in `checkins` (0003).

-- The constraint names below are the ones Postgres gave 0001's unnamed
-- checks; they are the same on every database.
ALTER TABLE items DROP CONSTRAINT items_kind_check,
    ADD CONSTRAINT items_kind_check CHECK (kind IN ('project', 'task', 'event', 'note', 'habit'));
ALTER TABLE items DROP CONSTRAINT items_check4,
    ADD CONSTRAINT items_repeat_kinds CHECK (kind IN ('task', 'event', 'habit') OR repeat IS NULL);

ALTER TABLE items
    ADD COLUMN habit_times  integer CHECK (habit_times BETWEEN 1 AND 31),
    ADD COLUMN habit_period text CHECK (habit_period IN ('week', 'month')),
    -- Optional amount per day ("8 glasses"); a day is done when reached.
    ADD COLUMN habit_goal   integer CHECK (habit_goal BETWEEN 1 AND 1000000),
    ADD COLUMN habit_unit   text,
    -- The first day it counts (YYYY-MM-DD, like the other dates).
    ADD COLUMN habit_start  text,
    -- Paused or finished: kept with its history, not due any more.
    ADD COLUMN archived     boolean NOT NULL DEFAULT false,
    ADD CONSTRAINT items_habit_columns CHECK (kind = 'habit' OR (habit_times IS NULL AND habit_period IS NULL
        AND habit_goal IS NULL AND habit_unit IS NULL AND habit_start IS NULL AND NOT archived)),
    -- Exactly one schedule; a unit only with a goal.
    ADD CONSTRAINT items_habit_shape CHECK (kind <> 'habit' OR (
        habit_start IS NOT NULL
        AND (habit_times IS NULL) = (habit_period IS NULL)
        AND (repeat IS NULL) <> (habit_times IS NULL)
        AND (habit_unit IS NULL OR habit_goal IS NOT NULL)));

CREATE INDEX habits_active ON items(space_id) WHERE kind = 'habit' AND NOT archived;

-- The first day of the week for "times a week" habits and week views.
ALTER TABLE user_settings
    ADD COLUMN week_start       text NOT NULL DEFAULT 'monday' CHECK (week_start IN ('monday', 'sunday')),
    ADD COLUMN week_start_clock text;
