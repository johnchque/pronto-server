-- Pronto's database. This file is the published baseline: it is never
-- edited; every change is a new numbered migration (docs/CONVENTIONS.md).

-- Accounts ------------------------------------------------------------------

CREATE TABLE users (
    id            uuid PRIMARY KEY,
    username      text NOT NULL UNIQUE,       -- lowercase [a-z0-9_-]
    display_name  text NOT NULL,
    password_hash text NOT NULL,              -- Argon2id PHC string
    is_admin      boolean NOT NULL DEFAULT false,
    created_at    timestamptz NOT NULL
);

-- One row per logged-in device. Only a SHA-256 hash of the token is stored.
CREATE TABLE devices (
    id           uuid PRIMARY KEY,
    user_id      uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name         text NOT NULL,
    token_hash   bytea NOT NULL UNIQUE,
    created_at   timestamptz NOT NULL,
    last_seen_at timestamptz
);
CREATE INDEX devices_user ON devices(user_id);

-- A space is a group of items with its own members (a user's personal space,
-- or one shared with others).
CREATE TABLE spaces (
    id          uuid PRIMARY KEY,
    name        text NOT NULL,
    -- Set for a user's personal space; NULL for shared spaces.
    personal_of uuid UNIQUE REFERENCES users(id) ON DELETE SET NULL,
    created_at  timestamptz NOT NULL
);

-- Roles in a space:
--   owner        everything, plus managing members and the space itself
--   editor       create, edit and delete items
--   contributor  create and edit items, not delete them (nor move them out)
CREATE TABLE space_members (
    space_id uuid NOT NULL REFERENCES spaces(id) ON DELETE CASCADE,
    user_id  uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    role     text NOT NULL CHECK (role IN ('owner', 'editor', 'contributor')),
    PRIMARY KEY (space_id, user_id)
);
CREATE INDEX space_members_user ON space_members(user_id);

-- A user's settings. No row means all defaults. `seq` comes from
-- `change_seq` (like the change log), so devices pull settings changes in
-- order with everything else.
CREATE TABLE user_settings (
    user_id    uuid PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    theme      text NOT NULL DEFAULT 'system' CHECK (theme IN ('system', 'light', 'dark')),
    time_zone  text,                     -- IANA name; NULL: not set
    -- The first day of the week (ISO 8601: Monday), for "times a week"
    -- habits and week views.
    week_start text NOT NULL DEFAULT 'monday' CHECK (week_start IN ('monday', 'sunday')),
    seq        bigint NOT NULL,
    version    bigint NOT NULL,          -- +1 on every write; the ETag
    updated_at timestamptz NOT NULL
);

-- When each setting was last written (hybrid logical clock), so edits from
-- several devices merge like item fields: latest edit wins.
CREATE TABLE setting_clocks (
    user_id uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    field   text NOT NULL,
    clock   text NOT NULL,
    PRIMARY KEY (user_id, field)
);

-- Search configuration ------------------------------------------------------

-- Like `simple` (no stemming, fine for mixed languages), but ignoring
-- accents: `cafe` finds `Café`. Doing it in the configuration (rather than
-- unaccenting the text first) also makes `ts_headline` mark the original,
-- accented words. See the `unaccent` chapter of the PostgreSQL docs.
CREATE EXTENSION IF NOT EXISTS unaccent;
CREATE TEXT SEARCH CONFIGURATION pronto (COPY = pg_catalog.simple);
ALTER TEXT SEARCH CONFIGURATION pronto
    ALTER MAPPING FOR hword, hword_part, word WITH unaccent, simple;

-- Content -------------------------------------------------------------------

