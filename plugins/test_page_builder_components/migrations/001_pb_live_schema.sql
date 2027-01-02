-- B651 fixture: the tables the live blocks read and write. Each is this
-- plugin's own, declared in `db_tables`.

-- The numbers a LiveCounter block shows, by the name its editor typed.
CREATE TABLE IF NOT EXISTS pb_live_counter (
    name  TEXT PRIMARY KEY,
    value BIGINT NOT NULL DEFAULT 0
);

-- What a LiveSignup block's form stored.
CREATE TABLE IF NOT EXISTS pb_live_signup (
    id      BIGSERIAL PRIMARY KEY,
    counter TEXT NOT NULL,
    email   TEXT NOT NULL,
    note    TEXT NOT NULL DEFAULT ''
);

-- One row per LiveProbe block set to `record`, so a test can prove that the
-- plugin was, or was not, called for a page.
CREATE TABLE IF NOT EXISTS pb_live_call (
    id     BIGSERIAL PRIMARY KEY,
    marker TEXT NOT NULL
);
