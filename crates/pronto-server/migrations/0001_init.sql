-- Pronto's database. Before 1.0 this file is edited in place (see
-- docs/CONVENTIONS.md); from 1.0 on, every change is a new migration.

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

CREATE TABLE space_members (
    space_id uuid NOT NULL REFERENCES spaces(id) ON DELETE CASCADE,
    user_id  uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    role     text NOT NULL CHECK (role IN ('owner', 'member')),
    PRIMARY KEY (space_id, user_id)
);
CREATE INDEX space_members_user ON space_members(user_id);

-- A user's settings. No row means all defaults. Each setting remembers when
-- it was last written (a hybrid logical clock), so edits from several
-- devices merge like item fields: latest edit wins. `seq` comes from
-- `change_seq` (like the change log), so devices pull settings changes in
-- order with everything else.
CREATE TABLE user_settings (
    user_id        uuid PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    theme          text NOT NULL DEFAULT 'system' CHECK (theme IN ('system', 'light', 'dark')),
    timezone       text,                 -- IANA name; NULL: not set
    theme_clock    text,
    timezone_clock text,
    seq            bigint NOT NULL,
    version        bigint NOT NULL,      -- +1 on every write; the ETag
    updated_at     timestamptz NOT NULL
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

-- Projects, tasks, events and notes: the source of truth. (Devices keep
-- their own copies, e.g. as Markdown files; the server has no files.)
--
-- All four kinds in one table ("single-table inheritance"): they share most
-- fields and are often queried together (search, project contents, sync).
-- Per-kind rules are CHECK constraints; per-kind queries use partial indexes.
--
-- Item dates (due, scheduled, completed, start, end, created) are text in
-- their written form: a date (`2026-12-05`), a floating time
-- (`2026-12-05T09:00`) or an instant (`…Z`, `…+01:00`). Their first ten
-- characters are always the calendar date.
CREATE TABLE items (
    id          uuid PRIMARY KEY,
    kind        text NOT NULL CHECK (kind IN ('project', 'task', 'event', 'note')),
    space_id    uuid NOT NULL REFERENCES spaces(id) ON DELETE CASCADE,
    project_id  uuid,                       -- for projects: the parent project
    title       text NOT NULL,
    section     text,
    -- tasks
    parent_id   uuid,
    status      text CHECK (status IN ('todo', 'done', 'cancelled')),
    priority    smallint CHECK (priority BETWEEN 1 AND 4),   -- 1 low … 4 urgent
    due         text,
    scheduled   text,
    duration    integer CHECK (duration BETWEEN 1 AND 10080), -- minutes
    completed   text,
    -- events
    start_at    text,
    end_at      text,
    timezone    text,
    location    text,
    -- tasks and events
    repeat      text,
    -- projects
    color       text,
    sections    text[],                     -- in display order
    -- all
    tags        text[] NOT NULL,            -- as written, in order
    tag_keys    text[] NOT NULL,            -- lowercased, for filtering
    tags_text   text NOT NULL,              -- tags joined by spaces, for search
    extra       jsonb NOT NULL,             -- properties Pronto doesn't interpret
    created     text,
    updated_at  timestamptz NOT NULL,
    version     bigint NOT NULL,            -- +1 on every write; the ETag
    body        text NOT NULL,
    search      tsvector GENERATED ALWAYS AS (
                    setweight(to_tsvector('pronto', title), 'A') ||
                    setweight(to_tsvector('pronto', tags_text), 'B') ||
                    setweight(to_tsvector('pronto', body), 'C')
                ) STORED,

    CHECK (kind = 'task' OR (parent_id IS NULL AND status IS NULL AND priority IS NULL
                             AND due IS NULL AND scheduled IS NULL AND duration IS NULL
                             AND completed IS NULL)),
    CHECK (kind <> 'task' OR status IS NOT NULL),
    CHECK (kind = 'event' OR (start_at IS NULL AND end_at IS NULL AND timezone IS NULL AND location IS NULL)),
    CHECK (kind <> 'event' OR start_at IS NOT NULL),
    CHECK (kind IN ('task', 'event') OR repeat IS NULL),
    CHECK (kind = 'project' OR (color IS NULL AND sections IS NULL)),
    CHECK (kind <> 'project' OR section IS NULL)
);
CREATE INDEX items_space_kind ON items(space_id, kind);
CREATE INDEX items_project    ON items(project_id);
CREATE INDEX items_parent     ON items(parent_id) WHERE kind = 'task';
CREATE INDEX tasks_open_dated ON items(space_id, (coalesce(scheduled, due))) WHERE kind = 'task' AND status = 'todo';
CREATE INDEX events_by_start  ON items(space_id, start_at) WHERE kind = 'event';
CREATE INDEX items_tag_keys   ON items USING gin (tag_keys);
CREATE INDEX items_search     ON items USING gin (search);

-- Sync ----------------------------------------------------------------------

-- `epoch` identifies this database's history. Cursors from another epoch
-- (e.g. after restoring a backup) mean "start over".
-- `purged_seq`: the highest change number of a delete marker that has been
-- cleared. Cursors from before it may have missed a delete: "start over".
CREATE TABLE meta (key text PRIMARY KEY, value text NOT NULL);
INSERT INTO meta (key, value) VALUES
    ('epoch', replace(gen_random_uuid()::text, '-', '')),
    ('purged_seq', '0');

-- The latest change of every item: devices pull "changes after seq N".
-- Deleted items stay as markers (no content) so devices learn about the
-- deletion; markers older than PRONTO_TOMBSTONE_DAYS are cleared.
--
-- Sequence numbers must become visible in order, or a device could pull 11
-- before 10 commits and never see 10. Every transaction that logs a change
-- first takes the advisory lock in `content/index.rs`, and only then draws
-- from this sequence, holding the lock until it commits.
CREATE SEQUENCE change_seq;
CREATE TABLE changes (
    item_id    uuid PRIMARY KEY,
    seq        bigint NOT NULL UNIQUE,
    space_id   uuid NOT NULL,              -- no foreign key: markers outlive rows
    kind       text NOT NULL,
    deleted    boolean NOT NULL,
    changed_at timestamptz NOT NULL
);
CREATE INDEX changes_space_seq ON changes(space_id, seq);
CREATE INDEX changes_markers   ON changes(changed_at) WHERE deleted;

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