-- Projects, tasks, events, notes and habits: the source of truth. (Devices
-- keep their own copies, e.g. as Markdown files; the server has no files.)
--
-- All kinds in one table ("single-table inheritance"): they share most
-- fields and are often queried together (search, project contents, sync).
-- Per-kind rules are CHECK constraints; per-kind queries use partial indexes.
--
-- Times follow iCalendar (RFC 5545) and JSCalendar (RFC 8984):
--   * `start` and `due` are a date plus an optional local time (no time: all
--     day), read in `time_zone` (an IANA name; NULL: floating, the same
--     wall-clock time anywhere).
--   * `_at` columns are instants; `_on` columns are dates.
--   * Recurrence ids are text in the form of the start: `2026-12-05` or
--     `2026-12-05T09:00:00`.
CREATE TABLE items (
    id          uuid PRIMARY KEY,
    kind        text NOT NULL CHECK (kind IN ('project', 'task', 'event', 'note', 'habit')),
    space_id    uuid NOT NULL REFERENCES spaces(id) ON DELETE CASCADE,
    project_id  uuid,                       -- for projects: the parent project
    title       text NOT NULL,
    section     text,

    -- tasks and events
    start_date  date,
    start_time  time,
    time_zone   text,
    uid         text,                       -- iCalendar UID; NULL: the id
    -- tasks, events and habits: an RRULE
    recurrence_rule text,
    -- tasks: the occurrence the open task stands for; overrides: the
    -- original start of the occurrence they replace (RECURRENCE-ID)
    recurrence_id   text,

    -- tasks
    parent_id   uuid,
    status      text CHECK (status IN ('todo', 'done', 'cancelled')),
    priority    smallint CHECK (priority BETWEEN 1 AND 4),   -- 1 low … 4 urgent
    due_date    date,
    due_time    time,
    estimated_duration interval,
    completed_at    timestamptz,
    -- repeat on the schedule, or counted from the last completion
    recurrence_from text CHECK (recurrence_from IN ('schedule', 'completion')),

    -- events
    duration    interval,                   -- all day: whole days
    location    text,
    excluded_recurrence_ids text[],         -- EXDATE
    recurrence_dates        text[],         -- RDATE
    -- the series this event overrides one occurrence of
    series_id   uuid,

    -- habits: a schedule of `recurrence_rule` ("on certain days") or
    -- `habit_times` per `habit_period` ("3 times a week")
    habit_times  integer CHECK (habit_times BETWEEN 1 AND 31),
    habit_period text CHECK (habit_period IN ('week', 'month')),
    -- an amount per day ("8 glasses"); a day is done when reached
    habit_goal   integer CHECK (habit_goal BETWEEN 1 AND 1000000),
    habit_unit   text,
    starts_on    date,                      -- the first day it counts
    -- paused or finished: kept with its history, not due any more
    archived     boolean NOT NULL DEFAULT false,

    -- projects
    color       text,
    sections    text[],                     -- in display order

    -- all
    tags        text[] NOT NULL,            -- as written, in order
    tag_keys    text[] NOT NULL,            -- lowercased, for filtering
    tags_text   text NOT NULL,              -- tags joined by spaces, for search
    extra       jsonb NOT NULL,             -- properties Pronto doesn't interpret
    created_at  timestamptz NOT NULL,
    updated_at  timestamptz NOT NULL,
    version     bigint NOT NULL,            -- +1 on every write; the ETag
    body        text NOT NULL,
    search      tsvector GENERATED ALWAYS AS (
                    setweight(to_tsvector('pronto', title), 'A') ||
                    setweight(to_tsvector('pronto', tags_text), 'B') ||
                    setweight(to_tsvector('pronto', body), 'C')
                ) STORED,

    CONSTRAINT items_task_columns CHECK (kind = 'task' OR (parent_id IS NULL AND status IS NULL
        AND priority IS NULL AND due_date IS NULL AND due_time IS NULL AND estimated_duration IS NULL
        AND completed_at IS NULL AND recurrence_from IS NULL)),
    CONSTRAINT items_task_status CHECK (kind <> 'task' OR status IS NOT NULL),
    CONSTRAINT items_event_columns CHECK (kind = 'event' OR (duration IS NULL AND location IS NULL
        AND series_id IS NULL AND excluded_recurrence_ids IS NULL AND recurrence_dates IS NULL)),
    CONSTRAINT items_event_start CHECK (kind <> 'event' OR start_date IS NOT NULL),
    CONSTRAINT items_dated_kinds CHECK (kind IN ('task', 'event') OR (start_date IS NULL AND start_time IS NULL
        AND time_zone IS NULL AND recurrence_id IS NULL AND uid IS NULL)),
    CONSTRAINT items_times_have_dates CHECK ((start_time IS NULL OR start_date IS NOT NULL)
        AND (due_time IS NULL OR due_date IS NOT NULL)),
    CONSTRAINT items_recurrence_kinds CHECK (kind IN ('task', 'event', 'habit') OR recurrence_rule IS NULL),
    CONSTRAINT items_durations CHECK (
        (estimated_duration IS NULL OR estimated_duration BETWEEN interval '1 minute' AND interval '7 days')
        AND (duration IS NULL OR duration BETWEEN interval '0' AND interval '366 days')),
    -- An override is one changed occurrence: it names it, and doesn't repeat.
    CONSTRAINT items_override_shape CHECK (series_id IS NULL OR (recurrence_id IS NOT NULL
        AND recurrence_rule IS NULL AND excluded_recurrence_ids IS NULL AND recurrence_dates IS NULL)),
    CONSTRAINT items_habit_columns CHECK (kind = 'habit' OR (habit_times IS NULL AND habit_period IS NULL
        AND habit_goal IS NULL AND habit_unit IS NULL AND starts_on IS NULL AND NOT archived)),
    -- Exactly one schedule; a unit only with a goal.
    CONSTRAINT items_habit_shape CHECK (kind <> 'habit' OR (
        starts_on IS NOT NULL
        AND (habit_times IS NULL) = (habit_period IS NULL)
        AND (recurrence_rule IS NULL) <> (habit_times IS NULL)
        AND (habit_unit IS NULL OR habit_goal IS NOT NULL))),
    CONSTRAINT items_project_columns CHECK (kind = 'project' OR (color IS NULL AND sections IS NULL)),
    CONSTRAINT items_project_section CHECK (kind <> 'project' OR section IS NULL)
);
CREATE INDEX items_space_kind ON items(space_id, kind);
CREATE INDEX items_project    ON items(project_id);
CREATE INDEX items_parent     ON items(parent_id) WHERE kind = 'task';
CREATE INDEX tasks_open_dated ON items(space_id, (coalesce(start_date, due_date))) WHERE kind = 'task' AND status = 'todo';
CREATE INDEX events_by_start  ON items(space_id, start_date) WHERE kind = 'event';
CREATE INDEX habits_active    ON items(space_id) WHERE kind = 'habit' AND NOT archived;
CREATE UNIQUE INDEX items_overrides ON items(series_id, recurrence_id) WHERE series_id IS NOT NULL;
CREATE INDEX items_tag_keys   ON items USING gin (tag_keys);
CREATE INDEX items_search     ON items USING gin (search);

