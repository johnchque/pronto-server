-- M8: recurring tasks and events, and check-ins (shared with habits, M8.5).

-- Tasks: repeat on a fixed schedule (`repeat`, default) or counted from
-- the last completion. `occurrence`: the rule date the open task stands for
-- (tasks), or the original start an override replaces (events).
ALTER TABLE items
    ADD COLUMN repeat_from text CHECK (repeat_from IN ('schedule', 'completion')),
    ADD COLUMN occurrence  text,
    -- Events: occurrences of the series that don't happen (iCal EXDATE),
    -- by their original start.
    ADD COLUMN skip        text[],
    -- Events: the series this event overrides one occurrence of (iCal
    -- RECURRENCE-ID), with `occurrence` = the original start.
    ADD COLUMN series_id   uuid,
    ADD CONSTRAINT items_repeat_from_tasks CHECK (kind = 'task' OR repeat_from IS NULL),
    ADD CONSTRAINT items_occurrence_kinds CHECK (kind IN ('task', 'event') OR occurrence IS NULL),
    ADD CONSTRAINT items_skip_events CHECK (kind = 'event' OR skip IS NULL),
    ADD CONSTRAINT items_series_events CHECK (kind = 'event' OR series_id IS NULL),
    -- An override is one changed occurrence: it names it, and doesn't repeat.
    ADD CONSTRAINT items_override_shape CHECK (
        series_id IS NULL OR (occurrence IS NOT NULL AND repeat IS NULL AND skip IS NULL)
    );
CREATE UNIQUE INDEX items_overrides ON items(series_id, occurrence) WHERE series_id IS NOT NULL;

-- One record per item and day: a repeating task's completion (or skip), and
-- later a habit's check-in. `id` is a UUIDv5 of (item_id, day), so devices
-- and the server agree on it. Synced through `changes` with kind 'checkin'.
CREATE TABLE checkins (
    id       uuid PRIMARY KEY,
    item_id  uuid NOT NULL REFERENCES items(id) ON DELETE CASCADE,
    day      date NOT NULL,                 -- the occurrence (or day) it counts for
    state    text NOT NULL CHECK (state IN ('done', 'skipped')),
    amount   integer CHECK (amount >= 0),
    note     text,
    by_user  uuid REFERENCES users(id) ON DELETE SET NULL,
    at       timestamptz NOT NULL,          -- when it was recorded
    clock    text NOT NULL,                 -- HLC of the last write: latest edit wins
    UNIQUE (item_id, day)
);

-- The change log also carries check-ins: `changes.kind = 'checkin'`,
-- `item_id` = the check-in's id.
