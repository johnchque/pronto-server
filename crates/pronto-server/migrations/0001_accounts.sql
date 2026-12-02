-- Accounts database (pronto.db): who can log in and who can see which space.
-- No content lives here; content is in the vault.
-- Ids are UUIDv7 strings, timestamps are RFC 3339 UTC strings.

CREATE TABLE users (
    id            TEXT PRIMARY KEY,
    username      TEXT NOT NULL UNIQUE,  -- lowercase [a-z0-9_-]
    display_name  TEXT NOT NULL,
    password_hash TEXT NOT NULL,         -- Argon2id PHC string
    is_admin      INTEGER NOT NULL DEFAULT 0,
    created_at    TEXT NOT NULL
);

-- One row per logged-in device. Only a SHA-256 hash of the token is stored.
CREATE TABLE devices (
    id           TEXT PRIMARY KEY,
    user_id      TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name         TEXT NOT NULL,
    token_hash   BLOB NOT NULL UNIQUE,
    created_at   TEXT NOT NULL,
    last_seen_at TEXT
);
CREATE INDEX devices_user ON devices(user_id);

-- A space is a top-level folder of the vault.
CREATE TABLE spaces (
    id          TEXT PRIMARY KEY,
    folder      TEXT NOT NULL UNIQUE,
    name        TEXT NOT NULL,
    -- Set for a user's personal space; NULL for shared spaces.
    personal_of TEXT UNIQUE REFERENCES users(id) ON DELETE SET NULL,
    created_at  TEXT NOT NULL
);

CREATE TABLE space_members (
    space_id TEXT NOT NULL REFERENCES spaces(id) ON DELETE CASCADE,
    user_id  TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    role     TEXT NOT NULL CHECK (role IN ('owner', 'member')),
    PRIMARY KEY (space_id, user_id)
);
CREATE INDEX space_members_user ON space_members(user_id);