-- One record per item and day: a habit's check-in, or a repeating task's
-- completion (or skip). `id` is a UUIDv5 of (item_id, day), so devices and
-- the server agree on it. Synced through `changes` with kind 'checkin'.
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

-- Sync ----------------------------------------------------------------------

-- `epoch` identifies this database's history. Cursors from another epoch
-- (e.g. after restoring a backup) mean "start over".
-- `purged_seq`: the highest change number of a delete marker that has been
-- cleared. Cursors from before it may have missed a delete: "start over".
CREATE TABLE meta (key text PRIMARY KEY, value text NOT NULL);
INSERT INTO meta (key, value) VALUES
    ('epoch', replace(gen_random_uuid()::text, '-', '')),
    ('purged_seq', '0');

-- The latest change of every item (or check-in: `kind = 'checkin'`,
-- `item_id` = its id) in every space: devices pull "changes after seq N".
--   present  the item is in this space (its latest change)
--   deleted  the item was deleted
--   moved    the item left this space (it's in another one now)
-- A device that sees only space A removes a moved item; one that sees both
-- gets the `moved` entry first and the `present` one after it, so keeps it.
-- Markers (deleted, moved) older than PRONTO_TOMBSTONE_DAYS are cleared.
--
-- Sequence numbers must become visible in order, or a device could pull 11
-- before 10 commits and never see 10. Every transaction that logs a change
-- first takes the advisory lock in `content/index.rs`, and only then draws
-- from this sequence, holding the lock until it commits.
CREATE SEQUENCE change_seq;
CREATE TABLE changes (
    item_id    uuid NOT NULL,
    space_id   uuid NOT NULL,              -- no foreign key: markers outlive rows
    seq        bigint NOT NULL UNIQUE,
    kind       text NOT NULL,
    state      text NOT NULL CHECK (state IN ('present', 'deleted', 'moved')),
    changed_at timestamptz NOT NULL,
    PRIMARY KEY (item_id, space_id)
);
CREATE INDEX changes_item      ON changes(item_id);
CREATE INDEX changes_space_seq ON changes(space_id, seq);
CREATE INDEX changes_markers   ON changes(changed_at) WHERE state <> 'present';

-- When each field of each item was last written (hybrid logical clock), so
-- concurrent edits merge field by field, latest edit winning.
CREATE TABLE field_clocks (
    item_id uuid NOT NULL REFERENCES items(id) ON DELETE CASCADE,
    field   text NOT NULL,
    clock   text NOT NULL,
    PRIMARY KEY (item_id, field)
);

-- The last pushed change applied for each device (makes pushes idempotent).
CREATE TABLE sync_clients (
    device_id        uuid PRIMARY KEY REFERENCES devices(id) ON DELETE CASCADE,
    last_mutation_id bigint NOT NULL
);
